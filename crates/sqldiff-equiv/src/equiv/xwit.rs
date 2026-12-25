//! Witnesses for statement pairs across dialects, found on the canonical
//! terms (`canon`).
//!
//! Two statements whose terms differ only where no rule in `compare`
//! explains the difference (a changed comparison operator, a dropped or
//! changed WHERE, a different parameter, literal or column) are run on a
//! small database: one table of one or two rows plus the parameter values.
//! A witness is an assignment under which both statements finish and their
//! observable results differ: the rows a DELETE or UPDATE leaves, the row an
//! INSERT adds, the rows a query returns, a returned value or the values the
//! OUT parameters get. An `UPDATE … FROM OPENJSON` is run for one kind of
//! document (`json_source`).
//!
//! The terms are dialect-neutral: every place where the dialects behave
//! differently is an explicit part of the term. The evaluator only models
//! terms whose meaning is the same in every dialect for the values it uses
//! (integers, NULL, short ASCII strings without blanks, opaque values that
//! are only copied, date or time values that a column is only compared
//! with for equality, `typed_columns`, the 0 and 1 of a T-SQL bit column
//! that is a PostgreSQL boolean, `bit_domain`, and the period end of a
//! current row, `current_end`), and gives up on anything else, so the search
//! never claims more than it can show. Values are chosen within the parameter and
//! catalog types; what it cannot know without a catalog (column types,
//! constraints, triggers) is stated as an assumption.

use std::collections::{BTreeMap, BTreeSet};

use sqldiff_syntax::Dialect;

use super::lower::Unit;
use super::schema::{Column, Fam, Schema, Table, Ty};
use super::term::{self, Term};
use crate::model::Assumption;

pub fn witness_data() -> Assumption {
    Assumption::default(
        "ASM-WITNESS-DATA",
        "The tables can hold the witness rows: the columns it sets are ordinary columns that hold the numbers, strings, date and time values or NULLs it gives them, a row of a system-versioned table is a current row, whose period end is end of time on each side, a column the statement fills from a JSON document holds a value of the type the statement reads it as, and no constraint or trigger rejects or replaces the write",
    )
}

/// One side of the comparison.
pub struct Side<'u> {
    pub unit: &'u Unit,
    pub schema: &'u Schema,
    pub name: String,
}

pub struct Found {
    pub witness: String,
    pub assumptions: Vec<Assumption>,
}

type R<T> = Result<T, String>;

// ---- values ------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum V {
    Null,
    Int(i64),
    Str(String),
    /// A value of a type the witness does not need to know; only copied.
    Tok(u8),
    /// A date or time column's value (`typed_columns`): the value of a
    /// literal it is compared with, or None for a value different from all
    /// of them.
    Temporal(Option<Literal>),
    /// A T-SQL bit column's 0 or 1, which is the PostgreSQL boolean column's
    /// false or true (`bit_domain`); only compared with 0 or 1.
    Bit(bool),
    /// The period-end column of a current row (`current_end`): each side's
    /// end of time, `END_TSQL` in SQL Server and `END_PG` in PostgreSQL.
    CurrentEnd,
}

/// T-SQL's end of time, as a current row's `datetime2(7)` period end holds it.
const END_TSQL: &str = "9999-12-31 23:59:59.9999999";
/// The value it is in PostgreSQL (ASM-END-OF-TIME).
const END_PG: &str = "9999-12-31 23:59:59.999999";

/// A date or time literal as canon writes it, `(tval kind text)`: kind
/// `date`, `time` or `ts`, and the one text its value has
/// (`yyyy-mm-dd`, `hh:mm:ss[.f]`, `yyyy-mm-dd hh:mm:ss[.f]`, no trailing
/// zeros in the fraction; `literal::convert` is the only producer), so two
/// literals of a kind are the same value exactly when they are the same text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Literal {
    kind: String,
    text: String,
}

impl Literal {
    fn of(t: &Term) -> Option<Literal> {
        if !t.is("tval") || t.kids().len() != 2 {
            return None;
        }
        let kind = t.kid(0)?.atom()?;
        matches!(kind, "date" | "time" | "ts").then_some(())?;
        Some(Literal {
            kind: kind.to_string(),
            text: t.kid(1)?.atom()?.to_string(),
        })
    }

    /// Whether a column of type `ty` in dialect `d` can hold exactly this
    /// value. Only the column's own family: a date literal for a date, a time
    /// for a time, a timestamp for a timestamp without time zone, with at
    /// least the literal's fraction digits. T-SQL datetime (1/300 s, from
    /// 1753) surely holds multiples of 10 ms; smalldatetime whole minutes
    /// from 1900 to 2078 (and a part of 2079, left out).
    fn fits(&self, ty: &Ty, d: Dialect) -> bool {
        let fraction = self.text.split_once('.').map_or(0, |x| x.1.len()) as u32;
        let year: u32 = self.text.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
        match (self.kind.as_str(), ty.fam) {
            ("date", Fam::Date) => true,
            ("time", Fam::Time) => ty.len.is_some_and(|p| fraction <= p),
            ("ts", Fam::Timestamp) => match ty.scale {
                None => ty.len.is_some_and(|p| fraction <= p),
                Some(300) => d == Dialect::Tsql && fraction <= 2 && year >= 1753,
                Some(60) => {
                    d == Dialect::Tsql
                        && fraction == 0
                        && self.text.ends_with(":00")
                        && (1900..=2078).contains(&year)
                }
                Some(_) => false,
            },
            _ => false,
        }
    }

    fn show(&self) -> String {
        let kind = match self.kind.as_str() {
            "date" => "DATE",
            "time" => "TIME",
            _ => "TIMESTAMP",
        };
        format!("{kind} '{}'", self.text)
    }
}

