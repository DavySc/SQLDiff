//! `CREATE INDEX`, `CREATE SEQUENCE` and `CREATE SCHEMA` compared across
//! dialects: T-SQL against PostgreSQL or Db2 for i. Also, T-SQL against
//! PostgreSQL only: `GRANT`, `DROP TABLE / VIEW / PROCEDURE / FUNCTION /
//! SEQUENCE / SCHEMA` and a column default added after the table
//! (`ADD [CONSTRAINT n] DEFAULT v FOR c` against `ALTER COLUMN c SET DEFAULT v`).
//!
//! Like `table.rs`, each statement is read completely, and a clause the
//! model does not know leaves the statement not compared. Clauses that
//! change nothing but storage or how the index is built (fill factor,
//! filegroups, `ONLINE`, `MAXDOP`, PostgreSQL `TABLESPACE`) are passed over
//! as normalizations; nothing else is skipped.
//!
//! What an index changes in results: a unique index rejects rows, and which
//! rows it rejects depends on its key columns, its filter, how it treats
//! NULLs and how the key columns compare strings. Everything else about an
//! index (column order, sort direction, included columns, clustering)
//! shapes only how fast statements run. Two indexes are equal when both
//! agree; a different shape is not proven, since the engine does not judge
//! speed, and a different set of rejected rows is a difference with a case.
//!
//! Facts (SQL Server 2022 and PostgreSQL 18, checked on both): see
//! `docs/cross-dialect-proofs.md`, "Indexes, sequences and schemas".

use sqldiff_syntax::Dialect;

use super::ast::{Tok, K};
use super::table::{
    close, dotted, filegroup, key, name_of, number, split, text, text_name, word, Name,
};

type R<T> = Result<T, String>;

/// One key column of an index.
#[derive(Debug, Clone)]
pub struct KeyCol {
    pub name: Name,
    pub desc: bool,
    /// PostgreSQL `NULLS FIRST` (`Some(true)`) or `NULLS LAST`.
    pub nulls_first: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct Index {
    pub dialect: Dialect,
    pub name: Name,
    pub table: Vec<Name>,
    pub table_toks: Vec<Tok>,
    pub unique: bool,
    /// T-SQL `CLUSTERED`.
    pub clustered: bool,
    pub keys: Vec<KeyCol>,
    pub include: Vec<Name>,
    /// The filter predicate's tokens (T-SQL filtered, PostgreSQL partial index).
    pub filter: Option<Vec<Tok>>,
    /// PostgreSQL `NULLS NOT DISTINCT`.
    pub nulls_not_distinct: bool,
    /// Storage and build clauses passed over, as written.
    pub storage: Vec<String>,
    /// Byte offsets of the statement and of its filter.
    pub off: usize,
    pub filter_off: usize,
    /// The index name has a schema part.
    pub qualified: bool,
}

#[derive(Debug, Clone)]
pub struct Sequence {
    pub dialect: Dialect,
    pub name: Vec<Name>,
    /// Upper case, arguments dropped: `BIGINT`, `INTEGER`, `TINYINT`, ...
    pub ty: Option<String>,
    pub start: Option<i128>,
    pub inc: Option<i128>,
    pub min: Option<i128>,
    pub max: Option<i128>,
    pub cycle: Option<bool>,
    /// `Some(None)` for NO CACHE, `Some(Some(n))` for CACHE n.
    pub cache: Option<Option<i128>>,
    pub storage: Vec<String>,
    pub off: usize,
}

#[derive(Debug, Clone)]
pub struct SchemaDef {
    pub dialect: Dialect,
    pub name: Name,
    pub owner: Option<Name>,
    pub off: usize,
}

/// `CREATE ROLE name`: a T-SQL database role, or a PostgreSQL role made
/// `NOLOGIN` (the form the converter writes, `ASM-ROLE-NOLOGIN`).
#[derive(Debug, Clone)]
pub struct RoleDef {
    pub dialect: Dialect,
    pub name: Name,
    pub nologin: bool,
    pub off: usize,
}

/// `GRANT privileges ON table TO principals [WITH GRANT OPTION]` (T-SQL
/// `ON [OBJECT::]name`): the object privileges both dialects grant one to
/// one on a table or view.
#[derive(Debug, Clone)]
pub struct Grant {
    pub dialect: Dialect,
    /// Upper case, sorted.
    pub privileges: Vec<String>,
    pub object: Vec<Name>,
    pub grantees: Vec<Name>,
    pub grant_option: bool,
    pub off: usize,
}

/// `DROP kind [IF EXISTS] name`: one object.
#[derive(Debug, Clone)]
pub struct DropDef {
    pub dialect: Dialect,
    /// `TABLE`, `VIEW`, `PROCEDURE`, `FUNCTION`, `SEQUENCE`, `SCHEMA` or
    /// `TRIGGER`.
    pub kind: &'static str,
    pub name: Vec<Name>,
    pub if_exists: bool,
    /// PostgreSQL `DROP TRIGGER name ON table`: the table (empty otherwise).
    pub table: Vec<Name>,
    /// PostgreSQL: the trigger function a `DROP FUNCTION IF EXISTS f()`
    /// right after the DROP TRIGGER drops with it (set by the caller).
    pub function: Option<Vec<Name>>,
    pub off: usize,
}

impl DropDef {
    /// What the drop is paired by: schema (`None` for the default one) and
    /// name. A trigger is found in its table's schema: PostgreSQL's by its
    /// table, T-SQL's by its own name (SQL Server keeps a trigger in its
    /// table's schema, Msg 2103).
    pub fn key(&self) -> R<(Option<String>, String)> {
        if self.kind == "TRIGGER" && !self.table.is_empty() {
            let mut parts: Vec<Name> = self.table[..self.table.len() - 1].to_vec();
            parts.extend(self.name.iter().cloned());
            return object_key(&parts, self.dialect);
        }
        object_key(&self.name, self.dialect)
    }
}

/// A column default set after the table: T-SQL `ALTER TABLE t ADD
/// [CONSTRAINT n] DEFAULT v FOR c`, PostgreSQL `ALTER TABLE t ALTER [COLUMN]
/// c SET DEFAULT v`.
#[derive(Debug, Clone)]
pub struct SetDefault {
    pub dialect: Dialect,
    pub table: Vec<Name>,
    pub column: Name,
    /// The T-SQL constraint name.
    pub name: Option<Name>,
    pub value: Vec<Tok>,
    pub off: usize,
}

/// What `ALTER TABLE … ADD CONSTRAINT` adds.
#[derive(Debug, Clone)]
pub enum Added {
    Key(super::table::Key),
    Fk(super::table::ForeignKey),
}

/// T-SQL `ALTER TABLE t [WITH CHECK] ADD CONSTRAINT n {PRIMARY KEY | UNIQUE
/// | FOREIGN KEY} …`; PostgreSQL `ALTER TABLE [ONLY] t ADD CONSTRAINT n …`.
/// One named key or foreign key, checked against the rows already there
/// (not WITH NOCHECK, not NOT VALID).
#[derive(Debug, Clone)]
pub struct AddConstraint {
    pub dialect: Dialect,
    pub table: Vec<Name>,
    pub table_toks: Vec<Tok>,
    pub name: Name,
    pub added: Added,
    /// T-SQL: a primary key without NONCLUSTERED, or CLUSTERED.
    pub clustered: bool,
    pub storage: Vec<String>,
    pub off: usize,
}

/// T-SQL `TRUNCATE TABLE t`; PostgreSQL `TRUNCATE [TABLE] t [RESTART |
/// CONTINUE IDENTITY] [RESTRICT]`. One table.
#[derive(Debug, Clone)]
pub struct Truncate {
    pub dialect: Dialect,
    pub table: Vec<Name>,
    /// PostgreSQL RESTART IDENTITY (T-SQL always restarts).
    pub restart: bool,
    pub off: usize,
}

#[derive(Debug, Clone)]
pub enum Ddl {
    Index(Index),
    Sequence(Sequence),
    Schema(SchemaDef),
    Role(RoleDef),
    Grant(Grant),
    Drop(DropDef),
    Default(SetDefault),
    Truncate(Truncate),
    Constraint(AddConstraint),
}

impl Ddl {
    pub fn what(&self) -> &'static str {
        match self {
            Ddl::Index(_) => "CREATE INDEX",
            Ddl::Sequence(_) => "CREATE SEQUENCE",
            Ddl::Schema(_) => "CREATE SCHEMA",
            Ddl::Role(_) => "CREATE ROLE",
            Ddl::Grant(_) => "GRANT",
            Ddl::Drop(d) => match d.kind {
                "TABLE" => "DROP TABLE",
                "VIEW" => "DROP VIEW",
                "PROCEDURE" => "DROP PROCEDURE",
                "FUNCTION" => "DROP FUNCTION",
                "SEQUENCE" => "DROP SEQUENCE",
                "TRIGGER" => "DROP TRIGGER",
                _ => "DROP SCHEMA",
            },
            Ddl::Default(_) => "column default",
            Ddl::Truncate(_) => "TRUNCATE TABLE",
            Ddl::Constraint(c) => match &c.added {
                Added::Key(k) if k.primary => "ADD PRIMARY KEY",
                Added::Key(_) => "ADD UNIQUE",
                Added::Fk(_) => "ADD FOREIGN KEY",
            },
        }
    }
}

/// Whether a statement's first words make it one of the statements this
/// module reads (`CREATE … INDEX`, `CREATE SEQUENCE`, `CREATE SCHEMA`,
/// `GRANT`, and the `DROP` and `ALTER TABLE` of `is_drop_or_alter`).
pub fn is_ddl(words: &[String]) -> bool {
    let w = |i: usize| words.get(i).map(String::as_str).unwrap_or("");
    if w(0) == "GRANT" || is_drop_or_alter(words) {
        return true;
    }
    if w(0) != "CREATE" {
        return false;
    }
    let mut i = 1;
    if w(1) == "OR" && w(2) == "REPLACE" {
        i = 3;
    }
    matches!(w(i), "SEQUENCE" | "SCHEMA" | "ROLE")
        || (i..words.len().min(i + 4)).any(|j| w(j) == "INDEX")
}

/// Whether a statement's first words make it a `DROP` or `ALTER TABLE`
/// this module reads (`parse` says whether it reads the rest).
fn is_drop_or_alter(words: &[String]) -> bool {
    let w = |i: usize| words.get(i).map(String::as_str).unwrap_or("");
    match w(0) {
        "DROP" => drop_kind(w(1)).is_some(),
        "ALTER" => w(1) == "TABLE",
        "TRUNCATE" => true,
        _ => false,
    }
}

fn drop_kind(w: &str) -> Option<&'static str> {
    Some(match w {
        "TABLE" => "TABLE",
        "VIEW" => "VIEW",
        "PROCEDURE" | "PROC" => "PROCEDURE",
        "FUNCTION" => "FUNCTION",
        "SEQUENCE" => "SEQUENCE",
        "SCHEMA" => "SCHEMA",
        "TRIGGER" => "TRIGGER",
        _ => return None,
    })
}

/// The name a part resolves to (see `table::key`); a quoted Db2 for i name
/// that is not all capitals matches no unquoted name.
pub(super) fn fold(n: &Name, d: Dialect) -> R<String> {
    if d == Dialect::Db2i && n.quoted && n.text != n.text.to_uppercase() {
        return Err(format!(
            "the quoted name \"{}\" keeps its lower-case letters in Db2 for i",
            n.text
        ));
    }
    key(n, d)
}

/// Schema (`None` for the default one) and object name.
pub fn object_key(parts: &[Name], d: Dialect) -> R<(Option<String>, String)> {
    let ks = parts.iter().map(|n| fold(n, d)).collect::<R<Vec<_>>>()?;
    let default = match d {
        Dialect::Tsql => Some("dbo"),
        Dialect::Postgres => Some("public"),
        Dialect::Db2i => None,
    };
    // The default schema by its stored spelling: PostgreSQL's "Public" is
    // another schema.
    let is_default = |n: &Name| match (d, default) {
        (Dialect::Postgres, Some(def)) => super::table::stored(n) == def,
        (_, Some(def)) => n.text.eq_ignore_ascii_case(def),
        (_, None) => false,
    };
    match (ks.as_slice(), parts) {
        ([t], _) => Ok((None, t.clone())),
        ([_, t], [s, _]) if is_default(s) => Ok((None, t.clone())),
        ([s, t], _) => Ok((Some(s.clone()), t.clone())),
        _ => Err("a name with a database or server part".into()),
    }
}

/// Schema (`None` for the default one) and name as the dialect resolves
/// them, for checks within one dialect: unlike `object_key`, a quoted
/// PostgreSQL name keeps its case.
pub fn stored_key(parts: &[Name], d: Dialect) -> R<(Option<String>, String)> {
    if d != Dialect::Postgres {
        return object_key(parts, d);
    }
    let ks: Vec<String> = parts.iter().map(super::table::stored).collect();
    match ks.as_slice() {
        [t] => Ok((None, t.clone())),
        [s, t] if s == "public" => Ok((None, t.clone())),
        [s, t] => Ok((Some(s.clone()), t.clone())),
        _ => Err("a name with a database or server part".into()),
    }
}