impl V {
    fn show(&self) -> String {
        match self {
            V::Null => "NULL".into(),
            V::Int(i) => i.to_string(),
            V::Str(s) => format!("'{s}'"),
            V::Tok(k) => format!("<value {k}>"),
            V::Temporal(Some(l)) => l.show(),
            V::Temporal(None) => "another value".into(),
            V::Bit(false) => "0 (false)".into(),
            V::Bit(true) => "1 (true)".into(),
            V::CurrentEnd => "end of time".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum T3 {
    T,
    F,
    U,
}

impl T3 {
    fn not(self) -> T3 {
        match self {
            T3::T => T3::F,
            T3::F => T3::T,
            T3::U => T3::U,
        }
    }
}

/// Why an evaluation stopped.
enum Stop {
    /// The world makes a statement fail (division by zero, overflow):
    /// try another one.
    Fail,
    /// The term is outside what the evaluator models.
    Unsupported(String),
}

type E<T> = Result<T, Stop>;

fn unsupported<T>(s: impl Into<String>) -> E<T> {
    Err(Stop::Unsupported(s.into()))
}

/// Integers beyond this range might not fit the column or parameter type.
const LIMIT: i64 = 1 << 30;

// ---- slots and kinds ----------------------------------------------------

/// An input: a parameter (by position, from 1) or a column of the table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Slot {
    Param(usize),
    Col(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Any,
    Num,
    Str,
}

/// What the statements need from their inputs.
#[derive(Default)]
struct Need {
    table: Option<String>,
    /// The statement reads no table of its own, so a subquery's columns
    /// are the only ones in scope.
    scalar_ok: bool,
    kinds: BTreeMap<Slot, Kind>,
    /// Slots that must hold the same kind (a column set from an expression).
    links: Vec<(Slot, Slot)>,
    ints: BTreeSet<i64>,
    strs: BTreeSet<String>,
    /// Columns compared with date or time literals, and those literals
    /// (`typed_columns` checks that they are used no other way).
    temporal: BTreeMap<String, BTreeSet<Literal>>,
}

impl Need {
    fn unify(&mut self, s: Slot, k: Kind) -> R<()> {
        let cur = self.kinds.entry(s.clone()).or_insert(Kind::Any);
        match (*cur, k) {
            (_, Kind::Any) => Ok(()),
            (Kind::Any, k) => {
                *cur = k;
                Ok(())
            }
            (c, k) if c == k => Ok(()),
            _ => Err(format!("{s:?} is used both as a number and as a string")),
        }
    }

    fn slot(&self, t: &Term) -> R<Option<Slot>> {
        if t.is("sym") {
            let id = t.kid(0).and_then(Term::atom).unwrap_or("");
            return match id.strip_prefix('p').and_then(|x| x.parse::<usize>().ok()) {
                Some(i) if i > 0 => Ok(Some(Slot::Param(i))),
                _ => Err(format!("variable `{id}` is not a parameter")),
            };
        }
        if t.is("col") {
            let tab = t.kid(0).and_then(Term::atom).unwrap_or("?");
            let col = t.kid(1).and_then(Term::atom).unwrap_or("");
            if Some(tab) != self.table.as_deref() {
                return Err(format!("column of another table ({tab})"));
            }
            return Ok(Some(Slot::Col(col.to_string())));
        }
        Ok(None)
    }

    /// A value expression used as kind `k`.
    fn value(&mut self, t: &Term, k: Kind) -> R<()> {
        if let Some(s) = self.slot(t)? {
            return self.unify(s, k);
        }
        match (t.head(), t) {
            ("null", Term::A(_)) => Ok(()),
            ("num", _) => {
                if k == Kind::Str {
                    return Err("number used as a string".into());
                }
                let v = num(t).ok_or("non-integer number")?;
                self.ints.insert(v);
                Ok(())
            }
            ("str", _) => {
                if k == Kind::Num {
                    return Err("string used as a number".into());
                }
                let s = t.kid(0).and_then(Term::atom).unwrap_or("");
                if !plain_str(s) {
                    return Err("string literal with blanks or non-ASCII characters".into());
                }
                self.strs.insert(s.to_string());
                Ok(())
            }
            ("add" | "sub" | "mul", Term::N(_, kids)) if kids.len() == 2 && k != Kind::Str => {
                for x in kids {
                    self.value(x, Kind::Num)?;
                }
                Ok(())
            }
            ("neg", Term::N(_, kids)) if kids.len() == 1 && k != Kind::Str => {
                self.value(&kids[0], Kind::Num)
            }
            ("conv", Term::N(_, kids)) if kids.len() == 2 && k != Kind::Str => {
                conv_max(&kids[0]).ok_or("conversion to a non-numeric type")?;
                self.value(&kids[1], Kind::Num)
            }
            // A dialect's conversion of a number: the same for the integers
            // the search uses (see `dcast_int`).
            ("dcast", Term::N(_, kids)) if k != Kind::Str && dcast_int(t).is_some() => {
                self.value(&kids[4], Kind::Num)
            }
            // A subquery value, only where no other table is in scope.
            ("scalar", Term::N(_, kids)) if kids.len() == 3 && self.scalar_ok => {
                if !matches!(kids[2].atom(), Some("null" | "error" | "unchanged")) {
                    return Err("subquery without rows".into());
                }
                let q = query(&kids[0], false)?;
                if q.items.len() != 1 {
                    return Err("subquery with several columns".into());
                }
                match &self.table {
                    Some(t) if *t != q.table => return Err("subqueries on two tables".into()),
                    _ => self.table = Some(q.table.clone()),
                }
                self.pred(q.filter)?;
                self.value(q.items[0], k)
            }
            (h, _) => Err(format!("`{h}` is not evaluated")),
        }
    }

    /// The kind an assigned value gives its column.
    fn assigned(&mut self, col: &str, v: &Term) -> R<()> {
        let c = Slot::Col(col.to_string());
        self.unify(c.clone(), Kind::Any)?;
        if let Some(s) = self.slot(v)? {
            self.unify(s.clone(), Kind::Any)?;
            self.links.push((c, s));
            return Ok(());
        }
        let k = match v.head() {
            "num" | "add" | "sub" | "mul" | "neg" => Kind::Num,
            "str" => Kind::Str,
            _ => Kind::Any,
        };
        self.unify(c, k)?;
        self.value(v, k)
    }

    fn pred(&mut self, t: &Term) -> R<()> {
        let kids = t.kids();
        match t.head() {
            "-" if t.atom().is_some() => Ok(()),
            "cmp" if kids.len() == 3 => {
                op(&kids[0])?;
                if let Some((col, lit)) = typed_cmp(t) {
                    let Some(Slot::Col(c)) = self.slot(col)? else {
                        return Err(
                            "a date or time literal compared with other than a column".into()
                        );
                    };
                    self.temporal.entry(c).or_default().insert(lit);
                    return Ok(());
                }
                self.value(&kids[1], Kind::Num)?;
                self.value(&kids[2], Kind::Num)
            }
            "strcmp" if kids.len() == 5 => {
                let o = kids[0].atom().unwrap_or("");
                if o != "=" && o != "<>" {
                    return Err("string ordering comparison".into());
                }
                if !matches!(kids[1].atom(), Some("ci" | "cs")) {
                    return Err("string comparison collation".into());
                }
                if !matches!(kids[2].atom(), Some("pad" | "nopad" | "pad-mixed")) {
                    return Err("string comparison padding".into());
                }
                self.value(&kids[3], Kind::Str)?;
                self.value(&kids[4], Kind::Str)
            }
            "and" | "or" if !kids.is_empty() => kids.iter().try_for_each(|k| self.pred(k)),
            "not" if kids.len() == 1 => self.pred(&kids[0]),
            "isnull" if kids.len() == 2 => {
                flag(&kids[1])?;
                self.value(&kids[0], Kind::Any)
            }
            // Without a dialect tag: membership of numbers.
            "in" if kids.len() == 3 && kids[1].is("list") => {
                flag(&kids[2])?;
                self.value(&kids[0], Kind::Num)?;
                kids[1]
                    .kids()
                    .iter()
                    .try_for_each(|x| self.value(x, Kind::Num))
            }
            "between" if kids.len() == 4 => {
                flag(&kids[3])?;
                for x in &kids[..3] {
                    self.value(x, Kind::Num)?;
                }
                Ok(())
            }
            h => Err(format!("condition `{h}` is not evaluated")),
        }
    }

    fn propagate(&mut self) -> R<()> {
        loop {
            let mut changed = false;
            for (x, y) in self.links.clone() {
                let (kx, ky) = (self.kinds[&x], self.kinds[&y]);
                if kx != ky {
                    if kx == Kind::Any {
                        self.unify(x, ky)?;
                    } else {
                        self.unify(y, kx)?;
                    }
                    changed = true;
                }
            }
            if !changed {
                return Ok(());
            }
        }
    }
}

fn num(t: &Term) -> Option<i64> {
    let v: i64 = t.kid(0)?.atom()?.parse().ok()?;
    (v.abs() < LIMIT).then_some(v)
}

/// Short ASCII words with a letter: they compare the same under every
/// collation and padding rule, and are not dates or numbers in disguise.
fn plain_str(s: &str) -> bool {
    s.len() <= 30
        && s.chars().any(|c| c.is_ascii_alphabetic())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn op(t: &Term) -> R<&str> {
    match t.atom() {
        Some(o @ ("=" | "<>" | "<" | ">" | "<=" | ">=")) => Ok(o),
        _ => Err("comparison operator".into()),
    }
}

/// `col = literal` or `col <> literal` (either order) on canon's terms: the
/// column term and the date or time literal.
fn typed_cmp(t: &Term) -> Option<(&Term, Literal)> {
    let [o, x, y] = t.kids() else { return None };
    if !t.is("cmp") || !matches!(o.atom(), Some("=" | "<>")) {
        return None;
    }
    [(x, y), (y, x)]
        .into_iter()
        .find_map(|(c, l)| c.is("col").then(|| Literal::of(l).map(|l| (c, l)))?)
}

/// How many literals one column may be compared with.
const MAX_LITERALS: usize = 8;

/// The domains of the columns compared with date or time literals. Such a
/// column is an abstract value: the value of one of the literals, another
/// value, or NULL. That is every case its comparisons can tell apart, and
/// "another value" exists, since a date, time or timestamp type holds far
/// more than `MAX_LITERALS` values (the fewest, time(0), has 86,400). That
/// only holds when:
/// - the statements use the column nowhere else: not selected, assigned,
///   set, ordered by, or compared with anything but such literals;
/// - the catalogs of both sides give it a type that holds each literal's
///   value (`Literal::fits`): a column that cannot hold one is never equal
///   to it, so a row with that value is no possible row;
/// - neither side fills it itself (computed or period column).
///
/// A period column of a system-versioned table that meets the conditions of
/// `current_end` instead holds that one value in every row.
fn typed_columns(
    what: What,
    need: &Need,
    terms: [&Term; 2],
    sides: [&Side; 2],
) -> R<Vec<(String, Vec<V>)>> {
    let mut out = Vec::new();
    let Some(table) = need.table.as_deref() else {
        return Ok(out);
    };
    for (col, literals) in &need.temporal {
        if literals.len() > MAX_LITERALS {
            return Err(format!("{col} is compared with too many literals"));
        }
        let this = |t: &Term| {
            t.is("col")
                && t.kid(0).and_then(Term::atom) == Some(table)
                && t.kid(1).and_then(Term::atom) == Some(col.as_str())
        };
        for t in terms {
            let compared = t.count(&|x| typed_cmp(x).is_some_and(|(c, _)| this(c)));
            let assigned = t.any(&|x| x.is("kv") && x.kid(0).and_then(Term::atom) == Some(col));
            if assigned || t.count(&this) != compared {
                return Err(format!(
                    "{col} is used other than compared for equality with date or time literals"
                ));
            }
        }
        if sides
            .iter()
            .any(|s| catalog_column(s, table, col).is_some_and(|c| c.period))
        {
            current_end(what, table, col, terms, sides)?;
            out.push((col.clone(), vec![V::CurrentEnd]));
            continue;
        }
        for side in sides {
            let c = catalog_column(side, table, col)
                .ok_or_else(|| format!("{col} is a column of unknown type"))?;
            if c.generated || c.period {
                return Err(format!("{col} is filled by the database"));
            }
            if let Some(l) = literals.iter().find(|l| !l.fits(&c.ty, side.unit.dialect)) {
                return Err(format!("{col} may not hold the value of {}", l.show()));
            }
        }
        let mut domain: Vec<V> = literals
            .iter()
            .map(|l| V::Temporal(Some(l.clone())))
            .collect();
        domain.push(V::Temporal(None));
        if !not_null(sides, col, Some(table)) {
            domain.push(V::Null);
        }
        out.push((col.clone(), domain));
    }
    Ok(out)
}

/// The table `table` (as canon names it) in one side's catalog.
fn catalog_table<'s>(side: &Side<'s>, table: &str) -> Option<&'s Table> {
    let (schema, name) = match table.rsplit_once('.') {
        Some((s, n)) => (Some(s), n),
        None => (None, table),
    };
    side.schema.table_exact(schema, name)
}

/// The column `col` of `table` in one side's catalog.
fn catalog_column<'s>(side: &Side<'s>, table: &str, col: &str) -> Option<&'s Column> {
    catalog_table(side, table)?.column(col)
}

/// Whether `col` is a `bit` column in the T-SQL catalog and a `boolean`
/// column in the PostgreSQL one.
fn bit_boolean(sides: [&Side; 2], table: &str, col: &str) -> bool {
    let is = |d: Dialect, fam: Fam, len: Option<u32>| {
        sides.iter().any(|s| {
            s.unit.dialect == d
                && catalog_column(s, table, col).is_some_and(|c| c.ty.fam == fam && c.ty.len == len)
        })
    };
    is(Dialect::Tsql, Fam::Int, Some(1)) && is(Dialect::Postgres, Fam::Bool, None)
}

/// `this = 0`, `this <> 1` and the like (either order), or a null test of
/// `this`: the uses under which a bit and a boolean column select the same
/// rows.
fn bit_test(t: &Term, this: &dyn Fn(&Term) -> bool) -> bool {
    let bit = |x: &Term| x.is("num") && matches!(x.kid(0).and_then(Term::atom), Some("0" | "1"));
    match (t.head(), t.kids()) {
        ("cmp", [o, x, y]) => {
            matches!(o.atom(), Some("=" | "<>")) && (this(x) && bit(y) || bit(x) && this(y))
        }
        ("isnull", [x, _]) => this(x),
        _ => false,
    }
}

/// The values of a `bit_boolean` column that the statements compare: 0
/// (false), 1 (true), and NULL where neither catalog forbids it. Only when
/// every use of the column in both statements is a `bit_test`: SQL Server
/// compares a bit with another number as int (and reads any non-zero number
/// as 1 where it converts to bit), and PostgreSQL has no `boolean = integer`,
/// so canon's numbers stand for the same test on both sides only for 0 and 1.
/// The column is one neither database fills.
fn bit_domain(table: &str, col: &str, terms: [&Term; 2], sides: [&Side; 2]) -> R<Vec<V>> {
    let this = |t: &Term| {
        t.is("col")
            && t.kid(0).and_then(Term::atom) == Some(table)
            && t.kid(1).and_then(Term::atom) == Some(col)
    };
    for t in terms {
        let assigned = t.any(&|x| x.is("kv") && x.kid(0).and_then(Term::atom) == Some(col));
        if assigned || t.count(&this) != t.count(&|x| bit_test(x, &this)) {
            return Err(format!(
                "bit column {col} is used other than compared with 0 or 1"
            ));
        }
    }
    for side in sides {
        let c = catalog_column(side, table, col)
            .ok_or_else(|| format!("{col} is a column of unknown type"))?;
        if c.generated || c.identity || c.period {
            return Err(format!("{col} is filled by the database"));
        }
    }
    let mut domain = vec![V::Bit(false), V::Bit(true)];
    if !not_null(sides, col, Some(table)) {
        domain.push(V::Null);
    }
    Ok(domain)
}

/// Whether the witness may put only current rows into the table, so that the
/// period column `col` holds end of time on each side. SQL Server keeps every
/// row of a system-versioned table that way (a row that ended is in the
/// history table), and the converted PostgreSQL column holds the 6-digit
/// value (ASM-END-OF-TIME). Only when:
/// - on a T-SQL side the column is the period's end (not its start) and
///   `datetime2(7)`; on a PostgreSQL side it is an ordinary `timestamp(6)`;
/// - each statement uses it only in `=` with its own side's end of time, so
///   the comparison is true of every row on both sides;
/// - the statement only reads the table: what a write leaves or triggers in
///   the period columns is not modelled.
fn current_end(what: What, table: &str, col: &str, terms: [&Term; 2], sides: [&Side; 2]) -> R<()> {
    if matches!(what, What::Delete | What::Update | What::Insert) {
        return Err(format!(
            "{col} is a period column of a table the statement writes"
        ));
    }
    let this = |t: &Term| {
        t.is("col")
            && t.kid(0).and_then(Term::atom) == Some(table)
            && t.kid(1).and_then(Term::atom) == Some(col)
    };
    for (term, side) in terms.into_iter().zip(sides) {
        let c = catalog_column(side, table, col)
            .ok_or_else(|| format!("{col} is a column of unknown type"))?;
        let (end, digits, holds) = match side.unit.dialect {
            Dialect::Tsql => (END_TSQL, 7, c.period_end),
            Dialect::Postgres => (END_PG, 6, !c.period && !c.generated),
            _ => return Err(format!("{col} is filled by the database")),
        };
        let ty = c.ty;
        if !holds
            || c.identity
            || ty.fam != Fam::Timestamp
            || ty.scale.is_some()
            || ty.len != Some(digits)
        {
            return Err(format!("{col} may not hold end of time as a period end"));
        }
        let at_end = |t: &Term| {
            typed_cmp(t).is_some_and(|(x, l)| {
                this(x) && t.kid(0).and_then(Term::atom) == Some("=") && l.text == end
            })
        };
        if term.count(&this) != term.count(&at_end) {
            return Err(format!(
                "period column {col} is used other than `=` end of time"
            ));
        }
    }
    Ok(())
}

fn flag(t: &Term) -> R<bool> {
    match t.atom() {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err("flag".into()),
    }
}

// ---- statements ---------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    Delete,
    Update,
    Insert,
    Query,
    Return,
    Assign,
    /// `SELECT` assigning several variables.
    AssignRow,
}

/// The parts of a statement the evaluator runs.
struct Stmt<'t> {
    what: What,
    table: Option<String>,
    filter: Option<&'t Term>,
    /// UPDATE SET / INSERT values, by column.
    sets: Vec<(String, &'t Term)>,
    /// Query items or the returned value.
    items: Vec<&'t Term>,
    distinct: bool,
    /// TOP / LIMIT: at most this many rows (the world keeps to fewer
    /// qualifying rows, so which ones are kept never matters).
    limit: Option<usize>,
    /// Assigned variables.
    targets: Vec<String>,
    /// The FROM list of an `UPDATE … FROM`.
    from: Option<&'t Term>,
    /// Columns assigned from the JSON document: their values are unknown,
    /// so they are left out of what is compared (`json_source`).
    unknown: BTreeSet<String>,
}

/// A query over one table: `(q distinct items from where group having order page lock)`.
struct Query<'t> {
    table: String,
    filter: &'t Term,
    items: Vec<&'t Term>,
    distinct: bool,
    limit: Option<usize>,
}

fn query(t: &Term, named_items: bool) -> R<Query<'_>> {
    let q = t.kids();
    if !t.is("q") || q.len() != 9 {
        return Err("query shape".into());
    }
    let distinct = match &q[0] {
        Term::A(s) if s == "all" => false,
        Term::A(s) if s == "distinct" => true,
        _ => return Err("DISTINCT under a collation".into()),
    };
    let from = q[2].kids();
    if !q[2].is("from") || from.len() != 1 || !from[0].is("t") {
        return Err("query over other than one table".into());
    }
    let none = |x: &Term| x.atom() == Some("-");
    if !q[4].is("group") || !q[4].kids().is_empty() || !none(&q[5]) {
        return Err("grouping".into());
    }
    let limit = if none(&q[7]) {
        None
    } else {
        let p = q[7].kids();
        let zero = p.first().is_some_and(|o| o.is("num") && num(o) == Some(0));
        match p.get(1) {
            Some(l) if zero && l.is("num") => match num(l) {
                Some(n) if n >= 1 => Some(n as usize),
                _ => return Err("paging".into()),
            },
            _ => return Err("paging".into()),
        }
    };
    let mut items = Vec::new();
    for it in q[1].kids() {
        if named_items {
            if !it.is("item") || it.kids().len() != 2 {
                return Err("select item".into());
            }
            items.push(&it.kids()[0]);
        } else {
            items.push(it);
        }
    }
    Ok(Query {
        table: table_atom(from[0].kid(0))?,
        filter: &q[3],
        items,
        distinct,
        limit,
    })
}

/// For a dialect's conversion (`dcast`) of a number, or of a value of
/// unknown type, to a number: the largest integer it keeps. An integer in
/// range converts unchanged in every dialect (the dialects differ only on
/// fractions, text and out-of-range values), and the search only uses
/// integers.
fn dcast_int(t: &Term) -> Option<i64> {
    let src = t.kid(3)?;
    let numeric_src = src.atom() == Some("?")
        || matches!(
            src.kid(0).and_then(Term::atom),
            Some("Int" | "Exact" | "Float")
        );
    if !numeric_src {
        return None;
    }
    conv_max(t.kid(2)?)
}

/// Largest value of a numeric conversion target `(ty Fam len scale)`.
fn conv_max(t: &Term) -> Option<i64> {
    // `int_max` gives None for every other family.
    int_max(&ty_of(t)?)
}

/// The type a `(ty Fam len scale)` term names, of the families a conversion
/// the witness evaluates or passes over can have.
fn ty_of(t: &Term) -> Option<Ty> {
    if !t.is("ty") {
        return None;
    }
    let k = t.kids();
    let fam = match k.first()?.atom()? {
        "Int" => Fam::Int,
        "Exact" => Fam::Exact,
        "Float" => Fam::Float,
        "Char" => Fam::Char,
        "VarChar" => Fam::VarChar,
        "Date" => Fam::Date,
        "Bool" => Fam::Bool,
        _ => return None,
    };
    let n = |i: usize| k.get(i).and_then(Term::atom).and_then(|x| x.parse().ok());
    Some(Ty {
        fam,
        len: n(1),
        scale: n(2),
    })
}