/// PostgreSQL: whether the statement's names may be compared up to letter
/// case (`object_key`, `fold`), given `schema`, the catalog with the
/// index's table added when the file creates it (see `Schema::case_check`).
pub fn case_check(x: &Ddl, schema: &super::schema::Schema) -> R<()> {
    let stored = super::table::stored;
    match x {
        Ddl::Index(i) if i.dialect == Dialect::Postgres => {
            for n in i
                .table
                .iter()
                .chain(i.keys.iter().map(|k| &k.name))
                .chain(&i.include)
            {
                schema.case_check(&stored(n), true)?;
            }
            schema.case_check(&stored(&i.name), false)?;
            for t in i.filter.iter().flatten() {
                if let Some(n) = name_of(t) {
                    schema.case_check(&stored(&n), false)?;
                }
            }
        }
        Ddl::Sequence(q) if q.dialect == Dialect::Postgres => {
            for n in &q.name {
                schema.case_check(&stored(n), false)?;
            }
        }
        Ddl::Schema(c) if c.dialect == Dialect::Postgres => {
            schema.case_check(&stored(&c.name), false)?;
        }
        Ddl::Role(r) if r.dialect == Dialect::Postgres => {
            schema.case_check(&stored(&r.name), false)?;
        }
        Ddl::Grant(g) if g.dialect == Dialect::Postgres => {
            for n in &g.object {
                schema.case_check(&stored(n), true)?;
            }
        }
        Ddl::Drop(x) if x.dialect == Dialect::Postgres => {
            for n in &x.name {
                schema.case_check(&stored(n), x.kind == "TABLE")?;
            }
            for n in &x.table {
                schema.case_check(&stored(n), true)?;
            }
        }
        Ddl::Default(x) if x.dialect == Dialect::Postgres => {
            for n in x.table.iter().chain(std::iter::once(&x.column)) {
                schema.case_check(&stored(n), true)?;
            }
        }
        Ddl::Truncate(x) if x.dialect == Dialect::Postgres => {
            for n in &x.table {
                schema.case_check(&stored(n), true)?;
            }
        }
        Ddl::Constraint(x) if x.dialect == Dialect::Postgres => {
            for n in &x.table {
                schema.case_check(&stored(n), true)?;
            }
            let (cols, refs): (&[Name], &[Name]) = match &x.added {
                Added::Key(k) => (&k.cols, &[]),
                Added::Fk(f) => (&f.cols, f.ref_cols.as_deref().unwrap_or(&[])),
            };
            for n in cols.iter().chain(refs) {
                schema.case_check(&stored(n), true)?;
            }
            if let Added::Fk(f) = &x.added {
                for n in &f.table {
                    schema.case_check(&stored(n), true)?;
                }
            }
            schema.case_check(&stored(&x.name), false)?;
        }
        _ => {}
    }
    Ok(())
}

/// What a statement is paired by: kind, schema and name (an index also by
/// its table, since T-SQL index names are per table).
pub fn pair_key(x: &Ddl) -> R<String> {
    Ok(match x {
        Ddl::Index(i) => {
            let (s, t) = object_key(&i.table, i.dialect)?;
            format!(
                "index {}.{t}.{}",
                s.unwrap_or_default(),
                fold(&i.name, i.dialect)?
            )
        }
        Ddl::Sequence(q) => {
            let (s, n) = object_key(&q.name, q.dialect)?;
            format!("sequence {}.{n}", s.unwrap_or_default())
        }
        Ddl::Schema(s) => format!("schema {}", fold(&s.name, s.dialect)?),
        Ddl::Role(r) => format!("role {}", fold(&r.name, r.dialect)?),
        Ddl::Grant(g) => {
            let (s, o) = object_key(&g.object, g.dialect)?;
            let to = g
                .grantees
                .iter()
                .map(|n| fold(n, g.dialect))
                .collect::<R<Vec<_>>>()?;
            format!(
                "grant {} on {}.{o} to {}",
                g.privileges.join(","),
                s.unwrap_or_default(),
                to.join(",")
            )
        }
        Ddl::Drop(x) if x.kind == "SCHEMA" => {
            format!("drop schema {}", fold(&x.name[0], x.dialect)?)
        }
        Ddl::Drop(x) => {
            let (s, n) = x.key()?;
            format!("drop {} {}.{n}", x.kind, s.unwrap_or_default())
        }
        Ddl::Default(x) => {
            let (s, t) = object_key(&x.table, x.dialect)?;
            format!(
                "default {}.{t}.{}",
                s.unwrap_or_default(),
                fold(&x.column, x.dialect)?
            )
        }
        Ddl::Truncate(x) => {
            let (s, t) = object_key(&x.table, x.dialect)?;
            format!("truncate {}.{t}", s.unwrap_or_default())
        }
        Ddl::Constraint(x) => {
            let (s, t) = object_key(&x.table, x.dialect)?;
            format!(
                "constraint {}.{t}.{}",
                s.unwrap_or_default(),
                fold(&x.name, x.dialect)?
            )
        }
    })
}

/// An `ALTER TABLE t ADD CONSTRAINT a …, CONSTRAINT b …` (T-SQL) or
/// `ALTER TABLE t ADD CONSTRAINT a …, ADD CONSTRAINT b …` (PostgreSQL) that
/// adds several constraints at once, as one `ALTER TABLE` statement for each
/// constraint (the prefix up to ADD, then the constraint). `None` unless it
/// has at least two items and every item starts as a constraint does. Both
/// dialects run the actions of one statement as a unit (all or none), so
/// the constraints compare one by one; the caller compares how many each
/// statement holds, so a statement split on one side only is not paired.
pub(super) fn split_adds(ts: &[Tok], d: Dialect) -> Option<Vec<Vec<Tok>>> {
    let ts = match ts.last() {
        Some(t) if t.kind == K::Semi => &ts[..ts.len() - 1],
        _ => ts,
    };
    if d == Dialect::Db2i || !word(ts.first(), "ALTER") || !word(ts.get(1), "TABLE") {
        return None;
    }
    // Commas outside parentheses, and the first ADD outside them.
    let (mut depth, mut commas, mut add) = (0usize, Vec::new(), None);
    for (i, t) in ts.iter().enumerate() {
        match t.kind {
            K::LParen => depth += 1,
            K::RParen => depth = depth.checked_sub(1)?,
            K::Comma if depth == 0 => commas.push(i),
            K::Word if depth == 0 && t.up == "ADD" && add.is_none() => add = Some(i),
            _ => {}
        }
    }
    let add = add?;
    if commas.is_empty() || commas[0] < add || depth != 0 {
        return None;
    }
    let mut bounds = vec![add];
    bounds.extend(commas.iter().map(|c| c + 1));
    bounds.push(ts.len() + 1);
    let mut out = Vec::new();
    for (k, w) in bounds.windows(2).enumerate() {
        let item = &ts[w[0]..(w[1] - 1).min(ts.len())];
        let mut one = ts[..add].to_vec();
        match (d, k) {
            (_, 0) => {}
            // PostgreSQL repeats ADD; T-SQL lists the next constraint.
            (Dialect::Postgres, _) if word(item.first(), "ADD") => {}
            (Dialect::Tsql, _) if word(item.first(), "CONSTRAINT") => one.push(ts[add].clone()),
            _ => return None,
        }
        if !word(item.first(), "ADD") && k == 0 {
            return None;
        }
        one.extend_from_slice(item);
        if !word(one.get(add), "ADD") || !word(one.get(add + 1), "CONSTRAINT") {
            return None;
        }
        out.push(one);
    }
    Some(out)
}

/// `parse`, one result for each constraint of a statement that adds several
/// (`split_adds`).
pub(super) fn parse_all(ts: &[Tok], d: Dialect) -> Vec<R<Ddl>> {
    match split_adds(ts, d) {
        Some(parts) => parts.iter().map(|p| parse(p, d)).collect(),
        None => vec![parse(ts, d)],
    }
}

/// Reads a whole statement (terminator dropped).
pub fn parse(ts: &[Tok], d: Dialect) -> R<Ddl> {
    let ts = match ts.last() {
        Some(t) if t.kind == K::Semi => &ts[..ts.len() - 1],
        _ => ts,
    };
    if word(ts.first(), "DROP") {
        return drop(ts, d).map(Ddl::Drop);
    }
    if word(ts.first(), "ALTER") {
        if adds_constraint(ts) {
            return add_constraint(ts, d).map(Ddl::Constraint);
        }
        return set_default(ts, d).map(Ddl::Default);
    }
    if word(ts.first(), "TRUNCATE") {
        return truncate(ts, d).map(Ddl::Truncate);
    }
    if word(ts.first(), "GRANT") {
        return grant(ts, d).map(Ddl::Grant);
    }
    if !word(ts.first(), "CREATE") {
        return Err("not a CREATE statement".into());
    }
    if word(ts.get(1), "OR") {
        return Err("CREATE OR REPLACE (it replaces an existing object)".into());
    }
    if word(ts.get(1), "SEQUENCE") {
        return sequence(ts, d).map(Ddl::Sequence);
    }
    if word(ts.get(1), "SCHEMA") {
        return schema(ts, d).map(Ddl::Schema);
    }
    if word(ts.get(1), "ROLE") {
        return role(ts, d).map(Ddl::Role);
    }
    index(ts, d).map(Ddl::Index)
}

/// Options in `WITH ( … )` of a T-SQL index that only shape it or how it is
/// built. `IGNORE_DUP_KEY = ON` (an INSERT drops duplicates with a warning
/// instead of failing) and `DROP_EXISTING = ON` (replaces an index) change
/// behaviour, so only their OFF values are among them.
const TSQL_INDEX_OPTIONS: &[&str] = &[
    "PAD_INDEX",
    "FILLFACTOR",
    "SORT_IN_TEMPDB",
    "STATISTICS_NORECOMPUTE",
    "STATISTICS_INCREMENTAL",
    "ONLINE",
    "RESUMABLE",
    "MAX_DURATION",
    "ALLOW_ROW_LOCKS",
    "ALLOW_PAGE_LOCKS",
    "OPTIMIZE_FOR_SEQUENTIAL_KEY",
    "MAXDOP",
    "DATA_COMPRESSION",
    "XML_COMPRESSION",
];

/// `WITH ( name = value, … )` at `i` of a T-SQL index: the index after it.
fn tsql_index_options(ts: &[Tok], i: usize, storage: &mut Vec<String>) -> R<usize> {
    let open = i + 1;
    if !ts.get(open).is_some_and(|t| t.kind == K::LParen) {
        return Err(format!(
            "the index option `{}` (WITH without parentheses)",
            text(&ts[i..ts.len().min(i + 4)])
        ));
    }
    let end = close(ts, open)?;
    for opt in split(&ts[open + 1..end]) {
        let ok = match opt {
            [n, eq, v] if eq.kind == K::Op && eq.text == "=" => {
                TSQL_INDEX_OPTIONS.contains(&n.up.as_str())
                    || (matches!(n.up.as_str(), "IGNORE_DUP_KEY" | "DROP_EXISTING")
                        && v.up == "OFF")
            }
            // `ONLINE = ON (WAIT_AT_LOW_PRIORITY (…))`, `DATA_COMPRESSION = PAGE ON PARTITIONS (…)`.
            [n, eq, ..] if eq.kind == K::Op && eq.text == "=" => {
                matches!(n.up.as_str(), "ONLINE")
            }
            _ => false,
        };
        if !ok {
            return Err(format!("the index option `{}`", text(opt)));
        }
    }
    storage.push(text(&ts[i..=end]));
    Ok(end + 1)
}

/// `( a [ASC|DESC] [NULLS FIRST|LAST], … )` at `i`.
fn key_cols(ts: &[Tok], i: usize, d: Dialect) -> R<(Vec<KeyCol>, usize)> {
    if !ts.get(i).is_some_and(|t| t.kind == K::LParen) {
        return Err("an index without a column list".into());
    }
    let end = close(ts, i)?;
    let mut cols = Vec::new();
    for item in split(&ts[i + 1..end]) {
        let what = || format!("the index key `{}`", text(item));
        let name = item
            .first()
            .filter(|t| matches!(t.kind, K::Word | K::Quoted))
            .and_then(name_of)
            .ok_or_else(|| format!("{} (an expression key)", what()))?;
        let mut j = 1;
        let mut desc = false;
        if word(item.get(j), "ASC") || word(item.get(j), "DESC") {
            desc = item[j].up == "DESC";
            j += 1;
        }
        let mut nulls_first = None;
        if d == Dialect::Postgres && word(item.get(j), "NULLS") {
            nulls_first = match item.get(j + 1).map(|t| t.up.as_str()) {
                Some("FIRST") => Some(true),
                Some("LAST") => Some(false),
                _ => return Err(what()),
            };
            j += 2;
        }
        if j != item.len() {
            // A collation, operator class, or an expression.
            return Err(what());
        }
        cols.push(KeyCol {
            name,
            desc,
            nulls_first,
        });
    }
    Ok((cols, end + 1))
}