fn table_atom(t: Option<&Term>) -> R<String> {
    let s = t.and_then(Term::atom).ok_or("table")?;
    if s.contains(':') || s.contains('#') || s.contains('@') || s == "?" {
        return Err(format!("table `{s}` is not a plain table"));
    }
    Ok(s.to_string())
}

fn kv_list(set: Option<&Term>) -> R<Vec<(String, &Term)>> {
    let set = set.filter(|s| s.is("set")).ok_or("SET list")?;
    set.kids()
        .iter()
        .map(|kv| {
            if !kv.is("kv") || kv.kids().len() != 2 {
                return Err("assignment of several columns".to_string());
            }
            Ok((
                kv.kids()[0].atom().ok_or("column")?.to_string(),
                &kv.kids()[1],
            ))
        })
        .collect()
}

fn variable(t: &Term) -> R<String> {
    t.is("sym")
        .then(|| t.kid(0).and_then(Term::atom))
        .flatten()
        .map(str::to_string)
        .ok_or_else(|| "assigned variable".into())
}

/// An ORDER BY key that cannot fail: a column, a parameter, a literal or a
/// random value.
fn plain_order_key(t: &Term) -> bool {
    t.is("ord")
        && t.kid(0)
            .is_some_and(|k| matches!(k.head(), "col" | "sym" | "num" | "str" | "fresh"))
}

fn statement(t: &Term) -> R<Stmt<'_>> {
    let k = t.kids();
    let base = |what| Stmt {
        what,
        table: None,
        filter: None,
        sets: Vec::new(),
        items: Vec::new(),
        distinct: false,
        limit: None,
        targets: Vec::new(),
        from: None,
        unknown: BTreeSet::new(),
    };
    match t.head() {
        "delete" if k.len() == 2 => Ok(Stmt {
            table: Some(table_atom(k.first())?),
            filter: Some(&k[1]),
            ..base(What::Delete)
        }),
        "update" if k.len() == 3 => Ok(Stmt {
            table: Some(table_atom(k.first())?),
            sets: kv_list(k.get(1))?,
            filter: Some(&k[2]),
            ..base(What::Update)
        }),
        // Only over one OPENJSON source (`search` checks it).
        "update-from" if k.len() == 4 => Ok(Stmt {
            table: Some(table_atom(k.first())?),
            sets: kv_list(k.get(1))?,
            from: Some(&k[2]),
            filter: Some(&k[3]),
            ..base(What::Update)
        }),
        "insert1" if k.len() == 2 => Ok(Stmt {
            table: Some(table_atom(k.first())?),
            sets: kv_list(k.get(1))?,
            ..base(What::Insert)
        }),
        "return" if k.len() == 1 => Ok(Stmt {
            items: vec![&k[0]],
            ..base(What::Return)
        }),
        "resultset" if k.len() == 1 => {
            let q = query(&k[0], true)?;
            Ok(Stmt {
                table: Some(q.table),
                filter: Some(q.filter),
                items: q.items,
                distinct: q.distinct,
                limit: q.limit,
                ..base(What::Query)
            })
        }
        // Only an OUT parameter's value is seen by the caller (`search`
        // checks that nothing later reads or sets it).
        "assign" if k.len() == 2 && k[0].is("sym") => Ok(Stmt {
            targets: vec![variable(&k[0])?],
            items: vec![&k[1]],
            ..base(What::Assign)
        }),
        // `SELECT @a = x, @b = y FROM t …`: the same, for several OUT
        // parameters set from one row.
        "assign-row" if k.len() == 2 && k[0].is("targets") && k[1].is("scalar") => {
            let t = k[1].kid(0).ok_or("assign-row shape")?;
            let q = query(t, false)?;
            // One row is read, so the order never picks it; a key that can
            // fail (a division) could still stop the statement.
            let order = &t.kids()[6];
            if !order.is("order") || !order.kids().iter().all(plain_order_key) {
                return Err("ORDER BY of an expression".into());
            }
            let targets = k[0].kids().iter().map(variable).collect::<R<Vec<_>>>()?;
            if targets.len() != q.items.len() {
                return Err("assign-row shape".into());
            }
            Ok(Stmt {
                table: Some(q.table),
                filter: Some(q.filter),
                items: q.items,
                distinct: q.distinct,
                limit: q.limit,
                targets,
                ..base(What::AssignRow)
            })
        }
        h => Err(format!("`{h}` statements are not evaluated")),
    }
}

// ---- UPDATE … FROM OPENJSON ----------------------------------------------

/// The document parameter of an `UPDATE … FROM OPENJSON`.
struct Json {
    param: usize,
    /// The properties the statement reads.
    keys: Vec<String>,
}

fn unhex(s: &str) -> Option<String> {
    let b = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(b).ok()
}

/// Whether a column of type `column` certainly takes some non-null value an
/// OPENJSON column of type `read_as` (the `jc` term's type, `json_type_tag`)
/// reads, in both dialects and without error. One value per WITH type does for
/// every column admitted here: a one-letter string, 0, a date, false. Pairs
/// of one family only; anything else, such as a number into a string column,
/// a date into a timestamp or T-SQL `text`, is not claimed. The same table
/// decides which `conv` targets that value passes (`passed_on`): the value
/// stays what it was, a string at most blank-padded in CHAR.
fn takes(column: Ty, read_as: &str) -> bool {
    match read_as.split(':').next() {
        Some("str") => {
            matches!(column.fam, Fam::Char | Fam::VarChar) && column.len.map_or(true, |l| l >= 1)
        }
        // 0 is in every integer type's range, T-SQL tinyint and bit included.
        Some("int" | "bigint") => matches!(column.fam, Fam::Int | Fam::Exact | Fam::Float),
        Some("dec") => matches!(column.fam, Fam::Exact | Fam::Float),
        Some("date") => column.fam == Fam::Date,
        // PostgreSQL boolean, or T-SQL bit (an integer of one bit).
        Some("bool") => {
            column.fam == Fam::Bool || (column.fam == Fam::Int && column.len == Some(1))
        }
        _ => false,
    }
}

/// The type (`jc`'s tag) of the OPENJSON column of source `source` whose value
/// the assigned value `v` passes on when that column is not NULL, without
/// failing for the witness's value of that type (`takes`); `cols` is the
/// source's column list and `column` the target column `v` is assigned to.
/// None for any other value. `v` is the source column itself, or it under any
/// number of:
/// - `conv`, the conversion a store implies, which canon writes only where
///   the dialects convert alike (a dialect's own is `dcast`, a dropped
///   fraction an inner `trunc`, an explicit one `cast`: none is admitted), to
///   a type `takes` says the value passes;
/// - `coalesce(value, column)` or `coalesce(value, NULL)`, which `COALESCE`
///   and an `ISNULL` that cuts nothing lower to: the result is the first
///   argument's value, and the other has the target column's type or none, so
///   the two meet in that column's family (`takes`, checked by the caller).
///   Another column or a literal could decide the result type and make the
///   statement fail on a value it never returns (`COALESCE('a', 0)`), and a
///   column in first place gives its own value.
fn passed_on<'t>(v: &Term, source: &str, column: &Term, cols: &'t Term) -> Option<&'t str> {
    if v.is("col") {
        (v.kid(0).and_then(Term::atom) == Some(source)).then_some(())?;
        let jc = cols.kids().iter().find(|c| c.kid(0) == v.kid(1))?;
        return jc.kid(3).and_then(Term::atom);
    }
    match v.kids() {
        [ty, x] if v.is("conv") => {
            let read_as = passed_on(x, source, column, cols)?;
            takes(ty_of(ty)?, read_as).then_some(read_as)
        }
        [f, x, other]
            if v.is("fn")
                && f.atom() == Some("coalesce")
                && (other == column || other.atom() == Some("null")) =>
        {
            passed_on(x, source, column, cols)
        }
        _ => None,
    }
}

/// Admits a pair of `UPDATE t SET … FROM OPENJSON(@doc) WITH (…) WHERE …`
/// and takes the columns assigned from the document out of the comparison.
///
/// The witness picks for `@doc` one JSON object that holds every property
/// the statement reads, each with a non-null scalar in the plain form of its
/// column's type (ASM-OPENJSON-VALUES). Such a document gives exactly one
/// source row on both sides: OPENJSON reads an object as one row (only `{}`
/// has none, and this object has a property), and the PostgreSQL form
/// (`canon::pg_json_rows`, the only one lowered to `openjson`) passes an
/// object other than `{}` to `jsonb_array_elements` wrapped in a one-element
/// array. No path, lax or strict, fails or reads NULL, because every
/// property is there, and no conversion fails, because each value is one of
/// its type; two columns reading one property could ask two forms of it, so
/// that is refused. Each row the filter keeps is then updated once.
///
/// A column assigned from the document must be able to take such a value, or
/// every such document fails both statements alike (a `date` into an `int`
/// column) and there is no difference to show. So on both sides the target
/// column's type must be known from the schema and take the WITH type without
/// error for some value (`takes`), and the column must not be an identity,
/// generated or period column. The document can hold that value: a string
/// short enough for a `varchar(10)` column read as `nvarchar(50)`, 0, a date.
///
/// What the assigned columns then hold is not computed: they are left out of
/// the rows compared on both sides (two row sets that differ without them
/// differ with them). That no constraint or trigger rejects the document's
/// values is part of ASM-WITNESS-DATA. It is enough that computing them cannot
/// fail for the chosen document, so a value read from the document must, on
/// both sides, pass a source column on (`passed_on`: bare, converted, or with
/// the target column or NULL as its replacement), every conversion on the way
/// taking the chosen value; the two sides' values must be equal to the
/// comparison (`compare::compare_across`), and the document may reach the
/// statement only through this one source.
fn json_source<'t>(a: &mut Stmt<'t>, b: &mut Stmt<'t>, sides: [&Side; 2]) -> R<Option<Json>> {
    let Some(from) = a.from else {
        return Ok(None);
    };
    // One term for both sides, so one source, columns and paths.
    if b.from != Some(from) {
        return Err("different FROM lists".into());
    }
    let [source] = from.kids() else {
        return Err("FROM of several sources".into());
    };
    let [table, src, cols] = source.kids() else {
        return Err("FROM of other than OPENJSON".into());
    };
    if !source.is("openjson") {
        return Err("FROM of other than OPENJSON".into());
    }
    let table = table.atom().ok_or("OPENJSON name")?;
    let param = variable(src)?
        .strip_prefix('p')
        .and_then(|i| i.parse::<usize>().ok())
        .filter(|i| *i > 0)
        .ok_or("OPENJSON of something other than a parameter")?;
    let mut keys = Vec::new();
    for c in cols.kids() {
        let key = c
            .kid(1)
            .and_then(Term::atom)
            .and_then(|k| k.strip_prefix("key:"))
            .and_then(unhex)
            .ok_or("OPENJSON column")?;
        if keys.contains(&key) {
            return Err("two OPENJSON columns read one property".into());
        }
        keys.push(key);
    }
    if [&*a, &*b].iter().any(|s| {
        s.filter.is_some_and(|f| f.any(&|x| x == src))
            || s.sets.iter().any(|(_, v)| v.any(&|x| x == src))
    }) {
        return Err("the JSON document is used elsewhere in the statement".into());
    }
    // Room for the braces, names and short values of the object.
    let room: usize = 2 + keys.iter().map(|k| k.len() + 16).sum::<usize>();
    for side in sides {
        let ty = side.unit.params.get(param - 1).and_then(|p| p.ty);
        if !ty.is_some_and(|t| t.is_string() && t.len.map_or(true, |l| l as usize >= room)) {
            return Err("the JSON parameter may not hold the document".into());
        }
    }
    if a.sets.iter().map(|x| &x.0).ne(b.sets.iter().map(|x| &x.0)) {
        return Err("different updated columns".into());
    }
    let reads = |v: &Term| v.any(&|x| x.is("col") && x.kid(0).and_then(Term::atom) == Some(table));
    let target = a.table.as_deref().ok_or("UPDATE without a table")?;
    let target = target.rsplit_once('.').map_or(target, |x| x.1);
    for ((col, x), (_, y)) in a.sets.iter().zip(&b.sets) {
        if !reads(x) && !reads(y) {
            continue;
        }
        let [da, db] = sides.map(|s| s.unit.dialect);
        let column_term = term::n(
            "col",
            vec![
                term::a(a.table.clone().unwrap_or_default()),
                term::a(col.clone()),
            ],
        );
        // The comparison must accept the two values as equal, so both read
        // the same source column.
        let read_as = passed_on(x, table, &column_term, cols)
            .filter(|_| passed_on(y, table, &column_term, cols).is_some())
            .filter(|_| {
                super::compare::compare_across(x, y, da, db)
                    .mismatches
                    .is_empty()
            })
            .ok_or_else(|| format!("{col} is computed from the JSON document"))?;
        for side in sides {
            let column = side.schema.table(target).and_then(|t| t.column(col));
            let Some(column) = column else {
                return Err(format!("the type of {col} is not known"));
            };
            if column.identity || column.generated || column.period || !takes(column.ty, read_as) {
                return Err(format!("{col} may not take a {read_as} value"));
            }
        }
        a.unknown.insert(col.clone());
    }
    b.unknown = a.unknown.clone();
    for s in [a, b] {
        let unknown = &s.unknown;
        s.sets.retain(|(c, _)| !unknown.contains(c));
    }
    Ok(Some(Json { param, keys }))
}

// ---- evaluation ---------------------------------------------------------

struct World<'w> {
    params: &'w BTreeMap<usize, V>,
    rows: &'w [BTreeMap<String, V>],
}