fn name_list(ts: &[Tok], i: usize, what: &str) -> R<(Vec<Name>, usize)> {
    if !ts.get(i).is_some_and(|t| t.kind == K::LParen) {
        return Err(format!("{what} without a column list"));
    }
    let end = close(ts, i)?;
    let mut out = Vec::new();
    for item in split(&ts[i + 1..end]) {
        match item {
            [n] => out.push(name_of(n).ok_or_else(|| format!("{what} item `{}`", text(item)))?),
            _ => return Err(format!("{what} item `{}`", text(item))),
        }
    }
    Ok((out, end + 1))
}

/// Where a filter predicate starting at `i` ends: at the first top-level
/// word in `stops`.
fn filter_end(ts: &[Tok], i: usize, stops: &[&str]) -> usize {
    let mut depth = 0usize;
    for (j, t) in ts.iter().enumerate().skip(i) {
        match t.kind {
            K::LParen => depth += 1,
            K::RParen => depth = depth.saturating_sub(1),
            K::Word if depth == 0 && stops.contains(&t.up.as_str()) => return j,
            _ => {}
        }
    }
    ts.len()
}

fn index(ts: &[Tok], d: Dialect) -> R<Index> {
    let mut i = 1;
    let mut unique = false;
    let mut clustered = false;
    let mut storage = Vec::new();
    if word(ts.get(i), "UNIQUE") {
        unique = true;
        i += 1;
        if d == Dialect::Db2i && word(ts.get(i), "WHERE") {
            return Err(
                "UNIQUE WHERE NOT NULL (Db2 for i: how it treats NULLs is not verified, fact V29)"
                    .into(),
            );
        }
    }
    if d == Dialect::Tsql && (word(ts.get(i), "CLUSTERED") || word(ts.get(i), "NONCLUSTERED")) {
        clustered = ts[i].up == "CLUSTERED";
        storage.push(ts[i].up.clone());
        i += 1;
    }
    if !word(ts.get(i), "INDEX") {
        let kind = ts
            .get(i)
            .map(|t| t.up.clone())
            .unwrap_or_default()
            .to_lowercase();
        return Err(match kind.as_str() {
            "columnstore" => {
                "a columnstore index (column-wise storage and batch execution: PostgreSQL and Db2 for i have no counterpart; a plain index or none changes no results, but it is a decision)".into()
            }
            "fulltext" => {
                "a full-text index (CONTAINS and FREETEXT need it; PostgreSQL text search or Db2 for i OmniFind are different features)".into()
            }
            "xml" | "primary" | "spatial" => format!("a {kind} index (no counterpart)"),
            "encoded" => "an encoded vector index (Db2 for i: no T-SQL counterpart)".into(),
            _ => format!("CREATE {} …", text(&ts[1..ts.len().min(i + 1)])),
        });
    }
    i += 1;
    if d == Dialect::Postgres && word(ts.get(i), "CONCURRENTLY") {
        return Err("CREATE INDEX CONCURRENTLY (it cannot run inside a transaction block, T-SQL's CREATE INDEX can)".into());
    }
    if word(ts.get(i), "IF") {
        return Err("CREATE INDEX IF NOT EXISTS (it does nothing when the name is taken)".into());
    }
    if word(ts.get(i), "ON") {
        return Err("an index without a name (the system names it)".into());
    }
    let (iname, j) = dotted(ts, i)?;
    let name = match iname.as_slice() {
        [n] => n.clone(),
        // Db2 for i and PostgreSQL may qualify the index; the index then
        // lives in that schema, which must be the table's.
        [_, n] if d != Dialect::Tsql => n.clone(),
        _ => return Err("an index name with several parts".into()),
    };
    i = j;
    if !word(ts.get(i), "ON") {
        return Err("CREATE INDEX without ON".into());
    }
    i += 1;
    if d == Dialect::Postgres && word(ts.get(i), "ONLY") {
        return Err("CREATE INDEX ON ONLY (a partitioned table's parent)".into());
    }
    let (table, j) = dotted(ts, i)?;
    // A local #temp table (one part) is read: `mod.rs` names the
    // PostgreSQL temporary table it became the same way. Global ##tables
    // and table variables are not.
    let local_temp = |n: &Name| n.text.starts_with('#') && !n.text.starts_with("##");
    if table.iter().any(|n| {
        (n.text.starts_with('#') && !(table.len() == 1 && local_temp(n))) || n.text.starts_with('@')
    }) {
        return Err("an index on a global temporary table or a table variable".into());
    }
    if iname.len() == 2 {
        let (si, _) = object_key(&iname, d)?;
        let (st, _) = object_key(&table, d)?;
        if si != st {
            return Err("the index is in another schema than its table".into());
        }
    }
    let table_toks = ts[i..j].to_vec();
    i = j;
    if d == Dialect::Postgres && word(ts.get(i), "USING") {
        let m = ts.get(i + 1).map(|t| t.up.clone()).unwrap_or_default();
        if m != "BTREE" {
            return Err(format!(
                "an index USING {} (only btree has the order and uniqueness T-SQL's indexes have)",
                m.to_lowercase()
            ));
        }
        storage.push("USING btree".into());
        i += 2;
    }
    let (keys, j) = key_cols(ts, i, d)?;
    i = j;
    let mut include = Vec::new();
    let mut filter = None;
    let mut filter_off = 0;
    let mut nnd = false;
    while i < ts.len() {
        let w = ts[i].up.clone();
        i = match (d, w.as_str()) {
            (Dialect::Tsql | Dialect::Postgres, "INCLUDE") if include.is_empty() => {
                let (v, j) = name_list(ts, i + 1, "INCLUDE")?;
                include = v;
                j
            }
            (Dialect::Postgres, "NULLS") => {
                match (word(ts.get(i + 1), "NOT"), word(ts.get(i + 2), "DISTINCT")) {
                    (true, true) => {
                        nnd = true;
                        i + 3
                    }
                    _ if word(ts.get(i + 1), "DISTINCT") => i + 2,
                    _ => return Err("NULLS without DISTINCT".into()),
                }
            }
            (Dialect::Tsql | Dialect::Postgres, "WHERE") if filter.is_none() => {
                let stops: &[&str] = if d == Dialect::Tsql {
                    &["WITH", "ON", "FILESTREAM_ON"]
                } else {
                    &[]
                };
                let end = filter_end(ts, i + 1, stops);
                if end == i + 1 {
                    return Err("WHERE without a predicate".into());
                }
                filter = Some(ts[i + 1..end].to_vec());
                filter_off = ts[i].off;
                end
            }
            (Dialect::Tsql, "WITH") => tsql_index_options(ts, i, &mut storage)?,
            // `ON scheme (column)`: partitioning places rows, nothing else.
            // SQL Server creates a unique index on a scheme only when its
            // key holds the partitioning column (Msg 1908), so one that
            // does not is not compared.
            (Dialect::Tsql, "ON") if ts.get(i + 2).is_some_and(|t| t.kind == K::LParen) => {
                let end = close(ts, i + 2)?;
                let cols = super::table::partition_columns(&ts[i - 1..=end]);
                if unique
                    && (cols.is_empty()
                        || !cols
                            .iter()
                            .all(|c| keys.iter().any(|k| k.name.text == c.text)))
                {
                    return Err(format!(
                        "a unique index on the partition scheme `{}`, whose column is not in the index key",
                        text(&ts[i..=end])
                    ));
                }
                storage.push(text(&ts[i..=end]));
                end + 1
            }
            (Dialect::Tsql, "ON") => filegroup(ts, i, &mut storage)?,
            (Dialect::Postgres, "WITH") => super::table::storage_options(
                ts,
                i,
                &["FILLFACTOR", "DEDUPLICATE_ITEMS"],
                &mut storage,
            )?,
            (Dialect::Postgres, "TABLESPACE") => {
                let n = ts
                    .get(i + 1)
                    .and_then(name_of)
                    .ok_or("TABLESPACE without a name")?;
                storage.push(format!("TABLESPACE {}", n.text));
                i + 2
            }
            _ => return Err(format!("the index clause `{}`", text(&ts[i..]))),
        };
    }
    Ok(Index {
        dialect: d,
        name,
        table,
        table_toks,
        unique,
        clustered,
        keys,
        include,
        filter,
        nulls_not_distinct: nnd,
        storage,
        off: ts[0].off,
        filter_off,
        qualified: iname.len() == 2,
    })
}

/// The integer type a sequence counts in, and its range.
fn seq_type(ty: &str, d: Dialect) -> R<(&'static str, i128, i128)> {
    Ok(match (d, ty) {
        (_, "SMALLINT") | (Dialect::Postgres, "INT2") => ("smallint", -32768, 32767),
        (_, "INT" | "INTEGER") | (Dialect::Postgres, "INT4") => {
            ("integer", -2147483648, 2147483647)
        }
        (_, "BIGINT") | (Dialect::Postgres, "INT8") => {
            ("bigint", -9223372036854775808, 9223372036854775807)
        }
        (Dialect::Tsql, "TINYINT") => ("tinyint", 0, 255),
        _ => return Err(format!("a sequence AS {}", ty.to_lowercase())),
    })
}

fn sequence(ts: &[Tok], d: Dialect) -> R<Sequence> {
    let mut i = 2;
    if word(ts.get(i), "IF") {
        return Err(
            "CREATE SEQUENCE IF NOT EXISTS (it does nothing when the name is taken)".into(),
        );
    }
    let (name, j) = dotted(ts, i)?;
    if name.len() > 2 {
        return Err("a name with a database or server part".into());
    }
    let mut q = Sequence {
        dialect: d,
        name,
        ty: None,
        start: None,
        inc: None,
        min: None,
        max: None,
        cycle: None,
        cache: None,
        storage: Vec::new(),
        off: ts[0].off,
    };
    i = j;
    let once = |set: bool, what: &str| -> R<()> {
        if set {
            Err(format!("{what} given twice"))
        } else {
            Ok(())
        }
    };
    while i < ts.len() {
        let w = ts[i].up.clone();
        i = match w.as_str() {
            "AS" => {
                once(q.ty.is_some(), "AS")?;
                let t = ts
                    .get(i + 1)
                    .filter(|t| t.kind == K::Word)
                    .ok_or("AS without a type")?;
                if ts.get(i + 2).is_some_and(|t| t.kind == K::LParen) {
                    return Err(format!("a sequence AS {}(…)", t.text));
                }
                q.ty = Some(t.up.clone());
                i + 2
            }
            "START" | "INCREMENT" | "RESTART" => {
                if w == "RESTART" {
                    return Err("RESTART in CREATE SEQUENCE".into());
                }
                let k = if word(ts.get(i + 1), "WITH") || word(ts.get(i + 1), "BY") {
                    i + 2
                } else {
                    i + 1
                };
                let (n, j) = number(ts, k)?;
                if w == "START" {
                    once(q.start.is_some(), "START WITH")?;
                    q.start = Some(n);
                } else {
                    once(q.inc.is_some(), "INCREMENT BY")?;
                    if n == 0 {
                        return Err("INCREMENT BY 0".into());
                    }
                    q.inc = Some(n);
                }
                j
            }
            "MINVALUE" | "MAXVALUE" => {
                let (n, j) = number(ts, i + 1)?;
                if w == "MINVALUE" {
                    once(q.min.is_some(), "MINVALUE")?;
                    q.min = Some(n);
                } else {
                    once(q.max.is_some(), "MAXVALUE")?;
                    q.max = Some(n);
                }
                j
            }
            "NO" => match ts.get(i + 1).map(|t| t.up.as_str()) {
                // NO MINVALUE / NO MAXVALUE: the default bound.
                Some("MINVALUE" | "MAXVALUE") => i + 2,
                Some("CYCLE") => {
                    once(q.cycle.is_some(), "CYCLE")?;
                    q.cycle = Some(false);
                    i + 2
                }
                Some("CACHE") => {
                    once(q.cache.is_some(), "CACHE")?;
                    q.cache = Some(None);
                    i + 2
                }
                Some("ORDER") if d == Dialect::Db2i => {
                    q.storage.push("NO ORDER".into());
                    i + 2
                }
                _ => return Err(format!("the sequence option `{}`", text(&ts[i..]))),
            },
            "NOMINVALUE" | "NOMAXVALUE" if d == Dialect::Db2i => i + 1,
            "NOCYCLE" if d == Dialect::Db2i => {
                once(q.cycle.is_some(), "CYCLE")?;
                q.cycle = Some(false);
                i + 1
            }
            "NOCACHE" if d == Dialect::Db2i => {
                once(q.cache.is_some(), "CACHE")?;
                q.cache = Some(None);
                i + 1
            }
            "CYCLE" => {
                once(q.cycle.is_some(), "CYCLE")?;
                q.cycle = Some(true);
                i + 1
            }
            "CACHE" => {
                once(q.cache.is_some(), "CACHE")?;
                match number(ts, i + 1) {
                    Ok((n, j)) => {
                        q.cache = Some(Some(n));
                        j
                    }
                    // T-SQL `CACHE` alone: the server's cache size.
                    Err(_) if d == Dialect::Tsql => {
                        q.cache = Some(Some(0));
                        i + 1
                    }
                    Err(e) => return Err(e),
                }
            }
            "ORDER" if d == Dialect::Db2i => {
                q.storage.push("ORDER".into());
                i + 1
            }
            _ => return Err(format!("the sequence option `{}`", text(&ts[i..]))),
        };
    }
    Ok(q)
}

/// `DROP kind [IF EXISTS] name [RESTRICT]`.
fn drop(ts: &[Tok], d: Dialect) -> R<DropDef> {
    if d == Dialect::Db2i {
        return Err("DROP on Db2 for i is not compared yet".into());
    }
    let kind = ts
        .get(1)
        .filter(|t| t.kind == K::Word)
        .and_then(|t| drop_kind(&t.up))
        .ok_or("not a DROP this module reads")?;
    let mut i = 2;
    let if_exists = word(ts.get(i), "IF") && word(ts.get(i + 1), "EXISTS");
    if if_exists {
        i += 2;
    }
    let (name, mut j) = dotted(ts, i)?;
    if ts.get(j).is_some_and(|t| t.kind == K::Comma) {
        // T-SQL drops the objects one by one and stops at the first that
        // fails, leaving the earlier ones dropped; PostgreSQL drops all or
        // none.
        return Err(format!("DROP {kind} of several objects"));
    }
    if ts.get(j).is_some_and(|t| t.kind == K::LParen) {
        return Err(format!("DROP {kind} with an argument list"));
    }
    let mut table = Vec::new();
    if kind == "TRIGGER" {
        match d {
            // T-SQL `ON DATABASE` / `ON ALL SERVER`: a DDL trigger.
            Dialect::Tsql if word(ts.get(j), "ON") => {
                return Err("DROP TRIGGER of a DDL trigger (ON DATABASE / ALL SERVER)".into());
            }
            Dialect::Postgres => {
                if !word(ts.get(j), "ON") {
                    return Err("DROP TRIGGER without ON table".into());
                }
                let (t, k) = dotted(ts, j + 1)?;
                if name.len() != 1 || t.len() > 2 {
                    return Err("DROP TRIGGER with a qualified trigger name".into());
                }
                table = t;
                j = k;
            }
            _ => {}
        }
    }
    if d == Dialect::Postgres && word(ts.get(j), "RESTRICT") {
        j += 1;
    }
    if j != ts.len() {
        return Err(format!("DROP {kind} with `{}`", text(&ts[j..])));
    }
    if kind == "SCHEMA" && name.len() != 1 {
        return Err("DROP SCHEMA with a qualified name".into());
    }
    Ok(DropDef {
        dialect: d,
        kind,
        name,
        if_exists,
        table,
        function: None,
        off: ts[0].off,
    })
}

/// PostgreSQL `DROP FUNCTION IF EXISTS f()`: the function's name. The form
/// the conversion of a DROP TRIGGER writes after it for the trigger's
/// function.
pub fn trigger_function_drop(ts: &[Tok]) -> Option<Vec<Name>> {
    let ts = match ts.last() {
        Some(t) if t.kind == K::Semi => &ts[..ts.len() - 1],
        _ => ts,
    };
    if !(word(ts.first(), "DROP")
        && word(ts.get(1), "FUNCTION")
        && word(ts.get(2), "IF")
        && word(ts.get(3), "EXISTS"))
    {
        return None;
    }
    let (name, j) = dotted(ts, 4).ok()?;
    (ts.len() == j + 2 && ts[j].kind == K::LParen && ts[j + 1].kind == K::RParen).then_some(name)
}

fn truncate(ts: &[Tok], d: Dialect) -> R<Truncate> {
    let what = || format!("the TRUNCATE `{}`", text(ts));
    let mut i = 1;
    match d {
        Dialect::Db2i => return Err("TRUNCATE on Db2 for i is not compared yet".into()),
        Dialect::Tsql if !word(ts.get(1), "TABLE") => return Err(what()),
        _ => {}
    }
    if word(ts.get(i), "TABLE") {
        i += 1;
    }
    // ONLY leaves inheriting tables out; T-SQL has none to leave.
    if word(ts.get(i), "ONLY") {
        return Err(what());
    }
    let (table, mut j) = dotted(ts, i)?;
    let mut restart = false;
    if d == Dialect::Postgres {
        if word(ts.get(j), "RESTART") && word(ts.get(j + 1), "IDENTITY") {
            restart = true;
            j += 2;
        } else if word(ts.get(j), "CONTINUE") && word(ts.get(j + 1), "IDENTITY") {
            j += 2;
        }
        if word(ts.get(j), "RESTRICT") {
            j += 1;
        }
    }
    // Several tables, CASCADE (truncates the tables that refer to it),
    // T-SQL WITH (PARTITIONS …).
    if j != ts.len() {
        return Err(what());
    }
    Ok(Truncate {
        dialect: d,
        table,
        restart: restart || d == Dialect::Tsql,
        off: ts[0].off,
    })
}

/// Whether `ALTER TABLE … ADD CONSTRAINT n` adds a key, a foreign key or a
/// check (not a T-SQL default).
pub(super) fn adds_constraint(ts: &[Tok]) -> bool {
    ts.iter().enumerate().any(|(i, t)| {
        t.up == "ADD"
            && word(ts.get(i + 1), "CONSTRAINT")
            && ["PRIMARY", "UNIQUE", "FOREIGN", "CHECK"]
                .iter()
                .any(|w| word(ts.get(i + 3), w))
    })
}

fn add_constraint(ts: &[Tok], d: Dialect) -> R<AddConstraint> {
    let what = || format!("the ALTER TABLE `{}`", text(ts));
    if d == Dialect::Db2i {
        return Err("ALTER TABLE … ADD CONSTRAINT on Db2 for i is not compared yet".into());
    }
    if !word(ts.get(1), "TABLE") {
        return Err(what());
    }
    let mut i = 2;
    if d == Dialect::Postgres && word(ts.get(i), "ONLY") {
        i += 1;
    }
    let at = i;
    let (table, mut i) = dotted(ts, i)?;
    let table_toks = ts[at..i].to_vec();
    if d == Dialect::Tsql && word(ts.get(i), "WITH") {
        if !word(ts.get(i + 1), "CHECK") {
            return Err(
                "WITH NOCHECK: the rows already in the table are not checked against the constraint"
                    .into(),
            );
        }
        i += 2;
    }
    if !word(ts.get(i), "ADD") || !word(ts.get(i + 1), "CONSTRAINT") {
        return Err(what());
    }
    let item = &ts[i + 1..];
    let n = item.len();
    if n >= 2 && word(item.get(n - 2), "NOT") && word(item.get(n - 1), "VALID") {
        return Err(
            "NOT VALID: the rows already in the table are not checked against the constraint"
                .into(),
        );
    }
    let name = item.get(1).and_then(name_of).ok_or_else(what)?;
    let (keys, fks, checks, storage) = super::table::constraint_item(item, d)?;
    let added = match (keys.as_slice(), fks.as_slice(), checks.is_empty()) {
        ([k], [], true) => Added::Key(k.clone()),
        ([], [f], true) => Added::Fk(f.clone()),
        _ => return Err("a CHECK constraint added to a table is not compared".into()),
    };
    let clustered = d == Dialect::Tsql
        && (storage.iter().any(|s| s == "CLUSTERED")
            || matches!(&added, Added::Key(k) if k.primary)
                && !storage.iter().any(|s| s == "NONCLUSTERED"));
    Ok(AddConstraint {
        dialect: d,
        table,
        table_toks,
        name,
        added,
        clustered,
        storage,
        off: ts[0].off,
    })
}

/// T-SQL `ALTER TABLE t ADD [CONSTRAINT n] DEFAULT v FOR c`; PostgreSQL
/// `ALTER TABLE [ONLY] t ALTER [COLUMN] c SET DEFAULT v`.
fn set_default(ts: &[Tok], d: Dialect) -> R<SetDefault> {
    let what = || format!("the ALTER TABLE `{}`", text(ts));
    if !word(ts.get(1), "TABLE") {
        return Err(what());
    }
    let mut i = 2;
    if d == Dialect::Postgres && word(ts.get(i), "ONLY") {
        i += 1;
    }
    let (table, mut i) = dotted(ts, i)?;
    let value_of = |v: &[Tok]| -> R<Vec<Tok>> {
        let mut v = v;
        while v.len() > 2 && v[0].kind == K::LParen && close(v, 0).ok() == Some(v.len() - 1) {
            v = &v[1..v.len() - 1];
        }
        if v.is_empty() {
            return Err("a default without a value".into());
        }
        Ok(v.to_vec())
    };
    match d {
        Dialect::Tsql => {
            if !word(ts.get(i), "ADD") {
                return Err(what());
            }
            i += 1;
            let mut name = None;
            if word(ts.get(i), "CONSTRAINT") {
                name = Some(ts.get(i + 1).and_then(name_of).ok_or_else(what)?);
                i += 2;
            }
            if !word(ts.get(i), "DEFAULT") {
                return Err(what());
            }
            // The value ends at the top-level FOR.
            let mut depth = 0i32;
            let mut f = None;
            for (k, t) in ts.iter().enumerate().skip(i + 1) {
                match t.kind {
                    K::LParen => depth += 1,
                    K::RParen => depth -= 1,
                    K::Word if depth == 0 && t.up == "FOR" => {
                        f = Some(k);
                        break;
                    }
                    _ => {}
                }
            }
            let f = f.ok_or_else(what)?;
            let column = ts.get(f + 1).and_then(name_of).ok_or_else(what)?;
            if f + 2 != ts.len() {
                return Err(what());
            }
            Ok(SetDefault {
                dialect: d,
                table,
                column,
                name,
                value: value_of(&ts[i + 1..f])?,
                off: ts[0].off,
            })
        }
        Dialect::Postgres => {
            if !word(ts.get(i), "ALTER") {
                return Err(what());
            }
            i += 1;
            if word(ts.get(i), "COLUMN") {
                i += 1;
            }
            let column = ts.get(i).and_then(name_of).ok_or_else(what)?;
            if !(word(ts.get(i + 1), "SET") && word(ts.get(i + 2), "DEFAULT")) {
                return Err(what());
            }
            // A second action after a top-level comma.
            let mut depth = 0i32;
            for t in &ts[i + 3..] {
                match t.kind {
                    K::LParen => depth += 1,
                    K::RParen => depth -= 1,
                    K::Comma if depth == 0 => return Err(what()),
                    _ => {}
                }
            }
            Ok(SetDefault {
                dialect: d,
                table,
                column,
                name: None,
                value: value_of(&ts[i + 3..])?,
                off: ts[0].off,
            })
        }
        Dialect::Db2i => Err("ALTER TABLE on Db2 for i is not compared yet".into()),
    }
}

/// `CREATE ROLE name` (T-SQL) or `CREATE ROLE name NOLOGIN` (PostgreSQL).
/// Any other option (LOGIN, PASSWORD, AUTHORIZATION, …) is refused.
fn role(ts: &[Tok], d: Dialect) -> R<RoleDef> {
    let name = ts
        .get(2)
        .filter(|t| matches!(t.kind, K::Word | K::Quoted))
        .and_then(name_of)
        .ok_or("CREATE ROLE without a name")?;
    let nologin = match &ts[3.min(ts.len())..] {
        [] => false,
        [t] if word(Some(t), "NOLOGIN") => true,
        rest => return Err(format!("CREATE ROLE with `{}` (options)", text(rest))),
    };
    Ok(RoleDef {
        dialect: d,
        name,
        nologin,
        off: ts[0].off,
    })
}

fn schema(ts: &[Tok], d: Dialect) -> R<SchemaDef> {
    let mut i = 2;
    if word(ts.get(i), "IF") {
        return Err("CREATE SCHEMA IF NOT EXISTS (it does nothing when the schema exists)".into());
    }
    if word(ts.get(i), "AUTHORIZATION") {
        return Err(
            "CREATE SCHEMA AUTHORIZATION without a schema name (named after the owner)".into(),
        );
    }
    let name = ts
        .get(i)
        .filter(|t| matches!(t.kind, K::Word | K::Quoted))
        .and_then(name_of)
        .ok_or("CREATE SCHEMA without a name")?;
    i += 1;
    let mut owner = None;
    if word(ts.get(i), "AUTHORIZATION") {
        owner = Some(
            ts.get(i + 1)
                .filter(|t| matches!(t.kind, K::Word | K::Quoted))
                .and_then(name_of)
                .ok_or("AUTHORIZATION without a name")?,
        );
        i += 2;
    }
    if i != ts.len() {
        return Err(format!(
            "CREATE SCHEMA with `{}` (schema elements or options)",
            text(&ts[i..])
        ));
    }
    if d == Dialect::Db2i && name.text.chars().count() > 10 {
        return Err(format!(
            "the Db2 for i schema name {} is longer than 10 characters, so its library gets another, generated system name (fact V29)",
            name.text
        ));
    }
    Ok(SchemaDef {
        dialect: d,
        name,
        owner,
        off: ts[0].off,
    })
}

/// The object privileges GRANT gives alike in T-SQL and PostgreSQL.
const GRANT_PRIVILEGES: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE", "REFERENCES"];