impl World<'_> {
    fn value(&self, t: &Term, row: &BTreeMap<String, V>) -> E<V> {
        if t.is("sym") {
            let i: usize = t.kids()[0].atom().unwrap_or("")[1..].parse().unwrap_or(0);
            return self
                .params
                .get(&i)
                .cloned()
                .map_or_else(|| unsupported("param"), Ok);
        }
        if t.is("col") {
            let c = t.kids()[1].atom().unwrap_or("");
            return row
                .get(c)
                .cloned()
                .map_or_else(|| unsupported("column"), Ok);
        }
        match t.head() {
            "null" => Ok(V::Null),
            "tval" => Literal::of(t)
                .map(|l| V::Temporal(Some(l)))
                .map_or_else(|| unsupported("literal"), Ok),
            "num" => num(t).map(V::Int).map_or_else(|| unsupported("number"), Ok),
            "str" => Ok(V::Str(t.kids()[0].atom().unwrap_or("").to_string())),
            "neg" => match self.value(&t.kids()[0], row)? {
                V::Int(x) => Ok(V::Int(-x)),
                V::Null => Ok(V::Null),
                _ => unsupported("negation"),
            },
            "conv" => match self.value(&t.kids()[1], row)? {
                V::Int(x) if x.abs() <= conv_max(&t.kids()[0]).unwrap_or(0) => Ok(V::Int(x)),
                V::Int(_) => Err(Stop::Fail),
                V::Null => Ok(V::Null),
                _ => unsupported("conversion"),
            },
            "dcast" => match (dcast_int(t), self.value(&t.kids()[4], row)?) {
                (Some(max), V::Int(x)) if x.abs() <= max => Ok(V::Int(x)),
                (Some(_), V::Int(_)) => Err(Stop::Fail),
                (Some(_), V::Null) => Ok(V::Null),
                _ => unsupported("conversion"),
            },
            "scalar" => {
                let q = query(&t.kids()[0], false).map_err(Stop::Unsupported)?;
                let mut hits = Vec::new();
                for r in self.rows {
                    if self.pred(q.filter, r)? == T3::T {
                        hits.push(self.value(q.items[0], r)?);
                    }
                }
                match (hits.len(), t.kids()[2].atom()) {
                    (1, _) => Ok(hits.pop().unwrap_or(V::Null)),
                    (0, Some("null")) => Ok(V::Null),
                    // An error, the variable's earlier value, or one of
                    // several rows: not compared.
                    _ => Err(Stop::Fail),
                }
            }
            h @ ("add" | "sub" | "mul") => {
                let (x, y) = (
                    self.value(&t.kids()[0], row)?,
                    self.value(&t.kids()[1], row)?,
                );
                match (x, y) {
                    (V::Int(x), V::Int(y)) => {
                        let r = match h {
                            "add" => x.checked_add(y),
                            "sub" => x.checked_sub(y),
                            _ => x.checked_mul(y),
                        };
                        match r {
                            Some(r) if r.abs() < LIMIT => Ok(V::Int(r)),
                            _ => Err(Stop::Fail),
                        }
                    }
                    (V::Null, _) | (_, V::Null) => Ok(V::Null),
                    _ => unsupported("arithmetic"),
                }
            }
            h => unsupported(format!("`{h}`")),
        }
    }

    fn cmp(o: &str, x: &V, y: &V) -> E<T3> {
        let ord = match (x, y) {
            (V::Null, _) | (_, V::Null) => return Ok(T3::U),
            (V::Int(a), V::Int(b)) => a.cmp(b),
            // True of each side's own end-of-time literal, the only
            // comparison `current_end` admits.
            (V::CurrentEnd, V::Temporal(Some(l))) | (V::Temporal(Some(l)), V::CurrentEnd)
                if o == "=" && (l.text == END_TSQL || l.text == END_PG) =>
            {
                return Ok(T3::T)
            }
            (V::Bit(a), V::Int(b)) | (V::Int(b), V::Bit(a)) if matches!(o, "=" | "<>") => {
                i64::from(*a).cmp(b)
            }
            // At least one side is a literal, so "another value" (None) is
            // different from it.
            (V::Temporal(a), V::Temporal(b)) if a.is_some() || b.is_some() => {
                return match o {
                    "=" => Ok(if a == b { T3::T } else { T3::F }),
                    "<>" => Ok(if a == b { T3::F } else { T3::T }),
                    _ => unsupported("ordering of dates or times"),
                };
            }
            _ => return unsupported("comparison of non-numbers"),
        };
        let r = match o {
            "=" => ord.is_eq(),
            "<>" => ord.is_ne(),
            "<" => ord.is_lt(),
            ">" => ord.is_gt(),
            "<=" => ord.is_le(),
            _ => ord.is_ge(),
        };
        Ok(if r { T3::T } else { T3::F })
    }

    fn pred(&self, t: &Term, row: &BTreeMap<String, V>) -> E<T3> {
        let k = t.kids();
        match t.head() {
            "-" => Ok(T3::T),
            "cmp" => {
                let (x, y) = (self.value(&k[1], row)?, self.value(&k[2], row)?);
                Self::cmp(k[0].atom().unwrap_or(""), &x, &y)
            }
            "strcmp" => {
                let (x, y) = (self.value(&k[3], row)?, self.value(&k[4], row)?);
                let eq = match (&x, &y) {
                    (V::Null, _) | (_, V::Null) => return Ok(T3::U),
                    // No blanks in the values, so padding does not matter.
                    (V::Str(a), V::Str(b)) => match k[1].atom() {
                        Some("ci") => a.eq_ignore_ascii_case(b),
                        _ => a == b,
                    },
                    _ => return unsupported("string comparison of non-strings"),
                };
                let r = if k[0].atom() == Some("=") { eq } else { !eq };
                Ok(if r { T3::T } else { T3::F })
            }
            "and" => {
                let mut r = T3::T;
                for x in k {
                    match self.pred(x, row)? {
                        T3::F => return Ok(T3::F),
                        T3::U => r = T3::U,
                        T3::T => {}
                    }
                }
                Ok(r)
            }
            "or" => {
                let mut r = T3::F;
                for x in k {
                    match self.pred(x, row)? {
                        T3::T => return Ok(T3::T),
                        T3::U => r = T3::U,
                        T3::F => {}
                    }
                }
                Ok(r)
            }
            "not" => Ok(self.pred(&k[0], row)?.not()),
            "isnull" => {
                let null = self.value(&k[0], row)? == V::Null;
                let neg = k[1].atom() == Some("true");
                Ok(if null != neg { T3::T } else { T3::F })
            }
            "in" => {
                let x = self.value(&k[0], row)?;
                let mut r = T3::F;
                for it in k[1].kids() {
                    match Self::cmp("=", &x, &self.value(it, row)?)? {
                        T3::T => {
                            r = T3::T;
                            break;
                        }
                        T3::U => r = T3::U,
                        T3::F => {}
                    }
                }
                Ok(if k[2].atom() == Some("true") {
                    r.not()
                } else {
                    r
                })
            }
            "between" => {
                let x = self.value(&k[0], row)?;
                let lo = Self::cmp(">=", &x, &self.value(&k[1], row)?)?;
                let hi = Self::cmp("<=", &x, &self.value(&k[2], row)?)?;
                let r = match (lo, hi) {
                    (T3::F, _) | (_, T3::F) => T3::F,
                    (T3::T, T3::T) => T3::T,
                    _ => T3::U,
                };
                Ok(if k[3].atom() == Some("true") {
                    r.not()
                } else {
                    r
                })
            }
            h => unsupported(format!("condition `{h}`")),
        }
    }

    fn run(&self, s: &Stmt) -> E<Obs> {
        let rows = self.rows;
        let keep = |row: &BTreeMap<String, V>| -> E<bool> {
            Ok(match s.filter {
                Some(f) => self.pred(f, row)? == T3::T,
                None => true,
            })
        };
        match s.what {
            What::Delete => {
                let mut left = Vec::new();
                for r in rows {
                    if !keep(r)? {
                        left.push(tuple(r));
                    }
                }
                left.sort();
                Ok(Obs::Rows(left))
            }
            What::Update => {
                let mut out = Vec::new();
                for r in rows {
                    let mut n = r.clone();
                    if keep(r)? {
                        for (c, v) in &s.sets {
                            n.insert(c.clone(), self.value(v, r)?);
                        }
                    }
                    n.retain(|c, _| !s.unknown.contains(c));
                    out.push(tuple(&n));
                }
                out.sort();
                Ok(Obs::Rows(out))
            }
            What::Insert => {
                let empty = BTreeMap::new();
                let mut row = Vec::new();
                for (c, v) in &s.sets {
                    row.push((c.clone(), self.value(v, &empty)?));
                }
                row.sort();
                Ok(Obs::Row(row))
            }
            What::Query => {
                let mut out = Vec::new();
                for r in rows {
                    if keep(r)? {
                        let mut t = Vec::new();
                        for it in &s.items {
                            t.push(self.value(it, r)?);
                        }
                        out.push(t);
                    }
                }
                out.sort();
                if s.distinct {
                    out.dedup();
                }
                if s.limit.is_some_and(|l| out.len() > l) {
                    return Err(Stop::Fail);
                }
                Ok(Obs::Rows(out))
            }
            What::Return | What::Assign => {
                Ok(Obs::Value(self.value(s.items[0], &BTreeMap::new())?))
            }
            What::AssignRow => {
                let mut hits = Vec::new();
                for r in rows {
                    if keep(r)? {
                        let mut t = Vec::new();
                        for it in &s.items {
                            t.push(self.value(it, r)?);
                        }
                        hits.push(t);
                    }
                }
                // As for one variable: with no row each target keeps its
                // earlier value, which is the caller's on T-SQL and need not
                // be on the other side, and with several it depends on the
                // order. Only exactly one row is compared.
                match (hits.len(), hits.pop()) {
                    (1, Some(t)) => Ok(Obs::Values(t)),
                    _ => Err(Stop::Fail),
                }
            }
        }
    }
}

fn tuple(r: &BTreeMap<String, V>) -> Vec<V> {
    r.values().cloned().collect()
}

#[derive(Debug, PartialEq)]
enum Obs {
    /// Rows left in the table, or rows returned (sorted).
    Rows(Vec<Vec<V>>),
    /// The inserted row, by column.
    Row(Vec<(String, V)>),
    Value(V),
    /// The values of the assigned variables, in target order.
    Values(Vec<V>),
}

// ---- domains ------------------------------------------------------------

/// Largest integer a type surely holds, or None when the type holds no
/// integers the witness can use.
fn int_max(t: &Ty) -> Option<i64> {
    match t.fam {
        Fam::Int => Some(match t.len {
            Some(1) => 1,
            // T-SQL tinyint holds no negative values.
            Some(8) => return None,
            Some(b) if b <= 8 => 127,
            Some(b) if b <= 16 => 32767,
            _ => LIMIT - 1,
        }),
        Fam::Exact => match (t.len, t.scale) {
            (None, _) => Some(LIMIT - 1),
            (Some(p), s) => {
                let digits = p.saturating_sub(s.unwrap_or(0)).min(9);
                if digits == 0 {
                    None
                } else {
                    Some(10i64.pow(digits) - 1)
                }
            }
        },
        Fam::Float => Some(LIMIT - 1),
        _ => None,
    }
}

/// The types an input has on the two sides; None where unknown.
fn types(sides: [&Side; 2], s: &Slot, table: Option<&str>) -> R<[Option<Ty>; 2]> {
    let mut out = [None, None];
    for (i, side) in sides.iter().enumerate() {
        out[i] = match s {
            Slot::Param(p) => Some(
                side.unit
                    .params
                    .get(p - 1)
                    .ok_or("parameter missing on one side")?
                    .ty
                    .ok_or("parameter of unknown type")?,
            ),
            Slot::Col(c) => table
                .map(|t| t.rsplit_once('.').map_or(t, |x| x.1))
                .and_then(|t| side.schema.table(t))
                .and_then(|t| t.column(c))
                .map(|c| c.ty),
        };
    }
    Ok(out)
}

fn not_null(sides: [&Side; 2], c: &str, table: Option<&str>) -> bool {
    let Some(t) = table.map(|t| t.rsplit_once('.').map_or(t, |x| x.1)) else {
        return false;
    };
    sides.iter().any(|s| {
        s.schema
            .table(t)
            .and_then(|t| t.column(c))
            .is_some_and(|c| c.not_null)
    })
}

/// Candidate values of one input, most useful first; NULL last.
fn domain(need: &Need, s: &Slot, kind: Kind, tys: &[Option<Ty>; 2], nullable: bool) -> R<Vec<V>> {
    let mut v = Vec::new();
    match kind {
        Kind::Num => {
            let mut max = LIMIT - 1;
            for t in tys.iter().flatten() {
                max = max.min(int_max(t).ok_or_else(|| format!("{s:?} is not numeric"))?);
            }
            let mut c: Vec<i64> = vec![0, 1, 2];
            for &k in &need.ints {
                c.extend([k, k + 1, k - 1]);
            }
            for x in c {
                let min = if need.ints.contains(&x) { -max } else { 0 };
                if (min..=max).contains(&x) && !v.contains(&V::Int(x)) {
                    v.push(V::Int(x));
                }
            }
            v.truncate(8);
        }
        Kind::Str => {
            let mut max = usize::MAX;
            for t in tys.iter().flatten() {
                if !t.is_string() {
                    return Err(format!("{s:?} is not a string"));
                }
                if let Some(l) = t.len {
                    max = max.min(l as usize);
                }
            }
            let mut c: Vec<String> = vec!["a".into(), "b".into()];
            c.extend(need.strs.iter().cloned());
            for x in c {
                // A CHAR column pads shorter values; keep to values that fit.
                if x.len() <= max && !v.contains(&V::Str(x.clone())) {
                    v.push(V::Str(x));
                }
            }
            v.truncate(6);
        }
        Kind::Any => v.extend([V::Tok(1), V::Tok(2)]),
    }
    if nullable {
        v.push(V::Null);
    }
    Ok(v)
}