/// `GRANT p [, p] ON [OBJECT:: | TABLE] name TO g [, g] [WITH GRANT OPTION]`.
/// Anything else (column lists, ALL, a schema, a database permission,
/// EXECUTE, `AS`) is refused: its scope differs between the dialects.
fn grant(ts: &[Tok], d: Dialect) -> R<Grant> {
    if d == Dialect::Db2i {
        return Err("GRANT on Db2 for i is not compared".into());
    }
    let mut privileges = Vec::new();
    let mut i = 1;
    loop {
        let p = ts
            .get(i)
            .filter(|t| t.kind == K::Word)
            .ok_or("GRANT without a privilege")?;
        if !GRANT_PRIVILEGES.contains(&p.up.as_str()) {
            return Err(format!(
                "GRANT {} (only {} are compared)",
                p.up,
                GRANT_PRIVILEGES.join(", ")
            ));
        }
        privileges.push(p.up.clone());
        i += 1;
        match ts.get(i) {
            Some(t) if t.kind == K::Comma => i += 1,
            Some(t) if t.kind == K::LParen => return Err("GRANT on columns".into()),
            _ => break,
        }
    }
    if !word(ts.get(i), "ON") {
        return Err("GRANT of a database permission (no ON)".into());
    }
    i += 1;
    match d {
        Dialect::Tsql => {
            if word(ts.get(i), "OBJECT") && ts.get(i + 1).is_some_and(|t| t.text == "::") {
                i += 2;
            } else if ts.get(i + 1).is_some_and(|t| t.text == "::") {
                return Err(format!(
                    "GRANT … ON {}:: (a permission on a whole class of objects)",
                    ts[i].up
                ));
            }
        }
        _ => {
            if word(ts.get(i), "TABLE") {
                i += 1;
            } else if ts.get(i).is_some_and(|t| {
                t.kind == K::Word
                    && matches!(
                        t.up.as_str(),
                        "ALL"
                            | "SCHEMA"
                            | "SEQUENCE"
                            | "FUNCTION"
                            | "PROCEDURE"
                            | "ROUTINE"
                            | "DATABASE"
                            | "TYPE"
                            | "DOMAIN"
                            | "LANGUAGE"
                            | "FOREIGN"
                            | "LARGE"
                            | "TABLESPACE"
                            | "PARAMETER"
                    )
                    && ts
                        .get(i + 1)
                        .is_some_and(|n| matches!(n.kind, K::Word | K::Quoted))
            }) {
                return Err(format!("GRANT … ON {} (not a table)", ts[i].up));
            }
        }
    }
    let (object, j) = dotted(ts, i)?;
    i = j;
    if !word(ts.get(i), "TO") {
        return Err(format!("GRANT with `{}`", text(&ts[i.min(ts.len())..])));
    }
    i += 1;
    let mut grantees = Vec::new();
    loop {
        if ["GROUP", "CURRENT_USER", "SESSION_USER", "CURRENT_ROLE"]
            .iter()
            .any(|w| word(ts.get(i), w))
        {
            return Err(format!("GRANT TO {}", ts[i].up));
        }
        let g = ts
            .get(i)
            .and_then(name_of)
            .ok_or("GRANT without a grantee")?;
        grantees.push(g);
        i += 1;
        if ts.get(i).is_some_and(|t| t.kind == K::Comma) {
            i += 1;
        } else {
            break;
        }
    }
    let mut grant_option = false;
    if word(ts.get(i), "WITH") && word(ts.get(i + 1), "GRANT") && word(ts.get(i + 2), "OPTION") {
        grant_option = true;
        i += 3;
    }
    if i != ts.len() {
        return Err(format!("GRANT with `{}`", text(&ts[i..])));
    }
    privileges.sort();
    privileges.dedup();
    grantees.sort_by_key(|n| n.text.to_lowercase());
    Ok(Grant {
        dialect: d,
        privileges,
        object,
        grantees,
        grant_option,
        off: ts[0].off,
    })
}

/// A key column's facts, from its table.
#[derive(Debug, Clone)]
pub struct ColFacts {
    pub nullable: bool,
    /// `Some(fixed)` for a character string column (blank-padded when fixed).
    pub string: Option<bool>,
}

/// What comparing two statements found. Byte offsets are (side A, side B).
#[derive(Debug)]
pub enum Event {
    Asm((&'static str, &'static str)),
    Diff {
        rule: &'static str,
        witness: String,
        at: (usize, usize),
    },
    Unknown(String),
    Note(String),
    /// Two index filters: the rows each index covers are those
    /// `SELECT 1 FROM t WHERE filter` selects. Different rows decide
    /// results only for a unique index.
    Filter {
        unique: bool,
        a: Vec<Tok>,
        b: Vec<Tok>,
        at: (usize, usize),
    },
    /// Two default values of one column: equal when `SELECT a` and
    /// `SELECT b` are.
    Default {
        a: Vec<Tok>,
        b: Vec<Tok>,
        at: (usize, usize),
    },
}

pub mod asm {
    pub const CLUSTERED: (&str, &str) = (
        "ASM-CLUSTERED",
        "A clustered index becomes a plain index: no query relies on rows coming back in the clustered key's order without ORDER BY",
    );
    pub const INDEX_NAMESPACE: (&str, &str) = (
        "ASM-INDEX-NAME-SCHEMA",
        "No other index, table, view or sequence in the schema has the index's name on the target (T-SQL index names are only unique per table; PostgreSQL and Db2 for i index names are schema objects)",
    );
    pub const DB2_INDEX_SCHEMA: (&str, &str) = (
        "ASM-DB2-INDEX-SCHEMA",
        "Db2 for i creates an unqualified index name in the default schema, not in its table's: statements that name the index (DROP INDEX) run with the same default schema",
    );
    pub const FILTERED_SET_OPTIONS: (&str, &str) = (
        "ASM-TSQL-FILTERED-INDEX-SET-OPTIONS",
        "Sessions that change the table run with ANSI_NULLS, QUOTED_IDENTIFIER, ANSI_PADDING, ANSI_WARNINGS, ARITHABORT and CONCAT_NULL_YIELDS_NULL ON and NUMERIC_ROUNDABORT OFF; otherwise T-SQL rejects the change (Msg 1934) because of the filtered index",
    );
    pub const SEQUENCE_TYPE: (&str, &str) = (
        "ASM-SEQUENCE-TYPE",
        "Expressions that use the sequence's next value do not depend on its data type beyond the values it hands out (T-SQL tinyint becomes smallint)",
    );
    pub const GRANT_PRINCIPAL: (&str, &str) = (
        "ASM-GRANT-PRINCIPAL",
        "The target role a GRANT names stands for the same users as the T-SQL principal of that name (T-SQL compares principal names without letter case), and no T-SQL DENY on the object outranks the grant (PostgreSQL has no DENY)",
    );
    pub const DROP_DEPENDENTS: (&str, &str) = (
        "ASM-DROP-NO-DEPENDENTS",
        "No view, routine or other object depends on the dropped object, and a dropped routine's name is not overloaded: PostgreSQL refuses such a DROP (RESTRICT) where SQL Server drops a table or view under a view that is not schema-bound",
    );
    pub const TRIGGER_DROP: (&str, &str) = (
        "ASM-TRIGGER-DROP",
        "The trigger the DROP TRIGGER names is the one the converted files' CREATE TRIGGER of that name defines: on that table, and on the target with the trigger function its conversion wrote, which no other trigger runs",
    );
    pub const DEFAULT_NAME: (&str, &str) = (
        "ASM-DEFAULT-CONSTRAINT-NAME",
        "The column has no default yet, and nothing refers to the default by its constraint name: SQL Server refuses a second default on a column (Msg 1781) where PostgreSQL's SET DEFAULT replaces it, and PostgreSQL defaults have no name",
    );
    pub const TRUNCATE: (&str, &str) = (
        "ASM-TRUNCATE",
        "TRUNCATE behaves alike on both: no indexed view or other schema-bound object refers to the table (SQL Server refuses the TRUNCATE then), no ON TRUNCATE trigger is on the target table (T-SQL has none to fire), no sequence other than an identity column's belongs to it (RESTART IDENTITY restarts every sequence the table owns), the identity starts where the T-SQL seed does, and no other session reads the table across it (PostgreSQL's TRUNCATE is not MVCC-safe)",
    );
    pub const ROLE_NOLOGIN: (&str, &str) = (
        "ASM-ROLE-NOLOGIN",
        "A T-SQL database role is the PostgreSQL role of the same name created NOLOGIN: the role has no login of its own, and no other PostgreSQL role of that name exists on the target cluster (PostgreSQL roles are cluster-wide)",
    );
    pub const SCHEMA_OWNER: (&str, &str) = (
        "ASM-SCHEMA-OWNER",
        "The schema's owner on the target holds the privileges its owner holds on the source: the role it names, or the user running the script, which stands for T-SQL dbo (the database owner)",
    );
}

fn side_text(s: String, tn: &str, on: &str) -> String {
    s.replace("{T}", tn).replace("{O}", on)
}

/// Compares statement `x` (side A) with `y` (side B), one of them T-SQL.
/// `cols(is_a, column)` gives a key column's facts from its table, when
/// known.
pub fn compare(
    x: &Ddl,
    y: &Ddl,
    na: &str,
    nb: &str,
    cols: &dyn Fn(bool, &str) -> Option<ColFacts>,
) -> Vec<Event> {
    let mut ev = Vec::new();
    let r = match (x, y) {
        (Ddl::Index(a), Ddl::Index(b)) => indexes(a, b, na, nb, cols, &mut ev),
        (Ddl::Sequence(a), Ddl::Sequence(b)) => sequences(a, b, na, nb, &mut ev),
        (Ddl::Schema(a), Ddl::Schema(b)) => schemas(a, b, na, nb, &mut ev),
        (Ddl::Role(a), Ddl::Role(b)) => roles(a, b, na, nb, &mut ev),
        (Ddl::Grant(a), Ddl::Grant(b)) => grants(a, b, na, nb, &mut ev),
        (Ddl::Drop(a), Ddl::Drop(b)) => drops(a, b, na, nb, &mut ev),
        (Ddl::Default(a), Ddl::Default(b)) => defaults(a, b, na, nb, &mut ev),
        (Ddl::Truncate(a), Ddl::Truncate(b)) => truncates(a, b, na, nb, &mut ev),
        (Ddl::Constraint(a), Ddl::Constraint(b)) => constraints(a, b, na, nb, cols, &mut ev),
        _ => Err(format!("{} against {}", x.what(), y.what())),
    };
    if let Err(e) = r {
        ev.push(Event::Unknown(e));
    }
    ev
}

/// Which side is T-SQL; the other must be PostgreSQL or Db2 for i.
fn tsql_side(da: Dialect, db: Dialect) -> R<bool> {
    match (da, db) {
        (Dialect::Tsql, Dialect::Postgres | Dialect::Db2i) => Ok(true),
        (Dialect::Postgres | Dialect::Db2i, Dialect::Tsql) => Ok(false),
        _ => Err("only T-SQL against PostgreSQL or Db2 for i is compared".into()),
    }
}

/// The column names a predicate requires to be NOT NULL: its top-level
/// `AND`ed `c IS NOT NULL` terms.
fn not_null_in(filter: &[Tok], d: Dialect) -> Vec<String> {
    let mut out = Vec::new();
    let mut ts = filter;
    while ts.len() >= 2 && ts[0].kind == K::LParen && close(ts, 0).ok() == Some(ts.len() - 1) {
        ts = &ts[1..ts.len() - 1];
    }
    let mut depth = 0usize;
    let mut start = 0;
    let mut parts = Vec::new();
    for (j, t) in ts.iter().enumerate() {
        match t.kind {
            K::LParen => depth += 1,
            K::RParen => depth = depth.saturating_sub(1),
            K::Word if depth == 0 && t.up == "OR" => return Vec::new(),
            K::Word if depth == 0 && t.up == "AND" => {
                parts.push(&ts[start..j]);
                start = j + 1;
            }
            _ => {}
        }
    }
    parts.push(&ts[start..]);
    for p in parts {
        if let [c, is, not, null] = p {
            if word(Some(is), "IS") && word(Some(not), "NOT") && word(Some(null), "NULL") {
                if let Some(Ok(k)) = name_of(c).map(|n| fold(&n, d)) {
                    out.push(k);
                }
            }
        }
    }
    out
}

/// Whether a predicate names the column `c` anywhere.
fn mentions(filter: Option<&[Tok]>, c: &str, d: Dialect) -> bool {
    filter.is_some_and(|f| {
        f.iter()
            .filter_map(name_of)
            .any(|n| fold(&n, d).is_ok_and(|k| k == c))
    })
}

fn indexes(
    x: &Index,
    y: &Index,
    na: &str,
    nb: &str,
    cols: &dyn Fn(bool, &str) -> Option<ColFacts>,
    ev: &mut Vec<Event>,
) -> R<()> {
    let (da, db) = (x.dialect, y.dialect);
    let tsql_a = tsql_side(da, db)?;
    let (tn, on) = if tsql_a { (na, nb) } else { (nb, na) };
    let (t, o) = if tsql_a { (x, y) } else { (y, x) };
    let side = |s: String| side_text(s, tn, on);
    let at = (x.off, y.off);
    let diff = |rule: &'static str, witness: String| Event::Diff {
        rule,
        witness: side(witness),
        at,
    };
    let (ka, kb) = (object_key(&x.table, da)?, object_key(&y.table, db)?);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    if ka.0.is_none() && kb.0.is_none() {
        ev.push(Event::Asm(super::canon::asm::DEFAULT_SCHEMA));
    }
    if ka != kb {
        ev.push(diff(
            "equiv.index-table",
            format!(
                "{na} indexes {} and {nb} indexes {}",
                text(&x.table_toks),
                text(&y.table_toks)
            ),
        ));
        return Ok(());
    }
    let (ix, iy) = (fold(&x.name, da)?, fold(&y.name, db)?);
    if ix != iy {
        ev.push(diff(
            "equiv.index-name",
            format!(
                "the index is named {} on {na} and {} on {nb}, so a statement that names it (DROP INDEX, ALTER INDEX, an index hint) finds it on one side only",
                x.name.text, y.name.text
            ),
        ));
    }
    ev.push(Event::Asm(asm::INDEX_NAMESPACE));
    // Db2 for i puts an unqualified index in the default schema, which need
    // not be its table's.
    if o.dialect == Dialect::Db2i && !o.qualified && o.table.len() == 2 {
        ev.push(Event::Asm(asm::DB2_INDEX_SCHEMA));
    }
    for (ix, n) in [(x, na), (y, nb)] {
        for s in &ix.storage {
            ev.push(Event::Note(format!(
                "index clause passed over on {n}: {s} (storage or how the index is built)"
            )));
        }
    }
    if t.clustered {
        ev.push(Event::Asm(asm::CLUSTERED));
    }
    if x.unique != y.unique {
        let (u, n) = if x.unique { (na, nb) } else { (nb, na) };
        ev.push(diff(
            "equiv.index-unique",
            format!(
                "two rows with the same ({}): {u} rejects the second by its unique index, {n} has a plain index and accepts it",
                key_names(x, da)?.join(", ")
            ),
        ));
        return Ok(());
    }
    let kx = key_names(x, da)?;
    let ky = key_names(y, db)?;
    let (mut sx, mut sy) = (kx.clone(), ky.clone());
    sx.sort();
    sy.sort();
    if x.unique && sx != sy {
        let only_x: Vec<&String> = sx.iter().filter(|c| !sy.contains(c)).collect();
        let only_y: Vec<&String> = sy.iter().filter(|c| !sx.contains(c)).collect();
        let w = match (only_x.is_empty(), only_y.is_empty()) {
            (true, _) => format!(
                "two rows with the same ({}) and a different {}: {na} rejects the second, {nb} accepts it",
                kx.join(", "),
                only_y[0]
            ),
            (_, true) => format!(
                "two rows with the same ({}) and a different {}: {nb} rejects the second, {na} accepts it",
                ky.join(", "),
                only_x[0]
            ),
            _ => format!(
                "the unique index covers ({}) on {na} and ({}) on {nb}: two rows that agree on one set and not the other are accepted on one side only",
                kx.join(", "),
                ky.join(", ")
            ),
        };
        ev.push(diff("equiv.index-key", w));
        return Ok(());
    }
    // The shape: key order, sort directions, included columns.
    let dir = |i: &Index| i.keys.iter().map(|k| k.desc).collect::<Vec<_>>();
    let incl = |i: &Index, d: Dialect| -> R<Vec<String>> {
        let mut v = i
            .include
            .iter()
            .map(|n| fold(n, d))
            .collect::<R<Vec<_>>>()?;
        v.sort();
        Ok(v)
    };
    let (inx, iny) = (incl(x, da)?, incl(y, db)?);
    let mut shape = Vec::new();
    if kx != ky {
        shape.push(format!(
            "key columns ({}) against ({})",
            kx.join(", "),
            ky.join(", ")
        ));
    } else if dir(x) != dir(y) {
        let show = |i: &Index, k: &[String]| {
            k.iter()
                .zip(&i.keys)
                .map(|(c, kc)| format!("{c} {}", if kc.desc { "DESC" } else { "ASC" }))
                .collect::<Vec<_>>()
                .join(", ")
        };
        shape.push(format!(
            "sort order ({}) against ({})",
            show(x, &kx),
            show(y, &ky)
        ));
    }
    if inx != iny {
        shape.push(format!(
            "included columns ({}) against ({})",
            inx.join(", "),
            iny.join(", ")
        ));
    }
    if !shape.is_empty() {
        ev.push(Event::Unknown(format!(
            "the indexes differ in {}: this changes how fast statements run, not their results, and is not judged",
            shape.join(" and ")
        )));
    }
    // NULLs sort first in a T-SQL index and last in an ascending PostgreSQL
    // or Db2 for i index; this places them in the index, nothing else.
    if o.keys.iter().any(|k| k.nulls_first.is_none()) {
        ev.push(Event::Note(format!(
            "NULL position in index keys: {tn} sorts NULLs first, {on} last in ascending keys (first in descending ones); statements with ORDER BY are compared on their own"
        )));
    }
    match (&x.filter, &y.filter) {
        (None, None) => {}
        (Some(a), Some(b)) => ev.push(Event::Filter {
            unique: x.unique,
            a: a.clone(),
            b: b.clone(),
            at: (x.filter_off, y.filter_off),
        }),
        _ => {
            let (f, n) = if x.filter.is_some() {
                (na, nb)
            } else {
                (nb, na)
            };
            ev.push(Event::Unknown(format!(
                "only {f} filters the index; {n} indexes every row{}",
                if x.unique {
                    ", so the unique index rejects rows outside the filter only there"
                } else {
                    ""
                }
            )));
        }
    }
    if t.filter.is_some() {
        ev.push(Event::Asm(asm::FILTERED_SET_OPTIONS));
    }
    if !x.unique {
        return Ok(());
    }
    // What a unique index rejects, column by column.
    let (kt, ko) = if tsql_a { (&kx, &ky) } else { (&ky, &kx) };
    let _ = ko;
    if o.dialect == Dialect::Db2i {
        ev.push(Event::Unknown(
            "a UNIQUE index on Db2 for i: how it treats NULLs and how it compares strings (case, trailing blanks) under the job's sort sequence is not verified on a real system (fact V29)".into(),
        ));
        return Ok(());
    }
    let skip_t = t
        .filter
        .as_ref()
        .map_or(Vec::new(), |f| not_null_in(f, t.dialect));
    let skip_o = o
        .filter
        .as_ref()
        .map_or(Vec::new(), |f| not_null_in(f, o.dialect));
    let mut null_cols = Vec::new();
    for c in kt {
        let ft = cols(tsql_a, c);
        let fo = cols(!tsql_a, c);
        let (Some(ft), Some(fo)) = (ft, fo) else {
            ev.push(Event::Unknown(format!(
                "the unique index's column {c} is not in a table both sides know (CREATE TABLE in the file or the catalog), so its NULLs and its string comparison are not known"
            )));
            return Ok(());
        };
        if ft.nullable && fo.nullable && !skip_t.contains(c) && !skip_o.contains(c) {
            if mentions(t.filter.as_deref(), c, t.dialect)
                || mentions(o.filter.as_deref(), c, o.dialect)
            {
                // `c > 0` leaves NULLs out like `c IS NOT NULL`, `c > 0 OR c
                // IS NULL` keeps them: which, the model does not decide.
                ev.push(Event::Unknown(format!(
                    "the unique index's filter names its nullable column {c} in a way other than `{c} IS NOT NULL`, so whether rows with NULL in {c} are in the index is not decided"
                )));
                return Ok(());
            }
            null_cols.push(c.clone());
        }
        if ft.string.is_some() && fo.string.is_some() && super::compare::ci_collation() {
            // Conversions: the duplicates T-SQL's collation rejects and
            // PostgreSQL accepts are flagged.
            ev.push(Event::Asm(super::canon::asm::TSQL_CI));
            ev.push(Event::Asm(super::canon::asm::CI_COLLATION));
        } else if ft.string.is_some() {
            ev.push(Event::Asm(super::canon::asm::TSQL_CI));
            ev.push(diff(
                "equiv.case-sensitivity",
                format!(
                    "for values of {c} that differ only in letter case ('A' and 'a'), {{T}} rejects the second row as a duplicate of the unique index and {{O}} accepts it"
                ),
            ));
            if fo.string == Some(false) {
                ev.push(diff(
                    "equiv.trailing-spaces",
                    format!(
                        "for values of {c} that differ only in trailing spaces ('a' and 'a '), {{T}} rejects the second row as a duplicate of the unique index and {{O}} accepts it"
                    ),
                ));
            }
        }
    }
    if !null_cols.is_empty() && !o.nulls_not_distinct {
        ev.push(diff(
            "equiv.unique-nulls",
            format!(
                "two rows with NULL in {} and the same other key values: {{T}} rejects the second as a duplicate of the unique index, {{O}} accepts it (NULLS NOT DISTINCT would reject it)",
                null_cols.join(", ")
            ),
        ));
    }
    Ok(())
}

fn key_names(i: &Index, d: Dialect) -> R<Vec<String>> {
    i.keys.iter().map(|k| fold(&k.name, d)).collect()
}

/// A sequence with every default filled in: type, start, step, bounds,
/// cycling.
#[derive(Debug, PartialEq, Eq)]
struct Values {
    ty: &'static str,
    start: i128,
    inc: i128,
    min: i128,
    max: i128,
    cycle: bool,
}

/// T-SQL (SQL Server 2022, checked in `sys.sequences`): bigint; bounds the
/// type's range; start at the minimum going up, the maximum going down.
/// PostgreSQL 18 (checked in `pg_sequences`): bigint; going up, minimum 1
/// and maximum the type's; going down, minimum the type's and maximum -1;
/// start at the minimum going up, the maximum going down. Db2 for i: no
/// default is relied on (fact V29), every value must be written.
fn values(q: &Sequence) -> R<Values> {
    let d = q.dialect;
    if d == Dialect::Db2i {
        let mut missing = Vec::new();
        for (set, what) in [
            (q.ty.is_some(), "AS"),
            (q.start.is_some(), "START WITH"),
            (q.inc.is_some(), "INCREMENT BY"),
            (q.min.is_some(), "MINVALUE"),
            (q.max.is_some(), "MAXVALUE"),
            (q.cycle.is_some(), "CYCLE or NO CYCLE"),
        ] {
            if !set {
                missing.push(what);
            }
        }
        if !missing.is_empty() {
            return Err(format!(
                "the Db2 for i sequence leaves {} to the defaults, which are not verified on a real system (fact V29)",
                missing.join(", ")
            ));
        }
    }
    let ty = q.ty.clone().unwrap_or_else(|| "BIGINT".into());
    let (ty, lo, hi) = seq_type(&ty, d)?;
    let inc = q.inc.unwrap_or(1);
    let up = inc > 0;
    let min = q.min.unwrap_or(match (d, up) {
        (Dialect::Postgres, true) => 1,
        _ => lo,
    });
    let max = q.max.unwrap_or(match (d, up) {
        (Dialect::Postgres, false) => -1,
        _ => hi,
    });
    let start = q.start.unwrap_or(if up { min } else { max });
    if min < lo || max > hi || min > max || start < min || start > max {
        return Err("a sequence whose bounds or start lie outside its type or each other (its CREATE fails)".into());
    }
    Ok(Values {
        ty,
        start,
        inc,
        min,
        max,
        cycle: q.cycle.unwrap_or(false),
    })
}