/// The witness's world is the state at the statement and its result is the
/// routine's: no other statement touches its table (writes before it would
/// make the chosen rows unreachable, writes after it could undo or repeat
/// the difference) or assigns a parameter it reads, and every other
/// statement was lowered.
fn isolated(need: &Need, document: Option<&Json>, others: [&[&Term]; 2]) -> R<()> {
    let table = need.table.as_deref();
    let params: Vec<String> = need
        .kinds
        .keys()
        .filter_map(|s| match s {
            Slot::Param(i) => Some(format!("p{i}")),
            Slot::Col(_) => None,
        })
        .chain(document.map(|j| format!("p{}", j.param)))
        .collect();
    for t in others.iter().flat_map(|l| l.iter()) {
        if t.is("raw") {
            return Err("another statement was not lowered".into());
        }
        if let Some(tab) = table {
            let prefix = format!("{tab}#");
            if t.any(&|x| x.atom().is_some_and(|s| s == tab || s.starts_with(&prefix))) {
                return Err(format!("another statement uses {tab}"));
            }
        }
        let param = |v: &Term| {
            v.is("sym")
                && v.kid(0)
                    .and_then(Term::atom)
                    .is_some_and(|id| params.iter().any(|p| p == id))
        };
        if t.any(&|x| {
            (x.is("assign") && x.kid(0).is_some_and(param))
                || (x.is("assign-row") && x.kid(0).is_some_and(|ts| ts.kids().iter().any(param)))
        }) {
            return Err("another statement assigns a parameter the witness reads".into());
        }
    }
    Ok(())
}

// ---- search -------------------------------------------------------------

/// Candidate values per column.
type Domains = Vec<(String, Vec<V>)>;

const MAX_WORLDS: usize = 400_000;

/// Looks for inputs under which the two statements' results differ.
/// `others` holds every other statement of each routine; the caller only
/// searches when all of them are proven equal to their counterparts.
pub fn search(x: &Term, y: &Term, sa: &Side, sb: &Side, others: [&[&Term]; 2]) -> R<Found> {
    let mut a = statement(x)?;
    let mut b = statement(y)?;
    if a.what != b.what || a.from.is_some() != b.from.is_some() {
        return Err("different kinds of statement".into());
    }
    if a.targets != b.targets {
        return Err("different variables assigned".into());
    }
    for t in &a.targets {
        let out = |s: &Side| {
            t.strip_prefix('p')
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| s.unit.params.get(i.wrapping_sub(1)))
                .is_some_and(|p| p.out)
        };
        if !out(sa) || !out(sb) {
            return Err("assignment to other than an OUT parameter".into());
        }
        let sym = term::n("sym", vec![term::a(t.clone())]);
        if others
            .iter()
            .flat_map(|l| l.iter())
            .any(|x| x.any(&|y| *y == sym))
        {
            return Err(format!("{t} is used by another statement"));
        }
    }
    if a.table != b.table {
        return Err("different tables".into());
    }
    if a.what == What::Insert {
        let ca: Vec<&String> = a.sets.iter().map(|x| &x.0).collect();
        let cb: Vec<&String> = b.sets.iter().map(|x| &x.0).collect();
        if ca != cb {
            return Err("different inserted columns".into());
        }
    }
    if a.items.len() != b.items.len() {
        return Err("different number of result columns".into());
    }
    let json = json_source(&mut a, &mut b, [sa, sb])?;
    let mut need = Need {
        table: a.table.clone(),
        scalar_ok: a.table.is_none(),
        ..Need::default()
    };
    for s in [&a, &b] {
        if let Some(f) = s.filter {
            need.pred(f)?;
        }
        for (c, v) in &s.sets {
            match s.what {
                What::Update => need.assigned(c, v)?,
                // Inserted values: compared as they are.
                _ => {
                    let k = if v.is("str") { Kind::Str } else { Kind::Any };
                    need.value(v, k)?
                }
            }
        }
        for it in &s.items {
            let k = if it.is("str") { Kind::Str } else { Kind::Any };
            need.value(it, k)?;
        }
    }
    need.propagate()?;
    isolated(&need, json.as_ref(), others)?;
    let sides = [sa, sb];
    let table = need.table.clone();
    let mut params: Vec<(usize, Vec<V>)> = Vec::new();
    let mut cols: Vec<(String, Vec<V>)> = Vec::new();
    let mut bits = false;
    for (s, k) in &need.kinds {
        let tys = types(sides, s, table.as_deref())?;
        if let [Some(p), Some(q)] = tys {
            if p.is_string() != q.is_string() {
                return Err(format!("{s:?} has different types on the two sides"));
            }
        }
        match s {
            Slot::Param(i) => params.push((*i, domain(&need, s, *k, &tys, false)?)),
            Slot::Col(c)
                if *k == Kind::Num
                    && table.as_deref().is_some_and(|t| bit_boolean(sides, t, c)) =>
            {
                let table = table.as_deref().unwrap_or_default();
                cols.push((c.clone(), bit_domain(table, c, [x, y], sides)?));
                bits = true;
            }
            Slot::Col(c) => {
                let nullable = !not_null(sides, c, table.as_deref());
                cols.push((c.clone(), domain(&need, s, *k, &tys, nullable)?));
            }
        }
    }
    cols.extend(typed_columns(a.what, &need, [x, y], sides)?);
    // The order of a row's values in `tuple`.
    cols.sort_by(|a, b| a.0.cmp(&b.0));
    let reads_rows = need.table.is_some() && a.what != What::Insert;
    let a = Stmt {
        table: need.table.clone(),
        ..a
    };
    let row_counts: &[usize] = if reads_rows { &[1, 2] } else { &[0] };
    // Every row holds the same end of time in a period column, so it is left
    // out of the rule that two rows differ; a unique key on that column alone
    // would forbid them, and then there is one row.
    let unique_end = cols.iter().any(|(c, d)| {
        d.contains(&V::CurrentEnd)
            && sides.iter().any(|s| {
                table
                    .as_deref()
                    .and_then(|t| catalog_table(s, t))
                    .is_some_and(|t| t.is_unique(std::slice::from_ref(c)))
            })
    });
    let row_counts = if unique_end {
        &row_counts[..1]
    } else {
        row_counts
    };
    // Worlds without NULL columns first, so a witness only rests on NULL
    // semantics when it has to.
    let non_null: Vec<(String, Vec<V>)> = cols
        .iter()
        .map(|(c, d)| {
            (
                c.clone(),
                d.iter().filter(|v| **v != V::Null).cloned().collect(),
            )
        })
        .collect();
    let with_nulls = cols.iter().any(|(_, d)| d.contains(&V::Null));
    let passes: Vec<(usize, &Domains)> = row_counts
        .iter()
        .map(|&n| (n, &non_null))
        .chain(
            row_counts
                .iter()
                .filter(|_| with_nulls)
                .map(|&n| (n, &cols)),
        )
        .collect();
    for (nrows, cols) in passes {
        let mut doms: Vec<&Vec<V>> = params.iter().map(|p| &p.1).collect();
        for _ in 0..nrows {
            doms.extend(cols.iter().map(|c| &c.1));
        }
        let total = doms
            .iter()
            .try_fold(1usize, |acc, d| acc.checked_mul(d.len()))
            .unwrap_or(usize::MAX);
        if total > MAX_WORLDS {
            if nrows <= 1 {
                return Err("too many inputs to search".into());
            }
            continue;
        }
        let mut idx = vec![0usize; doms.len()];
        loop {
            if let Some(f) = try_world(
                &a,
                &b,
                json.as_ref(),
                &params,
                cols,
                nrows,
                &doms,
                &idx,
                sa,
                sb,
            )? {
                let mut assumptions = Vec::new();
                if reads_rows || a.what == What::Insert {
                    assumptions.push(witness_data());
                }
                if cols.iter().any(|(_, d)| d.contains(&V::CurrentEnd)) {
                    assumptions.push(super::canon::asm::make(super::canon::asm::END_OF_TIME));
                }
                // The world's bit and boolean values are one row of data.
                if bits {
                    assumptions.push(super::canon::asm::make(super::table::asm::BIT_BOOLEAN));
                }
                return Ok(Found {
                    witness: f,
                    assumptions,
                });
            }
            // Next assignment.
            let mut k = 0;
            loop {
                if k == idx.len() {
                    break;
                }
                idx[k] += 1;
                if idx[k] < doms[k].len() {
                    break;
                }
                idx[k] = 0;
                k += 1;
            }
            if k == idx.len() {
                break;
            }
        }
    }
    Err("no witness found".into())
}

#[allow(clippy::too_many_arguments)]
fn try_world(
    a: &Stmt,
    b: &Stmt,
    json: Option<&Json>,
    params: &[(usize, Vec<V>)],
    cols: &[(String, Vec<V>)],
    nrows: usize,
    doms: &[&Vec<V>],
    idx: &[usize],
    sa: &Side,
    sb: &Side,
) -> R<Option<String>> {
    let pick = |k: usize| doms[k][idx[k]].clone();
    let pv: BTreeMap<usize, V> = params
        .iter()
        .enumerate()
        .map(|(k, (i, _))| (*i, pick(k)))
        .collect();
    let mut rows: Vec<BTreeMap<String, V>> = Vec::new();
    for r in 0..nrows {
        let base = params.len() + r * cols.len();
        rows.push(
            cols.iter()
                .enumerate()
                .map(|(k, (c, _))| (c.clone(), pick(base + k)))
                .collect(),
        );
    }
    // Two rows differ in every column and hold no NULL in the same column,
    // so no unique key over these columns is violated.
    if nrows == 2
        && cols.iter().any(|(c, _)| {
            (rows[0][c] == rows[1][c] && rows[0][c] != V::CurrentEnd) || rows[0][c] == V::Null
        })
    {
        return Ok(None);
    }
    let w = World {
        params: &pv,
        rows: &rows,
    };
    let (oa, ob) = match (w.run(a), w.run(b)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(Stop::Unsupported(e)), _) | (_, Err(Stop::Unsupported(e))) => return Err(e),
        _ => return Ok(None),
    };
    if oa == ob {
        return Ok(None);
    }
    Ok(Some(describe(a, json, &pv, cols, &rows, &oa, &ob, sa, sb)))
}