fn sequences(x: &Sequence, y: &Sequence, na: &str, nb: &str, ev: &mut Vec<Event>) -> R<()> {
    let (da, db) = (x.dialect, y.dialect);
    let tsql_a = tsql_side(da, db)?;
    let (tn, on) = if tsql_a { (na, nb) } else { (nb, na) };
    let (t, o) = if tsql_a { (x, y) } else { (y, x) };
    let at = (x.off, y.off);
    let (ka, kb) = (object_key(&x.name, da)?, object_key(&y.name, db)?);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    if ka.0.is_none() && kb.0.is_none() {
        ev.push(Event::Asm(super::canon::asm::DEFAULT_SCHEMA));
    }
    if ka != kb {
        ev.push(Event::Diff {
            rule: "equiv.sequence-name",
            witness: format!(
                "{na} creates the sequence {} and {nb} {}, so statements naming one find the other missing",
                super::table::text_name(&x.name),
                super::table::text_name(&y.name)
            ),
            at,
        });
        return Ok(());
    }
    let (vx, vy) = (values(x)?, values(y)?);
    let diff = |ev: &mut Vec<Event>, w: String| {
        ev.push(Event::Diff {
            rule: "equiv.sequence",
            witness: w,
            at,
        })
    };
    if vx.start != vy.start {
        diff(
            ev,
            format!(
                "the first value is {} on {na} and {} on {nb}",
                vx.start, vy.start
            ),
        );
    } else if vx.inc != vy.inc {
        diff(
            ev,
            format!(
                "the second value is {} on {na} and {} on {nb}",
                vx.start + vx.inc,
                vy.start + vy.inc
            ),
        );
    } else {
        // The values handed out depend on the last value reached from a
        // point (not on a bound the step never reaches), on what happens
        // after it, and when both cycle, on the restart point and the last
        // value of the following rounds. The near bound matters only then.
        let up = vx.inc > 0;
        let restart = |v: &Values| if up { v.min } else { v.max };
        let last = |v: &Values, from: i128| {
            if up {
                from + (v.max - from) / v.inc * v.inc
            } else {
                from - (from - v.min) / -v.inc * -v.inc
            }
        };
        let after = |v: &Values, n: &str| {
            if v.cycle {
                format!("{n} restarts at {}", restart(v))
            } else {
                format!("{n} fails (the sequence is exhausted)")
            }
        };
        let (lx, ly) = (last(&vx, vx.start), last(&vy, vy.start));
        let w = if lx != ly {
            let (first, v, n) = if (lx < ly) == up {
                (lx, &vx, na)
            } else {
                (ly, &vy, nb)
            };
            let other = if n == na { nb } else { na };
            Some(format!(
                "after the value {first}, {} and {other} goes on",
                after(v, n)
            ))
        } else if vx.cycle != vy.cycle {
            Some(format!(
                "after the last value {lx}, {} and {}",
                after(&vx, na),
                after(&vy, nb)
            ))
        } else if vx.cycle && restart(&vx) != restart(&vy) {
            Some(format!(
                "after the last value {lx}, {na} restarts at {} and {nb} at {}",
                restart(&vx),
                restart(&vy)
            ))
        } else if vx.cycle && last(&vx, restart(&vx)) != last(&vy, restart(&vy)) {
            Some(format!(
                "after restarting at {}, the last value is {} on {na} and {} on {nb}",
                restart(&vx),
                last(&vx, restart(&vx)),
                last(&vy, restart(&vy))
            ))
        } else {
            None
        };
        if let Some(w) = w {
            diff(ev, w);
        }
    }
    if vx.ty != vy.ty {
        let (vt, vo) = if tsql_a { (&vx, &vy) } else { (&vy, &vx) };
        let (_, lo, hi) = seq_type(&vo.ty.to_uppercase(), o.dialect)?;
        if vt.ty == "tinyint" && vo.ty == "smallint" && lo <= vt.min && vt.max <= hi {
            ev.push(Event::Asm(asm::SEQUENCE_TYPE));
        } else {
            ev.push(Event::Unknown(format!(
                "the sequence counts in {} on {tn} and {} on {on}",
                vt.ty, vo.ty
            )));
        }
    }
    // The cache: T-SQL hands out values in order across sessions whatever
    // its cache; PostgreSQL does with CACHE 1 (the default), and with a
    // larger cache each session takes its own block of values.
    let cache_o = o.cache.flatten().unwrap_or(1);
    match o.dialect {
        Dialect::Postgres if cache_o > 1 => ev.push(Event::Unknown(format!(
            "{on} caches {cache_o} values per session, so values are not handed out in call order across sessions as on {tn}"
        ))),
        Dialect::Db2i if o.cache != Some(None) => ev.push(Event::Unknown(
            "the Db2 for i sequence caches values: whether they are handed out in call order across jobs is not verified (fact V29); NO CACHE is"
                .to_string(),
        )),
        _ => {}
    }
    ev.push(Event::Note(format!(
        "sequence cache ({}): values are handed out in call order on both sides; values a crash or a rollback skips are gaps on both",
        match t.cache {
            Some(None) => format!("{tn} NO CACHE"),
            Some(Some(0)) | None => format!("{tn} server cache"),
            Some(Some(n)) => format!("{tn} CACHE {n}"),
        }
    )));
    for (q, n) in [(x, na), (y, nb)] {
        for s in &q.storage {
            ev.push(Event::Note(format!(
                "sequence clause passed over on {n}: {s}"
            )));
        }
    }
    Ok(())
}

/// A T-SQL `CREATE ROLE` (no options) against a PostgreSQL `CREATE ROLE …
/// NOLOGIN` of the same name: equal under `ASM-ROLE-NOLOGIN`.
fn roles(x: &RoleDef, y: &RoleDef, na: &str, nb: &str, ev: &mut Vec<Event>) -> R<()> {
    let (da, db) = (x.dialect, y.dialect);
    let tsql_a = tsql_side(da, db)?;
    let (t, p) = if tsql_a { (x, y) } else { (y, x) };
    let (pn, tn) = if tsql_a { (nb, na) } else { (na, nb) };
    let at = (x.off, y.off);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    if fold(&x.name, da)? != fold(&y.name, db)? {
        ev.push(Event::Diff {
            rule: "equiv.role-name",
            witness: format!(
                "{na} creates the role {} and {nb} {}, so statements naming one find the other missing",
                x.name.text, y.name.text
            ),
            at,
        });
        return Ok(());
    }
    // ASM-ROLE-NOLOGIN speaks of PostgreSQL roles only: Db2 for i has none.
    if p.dialect != Dialect::Postgres {
        ev.push(Event::Unknown(format!(
            "{pn} is not PostgreSQL, which is the only target with roles this rule converts to"
        )));
        return Ok(());
    }
    if t.nologin || !p.nologin {
        ev.push(Event::Unknown(format!(
            "{tn} creates the role with no options, and {pn} must create it NOLOGIN to compare"
        )));
        return Ok(());
    }
    ev.push(Event::Asm(asm::ROLE_NOLOGIN));
    Ok(())
}

fn schemas(x: &SchemaDef, y: &SchemaDef, na: &str, nb: &str, ev: &mut Vec<Event>) -> R<()> {
    let (da, db) = (x.dialect, y.dialect);
    let tsql_a = tsql_side(da, db)?;
    let (t, o) = if tsql_a { (x, y) } else { (y, x) };
    let (on, tn) = if tsql_a { (nb, na) } else { (na, nb) };
    let at = (x.off, y.off);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    if fold(&x.name, da)? != fold(&y.name, db)? {
        ev.push(Event::Diff {
            rule: "equiv.schema-name",
            witness: format!(
                "{na} creates the schema {} and {nb} {}, so statements naming one find the other missing",
                x.name.text, y.name.text
            ),
            at,
        });
        return Ok(());
    }
    let owner_t = t.owner.as_ref().map(|n| fold(n, t.dialect)).transpose()?;
    let owner_o = o.owner.as_ref().map(|n| fold(n, o.dialect)).transpose()?;
    match (owner_t.as_deref(), owner_o.as_deref()) {
        (a, b) if a == b => ev.push(Event::Asm(asm::SCHEMA_OWNER)),
        (Some("dbo"), None) => ev.push(Event::Asm(asm::SCHEMA_OWNER)),
        (a, b) => ev.push(Event::Unknown(format!(
            "the schema is owned by {} on {tn} and by {} on {on}; privileges are not compared",
            a.unwrap_or("the user running the script"),
            b.unwrap_or("the user running the script")
        ))),
    }
    if o.dialect == Dialect::Db2i {
        ev.push(Event::Note(format!(
            "CREATE SCHEMA on {on} also creates a library with a journal and SQL catalog views"
        )));
    }
    Ok(())
}