// ---- the witness in words ---------------------------------------------------

fn show_row(r: &BTreeMap<String, V>) -> String {
    let parts: Vec<String> = r
        .iter()
        .map(|(c, v)| format!("{c} = {}", v.show()))
        .collect();
    format!("({})", parts.join(", "))
}

fn show_tuple(t: &[V]) -> String {
    let parts: Vec<String> = t.iter().map(V::show).collect();
    format!("({})", parts.join(", "))
}

fn show_rows(rows: &[Vec<V>]) -> String {
    match rows.len() {
        0 => "no rows".into(),
        _ => rows
            .iter()
            .map(|r| show_tuple(r))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

#[allow(clippy::too_many_arguments)]
fn describe(
    s: &Stmt,
    json: Option<&Json>,
    params: &BTreeMap<usize, V>,
    cols: &[(String, Vec<V>)],
    rows: &[BTreeMap<String, V>],
    oa: &Obs,
    ob: &Obs,
    sa: &Side,
    sb: &Side,
) -> String {
    let names = |i: usize| {
        let name = |s: &Side| {
            s.unit
                .params
                .get(i - 1)
                .map(|p| p.name.clone())
                .unwrap_or_default()
        };
        let (na, nb) = (name(sa), name(sb));
        if na == nb {
            na
        } else {
            format!("{na} / {nb}")
        }
    };
    let mut inputs = Vec::new();
    for (i, v) in params {
        inputs.push(format!("parameter {i} ({}) is {}", names(*i), v.show()));
    }
    if let Some(j) = json {
        inputs.push(format!(
            "parameter {} ({}) is one JSON object that holds every property the statement reads ({}), each with a non-null value of the type the statement reads it as that the column it is assigned to takes",
            j.param,
            names(j.param),
            j.keys.join(", ")
        ));
    }
    let table = s.table.clone().unwrap_or_default();
    if !rows.is_empty() {
        let shown: Vec<String> = rows.iter().map(show_row).collect();
        inputs.push(format!(
            "{table} holds {} {}",
            if rows.len() == 1 {
                "the row"
            } else {
                "the rows"
            },
            shown.join(" and ")
        ));
        for (c, v) in rows[0].iter() {
            if *v == V::CurrentEnd {
                let at = |s: &Side| match s.unit.dialect {
                    Dialect::Tsql => END_TSQL,
                    _ => END_PG,
                };
                inputs.push(format!(
                    "each row is a current row, whose {c} is TIMESTAMP '{}' on {} and TIMESTAMP '{}' on {}",
                    at(sa),
                    sa.name,
                    at(sb),
                    sb.name
                ));
            }
        }
    }
    let when = if inputs.is_empty() {
        String::new()
    } else {
        format!("When {}, ", inputs.join(" and "))
    };
    let col_names: Vec<&str> = cols
        .iter()
        .map(|c| c.0.as_str())
        .filter(|c| !s.unknown.contains(*c))
        .collect();
    let effect = match (oa, ob) {
        (Obs::Rows(x), Obs::Rows(y)) if s.what == What::Delete => {
            let gone = |left: &Vec<Vec<V>>| rows.len() - left.len();
            let (ga, gb) = (gone(x), gone(y));
            if ga != gb {
                format!(
                    "{} deletes {} and {} deletes {}",
                    sa.name,
                    count(ga),
                    sb.name,
                    count(gb)
                )
            } else {
                format!(
                    "the two sides delete different rows: {} keeps {} and {} keeps {} (columns {})",
                    sa.name,
                    show_rows(x),
                    sb.name,
                    show_rows(y),
                    col_names.join(", ")
                )
            }
        }
        (Obs::Rows(x), Obs::Rows(y)) if s.what == What::Update => format!(
            "afterwards {table} holds {} on {} and {} on {} (columns {})",
            show_rows(x),
            sa.name,
            show_rows(y),
            sb.name,
            col_names.join(", ")
        ),
        (Obs::Rows(x), Obs::Rows(y)) => format!(
            "{} returns {} and {} returns {}",
            sa.name,
            show_rows(x),
            sb.name,
            show_rows(y)
        ),
        (Obs::Row(x), Obs::Row(y)) => {
            let show = |r: &Vec<(String, V)>| {
                let p: Vec<String> = r
                    .iter()
                    .map(|(c, v)| format!("{c} = {}", v.show()))
                    .collect();
                format!("({})", p.join(", "))
            };
            format!(
                "{} inserts {} into {table} and {} inserts {}",
                sa.name,
                show(x),
                sb.name,
                show(y)
            )
        }
        (Obs::Values(x), Obs::Values(y)) => {
            let targets: Vec<String> = s
                .targets
                .iter()
                .filter_map(|t| t.strip_prefix('p')?.parse().ok())
                .map(names)
                .collect();
            format!(
                "{} sets ({}) to {} and {} sets them to {}",
                sa.name,
                targets.join(", "),
                show_tuple(x),
                sb.name,
                show_tuple(y)
            )
        }
        (Obs::Value(x), Obs::Value(y)) => format!(
            "{} returns {} and {} returns {}",
            sa.name,
            x.show(),
            sb.name,
            y.show()
        ),
        _ => "the results differ".into(),
    };
    let mut out = format!("{when}{effect}");
    if let Some(c) = out.get_mut(0..1) {
        c.make_ascii_uppercase();
    }
    out
}

fn count(n: usize) -> String {
    match n {
        0 => "no row".into(),
        1 => "1 row".into(),
        n => format!("{n} rows"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The type table of `takes`. `canon` casts most mismatched assignments
    /// when the catalog is known, so the pairs are checked here directly.
    #[test]
    fn a_column_takes_only_its_own_family() {
        let ty = |fam, len| Ty {
            fam,
            len,
            scale: None,
        };
        for (column, read_as) in [
            (ty(Fam::Char, Some(5)), "str:50"),
            (ty(Fam::VarChar, Some(1)), "str:max"),
            (ty(Fam::VarChar, None), "str:50"),
            (ty(Fam::Int, Some(8)), "int"),
            (ty(Fam::Int, Some(1)), "bigint"),
            (ty(Fam::Exact, Some(2)), "int"),
            (ty(Fam::Float, Some(24)), "bigint"),
            (ty(Fam::Exact, Some(2)), "dec:12:2"),
            (ty(Fam::Float, Some(53)), "dec:12:2"),
            (ty(Fam::Date, None), "date"),
            (ty(Fam::Bool, None), "bool"),
            (ty(Fam::Int, Some(1)), "bool"),
        ] {
            assert!(takes(column, read_as), "{column:?} {read_as}");
        }
        for (column, read_as) in [
            (ty(Fam::Int, Some(32)), "date"),
            (ty(Fam::Int, Some(32)), "str:50"),
            (ty(Fam::Int, Some(32)), "dec:12:2"),
            (ty(Fam::Int, Some(32)), "bool"),
            (ty(Fam::VarChar, Some(100)), "int"),
            (ty(Fam::Timestamp, Some(6)), "date"),
            (ty(Fam::Date, None), "str:10"),
            (ty(Fam::Text, None), "str:50"),
            (ty(Fam::Uuid, None), "str:50"),
            (ty(Fam::Other, None), "int"),
        ] {
            assert!(!takes(column, read_as), "{column:?} {read_as}");
        }
    }

    /// A store's conversion is passed over only to a type the witness's value
    /// of the source column surely converts to. Canon writes the target
    /// column's type there, which `json_source` checks too, so this is
    /// tested on the terms.
    #[test]
    fn passed_on_checks_each_conversion() {
        let cols = term::n(
            "cols",
            vec![term::n(
                "jc",
                ["c", "key:63", "lax", "str:50"].map(term::a).to_vec(),
            )],
        );
        let source = term::n("col", vec![term::a("oj:j"), term::a("c")]);
        let column = term::n("col", vec![term::a("t"), term::a("c")]);
        let conv = |fam: &str, len: &str| {
            let ty = term::n("ty", [fam, len, "-"].map(term::a).to_vec());
            term::n("conv", vec![ty, source.clone()])
        };
        let pass = |v: &Term| passed_on(v, "oj:j", &column, &cols);
        assert_eq!(pass(&source), Some("str:50"));
        // The table's column of the same name is not the source's.
        assert_eq!(pass(&column), None);
        assert_eq!(pass(&conv("VarChar", "1")), Some("str:50"));
        assert_eq!(pass(&conv("Char", "20")), Some("str:50"));
        for (fam, len) in [
            ("Int", "32"),
            ("Date", "-"),
            ("VarChar", "0"),
            ("Uuid", "-"),
        ] {
            assert_eq!(pass(&conv(fam, len)), None, "{fam}");
        }
    }
}