/// Two GRANTs give the same privileges on the same object to the same
/// principals, with or without the right to grant them on.
fn grants(x: &Grant, y: &Grant, na: &str, nb: &str, ev: &mut Vec<Event>) -> R<()> {
    let (da, db) = (x.dialect, y.dialect);
    if !matches!(
        (da, db),
        (Dialect::Tsql, Dialect::Postgres) | (Dialect::Postgres, Dialect::Tsql)
    ) {
        return Err("GRANT is compared only between T-SQL and PostgreSQL".into());
    }
    let at = (x.off, y.off);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    let names =
        |g: &Grant| -> R<Vec<String>> { g.grantees.iter().map(|n| fold(n, g.dialect)).collect() };
    let mut diffs = Vec::new();
    if object_key(&x.object, da)? != object_key(&y.object, db)? {
        diffs.push(format!(
            "{na} grants on {} and {nb} on {}",
            text_name(&x.object),
            text_name(&y.object)
        ));
    }
    if x.privileges != y.privileges {
        diffs.push(format!(
            "{na} grants {} and {nb} {}",
            x.privileges.join(", "),
            y.privileges.join(", ")
        ));
    }
    if names(x)? != names(y)? {
        diffs.push(format!(
            "{na} grants to {} and {nb} to {}",
            x.grantees
                .iter()
                .map(|n| n.text.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            y.grantees
                .iter()
                .map(|n| n.text.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if x.grant_option != y.grant_option {
        diffs.push(format!(
            "{} grants WITH GRANT OPTION and {} does not",
            if x.grant_option { na } else { nb },
            if x.grant_option { nb } else { na }
        ));
    }
    if diffs.is_empty() {
        ev.push(Event::Asm(asm::GRANT_PRINCIPAL));
    } else {
        ev.push(Event::Diff {
            rule: "equiv.grant",
            witness: format!(
                "{}, so another set of users may run other statements on the object",
                diffs.join("; ")
            ),
            at,
        });
    }
    Ok(())
}

/// Only T-SQL against PostgreSQL: Db2 for i DROP and ALTER TABLE have no
/// verified facts yet.
fn tsql_pg(da: Dialect, db: Dialect) -> R<()> {
    match (da, db) {
        (Dialect::Tsql, Dialect::Postgres) | (Dialect::Postgres, Dialect::Tsql) => Ok(()),
        _ => Err("only T-SQL against PostgreSQL is compared".into()),
    }
}

/// Two DROPs: the same kind of object, the same name, both or neither
/// with IF EXISTS. Each fails when the object is missing (without IF
/// EXISTS) and when a foreign key references the table; PostgreSQL also
/// refuses an object others depend on (views, defaults, triggers), which
/// SQL Server drops.
fn drops(x: &DropDef, y: &DropDef, na: &str, nb: &str, ev: &mut Vec<Event>) -> R<()> {
    tsql_pg(x.dialect, y.dialect)?;
    let at = (x.off, y.off);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    let (kx, ky) = if x.kind == "SCHEMA" {
        (
            (None, fold(&x.name[0], x.dialect)?),
            (None, fold(&y.name[0], y.dialect)?),
        )
    } else {
        (x.key()?, y.key()?)
    };
    if x.kind != y.kind || kx != ky {
        ev.push(Event::Diff {
            rule: "equiv.drop-object",
            witness: format!(
                "{na} drops the {} {} and {nb} the {} {}",
                x.kind.to_lowercase(),
                super::table::text_name(&x.name),
                y.kind.to_lowercase(),
                super::table::text_name(&y.name)
            ),
            at,
        });
        return Ok(());
    }
    if kx.0.is_none() && x.kind != "SCHEMA" {
        ev.push(Event::Asm(super::canon::asm::DEFAULT_SCHEMA));
    }
    if x.if_exists != y.if_exists {
        let (with, without) = if x.if_exists { (na, nb) } else { (nb, na) };
        ev.push(Event::Diff {
            rule: "equiv.drop-if-exists",
            witness: format!(
                "when the {} does not exist, {without} fails and {with} (IF EXISTS) goes on",
                x.kind.to_lowercase()
            ),
            at,
        });
        return Ok(());
    }
    // A schema is dropped only when empty, on both. Nothing depends on a
    // trigger; which table and function it has is checked by the caller.
    match x.kind {
        "SCHEMA" => {}
        "TRIGGER" => ev.push(Event::Asm(asm::TRIGGER_DROP)),
        _ => ev.push(Event::Asm(asm::DROP_DEPENDENTS)),
    }
    Ok(())
}

/// Two column defaults set after the table: the same table and column; the
/// values are compared by the caller (`Event::Default`).
fn defaults(x: &SetDefault, y: &SetDefault, na: &str, nb: &str, ev: &mut Vec<Event>) -> R<()> {
    tsql_pg(x.dialect, y.dialect)?;
    let at = (x.off, y.off);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    let (tx, ty) = (
        object_key(&x.table, x.dialect)?,
        object_key(&y.table, y.dialect)?,
    );
    if tx != ty || fold(&x.column, x.dialect)? != fold(&y.column, y.dialect)? {
        ev.push(Event::Diff {
            rule: "equiv.column-default",
            witness: format!(
                "{na} sets the default of {}.{} and {nb} of {}.{}",
                super::table::text_name(&x.table),
                x.column.text,
                super::table::text_name(&y.table),
                y.column.text
            ),
            at,
        });
        return Ok(());
    }
    if tx.0.is_none() {
        ev.push(Event::Asm(super::canon::asm::DEFAULT_SCHEMA));
    }
    // T-SQL adds a default (named or not), PostgreSQL sets one.
    ev.push(Event::Asm(asm::DEFAULT_NAME));
    ev.push(Event::Default {
        a: x.value.clone(),
        b: y.value.clone(),
        at,
    });
    Ok(())
}

/// Two TRUNCATEs: the same table, and the identity restarted on both
/// (T-SQL always resets it to its seed).
fn truncates(x: &Truncate, y: &Truncate, na: &str, nb: &str, ev: &mut Vec<Event>) -> R<()> {
    tsql_pg(x.dialect, y.dialect)?;
    let at = (x.off, y.off);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    let (tx, ty) = (
        object_key(&x.table, x.dialect)?,
        object_key(&y.table, y.dialect)?,
    );
    if tx != ty {
        ev.push(Event::Diff {
            rule: "equiv.truncate-table",
            witness: format!(
                "{na} empties {} and {nb} {}",
                super::table::text_name(&x.table),
                super::table::text_name(&y.table)
            ),
            at,
        });
        return Ok(());
    }
    if !(x.restart && y.restart) {
        return Err(
            "PostgreSQL TRUNCATE without RESTART IDENTITY keeps the identity counter, where T-SQL resets it to its seed".into(),
        );
    }
    if tx.0.is_none() {
        ev.push(Event::Asm(super::canon::asm::DEFAULT_SCHEMA));
    }
    ev.push(Event::Asm(asm::TRUNCATE));
    Ok(())
}

/// Two added keys or foreign keys. Both check the rows already in the
/// table and fail the same way when one breaks the constraint, so they
/// agree when the constraint is the same: same table, name, kind and
/// columns, the same referenced table, columns and actions, and the same
/// rows rejected (NULLs in a unique key, letter case and trailing spaces in
/// string columns). A primary key on a column that allows NULL is not
/// compared: SQL Server refuses it (Msg 8111), PostgreSQL makes the column
/// NOT NULL.
fn constraints(
    x: &AddConstraint,
    y: &AddConstraint,
    na: &str,
    nb: &str,
    cols: &dyn Fn(bool, &str) -> Option<ColFacts>,
    ev: &mut Vec<Event>,
) -> R<()> {
    let (da, db) = (x.dialect, y.dialect);
    tsql_pg(da, db)?;
    let tsql_a = da == Dialect::Tsql;
    let (tn, on) = if tsql_a { (na, nb) } else { (nb, na) };
    let t = if tsql_a { x } else { y };
    let side = |s: String| side_text(s, tn, on);
    let at = (x.off, y.off);
    let diff = |rule: &'static str, witness: String| Event::Diff {
        rule,
        witness: side(witness),
        at,
    };
    let (ka, kb) = (object_key(&x.table, da)?, object_key(&y.table, db)?);
    ev.push(Event::Asm(super::canon::asm::IDENT_FOLD));
    if ka.0.is_none() && kb.0.is_none() {
        ev.push(Event::Asm(super::canon::asm::DEFAULT_SCHEMA));
    }
    if ka != kb {
        ev.push(diff(
            "equiv.constraint-table",
            format!(
                "{na} adds the constraint to {} and {nb} to {}",
                text(&x.table_toks),
                text(&y.table_toks)
            ),
        ));
        return Ok(());
    }
    if fold(&x.name, da)? != fold(&y.name, db)? {
        ev.push(diff(
            "equiv.constraint-name",
            format!(
                "the constraint is named {} on {na} and {} on {nb}, so a statement that names it finds it on one side only",
                x.name.text, y.name.text
            ),
        ));
    }
    for (c, n) in [(x, na), (y, nb)] {
        for s in &c.storage {
            ev.push(Event::Note(format!(
                "constraint clause passed over on {n}: {s} (storage or how its index is built)"
            )));
        }
    }
    if t.clustered {
        ev.push(Event::Asm(asm::CLUSTERED));
    }
    let names =
        |ns: &[Name], d: Dialect| -> R<Vec<String>> { ns.iter().map(|n| fold(n, d)).collect() };
    // The columns whose values the constraint compares.
    let compared: Vec<String> = match (&x.added, &y.added) {
        (Added::Key(kx), Added::Key(ky)) => {
            let what = |k: &super::table::Key| {
                if k.primary {
                    "primary key"
                } else {
                    "unique constraint"
                }
            };
            if kx.primary != ky.primary {
                ev.push(diff(
                    "equiv.constraint-kind",
                    format!("{na} adds a {} and {nb} a {}", what(kx), what(ky)),
                ));
                return Ok(());
            }
            let (mut sx, mut sy) = (names(&kx.cols, da)?, names(&ky.cols, db)?);
            sx.sort();
            sy.sort();
            if sx != sy {
                ev.push(diff(
                    "equiv.table-key",
                    format!(
                        "the {} covers ({}) on {na} and ({}) on {nb}: rows that agree on one set and not the other are rejected on one side only",
                        what(kx),
                        sx.join(", "),
                        sy.join(", ")
                    ),
                ));
                return Ok(());
            }
            let (kt, ko) = if tsql_a { (kx, ky) } else { (ky, kx) };
            let mut null_cols = Vec::new();
            for c in &sx {
                let (Some(ft), Some(fo)) = (cols(tsql_a, c), cols(!tsql_a, c)) else {
                    return Err(format!(
                        "the {}'s column {c} is not in a table both sides know (CREATE TABLE in the file or the catalog)",
                        what(kx)
                    ));
                };
                if kt.primary && (ft.nullable || fo.nullable) {
                    return Err(format!(
                        "the primary key's column {c} allows NULL: SQL Server refuses the constraint (Msg 8111), PostgreSQL makes the column NOT NULL"
                    ));
                }
                if !kt.primary && !ko.nulls_not_distinct && ft.nullable && fo.nullable {
                    null_cols.push(c.clone());
                }
            }
            if !null_cols.is_empty() {
                ev.push(diff(
                    "equiv.unique-nulls",
                    format!(
                        "two rows with NULL in {}: {{T}} rejects the second as a duplicate of the unique constraint, {{O}} accepts it (UNIQUE NULLS NOT DISTINCT would reject it)",
                        null_cols.join(", ")
                    ),
                ));
            }
            sx
        }
        (Added::Fk(fx), Added::Fk(fy)) => {
            let (cx, cy) = (names(&fx.cols, da)?, names(&fy.cols, db)?);
            if cx != cy {
                ev.push(diff(
                    "equiv.foreign-key",
                    format!(
                        "the foreign key is on ({}) on {na} and on ({}) on {nb}",
                        cx.join(", "),
                        cy.join(", ")
                    ),
                ));
                return Ok(());
            }
            if object_key(&fx.table, da)? != object_key(&fy.table, db)? {
                ev.push(diff(
                    "equiv.foreign-key",
                    format!(
                        "the foreign key on ({}) references {} on {na} and {} on {nb}",
                        cx.join(", "),
                        text_name(&fx.table),
                        text_name(&fy.table)
                    ),
                ));
                return Ok(());
            }
            match (&fx.ref_cols, &fy.ref_cols) {
                (Some(a), Some(b)) if names(a, da)? != names(b, db)? => {
                    ev.push(diff(
                        "equiv.foreign-key",
                        format!(
                            "the foreign key on ({}) references ({}) on {na} and ({}) on {nb}",
                            cx.join(", "),
                            names(a, da)?.join(", "),
                            names(b, db)?.join(", ")
                        ),
                    ));
                    return Ok(());
                }
                (Some(_), None) | (None, Some(_)) => {
                    return Err(format!(
                        "the foreign key on ({}) names the referenced columns on one side only",
                        cx.join(", ")
                    ))
                }
                _ => {}
            }
            for (what, a, b) in [
                ("deleting", &fx.on_delete, &fy.on_delete),
                ("updating", &fx.on_update, &fy.on_update),
            ] {
                if a != b {
                    ev.push(diff(
                        "equiv.foreign-key-action",
                        format!(
                            "{what} a referenced row of {}: {na} does {a}, {nb} does {b}",
                            text_name(&fx.table)
                        ),
                    ));
                }
            }
            for c in &cx {
                if cols(tsql_a, c).is_none() || cols(!tsql_a, c).is_none() {
                    return Err(format!(
                        "the foreign key's column {c} is not in a table both sides know (CREATE TABLE in the file or the catalog)"
                    ));
                }
            }
            cx
        }
        _ => {
            ev.push(diff(
                "equiv.constraint-kind",
                format!("{na} and {nb} add different kinds of constraint"),
            ));
            return Ok(());
        }
    };
    // String columns: T-SQL's default collation ignores case and trailing
    // spaces when it compares the key (or looks up the referenced row).
    for c in &compared {
        let (Some(ft), Some(fo)) = (cols(tsql_a, c), cols(!tsql_a, c)) else {
            continue;
        };
        if ft.string.is_some() && fo.string.is_some() && super::compare::ci_collation() {
            ev.push(Event::Asm(super::canon::asm::TSQL_CI));
            ev.push(Event::Asm(super::canon::asm::CI_COLLATION));
        } else if ft.string.is_some() {
            ev.push(Event::Asm(super::canon::asm::TSQL_CI));
            ev.push(diff(
                "equiv.case-sensitivity",
                format!(
                    "for values of {c} that differ only in letter case ('A' and 'a'), {{T}} treats them as the same value under the constraint and {{O}} does not"
                ),
            ));
            if fo.string == Some(false) {
                ev.push(diff(
                    "equiv.trailing-spaces",
                    format!(
                        "for values of {c} that differ only in trailing spaces ('a' and 'a '), {{T}} treats them as the same value under the constraint and {{O}} does not"
                    ),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqldiff_syntax::{parse as cst_parse, SyntaxKind};

    fn stmt(sql: &str, d: Dialect) -> Ddl {
        let root = cst_parse(sql, d).syntax();
        let n = root
            .descendants()
            .find(|n| n.kind() == SyntaxKind::STATEMENT)
            .unwrap();
        parse(&super::super::ast::tokens(&n), d).unwrap()
    }

    fn err(sql: &str, d: Dialect) -> String {
        let root = cst_parse(sql, d).syntax();
        let n = root
            .descendants()
            .find(|n| n.kind() == SyntaxKind::STATEMENT)
            .unwrap();
        parse(&super::super::ast::tokens(&n), d).unwrap_err()
    }

    #[test]
    fn reads_tsql_index() {
        let Ddl::Index(i) = stmt(
            "CREATE UNIQUE NONCLUSTERED INDEX IX_A ON dbo.T (A ASC, B DESC) INCLUDE (C) WHERE A IS NOT NULL WITH (FILLFACTOR = 90, ONLINE = ON) ON [PRIMARY];",
            Dialect::Tsql,
        ) else {
            panic!()
        };
        assert!(i.unique && !i.clustered);
        assert_eq!(i.keys.len(), 2);
        assert!(i.keys[1].desc);
        assert_eq!(i.include.len(), 1);
        assert_eq!(text(i.filter.as_ref().unwrap()), "A IS NOT NULL");
        assert_eq!(i.storage.len(), 3);
        assert_eq!(
            not_null_in(i.filter.as_ref().unwrap(), Dialect::Tsql),
            ["a"]
        );
    }

    #[test]
    fn refuses_what_changes_behaviour() {
        for (sql, d) in [
            (
                "CREATE UNIQUE INDEX i ON t (a) WITH (IGNORE_DUP_KEY = ON);",
                Dialect::Tsql,
            ),
            (
                "CREATE INDEX i ON t (a) WITH (DROP_EXISTING = ON);",
                Dialect::Tsql,
            ),
            ("CREATE CLUSTERED COLUMNSTORE INDEX i ON t;", Dialect::Tsql),
            ("CREATE INDEX CONCURRENTLY i ON t (a);", Dialect::Postgres),
            ("CREATE INDEX i ON t USING gin (a);", Dialect::Postgres),
            ("CREATE INDEX i ON t ((lower(a)));", Dialect::Postgres),
            ("CREATE INDEX i ON t (a COLLATE \"C\");", Dialect::Postgres),
            ("CREATE INDEX ON t (a);", Dialect::Postgres),
            ("CREATE INDEX i ON t (a) FILESTREAM_ON fs;", Dialect::Tsql),
            ("CREATE SEQUENCE s AS decimal(5, 0);", Dialect::Tsql),
            ("CREATE SCHEMA s CREATE TABLE t (a int);", Dialect::Postgres),
            ("CREATE SCHEMA DATALOADSIMULATION;", Dialect::Db2i),
        ] {
            let e = err(sql, d);
            assert!(!e.is_empty(), "{sql}");
        }
    }

    #[test]
    fn sequence_defaults() {
        let v = |sql: &str, d| match stmt(sql, d) {
            Ddl::Sequence(q) => values(&q).unwrap(),
            _ => panic!(),
        };
        let t = v("CREATE SEQUENCE s AS int;", Dialect::Tsql);
        assert_eq!(
            (t.start, t.min, t.max),
            (-2147483648, -2147483648, 2147483647)
        );
        let t = v("CREATE SEQUENCE s AS int INCREMENT BY -1;", Dialect::Tsql);
        assert_eq!(t.start, 2147483647);
        let p = v("CREATE SEQUENCE s AS integer;", Dialect::Postgres);
        assert_eq!((p.start, p.min, p.max), (1, 1, 2147483647));
        let p = v(
            "CREATE SEQUENCE s AS integer INCREMENT BY -1;",
            Dialect::Postgres,
        );
        assert_eq!((p.start, p.min, p.max), (-1, -2147483648, -1));
        let p = v("CREATE SEQUENCE s;", Dialect::Postgres);
        assert_eq!(p.ty, "bigint");
    }
}
