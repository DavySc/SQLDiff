//! Statement-level semantic equivalence (design section 3, layer 5 item 3).
//!
//! Each side's routine is lowered to an ordered list of canonical statement
//! terms (`canon`), paired in order and compared (`compare`). A pair is
//! equal, equal under the assumptions its rewrites needed, different with a
//! witness, or unknown with the reason. Control flow other than the
//! recognised transaction protocols is reported as not covered, so the
//! verdict never claims more than was compared.

pub mod ast;
mod call;
pub mod canon;
pub mod compare;
pub mod coupling;
pub mod cursor;
pub mod ddl;
pub mod dynamic;
pub mod edit;
pub mod eval;
pub mod geography;
mod geography_area;
pub mod goto;
pub mod identity;
mod int_width;
mod known_bytes;
pub mod like;
pub mod literal;
pub mod lower;
pub mod objcheck;
pub mod options;
pub mod path;
pub mod schema;
pub mod script;
pub mod second;
pub mod table;
pub mod term;
mod trigger;
pub mod xwit;

use std::collections::BTreeMap;

use sqldiff_syntax::{ast as cst, Dialect, SyntaxNode};

use crate::artifact::Analyzed;
use crate::model::{
    fingerprint, Assumption, ChangeClass, Finding, FingerprintInput, Location, Side, Verdict,
};
use canon::{asm, Canon, Item};
use lower::{Unit, UnitKind};
use schema::Schema;
use sqldiff_model::work::Allowance;
use term::{a, n, Term};

/// Result of comparing two artifacts statement by statement.
#[derive(Debug, Default)]
pub struct Outcome {
    pub findings: Vec<Finding>,
    pub assumptions: Vec<Assumption>,
    pub normalizations: Vec<String>,
    pub unknown_reasons: Vec<String>,
    /// Statement pairs proven equal that are not token-identical.
    pub structural: usize,
    /// Statement pairs proven equal.
    pub equal: usize,
    /// Why B only refines A (`compare::Cmp::refinements`).
    pub refinements: Vec<String>,
    /// The statement pairs decided here (`coverage::unreceipted`).
    pub receipts: Vec<crate::coverage::Receipt>,
    /// Transaction statements between data statements, which statement-level
    /// equivalence does not compare: (side A?, where the statement starts,
    /// the unknown reason). The engine keeps the reason unless the
    /// behaviour model compared the routine that holds the statement.
    pub txn_unknown: Vec<(bool, usize, String)>,
    /// Which conditions of the routine pairs are the same fact about the
    /// input (`identity.rs`). A report: nothing reads it on the diff path.
    pub identity: Vec<identity::UnitReport>,
    /// Relational variable coupling (`coupling.rs`), computed only for the
    /// `coupling` report. A report: nothing reads it on the diff path.
    pub coupling: Vec<coupling::UnitCoupling>,
    /// Input, not result: the step budget of `coupling`, or `None` to not
    /// compute it ([`compare_report`]).
    /// Off, the analysis does not run and counts no work.
    coupling_cap: Option<u64>,
    /// The byte ranges of the statements each side's lowering passed over
    /// with a note instead of comparing (`Unit::noted`), A then B.
    pub noted: [Vec<(usize, usize)>; 2],
    /// Whether a table or DDL comparison passed over a detail (clustering,
    /// fill factor, ...) with a note.
    pub passed_over: bool,
}

impl Outcome {
    fn assume(&mut self, x: Assumption) {
        if !self.assumptions.iter().any(|y| y.id == x.id) {
            self.assumptions.push(x);
        }
    }

    fn normalize(&mut self, s: String) {
        if !self.normalizations.contains(&s) {
            self.normalizations.push(s);
        }
    }

    fn refine(&mut self, s: String) {
        if !self.refinements.contains(&s) {
            self.refinements.push(s);
        }
    }
}

fn side_name(a: &Analyzed) -> String {
    format!("side {:?} ({})", a.side, a.dialect().display_name())
}

/// Lowers every data statement of a unit, to compare with statements in
/// dialect `other`. A statement that does not canonicalise is compared as its
/// tokens (a `raw` term), which it re-tokenises for the purpose
/// ([`lower::LStmt::toks`]): the unit holds no token lists.
fn items(unit: &Unit, schema: &Schema, peer: &Schema, by_name: bool, other: Dialect) -> Vec<Item> {
    #[cfg(test)]
    lower_tests::check_unit(unit);
    let mut c = Canon::new(unit, schema);
    c.by_name = by_name;
    c.fold_quoted = other == Dialect::Tsql;
    c.other = Some(other);
    c.peer = Some(peer);
    // At most one item per statement and per marker.
    let mut out = Vec::with_capacity(unit.stmts.len() + unit.ctl.len());
    let mut stmts = unit.stmts.iter().enumerate().peekable();
    let mut ctl = unit.ctl.iter().peekable();
    loop {
        // The IF and loop markers before the next statement.
        let next = stmts.peek().map_or(usize::MAX, |(i, _)| *i);
        while let Some(m) = ctl.next_if(|m| m.after <= next) {
            c.reset();
            out.push(ctl_item(&mut c, unit, m));
        }
        let Some((at, s)) = stmts.next() else { break };
        c.reset();
        c.known_bytes = known_wkb_args(unit, s);
        let mut nodes = vec![s.node.clone()];
        let res = match (&s.msg, &s.ast) {
            // A statement of a cursor loop.
            _ if s.cursor.is_some() => c.cursor_op(s.cursor.as_ref().unwrap()),
            // A message a format builds: compared as its text.
            (Some(m), _) => c.message(m),
            (None, Err(e)) => Err(e.clone()),
            // T-SQL inline table function: `RETURN` and its SELECT are two CST statements.
            (None, Ok(ast::Stmt::Return(None))) if unit.kind == UnitKind::TableFn => {
                match stmts.peek() {
                    Some((_, next)) => match &next.ast {
                        Ok(ast::Stmt::Select(q)) => {
                            nodes.push(next.node.clone());
                            stmts.next();
                            c.stmt(&ast::Stmt::Return(Some(ast::Expr::Subquery(q.clone()))))
                        }
                        _ => c.stmt(&ast::Stmt::Return(None)),
                    },
                    None => c.stmt(&ast::Stmt::Return(None)),
                }
            }
            // Rows the caller receives: a T-SQL procedure's result set, a
            // PL/pgSQL RETURN QUERY.
            (None, Ok(st)) if unit.results.iter().any(|r| r.at == at) => {
                c.result_stmt(st, s.output.as_ref())
            }
            (None, Ok(st)) => match &s.output {
                Some(o) => c.output_stmt(st, o),
                None => c.stmt(st),
            },
        };
        let (term, err) = match res {
            Ok(t) => (t, None),
            Err(e) => (
                n(
                    "raw",
                    std::iter::once(a(unit.dialect.id()))
                        .chain(s.toks().iter().map(|t| {
                            // Only keywords and unquoted names fold; literals and
                            // quoted identifiers keep their case.
                            a(if t.kind == ast::K::Word {
                                t.up.clone()
                            } else {
                                t.text.clone()
                            })
                        }))
                        .collect(),
                ),
                Some(e),
            ),
        };
        let columns = c.column_pairs(&term);
        let breaks = c.take_breaks();
        let columns = join_reasons(columns, breaks.clone());
        out.push(Item {
            columns,
            breaks,
            term,
            nodes,
            asm: std::mem::take(&mut c.asm),
            disc: std::mem::take(&mut c.discharged),
            err,
            names: std::mem::take(&mut c.names),
        });
    }
    c.reset();
    c.lift(out)
}

fn join_reasons(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (a, b) => a.or(b),
    }
}

/// The binary variables a statement passes to a geography-from-WKB call, with
/// the bytes the code before the statement fixes them to
/// ([`known_bytes::before`]); the others are left out. It takes the
/// statement's tokens on demand ([`lower::LStmt::toks`]), once, and a
/// statement that does not mention the call ends after one scan of them.
fn known_wkb_args(unit: &Unit, s: &lower::LStmt) -> Vec<(String, String)> {
    let toks = s.toks();
    let mentions_wkb = toks
        .iter()
        .any(|t| matches!(t.up.as_str(), "STGEOMFROMWKB" | "ST_GEOMFROMWKB"));
    if !mentions_wkb {
        return Vec::new();
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for t in toks.iter() {
        let name = match (unit.dialect, t.kind) {
            (Dialect::Tsql, ast::K::Var) if !t.text.starts_with("@@") => t.text[1..].to_lowercase(),
            (Dialect::Postgres, ast::K::Word)
                if unit
                    .locals
                    .iter()
                    .any(|l| l.name.eq_ignore_ascii_case(&t.text)) =>
            {
                t.text.to_lowercase()
            }
            _ => continue,
        };
        if out.iter().any(|(n, _)| *n == name) {
            continue;
        }
        if let Ok(hex) = known_bytes::before(&s.node, &name, unit.dialect) {
            out.push((name, hex));
        }
    }
    out
}

/// The item of an IF or loop marker (`lower::CtlKind`): `ctl-if(cond)`,
/// `ctl-while(cond)`, `ctl-try`, `ctl-catch`, `ctl-else`, `ctl-end`,
/// `ctl-break`, `ctl-continue`, `ctl-rethrow`, `ctl-block`, `ctl-exit(n)`,
/// `ctl-call(callee)`.
fn ctl_item(c: &mut Canon, unit: &Unit, m: &lower::Ctl) -> Item {
    use lower::CtlKind as C;
    let (head, res): (&str, Result<Vec<Term>, String>) = match &m.kind {
        C::If(e) => (
            "ctl-if",
            e.clone().and_then(|e| c.condition(&e)).map(|t| vec![t]),
        ),
        C::While(e) => (
            "ctl-while",
            e.clone().and_then(|e| c.condition(&e)).map(|t| vec![t]),
        ),
        // Both dialects' tests of whether the statement just before touched
        // or returned a row (`lower::rows_test`).
        C::RowsIf(found, stmt) => {
            c.assume(canon::asm::ROWCOUNT_FOUND);
            (
                "ctl-if",
                Ok(vec![n(
                    "rows-found",
                    vec![a(*stmt), a(if *found { "true" } else { "false" })],
                )]),
            )
        }
        // Both dialects' tests of the FETCH just before (`cursor.rs`).
        C::FetchWhile(key) => (
            "ctl-while",
            Ok(vec![n("cursor-found", vec![a(key.clone())])]),
        ),
        C::Try => ("ctl-try", Ok(vec![])),
        C::Catch => ("ctl-catch", Ok(vec![])),
        C::Rethrow => ("ctl-rethrow", Ok(vec![])),
        C::Else => ("ctl-else", Ok(vec![])),
        C::End => ("ctl-end", Ok(vec![])),
        C::Break => ("ctl-break", Ok(vec![])),
        C::Continue => ("ctl-continue", Ok(vec![])),
        C::Block => ("ctl-block", Ok(vec![])),
        C::Exit(k) => ("ctl-exit", Ok(vec![a(k.to_string())])),
        C::Call => (
            "ctl-call",
            call::parse(&ast::tokens(&m.node), unit.dialect)
                .and_then(|s| call::pair_key(&s, unit.dialect))
                .map(|k| vec![a(k)]),
        ),
    };
    // A marker that could not be read keeps its head, so the branches
    // around it still line up; its own comparison is left unknown.
    let (term, err) = match res {
        Ok(kids) => (n(head, kids), None),
        Err(e) => (
            n(
                head,
                vec![n(
                    "raw",
                    vec![a(unit.dialect.id()), a(m.node.text().to_string())],
                )],
            ),
            Some(e),
        ),
    };
    let columns = c.column_pairs(&term);
    let breaks = c.take_breaks();
    let columns = join_reasons(columns, breaks.clone());
    Item {
        columns,
        breaks,
        term,
        // The anchor last: `start` places a marker by it.
        nodes: vec![m.node.clone(), m.anchor.clone()],
        asm: std::mem::take(&mut c.asm),
        disc: std::mem::take(&mut c.discharged),
        err,
        names: std::mem::take(&mut c.names),
    }
}

/// Whether an item is an IF or loop marker.
fn is_ctl(it: &Item) -> bool {
    it.term.head().starts_with("ctl-")
}

fn location(side: &Analyzed, nodes: &[SyntaxNode]) -> Location {
    let start = nodes.iter().map(|n| cst::sig_range(n).0).min().unwrap_or(0);
    let end = nodes
        .iter()
        .map(|n| cst::sig_range(n).1)
        .max()
        .unwrap_or(start);
    side.location(start, end)
}

fn line(side: &Analyzed, nodes: &[SyntaxNode]) -> usize {
    nodes.first().map(|n| side.line_of(n)).unwrap_or(0)
}

pub use trigger::functions as trigger_functions;

/// A piece of side B that a conversion wrote from a piece of side A: their
/// byte spans. A conversion records one per unit; units nest (a routine's
/// header unit spans its statements' units), and one input statement can
/// give several units (a declaration moved to the top of its block and the
/// assignment left in its place).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    pub a: (usize, usize),
    pub b: (usize, usize),
}

/// Cross-dialect comparison of two artifacts. Scripts are compared segment
/// by segment (`script.rs`): a T-SQL batch against the block it became.
/// With `anchors` (a conversion's trace), statements are paired only where
/// the anchors link them (`pair_items`).
pub fn compare(
    a: &Analyzed,
    b: &Analyzed,
    sa: &Schema,
    sb: &Schema,
    anchors: &[Anchor],
) -> Outcome {
    compare_within(a, b, sa, sb, anchors, &Allowance::new(None))
}

/// [`compare`] under a statement-level allowance: past it the statements not
/// yet compared are each named as not compared (an explicit Unknown reason),
/// never left silent, because in a cross-dialect comparison silence means
/// equal. What each unit's comparison spent (the meter's delta) is taken
/// from the allowance after it ran, and each statement pair costs one unit
/// besides. The overshoot is one unit's setup plus the pre-pass over its
/// pairs (`pair_items` compares every pair once to count the unequal ones
/// before the first check), then at most one pair. Outside a meter scope the
/// meter reads zero, so only the one unit per pair counts; that is
/// deterministic too. An allowance that is off is `compare`.
pub fn compare_within(
    a: &Analyzed,
    b: &Analyzed,
    sa: &Schema,
    sb: &Schema,
    anchors: &[Anchor],
    allowance: &Allowance,
) -> Outcome {
    compare_flagged(a, b, sa, sb, anchors, allowance, None)
}

/// [`compare`] that also computes `Outcome::coupling` (report only).
pub fn compare_report(
    a: &Analyzed,
    b: &Analyzed,
    sa: &Schema,
    sb: &Schema,
    anchors: &[Anchor],
) -> Outcome {
    compare_flagged(
        a,
        b,
        sa,
        sb,
        anchors,
        &Allowance::new(None),
        Some(coupling::MAX_STEPS),
    )
}

/// [`compare_report`] with another step budget (a test of the over-cap path).
pub fn compare_report_capped(
    a: &Analyzed,
    b: &Analyzed,
    sa: &Schema,
    sb: &Schema,
    cap: u64,
) -> Outcome {
    compare_flagged(a, b, sa, sb, &[], &Allowance::new(None), Some(cap))
}

fn compare_flagged(
    a: &Analyzed,
    b: &Analyzed,
    sa: &Schema,
    sb: &Schema,
    anchors: &[Anchor],
    allowance: &Allowance,
    coupling_cap: Option<u64>,
) -> Outcome {
    let mut out = Outcome {
        coupling_cap,
        ..Outcome::default()
    };
    if let Some(pairs) = trigger::pairs(a, b, sa, sb, &mut out) {
        for (mut ua, mut ub, sa, sb) in pairs {
            tv_names(a, b, &mut ua, &mut ub);
            compare_units(
                a, b, &mut ua, &mut ub, &sa, &sb, anchors, allowance, &mut out,
            );
        }
        return out;
    }
    if let Some(e) = trigger::embedded(a, b, sa, sb, &mut out) {
        for (mut ua, mut ub, sa, sb) in e.pairs {
            tv_names(a, b, &mut ua, &mut ub);
            compare_units(
                a, b, &mut ua, &mut ub, &sa, &sb, anchors, allowance, &mut out,
            );
        }
        // The rest of the artifacts, with the triggers and what was written
        // for them blanked out (same offsets and lines).
        let (xa, xb) = (
            blanked(a.artifact, &e.blank_a),
            blanked(b.artifact, &e.blank_b),
        );
        let (ra, rb) = (
            Analyzed::new(&xa, a.side, a.excerpt_lines),
            Analyzed::new(&xb, b.side, b.excerpt_lines),
        );
        compare_rest(&ra, &rb, sa, sb, anchors, allowance, &mut out);
        return out;
    }
    compare_rest(a, b, sa, sb, anchors, allowance, &mut out);
    out
}

/// The artifact with the given byte ranges overwritten by spaces (line
/// breaks kept), so offsets and line numbers stay those of the original.
pub fn blanked(
    art: &crate::artifact::Artifact,
    ranges: &[(usize, usize)],
) -> crate::artifact::Artifact {
    let mut bytes = art.text.clone().into_bytes();
    for &(s, e) in ranges {
        for c in bytes.iter_mut().take(e).skip(s) {
            if !matches!(*c, b'\n' | b'\r') {
                *c = b' ';
            }
        }
    }
    let mut x = art.clone();
    x.text = String::from_utf8(bytes).unwrap_or_else(|e| e.to_string());
    x
}

fn compare_rest(
    a: &Analyzed,
    b: &Analyzed,
    sa: &Schema,
    sb: &Schema,
    anchors: &[Anchor],
    allowance: &Allowance,
    out: &mut Outcome,
) {
    let mut pairs = script::segment_pairs(a, b, anchors, out).unwrap_or_else(|| {
        vec![(
            lower::lower_against(a, b.dialect()),
            lower::lower_against(b, a.dialect()),
        )]
    });
    // Each segment may name the tables the earlier ones create.
    let (mut seen_a, mut seen_b): (Vec<SyntaxNode>, Vec<SyntaxNode>) = (Vec::new(), Vec::new());
    for (ua, ub) in pairs.iter_mut() {
        ua.earlier_tables = seen_a.clone();
        ub.earlier_tables = seen_b.clone();
        seen_a.extend(ua.tables.iter().map(|(n, _)| n.clone()));
        seen_b.extend(ub.tables.iter().map(|(n, _)| n.clone()));
    }
    for (mut ua, mut ub) in pairs {
        script::name_locals(&mut ua, &mut ub);
        tv_names(a, b, &mut ua, &mut ub);
        compare_units(a, b, &mut ua, &mut ub, sa, sb, anchors, allowance, out);
    }
}

/// T-SQL against PostgreSQL or Db2 for i: the other side's temporary
/// tables, which the T-SQL side's table variables may have become. Each
/// set is the cached one of the `Analyzed` passed in, which may be a
/// blanked copy built from edited text (its own tree, its own set).
fn tv_names(a: &Analyzed, b: &Analyzed, ua: &mut Unit, ub: &mut Unit) {
    let tsql = sqldiff_syntax::Dialect::Tsql;
    if a.dialect() == tsql && b.dialect() != tsql {
        ua.other_temps = b.temp_table_names().clone();
    }
    if b.dialect() == tsql && a.dialect() != tsql {
        ub.other_temps = a.temp_table_names().clone();
    }
}

/// `schema` with the tables the unit creates for its own use, under the
/// keys its statements name them by: a column of a table variable or a
/// temporary table has its declared type, as a catalog table's column has.
fn local_schema<'s>(schema: &'s Schema, u: &Unit) -> std::borrow::Cow<'s, Schema> {
    let mut tables = Vec::new();
    for node in &u.local_tables {
        let text = node.text().to_string();
        let words = cst::first_words(node, 2);
        // `DECLARE @t [AS] TABLE (columns)` as `CREATE TABLE t (columns)`.
        if u.dialect == Dialect::Tsql && words.first().is_some_and(|w| w == "DECLARE") {
            let Some(open) = text.find('(') else {
                continue;
            };
            let var = ast::tokens(node).get(1).map(|t| t.text.clone());
            tables.push((format!("CREATE TABLE local_table {}", &text[open..]), var));
        } else {
            tables.push((text, None));
        }
    }
    let key_of = |var: &Option<String>, schema: Option<&str>, name: &str| {
        let parts: Vec<String> = match (var, schema) {
            (Some(v), _) => vec![v.clone()],
            (None, Some(s)) => vec![s.to_string(), name.to_string()],
            (None, None) => vec![name.to_string()],
        };
        Canon::table_name(&parts, &u.other_temps, &u.local_temps, u.routine.as_deref())
            .0
            .to_lowercase()
    };
    // A name created twice in the unit (dropped and created again) has no
    // one column list for all its statements: it stays untyped.
    let mut keys: BTreeMap<String, usize> = BTreeMap::new();
    for (ddl, var) in &tables {
        let mut key = None;
        Schema::default().with_local(ddl, u.dialect, |s, n| {
            let k = key_of(var, s, n);
            key = Some(k.clone());
            k
        });
        if let Some(k) = key {
            *keys.entry(k).or_default() += 1;
        }
    }
    let mut out = std::borrow::Cow::Borrowed(schema);
    for (ddl, var) in &tables {
        let once = |k: &str| keys.get(k) == Some(&1);
        let mut key = String::new();
        let s = out.with_local(ddl, u.dialect, |s, n| {
            key = key_of(var, s, n);
            key.clone()
        });
        if let Some(s) = s.filter(|_| once(&key)) {
            out = std::borrow::Cow::Owned(s);
        }
    }
    out
}

/// Compares one pair of units. The units are lent mutably only so that
/// `compare_units_within` can read a result-set function's `RETURN 0` as
/// `RETURN` in place (`zero_status`) instead of on copies; the caller does
/// not use them afterwards.
#[allow(clippy::too_many_arguments)]
fn compare_units(
    a: &Analyzed,
    b: &Analyzed,
    ua: &mut Unit,
    ub: &mut Unit,
    sa: &Schema,
    sb: &Schema,
    anchors: &[Anchor],
    allowance: &Allowance,
    out: &mut Outcome,
) {
    let before = sqldiff_model::work::now().total();
    compare_units_within(a, b, ua, ub, sa, sb, anchors, allowance, out);
    allowance.take(sqldiff_model::work::now().total().saturating_sub(before));
}

/// The text of an explicit Unknown for work the statement-level allowance
/// did not allow.
fn budget_reason(allowance: &Allowance) -> String {
    format!(
        "not compared: past the statement-level work budget ({} of {} units of work)",
        allowance.spent(),
        allowance.cap().unwrap_or(0)
    )
}

/// `compare_units`' comparison. When a T-SQL procedure became a function
/// RETURNS TABLE, its units' statements are rewritten in place (see
/// `zero_status`): nothing before that point reads a `RETURN 0` statement's
/// `ast` (the budget path and `local_schema` read nodes, tables and
/// declarations only), and nothing after it needs the statements as they were.
#[allow(clippy::too_many_arguments)]
fn compare_units_within(
    a: &Analyzed,
    b: &Analyzed,
    ua: &mut Unit,
    ub: &mut Unit,
    sa: &Schema,
    sb: &Schema,
    anchors: &[Anchor],
    allowance: &Allowance,
    out: &mut Outcome,
) {
    if allowance.exhausted() {
        // A unit not compared at all. Everything `compare_units` would have
        // reported for it is named on both sides, on its own line: the
        // header and signature, the statements, and the tables, DDL, calls,
        // dynamic SQL, table variables, transaction statements and
        // uncovered constructs it carries. One line-less reason besides
        // keeps the whole file from counting as converted, whatever a line
        // maps to.
        let why = budget_reason(allowance);
        out.unknown_reasons.push(format!(
            "a routine or script segment is {why}: it and everything in it is not proven"
        ));
        for (side, u) in [(a, &*ua), (b, &*ub)] {
            let name = side_name(side);
            let (hs, he) = u.header_at;
            // A script segment has no routine header (`header_at` is empty).
            let has_header = (hs, he) != (0, 0);
            let mut lines: Vec<(usize, &str)> = if has_header {
                vec![(
                    side.location(hs, he).start_line,
                    "the routine header and signature",
                )]
            } else {
                Vec::new()
            };
            lines.extend(u.stmts.iter().map(|s| (side.line_of(&s.node), "statement")));
            lines.extend(u.tables.iter().map(|(n, _)| (side.line_of(n), "table")));
            lines.extend(
                u.ddl
                    .iter()
                    .map(|(n, _)| (side.line_of(n), "DDL statement")),
            );
            lines.extend(u.calls.iter().map(|(n, _)| (side.line_of(n), "call")));
            lines.extend(
                u.dynamic
                    .iter()
                    .map(|(n, _)| (side.line_of(n), "dynamic SQL")),
            );
            lines.extend(
                u.table_vars
                    .iter()
                    .chain(&u.temp_drops)
                    .map(|(n, _)| (side.line_of(n), "temporary table statement")),
            );
            lines.extend(
                u.txn_stmts
                    .iter()
                    .map(|(n, _)| (side.line_of(n), "transaction statement")),
            );
            lines.extend(
                u.uncovered
                    .iter()
                    .map(|(n, _)| (side.line_of(n), "construct")),
            );
            // The unit's own lines, as ranges: the enclosing routine when
            // there is one (the lines after the last statement, like END
            // TRY and CATCH, belong to it), and each construct of a script
            // segment. IF, WHILE, DECLARE, TRY and CATCH lines, a
            // transaction inside a TRY, and every conversion unit in them
            // are reached even when no list above names them. Overlapping
            // ranges merge; a range never starts anywhere but at a
            // construct of this unit, so the routines between the batches
            // of a script keep their own status.
            let routine = if has_header {
                side.root
                    .descendants()
                    .filter(|n| {
                        n.kind() == sqldiff_syntax::SyntaxKind::ROUTINE && {
                            let (rs, re) = cst::sig_range(n);
                            rs <= hs && hs < re
                        }
                    })
                    .min_by_key(|n| {
                        let (rs, re) = cst::sig_range(n);
                        re - rs
                    })
            } else {
                None
            };
            let nodes: Vec<&SyntaxNode> = u
                .stmts
                .iter()
                .map(|s| &s.node)
                .chain(u.tables.iter().map(|(n, _)| n))
                .chain(u.ddl.iter().map(|(n, _)| n))
                .chain(u.calls.iter().map(|(n, _)| n))
                .chain(u.dynamic.iter().map(|(n, _)| n))
                .chain(u.table_vars.iter().chain(&u.temp_drops).map(|(n, _)| n))
                .chain(u.txn_stmts.iter().map(|(n, _)| n))
                .chain(u.uncovered.iter().map(|(n, _)| n))
                .chain(routine.as_ref())
                .collect();
            // In a script segment a construct stands for the whole top-level
            // statement it sits in (a WHILE or IF with its body, a TRY with
            // its CATCH), never for the routines or batches around it.
            let top = |n: &SyntaxNode| -> SyntaxNode {
                if has_header {
                    return n.clone();
                }
                n.ancestors()
                    .filter(|x| x.kind().is_unit())
                    .last()
                    .unwrap_or_else(|| n.clone())
            };
            let mut spans: Vec<(usize, usize)> = nodes
                .into_iter()
                .map(|n| {
                    let loc = side.node_location(&top(n));
                    (loc.start_line, loc.end_line)
                })
                .collect();
            if has_header {
                let h = side.location(hs, he);
                spans.push((h.start_line, h.end_line));
            }
            spans.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::new();
            for (f, l) in spans {
                match merged.last_mut() {
                    Some(m) if f <= m.1 => m.1 = m.1.max(l),
                    _ => merged.push((f, l)),
                }
            }
            for (first, last) in merged {
                out.unknown_reasons.push(format!(
                    "{name} lines {first}-{last}: everything in the routine or script segment is {why}"
                ));
            }
            let mut seen = std::collections::BTreeSet::new();
            for (l, what) in lines {
                if seen.insert((l, what)) {
                    out.unknown_reasons
                        .push(format!("{name} line {l}: {what} is {why}"));
                }
            }
        }
        return;
    }
    let (la, lb) = (local_schema(sa, ua), local_schema(sb, ub));
    let (sa, sb) = (la.as_ref(), lb.as_ref());
    let (na, nb) = (side_name(a), side_name(b));
    // A procedure that became a function RETURNS TABLE: its `RETURN 0`
    // sets the status every T-SQL procedure returns anyway, which nothing
    // reads from the function, so it is a plain RETURN.
    if matches!(result_set_function(ua, ub, &na, &nb), Some(Ok(()))) {
        zero_status(ua);
        zero_status(ub);
    }
    let (ua, ub): (&Unit, &Unit) = (ua, ub);
    for (side, u, name) in [(a, ua, &na), (b, ub, &nb)] {
        for (node, what) in &u.uncovered {
            let at = side.line_of(node);
            let why =
                format!("{name} line {at}: {what} is not covered by statement-level equivalence");
            if u.txn_placed.contains(node) {
                let start = usize::from(node.text_range().start());
                out.txn_unknown.push((std::ptr::eq(side, a), start, why));
                continue;
            }
            out.unknown_reasons.push(why);
            // The statements inside anything uncovered (an IF, loop, CATCH,
            // handler, or a routine beside others) were not compared either:
            // each is named on its own line, so none of them counts as
            // converted.
            let mut seen = vec![at];
            for st in node
                .descendants()
                .filter(|d| d != node && d.kind() == sqldiff_syntax::SyntaxKind::STATEMENT)
            {
                let l = side.line_of(&st);
                if !seen.contains(&l) {
                    seen.push(l);
                    out.unknown_reasons.push(format!(
                        "{name} line {l}: a statement inside {what} at line {at} is not covered by statement-level equivalence"
                    ));
                }
            }
        }
        for note in &u.notes {
            out.normalize(note.clone());
        }
        let at = usize::from(!std::ptr::eq(side, a));
        out.noted[at].extend(u.noted.iter().map(cst::sig_range));
    }
    let cursors = result_cursors(ua, ub, &na, &nb);
    match &cursors {
        Some(Ok(trimmed)) => {
            out.assume(asm::make(asm::RESULTSET_REFCURSOR));
            if ua.dialect == Dialect::Postgres {
                signature(trimmed, ub, &na, &nb, out);
            } else {
                signature(ua, trimmed, &na, &nb, out);
            }
        }
        Some(Err(why)) => {
            // Each result statement is named on its own line, so none of
            // them counts as converted.
            for (side, u, name) in [(a, ua, &na), (b, ub, &nb)] {
                for r in &u.results {
                    let at = side.line_of(&u.stmts[r.at].node);
                    out.unknown_reasons.push(format!(
                        "{name} line {at}: a result set is not compared: {why}"
                    ));
                }
            }
            signature(ua, ub, &na, &nb, out);
        }
        None => signature(ua, ub, &na, &nb, out),
    }
    script::locals(a, b, ua, ub, &na, &nb, out);
    let mut places = Vec::new();
    tables(a, b, ua, ub, sa, sb, &mut places, out);
    table_vars(a, b, ua, ub, sa, sb, &mut places, out);
    dynamic_sql(a, b, ua, ub, sa, sb, out);
    ddl_stmts(a, b, ua, ub, sa, sb, &mut places, out);
    for x in ua.assumptions.iter().chain(&ub.assumptions) {
        out.assume(x.clone());
    }
    if ua.txn_control || ub.txn_control {
        out.assume(asm::make(asm::NO_CALLER_TXN));
    }
    let ia = items(ua, sa, sb, false, ub.dialect);
    let ib = items(ub, sb, sa, false, ua.dialect);
    sqldiff_model::work::spend(
        sqldiff_model::work::Site::ItemsBuilt,
        (ia.len() + ib.len()) as u64,
    );
    if std::env::var_os("SQLDIFF_DEBUG_TERMS").is_some() {
        for (name, items) in [("A", &ia), ("B", &ib)] {
            for it in items.iter() {
                eprintln!(
                    "{name}: {}{}",
                    it.term,
                    it.err
                        .as_ref()
                        .map(|e| format!("  [{e}]"))
                        .unwrap_or_default()
                );
            }
        }
    }
    let touches = ia.iter().chain(&ib).any(|it| !it.names.is_empty());
    security(a, b, ua, ub, touches, out);
    // Witnesses across dialects compare parameters by position, so the
    // routines must take the same parameters.
    // Statements outside the comparison could change or undo the witness.
    // A trigger's images are rows of its table, which witnesses (tables
    // filled independently) do not keep.
    let wit = (ua.kind == ub.kind
        && ua.kind != UnitKind::Trigger
        && ua.params.len() == ub.params.len()
        && ua.uncovered.is_empty()
        && ub.uncovered.is_empty()
        // A called procedure can touch the witness's table.
        && ua.calls.is_empty()
        && ub.calls.is_empty()
        && ua.dynamic.is_empty()
        && ub.dynamic.is_empty()
        // Witnesses run the statements in a straight line.
        && !ia.iter().chain(&ib).any(is_ctl))
    .then(|| Witnessing {
        a: xwit::Side {
            unit: ua,
            schema: sa,
            name: na.clone(),
        },
        b: xwit::Side {
            unit: ub,
            schema: sb,
            name: nb.clone(),
        },
        // One statement on each side and nothing around it: the witness
        // inputs reach it and its result is the routine's.
        certain: ia.len() == 1 && ib.len() == 1 && !ua.txn_control && !ub.txn_control,
    });
    let gaps = [gaps(a, ua, &ia), gaps(b, ub, &ib)];
    let pairs = pair_items(a, b, &ia, &ib, &gaps, anchors, wit.as_ref(), allowance, out);
    out.identity
        .push(identity::analyze(a, b, ua, ub, &ia, &ib, &pairs));
    if let Some(cap) = out.coupling_cap {
        out.coupling
            .push(coupling::analyze(a, b, ua, ub, &ia, &ib, &pairs, cap));
    }
    calls(a, b, ua, ub, sa, sb, anchors, ((&ia, &ib), &pairs), out);
    for p in places {
        if !same_place_paired((&ia, &ib), &pairs, &p.x, &p.y, anchors) {
            out.unknown_reasons.push(p.reason);
        }
    }
    error_continues(a, b, ua, ub, &ia, &ib, out);
    linked(a, b, ua, ub, out);
}

/// A statement compared as part of another (`Unit::linked`: a T-SQL
/// cursor's DECLARE with its OPEN, its DEALLOCATE with its CLOSE) is not
/// shown equivalent when that other is not.
fn linked(a: &Analyzed, b: &Analyzed, ua: &Unit, ub: &Unit, out: &mut Outcome) {
    for (side, u, is_a) in [(a, ua, true), (b, ub, false)] {
        let name = side_name(side);
        for (main, part) in &u.linked {
            let (s, e) = cst::sig_range(main);
            let at = side.line_of(main);
            let prefix = format!("{name} line {at}:");
            let undecided = out.unknown_reasons.iter().any(|r| r.starts_with(&prefix))
                || out.findings.iter().any(|f| {
                    let l = if is_a { &f.a } else { &f.b };
                    f.verdict != Verdict::Equal
                        && l.as_ref()
                            .is_some_and(|l| l.byte_start < e && s < l.byte_end)
                });
            if undecided {
                out.unknown_reasons.push(format!(
                    "{name} line {}: compared as part of the statement at line {at}, which was not shown equivalent",
                    side.line_of(part)
                ));
            }
        }
    }
}

/// A statement compared on its own whose place among the data statements
/// differs by count: it is not compared (`reason`) unless the conversion's
/// trace places it among the same statements (`same_place_paired`).
struct Place {
    x: SyntaxNode,
    y: SyntaxNode,
    reason: String,
}

/// With a conversion's trace, whether call `xn` (side A) and its
/// counterpart `yn` (side B) sit among the same data statements although
/// the sides hold different numbers of statements before them (a statement
/// left unconverted, an initialization only one side writes): the trace
/// links the two calls, and every pair of statements the comparison made
/// is before the call on both sides or after it on both. A statement left
/// unpaired is reported on its own.
fn same_place_paired(
    (ia, ib): (&[Item], &[Item]),
    pairs: &[(usize, usize)],
    xn: &SyntaxNode,
    yn: &SyntaxNode,
    anchors: &[Anchor],
) -> bool {
    let (ca, cb) = (cst::sig_range(xn), cst::sig_range(yn));
    // The trace must link the two calls themselves.
    let linked = innermost(anchors, true, ca.0)
        .iter()
        .any(|&k| anchors[k].b.0 <= cb.0 && cb.0 < anchors[k].b.1);
    if !linked {
        return false;
    }
    // Whether every node of the item is before the call (`Some(true)`) or
    // after it (`Some(false)`); `None` when it holds or straddles the call.
    let before = |it: &Item, call: (usize, usize)| {
        // A TRY's markers hold the statements of its TRY part (`lower::
        // try_catch`): each stands where it starts, its END where it ends.
        let r: Vec<(usize, usize)> = match (it.term.head(), it.nodes.first()) {
            ("ctl-try" | "ctl-catch", Some(n)) => {
                let at = cst::sig_range(n).0;
                vec![(at, at)]
            }
            ("ctl-end", Some(n))
                if matches!(
                    n.kind(),
                    sqldiff_syntax::SyntaxKind::TRY_CATCH | sqldiff_syntax::SyntaxKind::BLOCK
                ) =>
            {
                let at = cst::sig_range(n).1;
                vec![(at, at)]
            }
            _ => it.nodes.iter().map(cst::sig_range).collect(),
        };
        if r.iter().all(|x| x.1 <= call.0) {
            Some(true)
        } else if r.iter().all(|x| x.0 >= call.1) {
            Some(false)
        } else {
            None
        }
    };
    pairs.iter().all(|&(i, j)| {
        let (p, q) = (before(&ia[i], ca), before(&ib[j], cb));
        p.is_some() && p == q
    })
}

/// Whether a PostgreSQL statement sits in a DO block in PL/pgSQL.
fn in_do(node: &SyntaxNode, d: Dialect) -> bool {
    let plpgsql = |r: &SyntaxNode| {
        let words: Vec<String> = cst::header_tokens(r)
            .iter()
            .map(|t| t.text().to_ascii_uppercase())
            .collect();
        match words.iter().position(|w| w == "LANGUAGE") {
            Some(i) => words.get(i + 1).is_some_and(|l| l == "PLPGSQL"),
            None => true,
        }
    };
    d == Dialect::Postgres
        && node.ancestors().any(|n| {
            n.kind() == sqldiff_syntax::SyntaxKind::ROUTINE && lower::is_do(&n) && plpgsql(&n)
        })
}

/// The statements of both sides and the pairs the comparison made of them.
type Paired<'a> = ((&'a [Item], &'a [Item]), &'a [(usize, usize)]);

/// Compares the procedure calls and object comments of both sides
/// (`call.rs`), paired in order by what they call or comment on; `paired`
/// is the statements of both sides and the pairs the comparison made.
#[allow(clippy::too_many_arguments)]
fn calls(
    a: &Analyzed,
    b: &Analyzed,
    ua: &Unit,
    ub: &Unit,
    sa: &Schema,
    sb: &Schema,
    anchors: &[Anchor],
    paired: Paired,
    out: &mut Outcome,
) {
    use sqldiff_syntax::Dialect;
    if ua.calls.is_empty() && ub.calls.is_empty() {
        return;
    }
    let (na, nb) = (side_name(a), side_name(b));
    let shown = |n: &SyntaxNode| {
        let text = n.text().to_string();
        let w: Vec<&str> = text.split_whitespace().collect();
        let mut s = w.join(" ");
        if s.chars().count() > 60 {
            s = s.chars().take(57).collect::<String>() + "…";
        }
        format!("`{s}`")
    };
    let t_is_a = match (a.dialect(), b.dialect()) {
        (Dialect::Tsql, Dialect::Postgres | Dialect::Db2i) => true,
        (Dialect::Postgres | Dialect::Db2i, Dialect::Tsql) => false,
        _ => {
            for (side, u, name) in [(a, ua, &na), (b, ub, &nb)] {
                for (node, _) in &u.calls {
                    out.unknown_reasons.push(format!(
                        "{name} line {}: the call {} is not compared: only T-SQL against PostgreSQL or Db2 for i is",
                        side.line_of(node),
                        shown(node)
                    ));
                }
            }
            return;
        }
    };
    let read = |side: &Analyzed, u: &Unit, name: &str, out: &mut Outcome| {
        let mut stmts = Vec::new();
        let mut keys = Vec::new();
        for (node, _) in &u.calls {
            match call::parse(&ast::tokens(node), side.dialect())
                .and_then(|s| call::pair_key(&s, side.dialect()).map(|k| (s, k)))
            {
                Ok((s, k)) => {
                    stmts.push(Some(s));
                    keys.push(Some(k));
                }
                Err(e) => {
                    out.unknown_reasons.push(format!(
                        "{name} line {}: the call {} is not compared: {e}",
                        side.line_of(node),
                        shown(node)
                    ));
                    stmts.push(None);
                    keys.push(None);
                }
            }
        }
        // The same object commented twice: T-SQL keeps two properties (or
        // fails on the same name), PostgreSQL keeps the last comment.
        for i in 0..keys.len() {
            let dup = keys[i].as_ref().is_some_and(|k| {
                k.starts_with("comment ")
                    && keys.iter().filter(|x| x.as_ref() == Some(k)).count() > 1
            });
            if dup {
                out.unknown_reasons.push(format!(
                    "{name} line {}: the comment {} is not compared: the same object is commented more than once",
                    side.line_of(&u.calls[i].0),
                    shown(&u.calls[i].0)
                ));
                keys[i] = None;
            }
        }
        (stmts, keys)
    };
    let (xa, ka) = read(a, ua, &na, out);
    let (xb, kb) = read(b, ub, &nb, out);
    let pairs = call::align(&ka, &kb);
    for (side, u, name, keys, mine) in [
        (
            a,
            ua,
            &na,
            &ka,
            pairs.iter().map(|p| p.0).collect::<Vec<_>>(),
        ),
        (
            b,
            ub,
            &nb,
            &kb,
            pairs.iter().map(|p| p.1).collect::<Vec<_>>(),
        ),
    ] {
        for (i, (node, _)) in u.calls.iter().enumerate() {
            if keys[i].is_some() && !mine.contains(&i) {
                out.unknown_reasons.push(format!(
                    "{name} line {}: the call {} is not compared: it has no counterpart on the other side",
                    side.line_of(node),
                    shown(node)
                ));
            }
        }
    }
    for (i, j) in pairs {
        let (xn, at_a) = (&ua.calls[i].0, ua.calls[i].1);
        let (yn, at_b) = (&ub.calls[j].0, ub.calls[j].1);
        let (la, lb) = (a.line_of(xn), b.line_of(yn));
        let unknown = |out: &mut Outcome, why: String| {
            out.unknown_reasons.push(format!(
                "{na} line {la}: the call {} (and {nb} line {lb}) is not compared: {why}",
                shown(xn)
            ));
        };
        // A comment reads and writes no data, so where it sits among the
        // data statements does not matter, as long as nothing after it can
        // create, change or drop the object again: only comments follow.
        let comment = lower::is_comment(xn, a.dialect()) && lower::is_comment(yn, b.dialect());
        if comment {
            if !only_comments_after(a, xn) || !only_comments_after(b, yn) {
                unknown(
                    out,
                    "statements other than comments follow it, so it is not the object's last change".into(),
                );
                continue;
            }
        } else if at_a != at_b
            && !(at_a.outside == at_b.outside
                && same_place_paired(paired.0, paired.1, xn, yn, anchors))
        {
            unknown(
                out,
                "it does not sit in the same place among the data statements".into(),
            );
            continue;
        }
        let (Some(sx), Some(sy)) = (&xa[i], &xb[j]) else {
            continue;
        };
        let side_a = call::Side {
            d: a.dialect(),
            unit: ua,
            schema: sa,
            name: &na,
            in_do: in_do(xn, a.dialect()),
        };
        let side_b = call::Side {
            d: b.dialect(),
            unit: ub,
            schema: sb,
            name: &nb,
            in_do: in_do(yn, b.dialect()),
        };
        let verdict = if t_is_a {
            call::compare((sx, &side_a), (sy, &side_b))
        } else {
            call::compare((sy, &side_b), (sx, &side_a))
        };
        match verdict {
            call::Verdict::Equal(asms) => {
                for x in asms {
                    out.assume(x);
                }
                out.equal += 1;
                out.structural += 1;
            }
            call::Verdict::Unknown(why) => unknown(out, why),
            call::Verdict::Diff(rule, witness, (ot, op)) => {
                let (oa, ob) = if t_is_a { (ot, op) } else { (op, ot) };
                let oa = if oa == 0 { cst::sig_range(xn).0 } else { oa };
                let ob = if ob == 0 { cst::sig_range(yn).0 } else { ob };
                let class = ChangeClass::Semantic;
                let anchor = |n: &SyntaxNode| {
                    crate::normalize::hash_strs(std::iter::once(n.text().to_string().as_str()))
                };
                out.findings.push(Finding {
                    fingerprint: fingerprint(&FingerprintInput {
                        object: &a.object,
                        class,
                        rule,
                        anchor_a: &anchor(xn),
                        anchor_b: &anchor(yn),
                    }),
                    rule: rule.to_string(),
                    class,
                    severity: class.default_severity(),
                    verdict: Verdict::Different,
                    witness: format!("Statements (A line {la}, B line {lb}) differ: {witness}."),
                    a: Some(line_at(a, oa)),
                    b: Some(line_at(b, ob)),
                    assumptions: Vec::new(),
                });
            }
        }
    }
}

/// The source lines that a PostgreSQL text names in the converter's
/// refusal `RAISE EXCEPTION 'sqldiff: statement at source line N was not
/// converted'`.
fn refused_lines(p: &Analyzed) -> Vec<usize> {
    use sqldiff_syntax::SyntaxKind;
    p.root
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::STATEMENT)
        .filter_map(|n| placeholder_line(&n))
        .collect()
}

/// The source line a statement names, when it is the PL/pgSQL statement the
/// converter writes in place of one it refuses: exactly `RAISE EXCEPTION
/// 'sqldiff: statement at source line N was not converted'`, with no other
/// argument or option. A hand-written statement with the same text reads the
/// same, so a caller may only use this to claim less.
pub fn placeholder_line(n: &SyntaxNode) -> Option<usize> {
    let ts = ast::tokens(n);
    let ts: Vec<&ast::Tok> = ts.iter().filter(|t| t.text != ";").collect();
    let [r, e, m] = ts.as_slice() else {
        return None;
    };
    if r.up != "RAISE" || e.up != "EXCEPTION" || m.kind != ast::K::Str {
        return None;
    }
    ast::string_value(&m.text)
        .ok()?
        .strip_prefix("sqldiff: statement at source line ")?
        .strip_suffix(" was not converted")?
        .parse()
        .ok()
}

/// Compares dynamic SQL (`dynamic.rs`): T-SQL `EXEC (…)` / `sp_executesql`
/// against PL/pgSQL `EXECUTE '…'`, paired in order, each by the one
/// statement its text runs. The texts are compared like two files, so the
/// pair is equal only when that comparison is.
#[allow(clippy::too_many_arguments)]
fn dynamic_sql(
    a: &Analyzed,
    b: &Analyzed,
    ua: &Unit,
    ub: &Unit,
    sa: &Schema,
    sb: &Schema,
    out: &mut Outcome,
) {
    use sqldiff_syntax::Dialect;
    if ua.dynamic.is_empty() && ub.dynamic.is_empty() {
        return;
    }
    let (na, nb) = (side_name(a), side_name(b));
    let shown = |n: &SyntaxNode| {
        let text = n.text().to_string();
        let w: Vec<&str> = text.split_whitespace().collect();
        let mut s = w.join(" ");
        if s.chars().count() > 60 {
            s = s.chars().take(57).collect::<String>() + "…";
        }
        format!("`{s}`")
    };
    let t_is_a = match (a.dialect(), b.dialect()) {
        (Dialect::Tsql, Dialect::Postgres) => Some(true),
        (Dialect::Postgres, Dialect::Tsql) => Some(false),
        _ => None,
    };
    // The converter writes `RAISE EXCEPTION 'sqldiff: statement at source
    // line N was not converted'` in place of a statement it refuses: a T-SQL
    // dynamic statement at line N then has no PostgreSQL counterpart. Without
    // those, the rest pair in order when the counts match.
    let mut da: Vec<&(SyntaxNode, lower::CallAt)> = ua.dynamic.iter().collect();
    let mut db: Vec<&(SyntaxNode, lower::CallAt)> = ub.dynamic.iter().collect();
    if let (Some(t_is_a), true) = (t_is_a, ua.dynamic.len() != ub.dynamic.len()) {
        let (t, p, dt, dp) = if t_is_a {
            (a, b, &mut da, &db)
        } else {
            (b, a, &mut db, &da)
        };
        let raised = refused_lines(p);
        let kept: Vec<_> = dt
            .iter()
            .copied()
            .filter(|(n, _)| !raised.contains(&t.line_of(n)))
            .collect();
        if kept.len() == dp.len() {
            let tn = side_name(t);
            for (n, _) in dt.iter().filter(|(n, _)| raised.contains(&t.line_of(n))) {
                out.unknown_reasons.push(format!(
                    "{tn} line {}: the dynamic SQL {} is not compared: it was not converted (PostgreSQL raises an error in its place)",
                    t.line_of(n),
                    shown(n)
                ));
            }
            *dt = kept;
        }
    }
    let paired = t_is_a.is_some() && da.len() == db.len();
    if !paired {
        let why = if t_is_a.is_none() {
            "only T-SQL against PostgreSQL is".to_string()
        } else {
            format!(
                "the sides run dynamic SQL {} and {} times",
                ua.dynamic.len(),
                ub.dynamic.len()
            )
        };
        for (side, u, name) in [(a, ua, &na), (b, ub, &nb)] {
            for (node, _) in &u.dynamic {
                out.unknown_reasons.push(format!(
                    "{name} line {}: the dynamic SQL {} is not compared: {why}",
                    side.line_of(node),
                    shown(node)
                ));
            }
        }
        return;
    }
    let t_is_a = t_is_a == Some(true);
    // Only assignments of variables run before: the tables hold whatever
    // the caller left, so a witness of the texts alone is one of the routine.
    let untouched = |u: &Unit, at: &lower::CallAt| {
        u.calls.is_empty()
            && u.uncovered.is_empty()
            && u.txn_stmts.is_empty()
            && u.stmts[..at.after.min(u.stmts.len())]
                .iter()
                .all(|s| matches!(s.ast, Ok(ast::Stmt::Assign(..))))
    };
    for (k, ((xn, at_a), (yn, at_b))) in da.into_iter().zip(db).enumerate() {
        let (la, lb) = (a.line_of(xn), b.line_of(yn));
        let unknown = |out: &mut Outcome, why: &str| {
            out.unknown_reasons.push(format!(
                "{na} line {la}: the dynamic SQL {} (and {nb} line {lb}) is not compared: {why}",
                shown(xn)
            ));
        };
        if at_a != at_b {
            unknown(
                out,
                "it does not sit in the same place among the data statements",
            );
            continue;
        }
        // Calls in the same gap run before or after it: both sides must
        // order them the same way, or a call's changes reach one text only.
        let around = |side: &Analyzed, u: &Unit, n: &SyntaxNode, at: &lower::CallAt| {
            let gap = u.calls.iter().filter(|(c, c_at)| {
                c_at.after == at.after && !lower::is_comment(c, side.dialect())
            });
            let before = gap
                .clone()
                .filter(|(c, _)| c.text_range().start() < n.text_range().start())
                .count();
            (before, gap.count())
        };
        if around(a, ua, xn, at_a) != around(b, ub, yn, at_b) {
            unknown(
                out,
                "calls next to it run in another order relative to it on the two sides",
            );
            continue;
        }
        let (tn, pn) = if t_is_a { (xn, yn) } else { (yn, xn) };
        let ttext = match dynamic::tsql_text(tn) {
            dynamic::Text::Known(s) => s,
            dynamic::Text::Null => {
                unknown(out, "the T-SQL text is NULL, so T-SQL runs nothing");
                continue;
            }
            dynamic::Text::Unknown(why) => {
                unknown(
                    out,
                    &format!("its T-SQL text is not known before it runs: {why}"),
                );
                continue;
            }
        };
        let ptext = match dynamic::pg_text(pn) {
            Some(Ok(s)) => s,
            Some(Err(why)) => {
                unknown(
                    out,
                    &format!("the PostgreSQL text is not a constant: {why}"),
                );
                continue;
            }
            None => {
                unknown(out, "the PostgreSQL side is not EXECUTE");
                continue;
            }
        };
        // `sp_executesql` parameters against `EXECUTE … USING` values.
        let passed = match dynamic::exec_params(tn) {
            Ok(x) => x,
            Err(why) => {
                unknown(out, &format!("its parameters are not read: {why}"));
                continue;
            }
        };
        let using = dynamic::pg_using(pn);
        let names: Vec<String> = passed
            .iter()
            .flat_map(|x| x.params.iter().map(|q| q.name.clone()))
            .collect();
        if names.len() != using.len() {
            unknown(
                out,
                &format!(
                    "T-SQL passes {} parameter value(s) and PostgreSQL {}",
                    names.len(),
                    using.len()
                ),
            );
            continue;
        }
        if let Some(why) = dynamic::tsql_inner_refusal_with(&ttext, &names) {
            unknown(out, &why);
            continue;
        }
        let pparse = sqldiff_syntax::parse(&ptext, Dialect::Postgres);
        let top = pparse
            .syntax()
            .children()
            .filter(|n| n.kind().is_unit())
            .count();
        if !pparse.diagnostics.is_empty() || top != 1 {
            unknown(out, "the PostgreSQL text is not one statement");
            continue;
        }
        // With parameters, each text becomes the body of a procedure taking
        // them, in order: T-SQL binds `@name` to the value passed, PostgreSQL
        // `$n` to the n-th USING value, typed by it.
        let (ttext, ptext) = match &passed {
            None => {
                if dynamic::pg_has_params(&pparse.syntax()) {
                    unknown(
                        out,
                        "the PostgreSQL text reads $n parameters and EXECUTE passes none",
                    );
                    continue;
                }
                (ttext, ptext)
            }
            Some(ps) => {
                let tside = call::Side {
                    d: Dialect::Tsql,
                    unit: if t_is_a { ua } else { ub },
                    schema: if t_is_a { sa } else { sb },
                    name: if t_is_a { &na } else { &nb },
                    in_do: false,
                };
                let pside = call::Side {
                    d: Dialect::Postgres,
                    unit: if t_is_a { ub } else { ua },
                    schema: if t_is_a { sb } else { sa },
                    name: if t_is_a { &nb } else { &na },
                    in_do: in_do(pn, Dialect::Postgres),
                };
                let mut typed = Vec::new();
                for q in &ps.params {
                    match ast::Parser::new(&q.ty, Dialect::Tsql).ty() {
                        Ok(ty) => typed.push((q.name.clone(), ty)),
                        Err(e) => {
                            unknown(out, &format!("the type of @{} is not read: {e}", q.name));
                            break;
                        }
                    }
                }
                if typed.len() != ps.params.len() {
                    continue;
                }
                let ptypes = match call::dynamic_args(&typed, &ps.args, &using, &tside, &pside) {
                    Ok((asms, types)) => {
                        for x in asms {
                            out.assume(x);
                        }
                        types
                    }
                    Err(why) => {
                        unknown(out, &why);
                        continue;
                    }
                };
                let body = match dynamic::pg_bind_params(&pparse.syntax(), ps.params.len()) {
                    Ok(b) => b,
                    Err(why) => {
                        unknown(out, &why);
                        continue;
                    }
                };
                let tdecl = ps
                    .params
                    .iter()
                    .map(|q| format!("@{} {}", q.name, ast_text(&q.ty)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let pdecl = ptypes
                    .iter()
                    .enumerate()
                    .map(|(i, ty)| {
                        let args = if ty.args.is_empty() {
                            String::new()
                        } else {
                            format!("({})", ty.args.join(", "))
                        };
                        format!("{}{} {}{args}", dynamic::PG_PARAM, i + 1, ty.name)
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    format!("CREATE PROCEDURE dbo.sqldiff_dynamic {tdecl}\nAS\nBEGIN\n{ttext}\nEND;\n"),
                    format!(
                        "CREATE OR REPLACE PROCEDURE sqldiff_dynamic({pdecl})\nLANGUAGE plpgsql\nAS $sqldiff_dynamic$\nBEGIN\n{};\nEND;\n$sqldiff_dynamic$;\n",
                        body.trim_end().trim_end_matches(';')
                    ),
                )
            }
        };
        let (ta, tb) = if t_is_a {
            (ttext.as_str(), ptext.as_str())
        } else {
            (ptext.as_str(), ttext.as_str())
        };
        let xa = crate::artifact::Artifact::new(
            format!("{} (dynamic SQL at line {la})", a.artifact.path),
            a.dialect(),
            ta,
        );
        let xb = crate::artifact::Artifact::new(
            format!("{} (dynamic SQL at line {lb})", b.artifact.path),
            b.dialect(),
            tb,
        );
        let (ia, ib) = (
            Analyzed::new(&xa, Side::A, a.excerpt_lines),
            Analyzed::new(&xb, Side::B, b.excerpt_lines),
        );
        let inner = compare(&ia, &ib, sa, sb, &[]);
        // The batch reads ANSI_NULLS and QUOTED_IDENTIFIER from the session,
        // not from the procedure.
        out.assume(asm::make(asm::DYNAMIC_SESSION_OPTIONS));
        for x in inner.assumptions {
            out.assume(x);
        }
        for n in inner.normalizations {
            out.normalize(n);
        }
        // Statements passed over inside the text are not at offsets of this
        // artifact: a same-dialect second opinion refuses the pair.
        out.passed_over |= inner.passed_over || inner.noted.iter().any(|v| !v.is_empty());
        for r in inner.refinements {
            out.refine(r);
        }
        for r in &inner.unknown_reasons {
            // `side A (T-SQL) line 1: why` → `why`.
            let why = r.split_once(": ").map_or(r.as_str(), |(_, w)| w);
            unknown(out, &format!("inside its text, {why}"));
        }
        let settled = inner.findings.is_empty() && inner.unknown_reasons.is_empty();
        // A witness picks the parameters' values, which the routine fixes.
        let first = k == 0 && passed.is_none() && untouched(ua, at_a) && untouched(ub, at_b);
        for f in inner.findings {
            if f.verdict == Verdict::Different && !first {
                unknown(
                    out,
                    &format!(
                        "inside its text the statements differ on data that earlier statements of the routine may not leave: {}",
                        f.witness
                    ),
                );
                continue;
            }
            let anchor = |n: &SyntaxNode| {
                crate::normalize::hash_strs(std::iter::once(n.text().to_string().as_str()))
            };
            out.findings.push(Finding {
                fingerprint: fingerprint(&FingerprintInput {
                    object: &a.object,
                    class: f.class,
                    rule: &f.rule,
                    anchor_a: &anchor(xn),
                    anchor_b: &anchor(yn),
                }),
                witness: format!(
                    "The dynamic SQL at A line {la} and B line {lb} runs statements that differ: {}",
                    f.witness
                ),
                a: Some(location(a, std::slice::from_ref(xn))),
                b: Some(location(b, std::slice::from_ref(yn))),
                ..f
            });
        }
        if settled {
            if inner.equal == 0 {
                unknown(out, "nothing in its text was compared");
            } else {
                out.equal += 1;
                out.structural += 1;
            }
        }
    }
}

/// Every statement after `node` in the artifact is an object comment.
fn only_comments_after(side: &Analyzed, node: &SyntaxNode) -> bool {
    let end = node.text_range().end();
    side.root
        .descendants()
        .filter(|n| {
            matches!(
                n.kind(),
                sqldiff_syntax::SyntaxKind::STATEMENT | sqldiff_syntax::SyntaxKind::ROUTINE
            ) && n.text_range().start() >= end
        })
        .all(|n| {
            n.kind() == sqldiff_syntax::SyntaxKind::STATEMENT
                && (lower::is_comment(&n, side.dialect()) || leaves_objects_alone(&n))
        })
}

/// A statement that cannot create, change, drop or rename a table, view,
/// routine, column or schema, whatever its operands: a session `SET`, a
/// T-SQL `ALTER DATABASE … SET`/`MODIFY`/`ADD` of database options and
/// files (it holds no schema object DDL), `USE`.
fn leaves_objects_alone(n: &SyntaxNode) -> bool {
    let w = cst::first_words(n, 3);
    let w: Vec<&str> = w.iter().map(String::as_str).collect();
    matches!(
        w.as_slice(),
        ["USE", ..] | ["SET", ..] | ["ALTER", "DATABASE", ..]
    )
}

/// A token made up for a statement built around a table's parts.
/// Tokens as SQL text, one space between them.
fn ast_text(ts: &[ast::Tok]) -> String {
    ts.iter()
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn synth(kind: ast::K, text: &str) -> ast::Tok {
    ast::Tok {
        kind,
        text: text.to_string(),
        up: text.to_uppercase(),
        off: 0,
    }
}

/// How two expressions built into statements compare.
enum Same {
    Yes(Vec<Assumption>),
    /// A difference the engine explains: class, rule, witness.
    No(ChangeClass, &'static str, String),
    Unknown(String),
}

/// Whether a column default reads PostgreSQL's `statement_timestamp()`. A
/// default is filled when a row is inserted, and inside a routine that clock
/// is the start of the CALL, not of the INSERT (SQL Server's SYSDATETIME()
/// default reads the INSERT's): which of the two a default means depends on
/// the statements that fill it, so it is never shown equal.
/// An equal verdict for defaults one of which reads `statement_timestamp()`
/// becomes "not proven", and so does the script reading of that clock
/// ([`compare::SCRIPT_CLOCK`]; a default is lowered as a script's), which
/// gets the default's reason. A difference or another unknown stays as it is.
fn clock_default_not_proven(v: Same, clock: bool) -> Same {
    match v {
        Same::Yes(_) if clock => Same::Unknown(STATEMENT_CLOCK_DEFAULT.to_string()),
        Same::Unknown(r) if clock && r == compare::SCRIPT_CLOCK => {
            Same::Unknown(STATEMENT_CLOCK_DEFAULT.to_string())
        }
        v => v,
    }
}

fn reads_statement_clock(toks: &[ast::Tok]) -> bool {
    toks.iter()
        .any(|t| t.kind == ast::K::Word && t.up == "STATEMENT_TIMESTAMP")
}

const STATEMENT_CLOCK_DEFAULT: &str = "a default that reads statement_timestamp() is the start of the CALL when a routine inserts the row, not the time of the INSERT";

/// Compares statement `x` (side A) with `y` (side B) term by term.
#[allow(clippy::too_many_arguments)]
fn same_stmt(
    x: &[ast::Tok],
    y: &[ast::Tok],
    ua: &Unit,
    ub: &Unit,
    sa: &Schema,
    sb: &Schema,
    na: &str,
    nb: &str,
) -> Same {
    same_stmt_in(x, y, ua, ub, sa, sb, na, nb, false, false)
}

/// `same_stmt`; `stored` when the expressions' values are stored in a
/// column (computed columns), see `Canon::stored_values`; `script` when each
/// unit is read as a script's (`Canon::as_script`), as `table_pair` does for
/// the expressions of a table a routine creates.
#[allow(clippy::too_many_arguments)]
fn same_stmt_in(
    x: &[ast::Tok],
    y: &[ast::Tok],
    ua: &Unit,
    ub: &Unit,
    sa: &Schema,
    sb: &Schema,
    na: &str,
    nb: &str,
    stored: bool,
    script: bool,
) -> Same {
    let lowered = |toks: &[ast::Tok],
                   u: &Unit,
                   s: &Schema,
                   peer: &Schema,
                   other: &Unit|
     -> Result<(Term, Vec<Assumption>, Option<String>), String> {
        let (st, out) = ast::parse_stmt_output(toks, u.dialect)?;
        let mut c = Canon::new(u, s);
        if script {
            c = c.as_script();
        }
        c.fold_quoted = other.dialect == Dialect::Tsql;
        c.stored_values = stored;
        c.other = Some(other.dialect);
        c.peer = Some(peer);
        let t = match &out {
            Some(o) => c.output_stmt(&st, o)?,
            None => c.stmt(&st)?,
        };
        let columns = c.column_pairs(&t);
        let columns = join_reasons(columns, c.take_breaks());
        Ok((t, std::mem::take(&mut c.asm), columns))
    };
    let (tx, mut asms, cx) = match lowered(x, ua, sa, sb, ub) {
        Ok(v) => v,
        Err(e) => return Same::Unknown(format!("{na}: {e}")),
    };
    let (ty, by, cy) = match lowered(y, ub, sb, sa, ua) {
        Ok(v) => v,
        Err(e) => return Same::Unknown(format!("{nb}: {e}")),
    };
    let c = compare::compare_across(&tx, &ty, ua.dialect, ub.dialect);
    for s in by.into_iter().chain(c.assumptions) {
        if !asms.iter().any(|z| z.id == s.id) {
            asms.push(s);
        }
    }
    if c.mismatches.is_empty() {
        return match cx.or(cy) {
            Some(why) => Same::Unknown(why),
            None => Same::Yes(asms),
        };
    }
    let mut excluded = None;
    for m in &c.mismatches {
        if let Some((class, rule, witness)) = compare::explain(m, na, nb) {
            match compare::excluded_witness(m, &tx, &ty) {
                Some(why) => excluded = excluded.or(Some(why)),
                None => return Same::No(class, rule, witness),
            }
        }
    }
    let m = &c.mismatches[0];
    Same::Unknown(excluded.unwrap_or_else(|| {
        compare::describe_unknown(m, na, nb).unwrap_or_else(|| compare::mismatch_text(m))
    }))
}

/// Constraint names are scoped differently: T-SQL keeps every constraint
/// name, DEFAULT ones included, in `sys.objects` with the tables, unique per
/// schema (Msg 2714); PostgreSQL wants a constraint name unique per table,
/// and a PRIMARY KEY or UNIQUE name, which is also its index's name, unique
/// among the schema's tables and indexes.
/// A file that reuses a name where either side refuses it is not compared:
/// the other side may well accept it.
fn constraint_name_clashes(side: &Analyzed, u: &Unit, name: &str, out: &mut Outcome) {
    let d = side.dialect();
    let pg = d == sqldiff_syntax::Dialect::Postgres;
    let norm = |n: &table::Name| {
        if pg {
            Some(table::stored(n))
        } else {
            table::key(n, d).ok()
        }
    };
    // (schema, table, constraint name, names an index, offset)
    let mut named: Vec<(Option<String>, String, String, bool, usize)> = Vec::new();
    // Tables and indexes: relations of the schema.
    let mut relations: Vec<(Option<String>, String)> = Vec::new();
    // T-SQL: the names in `sys.objects` (tables and every named constraint).
    let mut objects: Vec<(Option<String>, String, usize)> = Vec::new();
    for (n, _) in &u.tables {
        let toks = ast::tokens(n);
        let Ok(t) = table::parse(&toks, d) else {
            continue;
        };
        let Ok((schema, tname)) = ddl::stored_key(&t.name, d) else {
            continue;
        };
        relations.push((schema.clone(), tname.clone()));
        if !pg {
            objects.push((
                schema.clone(),
                tname.clone(),
                toks.first().map_or(0, |t| t.off),
            ));
            // `CONSTRAINT n` anywhere in the table: keys, checks and the
            // column defaults, whose names the table's parse does not keep.
            for w in toks.windows(2) {
                if table::word(Some(&w[0]), "CONSTRAINT") {
                    if let Some(cn) = table::name_of(&w[1]).as_ref().and_then(norm) {
                        objects.push((schema.clone(), cn, w[1].off));
                    }
                }
            }
        }
        let keys = t.keys.iter().map(|k| (&k.name, true, k.off));
        let fks = t.fks.iter().map(|f| (&f.name, false, f.off));
        let checks = t.checks.iter().map(|c| (&c.name, false, c.off));
        for (cn, ix, off) in keys.chain(fks).chain(checks) {
            if let Some(cn) = cn.as_ref().and_then(norm) {
                named.push((schema.clone(), tname.clone(), cn, ix, off));
            }
        }
    }
    for (node, _) in &u.ddl {
        for parsed in ddl::parse_all(&ast::tokens(node), d) {
            match parsed {
                Ok(ddl::Ddl::Constraint(c)) => {
                    let (Ok((schema, tname)), Some(cn)) =
                        (ddl::stored_key(&c.table, d), norm(&c.name))
                    else {
                        continue;
                    };
                    let ix = matches!(c.added, ddl::Added::Key(_));
                    objects.push((schema.clone(), cn.clone(), c.off));
                    named.push((schema, tname, cn, ix, c.off));
                }
                Ok(ddl::Ddl::Default(x)) => {
                    if let (Ok((schema, _)), Some(cn)) =
                        (ddl::stored_key(&x.table, d), x.name.as_ref().and_then(norm))
                    {
                        objects.push((schema, cn, x.off));
                    }
                }
                Ok(ddl::Ddl::Index(ix)) => {
                    if let (Ok((schema, _)), Some(n)) =
                        (ddl::stored_key(&ix.table, d), norm(&ix.name))
                    {
                        relations.push((schema, n));
                    }
                }
                _ => {}
            }
        }
    }
    for (i, (schema, tname, cn, ix, off)) in named.iter().enumerate() {
        let others = || {
            named
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != i)
                .map(|(_, o)| o)
        };
        let why = if !pg {
            None
        } else if others().any(|o| o.0 == *schema && o.1 == *tname && o.2 == *cn) {
            Some("PostgreSQL refuses a second constraint of that name on the table")
        } else if *ix
            && (relations.contains(&(schema.clone(), cn.clone()))
                || others().any(|o| o.3 && o.0 == *schema && o.2 == *cn))
        {
            Some("a PRIMARY KEY or UNIQUE constraint's name is also its index's name, which PostgreSQL wants unique among the schema's tables and indexes")
        } else {
            None
        };
        if let Some(why) = why {
            out.unknown_reasons.push(format!(
                "{name} line {}: the constraint name {cn} is used again in this schema and is not compared: {why}",
                line_at(side, *off).start_line
            ));
        }
    }
    for (i, (schema, cn, off)) in objects.iter().enumerate() {
        if objects[..i].iter().any(|o| o.0 == *schema && o.1 == *cn) {
            out.unknown_reasons.push(format!(
                "{name} line {}: the name {cn} is used again in this schema and is not compared: T-SQL constraint names are unique per schema among its tables and constraints, so SQL Server refuses it (Msg 2714)",
                line_at(side, *off).start_line
            ));
        }
    }
}

/// The rest of the line from byte `off`, white space trimmed.
fn line_at(side: &Analyzed, off: usize) -> crate::model::Location {
    let text = &side.artifact.text;
    let off = off.min(text.len());
    let end = text[off..].find('\n').map_or(text.len(), |i| off + i);
    let end = off + text[off..end].trim_end().len();
    side.location(off, end.max(off + 1).min(text.len().max(off)))
}

/// The scripts' `CREATE TABLE` statements paired by the table they create,
/// in order: only when every statement reads, no side creates one name
/// twice, and the pairs keep both sides' order. `None` otherwise.
fn tables_by_name(a: &Analyzed, b: &Analyzed, ua: &Unit, ub: &Unit) -> Option<Vec<(usize, usize)>> {
    let keys = |side: &Analyzed, u: &Unit| -> Option<Vec<(Option<String>, String)>> {
        let ks = u
            .tables
            .iter()
            .map(|(n, _)| {
                table::created_name_any(&ast::tokens(n))
                    .and_then(|name| table::table_key(&name, side.dialect()))
                    .ok()
            })
            .collect::<Option<Vec<_>>>()?;
        let mut seen = std::collections::BTreeSet::new();
        ks.iter().all(|k| seen.insert(k.clone())).then_some(ks)
    };
    let (ka, kb) = (keys(a, ua)?, keys(b, ub)?);
    let pairs = crate::normalize::lcs_pairs(&ka, &kb);
    // Every name both sides create is paired: otherwise the order differs.
    let common = ka.iter().filter(|k| kb.contains(k)).count();
    (pairs.len() == common).then_some(pairs)
}

/// Compares the scripts' `CREATE TABLE` statements, in order (`table.rs`).
#[allow(clippy::too_many_arguments)]
fn tables(
    a: &Analyzed,
    b: &Analyzed,
    ua: &Unit,
    ub: &Unit,
    sa: &Schema,
    sb: &Schema,
    places: &mut Vec<Place>,
    out: &mut Outcome,
) {
    if ua.tables.is_empty() && ub.tables.is_empty() {
        return;
    }
    let (na, nb) = (side_name(a), side_name(b));
    let pairs: Vec<(usize, usize)> = if ua.tables.len() == ub.tables.len() {
        (0..ua.tables.len()).map(|i| (i, i)).collect()
    } else if let Some(pairs) = tables_by_name(a, b, ua, ub) {
        // A table one side does not create (a statement the conversion
        // did not convert) is not compared; the others meet their own
        // counterparts.
        for (side, u, name, is_a) in [(a, ua, &na, true), (b, ub, &nb, false)] {
            for (i, (node, _)) in u.tables.iter().enumerate() {
                if !pairs.iter().any(|p| if is_a { p.0 == i } else { p.1 == i }) {
                    out.unknown_reasons.push(format!(
                        "{name} line {}: a CREATE TABLE is not compared: the other side creates no table of that name",
                        side.line_of(node)
                    ));
                }
            }
        }
        pairs
    } else {
        for (side, u, name) in [(a, ua, &na), (b, ub, &nb)] {
            for (node, _) in &u.tables {
                out.unknown_reasons.push(format!(
                    "{name} line {}: a CREATE TABLE is not compared: the sides create {} and {} tables",
                    side.line_of(node),
                    ua.tables.len(),
                    ub.tables.len()
                ));
            }
        }
        return;
    };
    for (xa, pa, xb, pb) in pairs.iter().map(|&(i, j)| {
        let ((xa, pa), (xb, pb)) = (&ua.tables[i], &ub.tables[j]);
        (xa, pa, xb, pb)
    }) {
        let (la, lb) = (a.line_of(xa), b.line_of(xb));
        if pa != pb {
            // Decided once the data statements are paired (`Place`): the
            // trace must place both tables among the same statements.
            places.push(Place {
                x: xa.clone(),
                y: xb.clone(),
                reason: format!(
                    "{na} line {la}: the CREATE TABLE (and {nb} line {lb}) is not compared: it comes after {pa} data statement(s) on one side and {pb} on the other"
                ),
            });
        }
        let pair = TablePair {
            what: "the CREATE TABLE".into(),
            xa,
            xb,
            ta: ast::tokens(xa),
            tb: ast::tokens(xb),
            ddl: (xa.text().to_string(), xb.text().to_string()),
        };
        table_pair(a, b, ua, ub, sa, sb, &pair, out);
    }
}

/// Compares each T-SQL table variable with the temporary table it became
/// (`classify::table_variable_table` names it): PostgreSQL `DROP TABLE IF
/// EXISTS pg_temp.t` then `CREATE TEMP TABLE pg_temp.t (…)`, so each run
/// starts empty; Db2 for i `DECLARE GLOBAL TEMPORARY TABLE SESSION.t (…) ON
/// COMMIT PRESERVE ROWS NOT LOGGED ON ROLLBACK PRESERVE ROWS WITH REPLACE`,
/// which keeps its rows on rollback as a table variable does (V16). The
/// columns are compared as tables are; each must stand in the same place.
#[allow(clippy::too_many_arguments)]
fn table_vars(
    a: &Analyzed,
    b: &Analyzed,
    ua: &Unit,
    ub: &Unit,
    sa: &Schema,
    sb: &Schema,
    places: &mut Vec<Place>,
    out: &mut Outcome,
) {
    use ast::K;
    if ua.table_vars.is_empty()
        && ub.table_vars.is_empty()
        && ub.temp_drops.is_empty()
        && ua.temp_tables.is_empty()
        && ua.temp_table_drops.is_empty()
        && ub.temp_table_drops.is_empty()
    {
        return;
    }
    let (na, nb) = (side_name(a), side_name(b));
    let (da, db) = (a.dialect(), b.dialect());
    let cross = da == sqldiff_syntax::Dialect::Tsql
        && matches!(
            db,
            sqldiff_syntax::Dialect::Postgres | sqldiff_syntax::Dialect::Db2i
        );
    // Name parts after the leading keywords of a temporary table statement.
    let name_at = |ts: &[ast::Tok], i: usize| -> (Vec<String>, usize) {
        let mut parts = Vec::new();
        let mut j = i;
        while let Some(t) = ts.get(j) {
            if !matches!(t.kind, K::Word | K::Quoted) {
                break;
            }
            parts.push(t.text.to_lowercase());
            j += 1;
            if ts.get(j).is_some_and(|t| t.kind == K::Dot) {
                j += 1;
            } else {
                break;
            }
        }
        (parts, j)
    };
    let creation = |x: &SyntaxNode| -> (Vec<ast::Tok>, Vec<String>, usize) {
        let ts = ast::tokens(x);
        let start = if db == sqldiff_syntax::Dialect::Db2i {
            4
        } else {
            3
        };
        let (parts, j) = name_at(&ts, start);
        (ts, parts, j)
    };
    let temp_schema = if db == sqldiff_syntax::Dialect::Db2i {
        "session"
    } else {
        "pg_temp"
    };
    let mut used_b = vec![false; ub.table_vars.len()];
    let mut used_drop = vec![false; ub.temp_drops.len()];
    for (xa, _) in &ua.table_vars {
        let la = a.line_of(xa);
        let ta = ast::tokens(xa);
        let var = ta.get(1).map(|t| t.text.clone()).unwrap_or_default();
        let unknown = |out: &mut Outcome, why: String| {
            out.unknown_reasons.push(format!(
                "{na} line {la}: the table variable {var} is not compared: {why}"
            ));
        };
        if !cross {
            unknown(
                out,
                "only a table variable converted from T-SQL to PostgreSQL or Db2 for i is compared"
                    .into(),
            );
            continue;
        }
        let want =
            crate::classify::table_variable_table(ua.routine.as_deref(), &var).to_lowercase();
        let found = ub.table_vars.iter().enumerate().find(|(k, (xb, _))| {
            !used_b[*k] && creation(xb).1 == [temp_schema.to_string(), want.clone()]
        });
        let Some((k, (xb, pb))) = found else {
            unknown(
                out,
                format!("{nb} creates no temporary table {temp_schema}.{want}"),
            );
            continue;
        };
        used_b[k] = true;
        let lb = b.line_of(xb);
        // Created once, where the routine's own statements run: not in a
        // loop, a branch, or a block whose error handler would undo it.
        if let Some(x) = [(xa, &na), (xb, &nb)]
            .into_iter()
            .find(|(x, _)| !runs_once(x))
        {
            unknown(
                out,
                format!(
                    "{} declares it inside a branch, loop or error-handling block",
                    x.1
                ),
            );
            continue;
        }
        // Nothing on B uses the table before it is created: T-SQL accepts
        // no use of a table variable before its DECLARE.
        let start = usize::from(xb.text_range().start());
        // Its own drop just before the creation (the routine's other table
        // variables are dropped at the same place).
        let drop_at = ub.temp_drops.iter().find(|(d, p)| {
            let ts = ast::tokens(d);
            p == pb
                && d.text_range().end() <= xb.text_range().start()
                && ts.len() > 4
                && name_at(&ts, 4).0 == [temp_schema.to_string(), want.clone()]
        });
        let used_before = b
            .root
            .descendants_with_tokens()
            .filter_map(|e| e.into_token())
            .filter(|t| usize::from(t.text_range().end()) <= start)
            .filter(|t| {
                !drop_at.is_some_and(|(d, _)| d.text_range().contains_range(t.text_range()))
            })
            .any(|t| t.text().eq_ignore_ascii_case(&want));
        if used_before {
            unknown(
                out,
                format!("{nb} uses {want} before line {lb}, where it is created"),
            );
            continue;
        }
        let (tb, _, j) = creation(xb);
        let (Some(oa), Some(ob)) = (
            ta.iter().position(|t| t.kind == K::LParen),
            (j < tb.len() && tb[j].kind == K::LParen).then_some(j),
        ) else {
            unknown(out, "no column list".into());
            continue;
        };
        let (Ok(ca), Ok(cb)) = (table::close(&ta, oa), table::close(&tb, ob)) else {
            unknown(out, "unbalanced parentheses".into());
            continue;
        };
        if ta[ca + 1..].iter().any(|t| t.kind != K::Semi) {
            unknown(out, "options after the column list".into());
            continue;
        }
        let tail: Vec<&str> = tb[cb + 1..].iter().map(|t| t.up.as_str()).collect();
        if db == sqldiff_syntax::Dialect::Db2i {
            // Rows kept on commit and on rollback, emptied when run again (V16).
            const KEEP: [&str; 12] = [
                "ON", "COMMIT", "PRESERVE", "ROWS", "NOT", "LOGGED", "ON", "ROLLBACK", "PRESERVE",
                "ROWS", "WITH", "REPLACE",
            ];
            if tail != KEEP {
                unknown(out, format!("{nb} line {lb} does not declare the table ON COMMIT PRESERVE ROWS NOT LOGGED ON ROLLBACK PRESERVE ROWS WITH REPLACE, so its rows do not live as a table variable's do"));
                continue;
            }
        } else {
            if !tail.is_empty() {
                unknown(out, format!("{nb} line {lb} has options after the column list (ON COMMIT may empty or drop the table)"));
                continue;
            }
            let drop = ub.temp_drops.iter().enumerate().find(|(k, (d, p))| {
                let ts = ast::tokens(d);
                !used_drop[*k] && p == pb && ts.len() > 4 && {
                    let (parts, end) = name_at(&ts, 4);
                    end == ts.len() && parts == [temp_schema.to_string(), want.clone()]
                }
            });
            let Some((k, _)) = drop else {
                unknown(out, format!("{nb} line {lb} creates the temporary table without dropping it first, so a second run finds it (and its rows) still there"));
                continue;
            };
            used_drop[k] = true;
            // The ROLLBACKs that run on B: a T-SQL one with none in its place
            // (refused there) leaves both tables as they are.
            let routine = xb
                .ancestors()
                .find(|n| n.kind() == sqldiff_syntax::SyntaxKind::ROUTINE)
                .unwrap_or_else(|| b.root.clone());
            if crate::classify::rolls_back(&routine) {
                unknown(out, format!("{nb} rolls back, and a PostgreSQL ROLLBACK empties the temporary table where T-SQL keeps the table variable's rows"));
                continue;
            }
        }
        out.assume(asm::make(TABLE_VARIABLE));
        // Both as `CREATE TABLE schema.name (columns)`, named and placed at
        // the variable and at the temporary table's name.
        let name_off = (ta[1].off, tb[j - 1].off);
        let head = |off: usize| {
            let at = |mut t: ast::Tok| {
                t.off = off;
                t
            };
            vec![
                at(synth(K::Word, "CREATE")),
                at(synth(K::Word, "TABLE")),
                at(synth(K::Word, temp_schema)),
                at(synth(K::Dot, ".")),
                at(synth(K::Word, &want)),
            ]
        };
        let mut ca_toks = head(name_off.0);
        ca_toks.extend(ta[oa..=ca].iter().cloned());
        let mut cb_toks = head(name_off.1);
        cb_toks.extend(tb[ob..=cb].iter().cloned());
        let pair = TablePair {
            what: format!("the table variable {var}"),
            xa,
            xb,
            ddl: (ast_text(&ca_toks), ast_text(&cb_toks)),
            ta: ca_toks,
            tb: cb_toks,
        };
        table_pair(a, b, ua, ub, sa, sb, &pair, out);
    }
    // T-SQL `CREATE TABLE #t` against the PostgreSQL `CREATE TEMP TABLE t`
    // it became, and their DROPs.
    let mut used_drop_a = vec![false; ua.temp_table_drops.len()];
    let mut used_drop_b = vec![false; ub.temp_table_drops.len()];
    let drop_of = |side: &Analyzed, u: &Unit, n: &SyntaxNode| {
        lower::temp_table_drop(n, side.dialect(), &u.local_temps)
    };
    for (xa, pa) in &ua.temp_tables {
        let la = a.line_of(xa);
        let ta = ast::tokens(xa);
        let hash = ta.get(2).map(|t| t.text.clone()).unwrap_or_default();
        let unknown = |out: &mut Outcome, why: String| {
            out.unknown_reasons.push(format!(
                "{na} line {la}: the temporary table {hash} is not compared: {why}"
            ));
        };
        if db != sqldiff_syntax::Dialect::Postgres {
            unknown(
                out,
                "only a #temp table converted from T-SQL to PostgreSQL is compared".into(),
            );
            continue;
        }
        let want = hash.trim_start_matches('#').to_lowercase();
        if hash.starts_with("##") || want.is_empty() {
            unknown(out, "a global temporary table".into());
            continue;
        }
        let found = ub.table_vars.iter().enumerate().find(|(k, (xb, _))| {
            !used_b[*k] && {
                let p = creation(xb).1;
                p == [want.clone()] || p == [temp_schema.to_string(), want.clone()]
            }
        });
        let Some((k, (xb, pb))) = found else {
            unknown(out, format!("{nb} creates no temporary table {want}"));
            continue;
        };
        used_b[k] = true;
        let lb = b.line_of(xb);
        if pa != pb {
            places.push(Place {
                x: xa.clone(),
                y: xb.clone(),
                reason: format!("{na} line {la}: the temporary table {hash} is not compared: it comes after {pa} statement(s) on one side and {pb} on the other"),
            });
        }
        if let Some(x) = [(xa, &na), (xb, &nb)]
            .into_iter()
            .find(|(x, _)| !runs_once(x))
        {
            unknown(
                out,
                format!(
                    "{} creates it inside a branch, loop or error-handling block",
                    x.1
                ),
            );
            continue;
        }
        // The DROP of it on each side: one, run once, in the same place.
        let drops = |side: &Analyzed, u: &Unit| -> Vec<usize> {
            u.temp_table_drops
                .iter()
                .enumerate()
                .filter(|(_, (n, _))| drop_of(side, u, n).is_some_and(|(t, _)| t == want))
                .map(|(i, _)| i)
                .collect()
        };
        let (dxa, dxb) = (drops(a, ua), drops(b, ub));
        let routine = ua.kind != UnitKind::Script;
        let drop_ok = match (dxa.as_slice(), dxb.as_slice()) {
            ([], []) if !routine => Ok(None),
            ([], []) => Err(format!("neither side drops it: T-SQL drops it when the procedure ends, {nb} keeps it for the session, so a second call fails")),
            ([i], [j]) => {
                let (da_, db_) = (&ua.temp_table_drops[*i], &ub.temp_table_drops[*j]);
                let fa = drop_of(a, ua, &da_.0).map(|x| x.1);
                let fb = drop_of(b, ub, &db_.0).map(|x| x.1);
                if da_.1 != db_.1 {
                    places.push(Place {
                        x: da_.0.clone(),
                        y: db_.0.clone(),
                        reason: format!("{na} line {}: the DROP of the temporary table {hash} is not compared: it comes after {} statement(s) on one side and {} on the other", a.line_of(&da_.0), da_.1, db_.1),
                    });
                }
                if fa != fb {
                    Err("IF EXISTS on one DROP and not on the other".into())
                } else if !runs_once(&da_.0) || !runs_once(&db_.0) {
                    Err("a DROP of it sits inside a branch, loop or error-handling block".into())
                } else if da_.0.text_range().start() < xa.text_range().start()
                    || db_.0.text_range().start() < xb.text_range().start()
                {
                    Err("a DROP of it comes before its CREATE".into())
                } else {
                    Ok(Some((*i, *j)))
                }
            }
            _ => Err("it is dropped on one side only, or more than once".into()),
        };
        let drop_pair = match drop_ok {
            Ok(x) => x,
            Err(why) => {
                unknown(out, why);
                continue;
            }
        };
        // Leaving between CREATE and DROP skips the DROP on PostgreSQL only.
        let leaves = |side: &Analyzed, from: &SyntaxNode, to: Option<&SyntaxNode>| {
            let (s0, s1) = (
                from.text_range().end(),
                to.map(|t| t.text_range().start())
                    .unwrap_or(side.root.text_range().end()),
            );
            side.root
                .descendants_with_tokens()
                .filter_map(|e| e.into_token())
                .filter(|t| t.text_range().start() >= s0 && t.text_range().end() <= s1)
                .any(|t| {
                    matches!(
                        t.text().to_ascii_uppercase().as_str(),
                        "RETURN" | "GOTO" | "EXIT"
                    )
                })
        };
        if let Some((i, j)) = drop_pair {
            if leaves(a, xa, Some(&ua.temp_table_drops[i].0))
                || leaves(b, xb, Some(&ub.temp_table_drops[j].0))
            {
                unknown(
                    out,
                    "the routine can return between its CREATE and its DROP, which T-SQL's end-of-procedure drop covers and PostgreSQL's does not".into(),
                );
                continue;
            }
            used_drop_a[i] = true;
            used_drop_b[j] = true;
        }
        // Nothing on B uses the table before it is created.
        let start = usize::from(xb.text_range().start());
        let used_before = b
            .root
            .descendants_with_tokens()
            .filter_map(|e| e.into_token())
            .filter(|t| usize::from(t.text_range().end()) <= start)
            .any(|t| t.text().eq_ignore_ascii_case(&want));
        if used_before {
            unknown(
                out,
                format!("{nb} uses {want} before line {lb}, where it is created"),
            );
            continue;
        }
        let (tb, _, j) = creation(xb);
        let (Some(oa), Some(ob)) = (
            ta.iter().position(|t| t.kind == K::LParen),
            (j < tb.len() && tb[j].kind == K::LParen).then_some(j),
        ) else {
            unknown(out, "no column list".into());
            continue;
        };
        let (Ok(ca), Ok(cb)) = (table::close(&ta, oa), table::close(&tb, ob)) else {
            unknown(out, "unbalanced parentheses".into());
            continue;
        };
        if ta[ca + 1..].iter().any(|t| t.kind != K::Semi)
            || tb[cb + 1..].iter().any(|t| t.kind != K::Semi)
        {
            unknown(
                out,
                "options after the column list (ON COMMIT may empty or drop the table)".into(),
            );
            continue;
        }
        out.assume(asm::make(TEMP_TABLE));
        let name_off = (ta[2].off, tb[j - 1].off);
        let head = |off: usize| {
            let at = |mut t: ast::Tok| {
                t.off = off;
                t
            };
            vec![
                at(synth(K::Word, "CREATE")),
                at(synth(K::Word, "TABLE")),
                at(synth(K::Word, temp_schema)),
                at(synth(K::Dot, ".")),
                at(synth(K::Word, &want)),
            ]
        };
        let mut ca_toks = head(name_off.0);
        ca_toks.extend(ta[oa..=ca].iter().cloned());
        let mut cb_toks = head(name_off.1);
        cb_toks.extend(tb[ob..=cb].iter().cloned());
        let pair = TablePair {
            what: format!("the temporary table {hash}"),
            xa,
            xb,
            ddl: (ast_text(&ca_toks), ast_text(&cb_toks)),
            ta: ca_toks,
            tb: cb_toks,
        };
        table_pair(a, b, ua, ub, sa, sb, &pair, out);
    }
    for (side, u, used, name) in [(a, ua, &used_drop_a, &na), (b, ub, &used_drop_b, &nb)] {
        for (k, (x, _)) in u.temp_table_drops.iter().enumerate() {
            if !used[k] {
                out.unknown_reasons.push(format!(
                    "{name} line {}: a DROP of a temporary table is not covered by statement-level equivalence",
                    side.line_of(x)
                ));
            }
        }
    }
    for (k, (xb, _)) in ub.table_vars.iter().enumerate() {
        if !used_b[k] {
            out.unknown_reasons.push(format!(
                "{nb} line {}: a temporary table that is not a table variable of {na} is not covered by statement-level equivalence",
                b.line_of(xb)
            ));
        }
    }
    for (k, (xb, _)) in ub.temp_drops.iter().enumerate() {
        if !used_drop[k] {
            out.unknown_reasons.push(format!(
                "{nb} line {}: a DDL statement `DROP TABLE IF EXISTS` is not covered by statement-level equivalence",
                b.line_of(xb)
            ));
        }
    }
}

/// T-SQL: why a unique index or an added primary or unique key is not
/// compared, when a `CREATE TABLE` of its table anywhere in the file names a
/// partition scheme (`table::partition_columns`) whose column the key does
/// not hold: the index is built on the table's scheme by default, and SQL
/// Server refuses a unique index whose key lacks the partitioning column
/// (Msg 1908). One placed on a filegroup of its own is exempt, which this
/// does not use. A table of another file is not seen here: the catalog does
/// not record partitioning.
fn partitioned_without(side: &Analyzed, dd: &ddl::Ddl) -> Option<String> {
    let d = side.dialect();
    if d != Dialect::Tsql {
        return None;
    }
    let (table, cols): (&[table::Name], Vec<&table::Name>) = match dd {
        ddl::Ddl::Index(ix) if ix.unique => (&ix.table, ix.keys.iter().map(|k| &k.name).collect()),
        ddl::Ddl::Constraint(c) => match &c.added {
            ddl::Added::Key(k) => (&c.table, k.cols.iter().collect()),
            ddl::Added::Fk(_) => return None,
        },
        _ => return None,
    };
    let want = ddl::object_key(table, d).ok()?;
    for n in side.root.descendants() {
        if n.kind() != sqldiff_syntax::SyntaxKind::STATEMENT {
            continue;
        }
        let ts = ast::tokens(&n);
        let Ok(c) = table::created_name(&ts) else {
            continue;
        };
        if ddl::object_key(&c, d).ok().as_ref() != Some(&want) {
            continue;
        }
        if let Some(p) = table::partition_columns(&ts)
            .iter()
            .find(|p| !cols.iter().any(|k| k.text == p.text))
        {
            return Some(format!(
                "the file creates its table on a partition scheme, and the key does not hold the partitioning column {}: SQL Server refuses such a unique index",
                p.text
            ));
        }
    }
    None
}

/// Whether a T-SQL file gives the column of `sd` a default (or makes it an
/// identity) before `at`: in the CREATE TABLE of its table or an earlier
/// `ADD DEFAULT … FOR` it. `None` when that CREATE TABLE is not read.
fn default_before(side: &Analyzed, at: &SyntaxNode, sd: &ddl::SetDefault) -> Option<bool> {
    let d = side.dialect();
    let want = ddl::object_key(&sd.table, d).ok()?;
    let col = table::key(&sd.column, d).ok()?;
    for n in side.root.descendants() {
        if n.kind() != sqldiff_syntax::SyntaxKind::STATEMENT
            || n.text_range().start() >= at.text_range().start()
        {
            continue;
        }
        let ts = ast::tokens(&n);
        if let Ok(c) = table::created_name(&ts) {
            if ddl::object_key(&c, d).ok() != Some(want.clone()) {
                continue;
            }
            let t = table::parse(&ts, d).ok()?;
            let has = t.columns.iter().any(|c| {
                table::key(&c.name, d).ok().as_ref() == Some(&col)
                    && (c.default.is_some() || c.identity.is_some())
            });
            if has {
                return Some(true);
            }
        } else if let Ok(ddl::Ddl::Default(o)) = ddl::parse(&ts, d) {
            if ddl::object_key(&o.table, d).ok() == Some(want.clone())
                && table::key(&o.column, d).ok() == Some(col.clone())
            {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// Where `at` sits among the file's top-level statements (and routines)
/// that concern an object: `C` creates it, `D` drops it, `M` names it
/// otherwise (a run of these counts once), `X` is `at`'s own. For a schema
/// (`schema`), any statement naming the schema concerns it. `None` when the
/// object's name cannot be read.
fn object_events(
    side: &Analyzed,
    at: &SyntaxNode,
    name: &[table::Name],
    schema: bool,
) -> Option<String> {
    use ast::K;
    let d = side.dialect();
    let key = |n: &[table::Name]| -> Option<(Option<String>, String)> {
        if schema {
            let [s] = n else { return None };
            Some((None, table::key(s, d).ok()?))
        } else {
            ddl::object_key(n, d).ok()
        }
    };
    let want = key(name)?;
    let word = &want.1;
    let items: Vec<SyntaxNode> = cst::structural_children(&side.root)
        .into_iter()
        .flat_map(|n| {
            if n.kind() == sqldiff_syntax::SyntaxKind::BATCH {
                cst::structural_children(&n)
            } else {
                vec![n]
            }
        })
        .collect();
    let mut out = String::new();
    for it in &items {
        let c = if it.text_range().contains_range(at.text_range()) {
            'X'
        } else {
            let ts = ast::tokens(it);
            let names =
                |t: &ast::Tok| table::name_of(t).is_some_and(|n| n.text.eq_ignore_ascii_case(word));
            if !ts.iter().any(names) {
                continue;
            }
            // `CREATE … KIND name` / `DROP KIND [IF EXISTS] name` of the
            // object itself.
            let own = (|| {
                let verb = ts.first()?.up.clone();
                if verb != "CREATE" && verb != "DROP" {
                    return None;
                }
                let k = ts.iter().position(|t| {
                    t.kind == K::Word
                        && matches!(
                            t.up.as_str(),
                            "TABLE"
                                | "VIEW"
                                | "PROC"
                                | "PROCEDURE"
                                | "FUNCTION"
                                | "SEQUENCE"
                                | "SCHEMA"
                                | "TRIGGER"
                                | "TYPE"
                                | "INDEX"
                        )
                })?;
                if (ts[k].up == "SCHEMA") != schema || ts[k].up == "INDEX" {
                    return None;
                }
                let mut i = k + 1;
                if ts.get(i).is_some_and(|t| t.up == "IF") {
                    i += if ts.get(i + 1).is_some_and(|t| t.up == "NOT") {
                        3
                    } else {
                        2
                    };
                }
                let (n, _) = table::dotted(&ts, i).ok()?;
                (key(&n)? == want).then_some(if verb == "CREATE" { 'C' } else { 'D' })
            })();
            own.unwrap_or('M')
        };
        if !(c == 'M' && out.ends_with('M')) {
            out.push(c);
        }
    }
    out.contains('X').then_some(out)
}

/// A T-SQL `DROP TRIGGER` against the PostgreSQL `DROP TRIGGER … ON table`
/// and `DROP FUNCTION IF EXISTS f()` it became. PostgreSQL names the
/// table, T-SQL does not: side A's catalog must define the trigger once (or
/// alike every time) with one event, AFTER or FOR, on that table; side B's
/// must define the PostgreSQL trigger on that table for that event,
/// running `f`, which no other trigger runs. Neither file may create, drop
/// or otherwise name the trigger elsewhere, so the catalog's definition is
/// the one in force where the DROP runs.
fn trigger_drop(
    a: &Analyzed,
    b: &Analyzed,
    sa: &Schema,
    sb: &Schema,
    (na, x): (&SyntaxNode, &ddl::DropDef),
    (nb, y): (&SyntaxNode, &ddl::DropDef),
) -> Result<(), String> {
    use crate::catalog::Trigger;
    let (t, p) = match (x.dialect, y.dialect) {
        (Dialect::Tsql, Dialect::Postgres) => ((a, sa, na, x), (b, sb, nb, y)),
        (Dialect::Postgres, Dialect::Tsql) => ((b, sb, nb, y), (a, sa, na, x)),
        _ => return Err("only T-SQL against PostgreSQL is compared".into()),
    };
    let names = |parts: &[String], quoted: bool| -> Vec<table::Name> {
        parts
            .iter()
            .map(|s| table::Name {
                text: s.clone(),
                quoted,
            })
            .collect()
    };
    // The definitions read for a name; all alike, or none is trusted.
    let one = |defs: Vec<&Trigger>, what: &str| -> Result<Trigger, String> {
        let first = defs
            .first()
            .copied()
            .cloned()
            .ok_or_else(|| format!("no CREATE TRIGGER of it is in {what}'s catalog"))?;
        if defs.iter().any(|d| **d != first) {
            return Err(format!(
                "{what}'s catalog defines the trigger more than once, differently"
            ));
        }
        Ok(first)
    };
    // Side A: the T-SQL trigger.
    let (ts_name, ts_schema) = match t.3.name.as_slice() {
        [n] => (n, None),
        [s, n] => (n, Some(s.text.as_str())),
        _ => return Err("a trigger name with a database part".into()),
    };
    let cat_t = t.1.catalog().ok_or("no catalog for the T-SQL side")?;
    let def_t = one(
        cat_t
            .whole()
            .triggers_named(Dialect::Tsql, ts_schema, &ts_name.text),
        side_name(t.0).as_str(),
    )?;
    if def_t.instead || def_t.events.len() != 1 {
        return Err("the T-SQL trigger is INSTEAD OF or has several events".into());
    }
    let table_t = ddl::object_key(&names(&def_t.table, false), Dialect::Tsql)?;
    let table_p = ddl::object_key(&p.3.table, Dialect::Postgres)?;
    if table_t != table_p {
        return Err(format!(
            "the T-SQL trigger is on {}, the PostgreSQL DROP TRIGGER names {}",
            def_t.table.join("."),
            table::text_name(&p.3.table)
        ));
    }
    // Side B: the PostgreSQL trigger on that table, and its function.
    let cat_p = p.1.catalog().ok_or("no catalog for the PostgreSQL side")?;
    let pname = ddl::object_key(&p.3.name, Dialect::Postgres)?.1;
    let on_table = |d: &&Trigger| {
        ddl::object_key(&names(&d.table, true), Dialect::Postgres)
            .ok()
            .as_ref()
            == Some(&table_p)
    };
    let def_p = one(
        cat_p
            .whole()
            .triggers
            .iter()
            .filter(|d| d.name == pname)
            .filter(on_table)
            .collect(),
        side_name(p.0).as_str(),
    )?;
    if def_p.instead || def_p.events != def_t.events {
        return Err(format!(
            "the PostgreSQL trigger fires on {} and the T-SQL trigger on {}",
            def_p.events.join(", "),
            def_t.events.join(", ")
        ));
    }
    let func = def_p
        .function
        .clone()
        .ok_or("the PostgreSQL trigger's function is not known")?;
    let fkey = |n: &[table::Name]| ddl::object_key(n, Dialect::Postgres).ok();
    let dropped = p
        .3
        .function
        .as_ref()
        .ok_or("the PostgreSQL side does not drop the trigger's function, which stays behind (a later DROP SCHEMA then fails)")?;
    if fkey(dropped).is_none() || fkey(dropped) != fkey(&names(&func, true)) {
        return Err(format!(
            "the PostgreSQL side drops the function {}(), and the trigger runs {}()",
            table::text_name(dropped),
            func.join(".")
        ));
    }
    if cat_p.whole().triggers.iter().any(|d| {
        *d != def_p && d.function.as_ref().map(|f| fkey(&names(f, true))) == Some(fkey(dropped))
    }) {
        return Err("another PostgreSQL trigger runs the same function".into());
    }
    // Neither file names the trigger anywhere else.
    for (side, node, n) in [(t.0, t.2, ts_name), (p.0, p.2, &p.3.name[0])] {
        let own = |tok: &sqldiff_syntax::SyntaxToken| {
            node.text_range().contains_range(tok.text_range())
                || node.next_sibling().is_some_and(|f| {
                    side.dialect() == Dialect::Postgres
                        && f.text_range().contains_range(tok.text_range())
                })
        };
        let elsewhere = side
            .root
            .descendants_with_tokens()
            .filter_map(|e| e.into_token())
            .filter(|tok| !own(tok))
            .any(|tok| {
                matches!(
                    tok.kind(),
                    sqldiff_syntax::SyntaxKind::IDENT | sqldiff_syntax::SyntaxKind::QUOTED_IDENT
                ) && cst::unquote(tok.text()).eq_ignore_ascii_case(&n.text)
            });
        if elsewhere {
            return Err(format!(
                "{} also creates, drops or names the trigger {} elsewhere",
                side_name(side),
                n.text
            ));
        }
    }
    Ok(())
}

/// Whether `x` runs exactly once per run of its routine or script:
/// no enclosing branch, loop, handler or TRY/CATCH, and no enclosing block
/// with an EXCEPTION section (a PostgreSQL subtransaction that undoes it
/// before its handler runs).
/// Whether `x` sits in a routine's body (a DO block counts).
fn in_routine(x: &SyntaxNode) -> bool {
    x.ancestors()
        .any(|a| a.kind() == sqldiff_syntax::SyntaxKind::ROUTINE_BODY)
}

fn runs_once(x: &SyntaxNode) -> bool {
    use sqldiff_syntax::SyntaxKind as S;
    for a in x.ancestors().skip(1) {
        match a.kind() {
            S::ROUTINE_BODY | S::BATCH | S::SOURCE_FILE | S::ROUTINE => return true,
            S::BLOCK if a.children().any(|c| c.kind() == S::EXCEPTION_SECTION) => return false,
            S::IF_STMT
            | S::LOOP_STMT
            | S::CASE_STMT
            | S::BRANCH
            | S::TRY_CATCH
            | S::TRY_BLOCK
            | S::CATCH_BLOCK
            | S::EXCEPTION_SECTION
            | S::EXCEPTION_HANDLER
            | S::HANDLER => return false,
            _ => {}
        }
    }
    true
}

/// The table variable assumption the converter states (`ASM-TABLE-VARIABLE`).
const TEMP_TABLE: (&str, &str) = (
    "ASM-TEMP-TABLE",
    "A #temp table converted to a session-scoped temporary table is not created twice in one session: no temporary table of its name exists when the procedure creates it (T-SQL creates its own beside a caller's #t, PostgreSQL fails), and the procedure is not left by an error between creating and dropping it (T-SQL drops the table then, PostgreSQL keeps it)",
);

const TABLE_VARIABLE: (&str, &str) = (
    "ASM-TABLE-VARIABLE",
    "A table variable converted to a session- or job-scoped temporary table is not read after the batch that filled it, its routine is not re-entered while the table is in use, and on PostgreSQL no transaction is rolled back while it holds rows",
);

/// Two table definitions compared by `table_pair`: the statements, and the
/// `CREATE TABLE` tokens read from them.
struct TablePair<'n> {
    /// How the reasons name side A's statement.
    what: String,
    xa: &'n SyntaxNode,
    xb: &'n SyntaxNode,
    ta: Vec<ast::Tok>,
    tb: Vec<ast::Tok>,
    /// Each side's table as DDL, for the schema CHECK constraints read.
    ddl: (String, String),
}

/// Compares two table definitions column by column (`table.rs`), with their
/// defaults and CHECK constraints compared as expressions.
#[allow(clippy::too_many_arguments)]
fn table_pair(
    a: &Analyzed,
    b: &Analyzed,
    ua: &Unit,
    ub: &Unit,
    sa: &Schema,
    sb: &Schema,
    p: &TablePair,
    out: &mut Outcome,
) {
    use ast::K;
    let (na, nb) = (side_name(a), side_name(b));
    // A default or CHECK is evaluated by the statement that writes the row,
    // outside any routine body: a table a routine creates (a table variable)
    // has its expressions compared as a script's, not as PL/pgSQL statements.
    // `same_stmt_in(.., script = true)` reads each unit's kind as a script's
    // (`Canon::as_script`) without copying the unit: nothing else of the unit
    // differs, and `ua.dialect` and `ub.dialect` are the units' own.
    let same = |x: &[ast::Tok], y: &[ast::Tok], sa: &Schema, sb: &Schema, stored: bool| -> Same {
        let r = same_stmt_in(x, y, ua, ub, sa, sb, &na, &nb, stored, true);
        #[cfg(test)]
        view_tests::agrees_with_clone(x, y, ua, ub, sa, sb, &na, &nb, stored, &r);
        r
    };
    let (xa, xb) = (p.xa, p.xb);
    let (la, lb) = (a.line_of(xa), b.line_of(xb));
    let what = &p.what;
    let unknown = |out: &mut Outcome, why: String| {
        out.unknown_reasons.push(format!(
            "{na} line {la}: {what} (and {nb} line {lb}) is not compared: {why}"
        ));
    };
    let (ta, tb) = match (
        table::parse(&p.ta, a.dialect()),
        table::parse(&p.tb, b.dialect()),
    ) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(e), _) => {
            unknown(out, format!("{na}: {e}"));
            return;
        }
        (_, Err(e)) => {
            unknown(out, format!("{nb}: {e}"));
            return;
        }
    };
    let anchor = |n: &SyntaxNode| {
        crate::normalize::hash_strs(std::iter::once(n.text().to_string().as_str()))
    };
    let mut decided = true;
    let finding = |out: &mut Outcome,
                   rule: &str,
                   class: ChangeClass,
                   witness: String,
                   at: (usize, usize),
                   asms: Vec<String>| {
        out.findings.push(Finding {
            fingerprint: fingerprint(&FingerprintInput {
                object: &a.object,
                class,
                rule,
                anchor_a: &format!("{}:{}", anchor(xa), at.0),
                anchor_b: &format!("{}:{}", anchor(xb), at.1),
            }),
            rule: rule.to_string(),
            class,
            severity: class.default_severity(),
            verdict: Verdict::Different,
            witness,
            a: Some(line_at(a, at.0)),
            b: Some(line_at(b, at.1)),
            assumptions: asms,
        });
    };
    let mut asms: Vec<Assumption> = Vec::new();
    let add = |asms: &mut Vec<Assumption>, x: Assumption| {
        if !asms.iter().any(|y| y.id == x.id) {
            asms.push(x);
        }
    };
    let mut found = false;
    let sch = std::cell::OnceCell::new();
    let with_table = || {
        sch.get_or_init(|| {
            (
                sa.with_ddl(&p.ddl.0, a.dialect()),
                sb.with_ddl(&p.ddl.1, b.dialect()),
            )
        })
    };
    let pg = sqldiff_syntax::Dialect::Postgres;
    if a.dialect() == pg || b.dialect() == pg {
        let (sa2, sb2) = with_table();
        if let Err(e) = ta.case_check(sa2).and_then(|_| tb.case_check(sb2)) {
            unknown(out, e);
            return;
        }
    }
    for e in table::compare(&ta, &tb, &na, &nb) {
        match e {
            table::Event::Asm(x) => add(&mut asms, asm::make(x)),
            table::Event::Note(s) => {
                out.passed_over = true;
                out.normalize(s)
            }
            table::Event::Unknown(s) => {
                decided = false;
                unknown(out, s);
            }
            table::Event::Diff { rule, witness, at } => {
                found = true;
                let ids = asms.iter().map(|x| x.id.clone()).collect();
                finding(
                    out,
                    rule,
                    ChangeClass::Semantic,
                    format!("Tables (A line {la}, B line {lb}) differ: {witness}."),
                    at,
                    ids,
                );
            }
            table::Event::Default {
                col,
                a: ea,
                b: eb,
                at,
            } => {
                let select = |e: &[ast::Tok]| {
                    let mut v = vec![synth(K::Word, "SELECT")];
                    v.extend(e.iter().cloned());
                    v
                };
                let verdict = clock_default_not_proven(
                    same(&select(&ea), &select(&eb), sa, sb, false),
                    reads_statement_clock(&ea) || reads_statement_clock(&eb),
                );
                match verdict {
                    Same::Yes(xs) => xs.into_iter().for_each(|x| add(&mut asms, x)),
                    Same::No(class, rule, w) => {
                        found = true;
                        finding(
                            out,
                            rule,
                            class,
                            format!("Tables (A line {la}, B line {lb}) differ in the default of column {col}: {w}"),
                            at,
                            Vec::new(),
                        );
                    }
                    Same::Unknown(w) => {
                        decided = false;
                        unknown(
                            out,
                            format!("the defaults of column {col} were not shown equal: {w}"),
                        );
                    }
                }
            }
            table::Event::Computed {
                col,
                a: ea,
                b: eb,
                at,
            } => {
                let (sa2, sb2) = with_table();
                let select = |e: &[ast::Tok], name: &[ast::Tok]| {
                    let mut v = vec![synth(K::Word, "SELECT")];
                    v.extend(e.iter().cloned());
                    v.push(synth(K::Word, "FROM"));
                    v.extend(name.iter().cloned());
                    v
                };
                match same(
                    &select(&ea, &ta.name_toks),
                    &select(&eb, &tb.name_toks),
                    sa2,
                    sb2,
                    true,
                ) {
                    Same::Yes(xs) => xs.into_iter().for_each(|x| add(&mut asms, x)),
                    Same::No(class, rule, w) => {
                        found = true;
                        finding(
                            out,
                            rule,
                            class,
                            format!("Tables (A line {la}, B line {lb}) differ in the computed column {col}: {w}"),
                            at,
                            Vec::new(),
                        );
                    }
                    Same::Unknown(w) => {
                        decided = false;
                        unknown(
                            out,
                            format!("the computed column {col} was not shown equal: {w}"),
                        );
                    }
                }
            }
            table::Event::Check {
                what,
                a: ea,
                b: eb,
                at,
            } => {
                let (sa2, sb2) = with_table();
                // A check rejects the rows its predicate makes false:
                // those `WHERE NOT (predicate)` selects.
                let rejected = |e: &[ast::Tok], name: &[ast::Tok]| {
                    let mut v = vec![
                        synth(K::Word, "SELECT"),
                        synth(K::Num, "1"),
                        synth(K::Word, "FROM"),
                    ];
                    v.extend(name.iter().cloned());
                    v.push(synth(K::Word, "WHERE"));
                    v.push(synth(K::Word, "NOT"));
                    v.push(synth(K::LParen, "("));
                    v.extend(e.iter().cloned());
                    v.push(synth(K::RParen, ")"));
                    v
                };
                match same(
                    &rejected(&ea, &ta.name_toks),
                    &rejected(&eb, &tb.name_toks),
                    sa2,
                    sb2,
                    false,
                ) {
                    Same::Yes(xs) => xs.into_iter().for_each(|x| add(&mut asms, x)),
                    Same::No(class, rule, w) => {
                        found = true;
                        finding(
                            out,
                            rule,
                            class,
                            format!("Tables (A line {la}, B line {lb}) differ in the CHECK constraint `{what}`: {w}"),
                            at,
                            Vec::new(),
                        );
                    }
                    Same::Unknown(w) => {
                        decided = false;
                        unknown(
                            out,
                            format!("the CHECK constraint `{what}` was not shown equal: {w}"),
                        );
                    }
                }
            }
        }
    }
    for x in asms {
        out.assume(x);
    }
    if decided && !found {
        out.equal += 1;
        out.structural += 1;
    }
}

/// The facts of a key column from its table: a `CREATE TABLE` in the
/// file, else the catalog (when its name is not ambiguous there).
fn col_facts(
    side: &Analyzed,
    u: &Unit,
    schema: &Schema,
    table: &[table::Name],
    col: &str,
) -> Option<ddl::ColFacts> {
    let d = side.dialect();
    let want = ddl::stored_key(table, d).ok()?;
    for (node, _) in &u.tables {
        let Ok(t) = table::parse(&ast::tokens(node), d) else {
            continue;
        };
        if ddl::stored_key(&t.name, d).ok().as_ref() != Some(&want) {
            continue;
        }
        let c = table::column_by_key(&t, col)?;
        return Some(ddl::ColFacts {
            nullable: table::nullable(&t, c).ok()?,
            string: match c.ty {
                table::Ty::Str { fixed, .. } => Some(fixed),
                _ => None,
            },
        });
    }
    // A table an earlier segment of the script creates: used when exactly
    // one of them has the name (a name created twice has no one column list).
    let mut earlier = u.earlier_tables.iter().filter_map(|node| {
        let t = table::parse(&ast::tokens(node), d).ok()?;
        (ddl::stored_key(&t.name, d).ok().as_ref() == Some(&want)).then_some(t)
    });
    if let Some(t) = earlier.next() {
        if earlier.next().is_some() {
            return None;
        }
        let c = table::column_by_key(&t, col)?;
        return Some(ddl::ColFacts {
            nullable: table::nullable(&t, c).ok()?,
            string: match c.ty {
                table::Ty::Str { fixed, .. } => Some(fixed),
                _ => None,
            },
        });
    }
    let t = schema.table_exact(want.0.as_deref(), &want.1)?;
    let c = t.column(col)?;
    if c.collation.is_some() || matches!(c.ty.fam, schema::Fam::Other | schema::Fam::Binary) {
        return None;
    }
    Some(ddl::ColFacts {
        nullable: !c.not_null,
        string: match c.ty.fam {
            schema::Fam::Char => Some(true),
            schema::Fam::VarChar => Some(false),
            _ => None,
        },
    })
}

/// Compares the scripts' `CREATE INDEX`, `CREATE SEQUENCE` and `CREATE
/// SCHEMA` statements (`ddl.rs`), paired by kind and name.
#[allow(clippy::too_many_arguments)]
fn ddl_stmts(
    a: &Analyzed,
    b: &Analyzed,
    ua: &Unit,
    ub: &Unit,
    sa: &Schema,
    sb: &Schema,
    places: &mut Vec<Place>,
    out: &mut Outcome,
) {
    use ast::K;
    let (na, nb) = (side_name(a), side_name(b));
    constraint_name_clashes(a, ua, &na, out);
    constraint_name_clashes(b, ub, &nb, out);
    if ua.ddl.is_empty() && ub.ddl.is_empty() {
        return;
    }
    struct Stmt<'n> {
        node: &'n SyntaxNode,
        pos: usize,
        ddl: Result<ddl::Ddl, String>,
        key: Option<String>,
        /// How many constraints the statement adds at once (`ddl::split_adds`).
        adds: usize,
    }
    fn read<'n>(side: &Analyzed, u: &'n Unit) -> Vec<Stmt<'n>> {
        // PostgreSQL: the `DROP FUNCTION IF EXISTS f()` right after a DROP
        // TRIGGER is part of it (the trigger's function, checked against
        // the catalog in `trigger_drop`).
        let mut absorbed: Vec<usize> = Vec::new();
        let mut functions: Vec<Option<Vec<table::Name>>> = vec![None; u.ddl.len()];
        if side.dialect() == Dialect::Postgres {
            for (i, w) in u.ddl.windows(2).enumerate() {
                let ((n, _), (next, _)) = (&w[0], &w[1]);
                if cst::first_words(n, 2) != ["DROP", "TRIGGER"]
                    || n.next_sibling().as_ref() != Some(next)
                    || absorbed.contains(&i)
                {
                    continue;
                }
                if let Some(f) = ddl::trigger_function_drop(&ast::tokens(next)) {
                    functions[i] = Some(f);
                    absorbed.push(i + 1);
                }
            }
        }
        u.ddl
            .iter()
            .enumerate()
            .filter(|(i, _)| !absorbed.contains(i))
            .flat_map(|(i, (node, pos))| {
                let all = ddl::parse_all(&ast::tokens(node), side.dialect());
                let adds = all.len();
                all.into_iter().map(move |ddl| (i, node, pos, adds, ddl))
            })
            .map(|(i, node, pos, adds, mut ddl)| {
                if let Ok(ddl::Ddl::Drop(x)) = &mut ddl {
                    x.function = functions[i].clone();
                }
                // An index on a temporary table the unit created: named as
                // T-SQL names it (`#t`), so it pairs with the original.
                if let Ok(ddl::Ddl::Index(ix)) = &mut ddl {
                    if let [t] = ix.table.as_slice() {
                        if side.dialect() == sqldiff_syntax::Dialect::Postgres
                            && !t.quoted
                            && u.local_temps.contains(&t.text.to_lowercase())
                        {
                            ix.table = vec![table::Name {
                                text: format!("#{}", t.text),
                                quoted: false,
                            }];
                        }
                    }
                }
                let key = ddl.as_ref().ok().and_then(|x| ddl::pair_key(x).ok());
                Stmt {
                    node,
                    pos: *pos,
                    ddl,
                    key,
                    adds,
                }
            })
            .collect()
    }
    let (xs, ys) = (read(a, ua), read(b, ub));
    // What a statement whose name has no counterpart is paired by: its kind
    // (and an index's table), in order, when both sides have as many such.
    let group = |s: &Stmt| -> Option<String> {
        match s.ddl.as_ref().ok()? {
            ddl::Ddl::Index(i) => {
                let (sc, t) = ddl::object_key(&i.table, i.dialect).ok()?;
                Some(format!("index {}.{t}", sc.unwrap_or_default()))
            }
            x => Some(x.what().to_string()),
        }
    };
    let named = |s: &Stmt, other: &[Stmt]| {
        s.key
            .as_ref()
            .is_some_and(|k| other.iter().any(|o| o.key.as_ref() == Some(k)))
    };
    let mut renamed: Vec<(usize, usize)> = Vec::new();
    {
        let lx: Vec<usize> = (0..xs.len())
            .filter(|&i| xs[i].key.is_some() && !named(&xs[i], &ys))
            .collect();
        let ly: Vec<usize> = (0..ys.len())
            .filter(|&j| ys[j].key.is_some() && !named(&ys[j], &xs))
            .collect();
        let groups: std::collections::BTreeSet<String> =
            lx.iter().filter_map(|&i| group(&xs[i])).collect();
        for g in groups {
            let gx: Vec<usize> = lx
                .iter()
                .copied()
                .filter(|&i| group(&xs[i]).as_ref() == Some(&g))
                .collect();
            let gy: Vec<usize> = ly
                .iter()
                .copied()
                .filter(|&j| group(&ys[j]).as_ref() == Some(&g))
                .collect();
            if gx.len() == gy.len() {
                renamed.extend(gx.into_iter().zip(gy));
            }
        }
    }
    let is_renamed = |is_a: bool, i: usize| {
        renamed
            .iter()
            .any(|&(x, y)| if is_a { x == i } else { y == i })
    };
    let what_of = |s: &Stmt| -> String {
        match &s.ddl {
            Ok(x) => x.what().to_string(),
            Err(_) => cst::first_words(s.node, 2).join(" "),
        }
    };
    // Statements that cannot be paired: unread, or a name used twice.
    let count = |v: &[Stmt], k: &str| v.iter().filter(|s| s.key.as_deref() == Some(k)).count();
    for (side, v, other, name, is_a) in [(a, &xs, &ys, &na, true), (b, &ys, &xs, &nb, false)] {
        for (i, s) in v.iter().enumerate() {
            if is_renamed(is_a, i) {
                continue;
            }
            let why = match (&s.ddl, &s.key) {
                (Err(e), _) => e.clone(),
                (Ok(_), None) => "its name is not read".to_string(),
                (Ok(_), Some(k)) if count(v, k) > 1 => {
                    "the same object is created twice on this side".to_string()
                }
                (Ok(_), Some(k)) if count(other, k) == 0 => {
                    if other.iter().any(|o| o.key.is_none()) {
                        "it has no counterpart among the other side's statements that were read"
                            .to_string()
                    } else {
                        "it has no counterpart on the other side".to_string()
                    }
                }
                _ => continue,
            };
            out.unknown_reasons.push(format!(
                "{name} line {}: the {} is not compared: {why}",
                side.line_of(s.node),
                what_of(s)
            ));
        }
    }
    // Index names are schema objects outside T-SQL: two indexes of one
    // name, or an index named like a table of the file, fail there.
    for (side, v, u, name) in [(a, &xs, ua, &na), (b, &ys, ub, &nb)] {
        let d = side.dialect();
        if d == sqldiff_syntax::Dialect::Tsql {
            continue;
        }
        let mut seen: Vec<(Option<String>, String)> = u
            .tables
            .iter()
            .filter_map(|(n, _)| {
                let toks = ast::tokens(n);
                let t = table::parse(&toks, d).ok()?;
                ddl::stored_key(&t.name, d).ok()
            })
            .collect();
        for s in v.iter() {
            let Ok(ddl::Ddl::Index(ix)) = &s.ddl else {
                continue;
            };
            let Ok((schema, _)) = ddl::stored_key(&ix.table, d) else {
                continue;
            };
            let n = if d == sqldiff_syntax::Dialect::Postgres {
                table::stored(&ix.name)
            } else {
                let Ok(n) = table::key(&ix.name, d) else {
                    continue;
                };
                n
            };
            let k = (schema, n);
            if seen.contains(&k) {
                let loc = line_at(side, ix.off);
                let rule = "equiv.index-name-clash";
                let class = ChangeClass::Semantic;
                out.findings.push(Finding {
                    fingerprint: fingerprint(&FingerprintInput {
                        object: &a.object,
                        class,
                        rule,
                        anchor_a: &k.1,
                        anchor_b: &format!("{}", ix.off),
                    }),
                    rule: rule.to_string(),
                    class,
                    severity: class.default_severity(),
                    verdict: Verdict::Different,
                    witness: format!(
                        "{name} already has a table or index named {} in this schema, so its CREATE INDEX at line {} fails (relation already exists); T-SQL index names are only unique per table",
                        ix.name.text, loc.start_line
                    ),
                    a: (side.side == Side::A).then(|| loc.clone()),
                    b: (side.side == Side::B).then(|| loc.clone()),
                    assumptions: Vec::new(),
                });
            } else {
                seen.push(k);
            }
        }
    }
    let file_schemas = std::cell::OnceCell::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (i, x) in xs.iter().enumerate() {
        let Some(k) = &x.key else { continue };
        if count(&xs, k) != 1 || count(&ys, k) != 1 {
            continue;
        }
        let j = ys.iter().position(|y| y.key.as_ref() == Some(k)).unwrap();
        pairs.push((i, j));
    }
    pairs.extend(renamed.iter().copied());
    pairs.sort();
    for (i, j) in pairs {
        let (x, y) = (&xs[i], &ys[j]);
        let (Ok(dx), Ok(dy)) = (&x.ddl, &y.ddl) else {
            continue;
        };
        let (la, lb) = (a.line_of(x.node), b.line_of(y.node));
        let what = dx.what();
        let unknown = |out: &mut Outcome, why: String| {
            out.unknown_reasons.push(format!(
                "{na} line {la}: the {what} (and {nb} line {lb}) is not compared: {why}"
            ));
        };
        if x.adds != y.adds {
            unknown(
                out,
                format!(
                    "the ALTER TABLE adds {} constraint(s) at once on one side and {} on the other, so a failing one leaves different constraints behind",
                    x.adds, y.adds
                ),
            );
            continue;
        }
        if x.pos != y.pos {
            // Decided once the data statements are paired (`Place`).
            places.push(Place {
                x: x.node.clone(),
                y: y.node.clone(),
                reason: format!(
                    "{na} line {la}: the {what} (and {nb} line {lb}) is not compared: it comes after {} data statement(s) on one side and {} on the other",
                    x.pos, y.pos
                ),
            });
        }
        // An index or a constraint must follow its table on both sides when
        // the file creates it.
        let on_table = |dd: &ddl::Ddl| match dd {
            ddl::Ddl::Index(i) => Some(i.table.clone()),
            ddl::Ddl::Constraint(c) => Some(c.table.clone()),
            _ => None,
        };
        if let (Some(tx), Some(ty)) = (on_table(dx), on_table(dy)) {
            let before = |side: &Analyzed, u: &Unit, table: &[table::Name], at: &SyntaxNode| {
                let d = side.dialect();
                let want = ddl::stored_key(table, d).ok();
                u.tables.iter().any(|(n, _)| {
                    table::parse(&ast::tokens(n), d)
                        .ok()
                        .and_then(|t| ddl::stored_key(&t.name, d).ok())
                        == want
                        && n.text_range().start() > at.text_range().start()
                })
            };
            if before(a, ua, &tx, x.node) || before(b, ub, &ty, y.node) {
                unknown(
                    out,
                    format!("the file creates the table of the {what} after it on one side"),
                );
                continue;
            }
        }
        // A DROP or a table's default sits in the same place on both sides
        // among the file's statements that create, drop or name its object
        // (for a schema: anything in it).
        if let (ddl::Ddl::Drop(tx), ddl::Ddl::Drop(ty)) = (dx, dy) {
            if tx.kind == "TRIGGER" && ty.kind == "TRIGGER" {
                match trigger_drop(a, b, sa, sb, (x.node, tx), (y.node, ty)) {
                    Ok(()) => {}
                    Err(why) => {
                        unknown(out, why);
                        continue;
                    }
                }
            }
        }
        let target = |dd: &ddl::Ddl| match dd {
            ddl::Ddl::Default(x) => Some((x.table.clone(), false)),
            ddl::Ddl::Drop(x) if x.kind != "TRIGGER" => Some((x.name.clone(), x.kind == "SCHEMA")),
            _ => None,
        };
        if let (Some((nx, sx)), Some((ny, sy))) = (target(dx), target(dy)) {
            let ex = object_events(a, x.node, &nx, sx);
            let ey = object_events(b, y.node, &ny, sy);
            if ex.is_none() || ex != ey {
                unknown(
                    out,
                    "the file creates, drops or uses its object in another order around it on the two sides".into(),
                );
                continue;
            }
        }
        // SQL Server refuses a second default on a column (Msg 1781) where
        // PostgreSQL's SET DEFAULT replaces the one there.
        let second = [(a, x.node, dx), (b, y.node, dy)]
            .into_iter()
            .find_map(|(side, n, dd)| match dd {
                ddl::Ddl::Default(sd) if side.dialect() == Dialect::Tsql => {
                    match default_before(side, n, sd) {
                        Some(false) => None,
                        Some(true) => Some("the file already gives the column a default (or an identity) before it: SQL Server refuses a second default, PostgreSQL replaces it"),
                        None => Some("the file creates the column's table in a form not read, so whether the column has a default already is unknown"),
                    }
                }
                _ => None,
            });
        if let Some(why) = second {
            unknown(out, why.into());
            continue;
        }
        // A unique index or key on a table the file partitions is placed on
        // the table's scheme unless it says otherwise, and SQL Server then
        // wants the partitioning column in its key.
        let unaligned = [(a, dx), (b, dy)]
            .into_iter()
            .find_map(|(side, dd)| partitioned_without(side, dd));
        if let Some(why) = unaligned {
            unknown(out, why);
            continue;
        }
        // A TRUNCATE (or a routine's index or constraint) inside a branch,
        // loop or handler is placed by count only; and a row count read
        // after it may count it.
        if matches!(
            dx,
            ddl::Ddl::Truncate(_) | ddl::Ddl::Index(_) | ddl::Ddl::Constraint(_)
        ) && (matches!(dx, ddl::Ddl::Truncate(_)) || in_routine(x.node) || in_routine(y.node))
        {
            if !runs_once(x.node) || !runs_once(y.node) {
                unknown(out, "it sits inside a branch, loop or error handler".into());
                continue;
            }
            let counts = |side: &Analyzed| {
                side.root
                    .descendants_with_tokens()
                    .filter_map(|e| e.into_token())
                    .any(|t| {
                        let up = t.text().to_ascii_uppercase();
                        matches!(up.as_str(), "@@ROWCOUNT" | "ROWCOUNT_BIG" | "ROW_COUNT")
                    })
            };
            if counts(a) || counts(b) {
                unknown(
                    out,
                    "the file reads a row count, which the statement may set".into(),
                );
                continue;
            }
        }
        // PostgreSQL names are compared up to letter case only where no
        // other name differs from them only in case.
        let case_check = |side: &Analyzed, u: &Unit, s: &Schema, dd: &ddl::Ddl| {
            let d = side.dialect();
            if d != sqldiff_syntax::Dialect::Postgres {
                return Ok(());
            }
            let ddl::Ddl::Index(ix) = dd else {
                return ddl::case_check(dd, s);
            };
            let want = ddl::stored_key(&ix.table, d).ok();
            let file_table = u.tables.iter().find(|(n, _)| {
                table::parse(&ast::tokens(n), d)
                    .ok()
                    .and_then(|t| ddl::stored_key(&t.name, d).ok())
                    == want
            });
            let on_temp = || {
                // A routine's index on a temporary table it created
                // (`lower::temp_index`: an unquoted one-part name, which PostgreSQL
                // finds in `pg_temp` first): the names the index may use are
                // those of its one `CREATE TEMP TABLE name (…)`, read as a plain
                // table's. A name the unit creates twice has no one column list,
                // so nothing is added and a quoted name stays not compared.
                let temp = |p: &(Option<String>, String)| {
                    matches!(p.0.as_deref(), None | Some("pg_temp")).then(|| p.1.clone())
                };
                // The index reader above names such an index's table `#name`.
                let want = match &want {
                    Some((None, t)) => t.strip_prefix('#').map(str::to_string),
                    _ => None,
                };
                let mut made = u.table_vars.iter().filter_map(|(n, _)| {
                    let mut ts = ast::tokens(n);
                    if !matches!(ts.get(1).map(|t| t.up.as_str()), Some("TEMP" | "TEMPORARY")) {
                        return None;
                    }
                    ts.remove(1);
                    let t = table::parse(&ts, d).ok()?;
                    let name = temp(&ddl::stored_key(&t.name, d).ok()?);
                    (want.is_some() && name == want).then(|| {
                        ts.iter()
                            .map(|t| t.text.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                });
                match (made.next(), made.next()) {
                    (Some(text), None) => ddl::case_check(dd, &s.with_ddl(&text, d)),
                    _ => ddl::case_check(dd, s),
                }
            };
            match file_table {
                Some((n, _)) => ddl::case_check(dd, &s.with_ddl(&n.text().to_string(), d)),
                None => on_temp(),
            }
        };
        if let Err(e) = case_check(a, ua, sa, dx).and_then(|_| case_check(b, ub, sb, dy)) {
            unknown(out, e);
            continue;
        }
        // `GRANT … ON name` names a table in PostgreSQL; on the T-SQL side
        // it might as well be a function, a procedure or a sequence. Only a
        // table the file creates or the catalog has is compared.
        let grant_table = |side: &Analyzed, u: &Unit, s: &Schema, dd: &ddl::Ddl| {
            let ddl::Ddl::Grant(g) = dd else {
                return true;
            };
            let d = side.dialect();
            let Ok(want) = ddl::stored_key(&g.object, d) else {
                return false;
            };
            u.tables
                .iter()
                .map(|(n, _)| n)
                .chain(&u.earlier_tables)
                .any(|n| {
                    table::parse(&ast::tokens(n), d)
                        .ok()
                        .and_then(|t| ddl::stored_key(&t.name, d).ok())
                        .as_ref()
                        == Some(&want)
                })
                || s.table_exact(want.0.as_deref(), &want.1).is_some()
        };
        if !grant_table(a, ua, sa, dx) || !grant_table(b, ub, sb, dy) {
            unknown(
                out,
                "GRANT on an object that is not a table the file creates or the catalog has".into(),
            );
            continue;
        }
        let table_of = |d: &ddl::Ddl| match d {
            ddl::Ddl::Index(i) => Some((i.table.clone(), i.table_toks.clone())),
            ddl::Ddl::Constraint(c) => Some((c.table.clone(), c.table_toks.clone())),
            _ => None,
        };
        let (tx, ty) = (table_of(dx), table_of(dy));
        let facts = |is_a: bool, col: &str| -> Option<ddl::ColFacts> {
            if is_a {
                col_facts(a, ua, sa, &tx.as_ref()?.0, col)
            } else {
                col_facts(b, ub, sb, &ty.as_ref()?.0, col)
            }
        };
        let anchor = |n: &SyntaxNode| {
            crate::normalize::hash_strs(std::iter::once(n.text().to_string().as_str()))
        };
        let finding = |out: &mut Outcome,
                       rule: &str,
                       class: ChangeClass,
                       witness: String,
                       at: (usize, usize),
                       asms: Vec<String>| {
            out.findings.push(Finding {
                fingerprint: fingerprint(&FingerprintInput {
                    object: &a.object,
                    class,
                    rule,
                    anchor_a: &format!("{}:{}", anchor(x.node), at.0),
                    anchor_b: &format!("{}:{}", anchor(y.node), at.1),
                }),
                rule: rule.to_string(),
                class,
                severity: class.default_severity(),
                verdict: Verdict::Different,
                witness,
                a: Some(line_at(a, at.0)),
                b: Some(line_at(b, at.1)),
                assumptions: asms,
            });
        };
        let mut asms: Vec<Assumption> = Vec::new();
        let add = |asms: &mut Vec<Assumption>, x: Assumption| {
            if !asms.iter().any(|y| y.id == x.id) {
                asms.push(x);
            }
        };
        let (mut decided, mut found) = (true, false);
        for e in ddl::compare(dx, dy, &na, &nb, &facts) {
            match e {
                ddl::Event::Asm(x) => add(&mut asms, asm::make(x)),
                ddl::Event::Note(s) => {
                    out.passed_over = true;
                    out.normalize(s)
                }
                ddl::Event::Unknown(s) => {
                    decided = false;
                    unknown(out, s);
                }
                ddl::Event::Diff { rule, witness, at } => {
                    found = true;
                    let ids = asms.iter().map(|x| x.id.clone()).collect();
                    finding(
                        out,
                        rule,
                        ChangeClass::Semantic,
                        format!("Statements (A line {la}, B line {lb}) differ: {witness}."),
                        at,
                        ids,
                    );
                }
                ddl::Event::Default { a: ea, b: eb, at } => {
                    let select = |e: &[ast::Tok]| {
                        let mut v = vec![synth(K::Word, "SELECT")];
                        v.extend(e.iter().cloned());
                        v
                    };
                    let verdict = clock_default_not_proven(
                        same_stmt(&select(&ea), &select(&eb), ua, ub, sa, sb, &na, &nb),
                        reads_statement_clock(&ea) || reads_statement_clock(&eb),
                    );
                    match verdict {
                        Same::Yes(xs) => xs.into_iter().for_each(|x| add(&mut asms, x)),
                        Same::No(class, rule, w) => {
                            found = true;
                            finding(
                                out,
                                rule,
                                class,
                                format!("Column defaults (A line {la}, B line {lb}) differ: {w}"),
                                at,
                                Vec::new(),
                            );
                        }
                        Same::Unknown(w) => {
                            decided = false;
                            unknown(out, format!("the defaults were not shown equal: {w}"));
                        }
                    }
                }
                ddl::Event::Filter {
                    unique,
                    a: fa,
                    b: fb,
                    at,
                } => {
                    let (sa2, sb2) = file_schemas.get_or_init(|| {
                        (
                            sa.with_ddl(&a.artifact.text, a.dialect()),
                            sb.with_ddl(&b.artifact.text, b.dialect()),
                        )
                    });
                    // The rows an index covers: those its filter selects.
                    let covered = |e: &[ast::Tok], name: &[ast::Tok]| {
                        let mut v = vec![
                            synth(K::Word, "SELECT"),
                            synth(K::Num, "1"),
                            synth(K::Word, "FROM"),
                        ];
                        v.extend(name.iter().cloned());
                        v.push(synth(K::Word, "WHERE"));
                        v.extend(e.iter().cloned());
                        v
                    };
                    let (Some(tx), Some(ty)) = (&tx, &ty) else {
                        continue;
                    };
                    match same_stmt(
                        &covered(&fa, &tx.1),
                        &covered(&fb, &ty.1),
                        ua,
                        ub,
                        sa2,
                        sb2,
                        &na,
                        &nb,
                    ) {
                        Same::Yes(xs) => xs.into_iter().for_each(|x| add(&mut asms, x)),
                        Same::No(class, rule, w) if unique => {
                            found = true;
                            finding(
                                out,
                                rule,
                                class,
                                format!("Unique indexes (A line {la}, B line {lb}) cover different rows, so they reject different rows: {w}"),
                                at,
                                Vec::new(),
                            );
                        }
                        Same::No(_, _, w) => {
                            decided = false;
                            unknown(
                                out,
                                format!("the index filters cover different rows ({w}): this changes how fast statements run, not their results, and is not judged"),
                            );
                        }
                        Same::Unknown(w) => {
                            decided = false;
                            unknown(out, format!("the index filters were not shown equal: {w}"));
                        }
                    }
                }
            }
        }
        for x in asms {
            out.assume(x);
        }
        if decided && !found {
            out.equal += 1;
            out.structural += 1;
        }
    }
}

/// A T-SQL RAISERROR of severity 11 to 18 outside TRY: T-SQL goes on after
/// it even under XACT_ABORT ON and in a CATCH block (SQL Server 2022),
/// where PL/pgSQL stops at `RAISE EXCEPTION`. When `error_continues` leaves
/// the error path to other checks (a CATCH, XACT_ABORT ON, statements not
/// lowered), nothing compares what runs after such an error: a RAISERROR
/// with anything after it (or in a loop around it) is not compared.
fn raise_continues(
    tside: &Analyzed,
    oside: &Analyzed,
    t: &Unit,
    items: &[Item],
    out: &mut Outcome,
) {
    use sqldiff_syntax::SyntaxKind;
    let range = cst::sig_range;
    let mut later: Vec<(usize, usize)> = items
        .iter()
        .filter(|it| !is_ctl(it) && !(it.term.is("return") && it.term.kids().is_empty()))
        .filter_map(|it| it.nodes.first().map(range))
        .collect();
    later.extend(
        t.calls
            .iter()
            .chain(&t.dynamic)
            .map(|(n, _)| range(n))
            .chain(t.uncovered.iter().map(|(n, _)| range(n)))
            .chain(
                t.ddl
                    .iter()
                    .chain(&t.temp_tables)
                    .chain(&t.temp_table_drops)
                    .map(|(n, _)| range(n)),
            ),
    );
    let mut seen = Vec::new();
    for it in items {
        let Some(node) = it.nodes.first() else {
            continue;
        };
        if !it.term.is("raise-error")
            || it.err.is_some()
            || seen.contains(node)
            || node.ancestors().any(|n| n.kind() == SyntaxKind::TRY_BLOCK)
        {
            continue;
        }
        seen.push(node.clone());
        let own = range(node);
        // What a loop around it runs again.
        let lp = node
            .ancestors()
            .find(|n| n.kind() == SyntaxKind::LOOP_STMT)
            .map(|n| range(&n));
        let runs_after = |r: &(usize, usize)| {
            *r != own && (r.0 >= own.1 || lp.is_some_and(|l| l.0 <= r.0 && r.1 <= l.1))
        };
        if later.iter().any(runs_after) {
            let tname = side_name(tside);
            out.unknown_reasons.push(format!(
                "{tname} line {}: after this RAISERROR error {tname} goes on with the next statement (RAISERROR does not honour XACT_ABORT, and outside TRY nothing catches it), where {} stops at the error: what runs after it is not compared",
                tside.line_of(node),
                side_name(oside)
            ));
        }
    }
}

/// T-SQL keeps executing a procedure after a statement fails (unless
/// XACT_ABORT is on or a CATCH rethrows); PostgreSQL and Db2 for i stop at
/// the error. Any later statement with an effect then runs on one side only.
fn error_continues(
    a: &Analyzed,
    b: &Analyzed,
    ua: &Unit,
    ub: &Unit,
    ia: &[Item],
    ib: &[Item],
    out: &mut Outcome,
) {
    use sqldiff_syntax::Dialect::Tsql;
    let (t_is_a, t, items, tside, oside) = match (ua.dialect, ub.dialect) {
        (Tsql, d) if d != Tsql => (true, ua, ia, a, b),
        (d, Tsql) if d != Tsql => (false, ub, ib, b, a),
        _ => return,
    };
    // Error handlers on either side (uncovered) and statements that were not
    // lowered leave the error path to other checks.
    let o = if t_is_a { ub } else { ua };
    // Plain script statements on the other side run one by one: the client
    // decides whether the script goes on (the behaviour model's business).
    if !o.in_block || !matches!(t.kind, UnitKind::Proc | UnitKind::Script) {
        return;
    }
    if t.stops_on_error
        || t.catches
        || o.catches
        || !t.uncovered.is_empty()
        || !o.uncovered.is_empty()
        || items.iter().any(|it| it.err.is_some())
    {
        raise_continues(tside, oside, t, items, out);
        return;
    }
    let out_param = |s: &Term| {
        s.is("sym")
            && s.kid(0)
                .and_then(Term::atom)
                .and_then(|v| v.strip_prefix('p'))
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| t.params.get(i - 1))
                .is_some_and(|p| p.out)
    };
    let effect = |x: &Term| -> bool {
        if x.is("assign") {
            // Only an OUTPUT parameter is visible to the caller.
            return x.kid(0).is_some_and(out_param);
        }
        !(x.is("return") && x.kids().is_empty())
    };
    // An item lifted from several statements (INSERT; SET @id =
    // SCOPE_IDENTITY()) continues inside itself: the INSERT can fail and the
    // assignment still runs.
    let inner = |it: &Item| {
        it.nodes.len() > 1
            && (it.term.is("return")
                || it
                    .term
                    .kid(2)
                    .is_some_and(|k| k.is("into") && k.kid(0).is_some_and(out_param)))
    };
    // Data statements, IF and loop markers and calls in order: a call can
    // fail, and it has an effect (the procedure's, or the comment). A call
    // inside an IF or loop stands where its marker is.
    #[derive(Clone, Copy)]
    enum E {
        Item(usize),
        Call(usize),
        Dyn(usize),
        Ddl(usize),
    }
    // DDL compared on its own (TRUNCATE, a #temp table, its index and DROP)
    // fails and changes what it changes like a call.
    let ddls: Vec<SyntaxNode> = if t.kind == UnitKind::Proc {
        t.ddl
            .iter()
            .chain(&t.temp_tables)
            .chain(&t.temp_table_drops)
            .map(|(n, _)| n.clone())
            .collect()
    } else {
        Vec::new()
    };
    let call_of = |it: &Item| {
        t.calls
            .iter()
            .position(|(n, _)| it.term.is("ctl-call") && it.nodes.first() == Some(n))
    };
    // An END stands where its IF or loop ends.
    let at = |it: &Item| {
        it.nodes.first().map_or(0, |n| {
            if it.term.is("ctl-end") {
                cst::sig_range(n).1
            } else {
                cst::sig_range(n).0
            }
        })
    };
    let marked: Vec<usize> = items.iter().filter_map(call_of).collect();
    let mut seq: Vec<(usize, E)> = items
        .iter()
        .enumerate()
        .map(|(i, it)| (at(it), call_of(it).map_or(E::Item(i), E::Call)))
        .chain(
            t.calls
                .iter()
                .enumerate()
                // Inside a procedure; how a script goes on after a failed
                // statement depends on the client running it.
                .filter(|(_, (_, at))| at.outside.is_none() && t.kind == UnitKind::Proc)
                .filter(|(i, _)| !marked.contains(i))
                .map(|(i, (n, _))| (cst::sig_range(n).0, E::Call(i))),
        )
        // Dynamic SQL fails like a call and changes what its text changes.
        .chain(
            t.dynamic
                .iter()
                .enumerate()
                .filter(|_| t.kind == UnitKind::Proc)
                .map(|(i, (n, _))| (cst::sig_range(n).0, E::Dyn(i))),
        )
        .chain(
            ddls.iter()
                .enumerate()
                .map(|(i, n)| (cst::sig_range(n).0, E::Ddl(i))),
        )
        .collect();
    seq.sort_by_key(|x| x.0);
    // Calls inside a script's IF or loop are not in `seq` as effects.
    if t.kind != UnitKind::Proc {
        seq.retain(|(_, e)| matches!(e, E::Item(_)));
    }
    let head = |e: E| match e {
        E::Item(i) => items[i].term.head(),
        E::Call(_) | E::Dyn(_) | E::Ddl(_) => "call",
    };
    let is_effect = |e: E| match e {
        E::Item(i) => !is_ctl(&items[i]) && effect(&items[i].term),
        E::Call(_) | E::Dyn(_) | E::Ddl(_) => true,
    };
    // The END of each IF, ELSE and WHILE marker, and each END's opener.
    let mut close = vec![usize::MAX; seq.len()];
    let mut opener = vec![usize::MAX; seq.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (k, (_, e)) in seq.iter().enumerate() {
        match head(*e) {
            "ctl-if" | "ctl-while" | "ctl-try" | "ctl-block" => stack.push(k),
            "ctl-else" | "ctl-catch" => {}
            "ctl-end" => {
                if let Some(o) = stack.pop() {
                    opener[k] = o;
                    close[o] = k;
                }
            }
            _ => {}
        }
    }
    for k in 0..seq.len() {
        if matches!(head(seq[k].1), "ctl-else" | "ctl-catch") {
            close[k] = (k..seq.len())
                .find(|&e| head(seq[e].1) == "ctl-end" && opener[e] < k)
                .unwrap_or(usize::MAX);
        }
    }
    // What runs after the statement at `p` fails and the routine goes on:
    // the first effect sure to run (no IF, loop or jump decides it), else
    // the first effect that may run.
    enum Next {
        Sure(usize),
        Maybe(usize),
        None,
    }
    let after = |p: usize, maybe_only: bool| -> Next {
        let mut depth = 0usize;
        let mut unsure = maybe_only;
        let mut maybe = None;
        let mut k = p + 1;
        while k < seq.len() {
            let e = seq[k].1;
            match head(e) {
                "ctl-if" | "ctl-while" | "ctl-try" | "ctl-block" => depth += 1,
                // The branch around `p` ends: skip the ELSE branches.
                "ctl-else" | "ctl-catch" if depth == 0 => {
                    k = close[k];
                    continue;
                }
                "ctl-end" if depth > 0 => depth -= 1,
                "ctl-end" => {
                    // The loop around `p` goes round again: what it ran
                    // before `p` may run again, and it may never end.
                    let o = opener[k];
                    if o != usize::MAX && head(seq[o].1) == "ctl-while" {
                        if let Some(x) = (o + 1..p).find(|&x| is_effect(seq[x].1)) {
                            maybe = maybe.or(Some(x));
                        }
                        unsure = true;
                    }
                }
                "ctl-break" | "ctl-continue" | "ctl-exit" => unsure = true,
                "return" => {
                    if is_effect(e) {
                        if depth == 0 && !unsure {
                            return Next::Sure(k);
                        }
                        maybe = maybe.or(Some(k));
                    }
                    if depth == 0 && !unsure {
                        break;
                    }
                    unsure = true;
                }
                _ if is_effect(e) => {
                    if depth == 0 && !unsure {
                        return Next::Sure(k);
                    }
                    maybe = maybe.or(Some(k));
                }
                _ => {}
            }
            k += 1;
        }
        maybe.map_or(Next::None, Next::Maybe)
    };
    let mut first_maybe = None;
    let mut found = None;
    for (i, &(_, e)) in seq.iter().enumerate() {
        if let E::Item(k) = e {
            if inner(&items[k]) {
                found = Some((i, i));
                break;
            }
            match items[k].term.head() {
                // These cannot fail; a call marker's call is in `seq`.
                "ctl-else" | "ctl-catch" | "ctl-end" | "ctl-break" | "ctl-continue"
                | "ctl-block" | "ctl-exit" | "ctl-call" => continue,
                _ => {}
            }
            if items[k].nodes.len() == 1 && script::cannot_fail(t, &items[k].nodes[0]) {
                continue;
            }
            // The IF of a RAISERROR's severity variable compares an int
            // with 10 (`Canon::message` refuses another type).
            if items[k].term.is("ctl-if") && lower::severity_if(&items[k].nodes[0]) {
                continue;
            }
        }
        // Where a failing IF or WHILE condition goes on is not modelled.
        let cond = matches!(head(e), "ctl-if" | "ctl-while" | "ctl-try");
        match after(i, cond) {
            Next::Sure(j) => {
                found = Some((i, j));
                break;
            }
            Next::Maybe(j) => {
                first_maybe = first_maybe.or(Some((i, j)));
            }
            Next::None => {}
        }
    }
    let Some((i, j)) = found else {
        if let Some((i, j)) = first_maybe {
            let line_of = |e: E| match e {
                E::Item(k) => line(tside, &items[k].nodes),
                E::Call(k) => tside.line_of(&t.calls[k].0),
                E::Dyn(k) => tside.line_of(&t.dynamic[k].0),
                E::Ddl(k) => tside.line_of(&ddls[k]),
            };
            let tname = side_name(tside);
            let oname = side_name(oside);
            out.unknown_reasons.push(format!(
                "{tname} line {}: if this statement fails, {tname} reports the error and goes on (no SET XACT_ABORT ON or rethrowing CATCH), and the statement at line {} may run after it, where {oname} stops at the error: not compared",
                line_of(seq[i].1),
                line_of(seq[j].1)
            ));
        }
        return;
    };
    let nodes = |e: E| -> Vec<SyntaxNode> {
        match e {
            E::Item(k) => items[k].nodes.clone(),
            E::Call(k) => vec![t.calls[k].0.clone()],
            E::Dyn(k) => vec![t.dynamic[k].0.clone()],
            E::Ddl(k) => vec![ddls[k].clone()],
        }
    };
    let (xn, yn) = (nodes(seq[i].1), nodes(seq[j].1));
    let lx = location(tside, &xn[..1]);
    let ly = location(tside, &yn[yn.len() - 1..]);
    let tname = side_name(tside);
    let oname = side_name(oside);
    let witness = format!(
        "If the statement at {tname} line {} fails, {tname} reports the error and continues with line {} (no SET XACT_ABORT ON or rethrowing CATCH); {oname} stops at the error.",
        lx.start_line, ly.start_line
    );
    let asm = Assumption::default(
        "ASM-TSQL-CALLER-XACT-ABORT-OFF",
        "The caller's XACT_ABORT setting is OFF",
    );
    let rule = "equiv.error-continues";
    let class = ChangeClass::Transactional;
    let anchor_text = match seq[i].1 {
        E::Item(k) => items[k].term.to_string(),
        E::Call(_) | E::Dyn(_) | E::Ddl(_) => xn[0].text().to_string(),
    };
    let anchor = crate::normalize::hash_strs(std::iter::once(anchor_text.as_str()));
    out.findings.push(Finding {
        fingerprint: fingerprint(&FingerprintInput {
            object: &a.object,
            class,
            rule,
            anchor_a: if t_is_a { &anchor } else { "" },
            anchor_b: if t_is_a { "" } else { &anchor },
        }),
        rule: rule.to_string(),
        class,
        severity: class.default_severity(),
        verdict: Verdict::Different,
        witness,
        a: t_is_a.then(|| lx.clone()),
        b: (!t_is_a).then(|| lx.clone()),
        assumptions: vec![asm.id.clone()],
    });
    out.assume(asm);
}

/// Compares whose privileges the statements run with. Matching contexts
/// still need an assumption about the privileges themselves; an owner's
/// context against a caller's is a difference for any caller that may run
/// the routine but not touch its tables, the usual reason for the option.
fn security(a: &Analyzed, b: &Analyzed, ua: &Unit, ub: &Unit, touches: bool, out: &mut Outcome) {
    use lower::Security::{Caller, Naming, Owner};
    use sqldiff_syntax::Dialect::Tsql;
    let routine = |u: &Unit| !matches!(u.kind, UnitKind::View | UnitKind::Script);
    if !routine(ua) || !routine(ub) {
        return;
    }
    let tsql = ua.dialect == Tsql || ub.dialect == Tsql;
    let (na, nb) = (side_name(a), side_name(b));
    let cite = |u: &Unit| match &u.security_cite {
        Some((text, _)) => text.clone(),
        None => match (u.dialect, u.security) {
            (_, Naming) => "no SET OPTION USRPRF".to_string(),
            (Tsql, _) => "EXECUTE AS CALLER, the default".to_string(),
            _ => "SECURITY INVOKER, the default".to_string(),
        },
    };
    // Privileges matter only to statements that use tables.
    match (ua.security, ub.security) {
        _ if ua.security == ub.security && !touches => {}
        (Caller, Caller) => {
            if tsql {
                out.assume(asm::make(asm::OWNERSHIP_CHAIN));
            }
        }
        (Owner, Owner) => out.assume(asm::make(asm::OWNER_PRIVILEGES)),
        (Naming, Caller) | (Caller, Naming) if !touches => {}
        (Naming, Caller) | (Caller, Naming) => {
            out.assume(asm::make(asm::DB2_USRPRF_USER));
            if tsql {
                out.assume(asm::make(asm::OWNERSHIP_CHAIN));
            }
        }
        (Naming, Owner) | (Owner, Naming) => {
            let (owner, oname) = if ua.security == Owner {
                (ua, &na)
            } else {
                (ub, &nb)
            };
            out.unknown_reasons.push(format!(
                "{oname} runs with the owner's privileges ({}) and the Db2 for i side states no SET OPTION USRPRF, so its authority depends on the naming convention it was created with",
                cite(owner)
            ));
        }
        (Owner, Caller) | (Caller, Owner) => {
            let owner_is_a = ua.security == Owner;
            let (owner, caller, oname, cname) = if owner_is_a {
                (ua, ub, &na, &nb)
            } else {
                (ub, ua, &nb, &na)
            };
            if caller.dialect == Tsql {
                out.unknown_reasons.push(format!(
                    "{oname} runs with the owner's privileges ({}); {cname} checks the caller's ({}) except along T-SQL ownership chains, so which calls fail a permission check depends on who owns the objects",
                    cite(owner),
                    cite(caller)
                ));
                return;
            }
            let witness = format!(
                "A caller that may run the routine but holds no privileges of its own on the objects it uses: {oname} runs the statements with the owner's privileges ({}) and succeeds, {cname} checks the caller's privileges ({}) and fails with a permission error. Functions that report the current user differ too.",
                cite(owner),
                cite(caller)
            );
            let loc = |side: &Analyzed, u: &Unit| {
                let (s, e) = u.security_cite.as_ref().map(|c| c.1).unwrap_or(u.header_at);
                side.location(s, e)
            };
            let rule = "equiv.security-context";
            let class = ChangeClass::Semantic;
            out.findings.push(Finding {
                fingerprint: fingerprint(&FingerprintInput {
                    object: &a.object,
                    class,
                    rule,
                    anchor_a: &format!("{:?}", ua.security),
                    anchor_b: &format!("{:?}", ub.security),
                }),
                rule: rule.to_string(),
                class,
                severity: class.default_severity(),
                verdict: Verdict::Different,
                witness,
                a: Some(loc(a, ua)),
                b: Some(loc(b, ub)),
                assumptions: Vec::new(),
            });
        }
        (Naming, Naming) => {}
    }
}

/// A T-SQL procedure that returns one result set against the PL/pgSQL
/// function RETURNS TABLE it became (Davy's decision of 2026-10-30): `None`
/// for any other pair of units. Comparable only when each side returns its
/// rows from one statement that runs exactly once whenever the routine gets
/// that far, after no RETURN, and the procedure has no OUTPUT parameters
/// (the function has no other way to hand values back). Two result sets
/// would reach a T-SQL client apart, where RETURN QUERY appends rows to one;
/// a run that ends before the statement sends no result set, where the
/// function returns no rows.
fn result_set_function(ua: &Unit, ub: &Unit, na: &str, nb: &str) -> Option<Result<(), String>> {
    let (p, f, np, nf) = match (ua.kind, ub.kind) {
        (UnitKind::Proc, UnitKind::TableFn) => (ua, ub, na, nb),
        (UnitKind::TableFn, UnitKind::Proc) => (ub, ua, nb, na),
        _ => return None,
    };
    if p.dialect != Dialect::Tsql || f.dialect != Dialect::Postgres || f.sql_body {
        return None;
    }
    let one = |u: &Unit, name: &str, what: &str| {
        match u.results.as_slice() {
        [r] if r.top && !r.after_return => Ok(()),
        [r] if !r.top => Err(format!(
            "{name} returns its {what} from inside an IF, a loop or error handling; a procedure becomes a function RETURNS TABLE only when that statement runs exactly once"
        )),
        [_] => Err(format!(
            "{name} may RETURN before its {what}: a T-SQL client then gets no result set, a function caller no rows"
        )),
        [] => Err(format!("{name} returns no {what}")),
        _ => Err(format!(
            "{name} has several statements that return rows: T-SQL sends each as its own result set, RETURN QUERY appends them to one"
        )),
    }
    };
    Some((|| {
        if p.params.iter().any(|x| x.out) {
            return Err(format!(
                "{np} has OUTPUT parameters and {nf} is a function RETURNS TABLE; calling conventions are not compared"
            ));
        }
        one(p, np, "result set")?;
        one(f, nf, "RETURN QUERY")?;
        result_set_atomic(p, np, nf)
    })())
}

/// A T-SQL procedure against the PL/pgSQL procedure it became when it
/// returns result sets (decision D8 of 2026-11-02): `None` for any other
/// pair. The procedure gets one INOUT refcursor parameter `result_set_N`
/// per result set after its own parameters (and before an INOUT
/// `return_code`), each opened by `OPEN result_set_N FOR query`. On success
/// the PostgreSQL unit without those parameters, for the signature check;
/// otherwise why the result sets are not compared.
///
/// A PostgreSQL cursor reads its rows when they are fetched, under the
/// snapshot of its OPEN, in the caller's transaction (probed on PostgreSQL
/// 18, eval/refcursor/probe-pg.sql). It matches T-SQL, which sends each
/// result set as its statement runs, only where:
/// - every result statement is a plain SELECT directly in the routine body
///   on both sides, in step, so the sets T-SQL sends are always the first
///   parameters, with their numbers;
/// - nothing controls a transaction (a COMMIT or ROLLBACK closes the
///   cursors, and a procedure cannot COMMIT inside the caller's block);
/// - after the first result set only data changes, assignments, settings,
///   messages and RETURN: DROP, TRUNCATE and ALTER of a table a cursor
///   reads fail in PostgreSQL, and a call may do either or run a statement
///   the cursor would see;
/// - a result query calls nothing PostgreSQL runs when the rows are fetched
///   instead of when T-SQL runs the SELECT (`lazy_call`).
fn result_cursors(ua: &Unit, ub: &Unit, na: &str, nb: &str) -> Option<Result<Unit, String>> {
    let (p, f, np, nf) = match (ua.dialect, ub.dialect) {
        (Dialect::Tsql, Dialect::Postgres) => (ua, ub, na, nb),
        (Dialect::Postgres, Dialect::Tsql) => (ub, ua, nb, na),
        _ => return None,
    };
    if p.kind != UnitKind::Proc
        || f.kind != UnitKind::Proc
        || !f.results.iter().any(|r| r.cursor.is_some())
    {
        return None;
    }
    Some((|| {
        let k = f.results.len();
        if f.results
            .iter()
            .enumerate()
            .any(|(i, r)| r.cursor != Some(i + 1))
        {
            return Err(format!(
                "{nf} opens its refcursor parameters out of order, or returns rows another way"
            ));
        }
        if p.results.len() != k {
            return Err(format!(
                "{np} returns {} result set(s) and {nf} opens {k} cursor(s)",
                p.results.len()
            ));
        }
        let pk = p.params.len();
        let extra = f.params.get(pk..).unwrap_or_default();
        let cursor_params = extra.get(..k).unwrap_or_default();
        let rest = extra.get(k..).unwrap_or_default();
        let is_cursor = |i: usize, x: &lower::Param| {
            x.out
                && x.name == format!("result_set_{}", i + 1)
                && x.decl
                    .as_ref()
                    .is_some_and(|t| t.name.eq_ignore_ascii_case("refcursor"))
        };
        if cursor_params.len() != k
            || !cursor_params
                .iter()
                .enumerate()
                .all(|(i, x)| is_cursor(i, x))
            || !(rest.is_empty() || matches!(rest, [r] if r.name == "return_code" && r.out))
        {
            return Err(format!("{nf} does not take {k} INOUT refcursor parameter(s) result_set_1, … after the parameters of {np}"));
        }
        for (u, name) in [(p, np), (f, nf)] {
            for r in &u.results {
                if !r.top {
                    return Err(format!("{name} returns a result set from inside an IF, a loop or error handling: the numbers of the cursors would not follow the result sets T-SQL sends"));
                }
                if !matches!(u.stmts[r.at].ast, Ok(ast::Stmt::Select(_)))
                    || u.stmts[r.at].output.is_some()
                {
                    return Err(format!("{name} returns rows other than a plain SELECT"));
                }
                if let Some(w) = lazy_call(&u.stmts[r.at].toks()) {
                    return Err(format!("a result query of {name} uses {w}, which PostgreSQL evaluates when the rows are fetched, not when the cursor is opened"));
                }
            }
            // A well-placed BEGIN TRAN … COMMIT around the body is not kept
            // in the unit, so the routine's text is searched.
            let txn_in_text = u.stmts[u.results[0].at]
                .node
                .ancestors()
                .find(|x| {
                    matches!(
                        x.kind(),
                        sqldiff_syntax::SyntaxKind::ROUTINE_BODY
                            | sqldiff_syntax::SyntaxKind::ROUTINE
                    )
                })
                .map_or(true, |body| {
                    body.descendants().filter(|d| d.kind().is_unit()).any(|d| {
                        use crate::classify::StmtKind as K;
                        matches!(
                            crate::classify::stmt_kind(&d, u.dialect),
                            K::TxnBegin | K::TxnCommit | K::TxnRollback | K::Savepoint
                        )
                    })
                });
            if txn_in_text
                || !u.txn_stmts.is_empty()
                || !u.txn_placed.is_empty()
                || !u.cursor_loops.is_empty()
            {
                return Err(format!("{name} controls a transaction or uses cursors: a PostgreSQL cursor closes at COMMIT or ROLLBACK"));
            }
            // After the first result set: only what leaves an open cursor's
            // rows and the cursor alone. Searched in the text, so that no
            // statement the unit did not keep escapes.
            let first = &u.stmts[u.results[0].at].node;
            let Some(body) = first.ancestors().find(|x| {
                matches!(
                    x.kind(),
                    sqldiff_syntax::SyntaxKind::ROUTINE_BODY | sqldiff_syntax::SyntaxKind::ROUTINE
                )
            }) else {
                return Err(format!("{name}: the body of the routine is not known"));
            };
            let result_nodes: Vec<&SyntaxNode> =
                u.results.iter().map(|r| &u.stmts[r.at].node).collect();
            for d in body.descendants().filter(|d| d.kind().is_unit()) {
                use crate::classify::{stmt_kind, StmtKind as K};
                if result_nodes.contains(&&d) {
                    continue;
                }
                let kind = stmt_kind(&d, u.dialect);
                if d.text_range().end() <= first.text_range().start() {
                    // Before the first result set only what writes nothing:
                    // T-SQL autocommits a write that ran before a later
                    // failing statement, while the procedure here runs in
                    // the caller's transaction, where the error surfaces at
                    // FETCH and PostgreSQL rolls the write back.
                    if !matches!(
                        kind,
                        K::Assign
                            | K::Declare
                            | K::SessionSetting
                            | K::TxnSetting
                            | K::Return
                            | K::Raise
                            | K::Select
                            | K::Block
                            | K::If
                            | K::Loop
                            | K::Case
                            | K::Label
                            | K::Container
                    ) {
                        return Err(format!("{name} runs a {} before its first result set: T-SQL keeps the write when a later statement fails, PostgreSQL rolls it back because the error only surfaces when the cursor is fetched", kind.label()));
                    }
                    continue;
                }
                if d.text_range().start() < first.text_range().end() {
                    continue;
                }
                let ok = matches!(
                    kind,
                    K::Insert
                        | K::Update
                        | K::Delete
                        | K::Assign
                        | K::Declare
                        | K::SessionSetting
                        | K::Return
                        | K::Raise
                        | K::Select
                        | K::Block
                        | K::If
                        | K::Loop
                        | K::Case
                        | K::Label
                        | K::Container
                );
                if !ok {
                    return Err(format!("{name} runs a {} after its first result set: PostgreSQL fails to DROP, TRUNCATE or ALTER a table an open cursor reads, a call may do either, and COMMIT closes the cursor", kind.label()));
                }
            }
        }
        let mut t = f.clone();
        t.params.drain(pk..pk + k);
        Ok(t)
    })())
}

/// What a result query calls that PostgreSQL would run when the rows are
/// fetched, after the procedure returned, instead of when T-SQL runs the
/// SELECT: a user function (its own statements see later changes), a clock,
/// a random value, a sequence, or a session value.
fn lazy_call(ts: &[ast::Tok]) -> Option<String> {
    const WORDS: &[&str] = &[
        "NEWID",
        "NEWSEQUENTIALID",
        "RAND",
        "GETDATE",
        "GETUTCDATE",
        "SYSDATETIME",
        "SYSUTCDATETIME",
        "SYSDATETIMEOFFSET",
        "CURRENT_TIMESTAMP",
        "SCOPE_IDENTITY",
        "IDENT_CURRENT",
        "NEXT",
        "CRYPT_GEN_RANDOM",
        "RANDOM",
        "SETSEED",
        "NEXTVAL",
        "CURRVAL",
        "SETVAL",
        "LASTVAL",
        "CLOCK_TIMESTAMP",
        "STATEMENT_TIMESTAMP",
        "TIMEOFDAY",
        "NOW",
        "TRANSACTION_TIMESTAMP",
        "LOCALTIMESTAMP",
        "CURRENT_TIME",
        "CURRENT_DATE",
        "GEN_RANDOM_UUID",
        "UUID_GENERATE_V4",
        "PG_SLEEP",
        "SET_CONFIG",
        "CURRENT_SETTING",
        "TXID_CURRENT",
    ];
    for t in ts {
        if t.kind == ast::K::Var && t.text.starts_with("@@") {
            return Some(t.text.clone());
        }
        if t.kind == ast::K::Word && WORDS.contains(&t.up.as_str()) {
            return Some(t.up.clone());
        }
    }
    ts.windows(4)
        .any(|w| {
            matches!(w[0].kind, ast::K::Word | ast::K::Quoted)
                && w[1].kind == ast::K::Dot
                && matches!(w[2].kind, ast::K::Word | ast::K::Quoted)
                && w[3].kind == ast::K::LParen
        })
        .then(|| "a schema-qualified call (a user function)".to_string())
}

/// The function runs inside its caller's statement, so an error anywhere in
/// it undoes all of its writes and returns no rows. The T-SQL procedure
/// matches that only when no work it commits on its own comes before its
/// result set, and nothing that can still fail comes after it: a durable
/// write before the result set is autocommitted unless one explicit
/// transaction (under SET XACT_ABORT ON) spans both, and a statement after
/// it fails once the rows have reached the client.
fn result_set_atomic(p: &Unit, np: &str, nf: &str) -> Result<(), String> {
    use crate::classify::{is_temp_target, stmt_kind, write_target, StmtKind as K};
    use sqldiff_syntax::SyntaxKind as SK;
    let r = &p.stmts[p.results[0].at].node;
    let (rs, re) = (r.text_range().start(), r.text_range().end());
    let Some(body) = r
        .ancestors()
        .find(|a| matches!(a.kind(), SK::ROUTINE_BODY | SK::ROUTINE))
    else {
        return Err(format!("{np}: the body of the routine is not known"));
    };
    let durable = |d: &SyntaxNode| match stmt_kind(d, Dialect::Tsql) {
        K::Select => cst::sig_tokens(d).any(|t| t.text().eq_ignore_ascii_case("INTO")),
        k if k.is_write() => !write_target(d).is_some_and(|t| is_temp_target(&t)),
        K::Assign
        | K::SessionSetting
        | K::Declare
        | K::TxnSetting
        | K::TxnBegin
        | K::TxnCommit
        | K::Raise
        | K::Return
        | K::Block
        | K::If
        | K::Loop
        | K::Case
        | K::Label
        | K::Container => false,
        _ => true,
    };
    let mut first_write = None;
    let mut begin = None;
    let mut commit = None;
    for d in body.descendants().filter(|d| d.kind().is_unit() && d != r) {
        let range = d.text_range();
        let kind = stmt_kind(&d, Dialect::Tsql);
        match kind {
            K::TxnRollback | K::Savepoint => {
                return Err(format!(
                    "{np} rolls back explicitly, and {nf}, a function RETURNS TABLE, cannot"
                ))
            }
            K::TxnBegin if begin.is_none() => begin = Some(range.start()),
            K::TxnCommit if commit.is_none() => commit = Some(range.start()),
            K::TxnBegin | K::TxnCommit => {
                return Err(format!(
                    "{np} runs several transactions, which T-SQL commits one by one, and {nf} runs in its caller's one statement"
                ))
            }
            _ => {}
        }
        if range.end() <= rs && durable(&d) {
            first_write.get_or_insert(range.start());
        }
        if range.start() >= re && !matches!(kind, K::Return | K::TxnCommit) {
            return Err(format!(
                "{np} runs statements after its result set: one that fails does so after the rows reached the T-SQL client, while {nf} then returns no rows"
            ));
        }
    }
    let Some(w) = first_write else { return Ok(()) };
    match (begin, commit) {
        (Some(b), Some(c)) if p.stops_on_error && b <= w && c >= re => Ok(()),
        _ => Err(format!(
            "{np} writes before its result set outside one transaction that also spans the result set: T-SQL commits that write on its own, so it stays when the result set fails, while {nf} runs in its caller's statement and the error undoes it"
        )),
    }
}

/// Reads each T-SQL `RETURN 0` of `u` as `RETURN`, in place (see
/// `compare_units_within`).
fn zero_status(u: &mut Unit) {
    if u.dialect == Dialect::Tsql {
        for s in &mut u.stmts {
            if matches!(&s.ast, Ok(ast::Stmt::Return(Some(ast::Expr::Num(v)))) if v == "0") {
                s.ast = Ok(ast::Stmt::Return(None));
            }
        }
    }
}

fn signature(ua: &Unit, ub: &Unit, na: &str, nb: &str, out: &mut Outcome) {
    let result_kind = |k: UnitKind| matches!(k, UnitKind::View | UnitKind::TableFn);
    if let Some(why) = result_set_function(ua, ub, na, nb) {
        match why {
            Ok(()) => out.assume(asm::make(asm::RESULT_SET_FUNCTION)),
            Err(why) => out.unknown_reasons.push(why),
        }
    } else if ua.kind != ub.kind && !(result_kind(ua.kind) && result_kind(ub.kind)) {
        out.unknown_reasons.push(format!(
            "{na} is a {} and {nb} is a {}; calling conventions are not compared",
            ua.kind.label(),
            ub.kind.label()
        ));
    }
    if ua.params.len() != ub.params.len() {
        out.unknown_reasons.push(format!(
            "{na} takes {} parameter(s) and {nb} takes {}",
            ua.params.len(),
            ub.params.len()
        ));
        return;
    }
    for (i, (x, y)) in ua.params.iter().zip(&ub.params).enumerate() {
        match (x.ty, y.ty) {
            // A T-SQL bit becomes a PostgreSQL boolean: the converter's
            // default mapping (ASM-BIT-BOOLEAN), and the terms treat them alike.
            (Some(tx), Some(ty)) if bit_bool(tx, ty) => {}
            (Some(tx), Some(ty)) if tx.fam != ty.fam => out.unknown_reasons.push(format!(
                "parameter {} is {:?} on {na} and {:?} on {nb}",
                i + 1,
                tx.fam,
                ty.fam
            )),
            (Some(tx), Some(ty)) if tx != ty => out.assume(Assumption::default(
                "ASM-ARGUMENT-LENGTHS",
                "Arguments fit the shorter of the declared parameter types",
            )),
            _ => {}
        }
        // PostgreSQL ignores a parameter type's length, precision and scale
        // (`call::asms::PARAM_TYPMOD`): the body then sees what callers pass.
        let pg = [(ua.dialect, x.ty), (ub.dialect, y.ty)]
            .into_iter()
            .find(|(d, _)| *d == Dialect::Postgres);
        if ua.dialect != ub.dialect
            && pg.is_some_and(|(_, t)| t.is_some_and(|t| canon::untypmod(t) != t))
        {
            out.assume(asm::make(call::asms::PARAM_TYPMOD));
        }
        fixed_lengths(
            (ua.dialect, x.ty),
            (ub.dialect, y.ty),
            &format!("parameter {}", i + 1),
            out,
        );
        temporal_types(
            (ua.dialect, x.ty, x.decl.as_ref()),
            (ub.dialect, y.ty, y.decl.as_ref()),
            &format!("parameter {}", i + 1),
            out,
        );
        let bits = matches!((x.ty, y.ty), (Some(tx), Some(ty)) if bit_bool(tx, ty));
        match (&x.default, &y.default) {
            (Some(dx), Some(dy))
                if bits && bool_default(dx).is_some_and(|v| Some(v) == bool_default(dy)) => {}
            (Some(dx), Some(dy)) if dx != dy => out.unknown_reasons.push(format!(
                "parameter {} defaults to {dx} on {na} and {dy} on {nb}",
                i + 1
            )),
            // A default on one side only widens which calls are accepted;
            // calls both sides accept behave the same.
            (Some(_), None) | (None, Some(_)) => out.normalizations.push(format!(
                "parameter {} has a default only on {}; calls that omit it are valid only there",
                i + 1,
                if x.default.is_some() { na } else { nb }
            )),
            _ => {}
        }
        if x.out != y.out {
            out.unknown_reasons.push(format!(
                "parameter {} is an output parameter on only one side",
                i + 1
            ));
        }
    }
    fixed_lengths(
        (ua.dialect, ua.returns),
        (ub.dialect, ub.returns),
        "the return value",
        out,
    );
    temporal_types(
        (ua.dialect, ua.returns, ua.returns_decl.as_ref()),
        (ub.dialect, ub.returns, ub.returns_decl.as_ref()),
        "the return value",
        out,
    );
    match (ua.returns, ub.returns) {
        (Some(x), Some(y)) if bit_bool(x, y) => {}
        (Some(x), Some(y)) if x.fam != y.fam => out.unknown_reasons.push(format!(
            "the return type is {:?} on {na} and {:?} on {nb}",
            x.fam, y.fam
        )),
        (Some(x), Some(y)) if x != y => out.assume(Assumption::default(
            "ASM-RETURN-LENGTHS",
            "Returned values fit the shorter of the declared return types",
        )),
        _ => {}
    }
}

/// A parameter or return value declared `char(n)` or `nchar(n)` on both
/// sides of a comparison with T-SQL, with another `n`: not shown equivalent
/// (#544). T-SQL pads the value to its own length, and no assumption covers
/// that: ASM-ARGUMENT-LENGTHS and ASM-RETURN-LENGTHS are about values that
/// fit the shorter type, and ASM-PG-PARAMETER-TYPMOD cannot then hold for
/// both lengths.
fn fixed_lengths(
    x: (Dialect, Option<schema::Ty>),
    y: (Dialect, Option<schema::Ty>),
    what: &str,
    out: &mut Outcome,
) {
    if x.0 != Dialect::Tsql && y.0 != Dialect::Tsql {
        return;
    }
    let fixed = |t: Option<schema::Ty>| t.filter(|t| t.fam == schema::Fam::Char)?.len;
    if let (Some(n), Some(m)) = (fixed(x.1), fixed(y.1)) {
        if n != m {
            out.unknown_reasons.push(format!(
                "{what} is a fixed-length string of {n} characters on one side and {m} on the other: a value is padded with blanks to the declared length"
            ));
        }
    }
}

/// One side of a signature: its dialect, the type family and the type as
/// declared.
type Declared<'a> = (Dialect, Option<schema::Ty>, Option<&'a ast::Type>);

/// A date or time parameter or return value, judged by the declared types as
/// a local variable is (`table::types`: the column rule without
/// ASM-DATETIME-TICK, whose text leaves parameters out). The type families
/// alone let `datetime` pass for `timestamp(3)` and `datetimeoffset` for
/// `timestamptz`, and no length assumption covers 1/300 s ticks, rounding to
/// the minute, fraction digits or an offset (issue #535 item 9). So a pair
/// `table::types` calls a difference is not shown equivalent, and
/// `datetime2(7)` or `time(7)` against 6 digits rests on
/// ASM-FRACTIONAL-SECONDS in a conversion check (issue #536). Other types,
/// and pairs `table::types` does not read, are left to the family comparison.
fn temporal_types(x: Declared<'_>, y: Declared<'_>, what: &str, out: &mut Outcome) {
    // Different families are reported by the caller.
    if x.1.map(|t| t.fam) != y.1.map(|t| t.fam) {
        return;
    }
    let Some(c) = declared_temporal((x.0, x.2), (y.0, y.2)) else {
        return;
    };
    match c.diff {
        Some(why) => out.unknown_reasons.push(format!(
            "{what} is declared with types that keep values differently: {}",
            why.replace("{T}", "SQL Server")
                .replace("{P}", "PostgreSQL")
                .replace("in the column", "in it")
        )),
        None => {
            for a in c.asms {
                out.assume(asm::make(a));
            }
        }
    }
}

/// `table::types` of a T-SQL date or time type and the PostgreSQL type it is
/// declared as on the other side; `None` for any other pair.
fn declared_temporal(
    x: (Dialect, Option<&ast::Type>),
    y: (Dialect, Option<&ast::Type>),
) -> Option<table::TyCmp> {
    let (t, p) = match (x.0, y.0) {
        (Dialect::Tsql, Dialect::Postgres) => (x.1, y.1),
        (Dialect::Postgres, Dialect::Tsql) => (y.1, x.1),
        _ => return None,
    };
    let t = table::catalog_type(t?, Dialect::Tsql)?;
    let p = table::catalog_type(p?, Dialect::Postgres)?;
    use table::Ty as T;
    matches!(
        t,
        T::Time(_) | T::DateTime | T::SmallDateTime | T::DateTime2(_) | T::DateTimeOffset(_)
    )
    .then(|| table::types(&t, &p))
}

/// A bit (an integer of one bit, only T-SQL has one) against a boolean.
fn bit_bool(x: schema::Ty, y: schema::Ty) -> bool {
    let bit = |t: schema::Ty| t.fam == schema::Fam::Int && t.len == Some(1);
    let bool = |t: schema::Ty| t.fam == schema::Fam::Bool;
    (bit(x) && bool(y)) || (bool(x) && bit(y))
}

/// A bit or boolean parameter default as true or false: 1 / 0 or TRUE / FALSE.
fn bool_default(s: &str) -> Option<bool> {
    match s
        .trim_matches(|c: char| c == '(' || c == ')' || c.is_whitespace())
        .to_ascii_uppercase()
        .as_str()
    {
        "1" | "TRUE" => Some(true),
        "0" | "FALSE" => Some(false),
        _ => None,
    }
}

fn key(t: &Term) -> String {
    // IF and loop markers line up by kind; their conditions are compared
    // once paired.
    if t.head().starts_with("ctl-") {
        return t.head().to_string();
    }
    format!(
        "{}:{}",
        t.head(),
        t.kid(0).map(|k| k.to_string()).unwrap_or_default()
    )
}

/// What a cross-dialect witness search needs beyond the statement pair.
struct Witnessing<'u> {
    a: xwit::Side<'u>,
    b: xwit::Side<'u>,
    certain: bool,
}

fn other_terms(items: &[Item], k: usize) -> Vec<&Term> {
    items
        .iter()
        .enumerate()
        .filter(|(n, _)| *n != k)
        .map(|(_, x)| &x.term)
        .collect()
}

/// A stretch of a unit's body that statement-level equivalence leaves out
/// (an IF, a loop, an uncovered statement, a CATCH or EXCEPTION section):
/// the item index it sits before, its line and what it is. Declarations,
/// handlers, labels and routine options are not gaps: they do not take a
/// statement's place.
struct Gap {
    before: usize,
    /// Byte offset where it starts.
    start: usize,
    line: usize,
    what: String,
}

fn gaps(side: &Analyzed, u: &Unit, items: &[Item]) -> Vec<Gap> {
    use sqldiff_syntax::SyntaxKind as SK;
    // A marker stands where it is written, not at its anchor.
    let starts: Vec<usize> = items
        .iter()
        .map(|it| {
            let nodes = if is_ctl(it) {
                &it.nodes[..1]
            } else {
                &it.nodes[..]
            };
            nodes.iter().map(|n| cst::sig_range(n).0).min().unwrap_or(0)
        })
        .collect();
    let mut found: Vec<(usize, Gap)> = Vec::new();
    for (node, what) in &u.uncovered {
        let takes_place = match node.kind() {
            SK::IF_STMT
            | SK::LOOP_STMT
            | SK::CASE_STMT
            | SK::CATCH_BLOCK
            | SK::EXCEPTION_SECTION
            | SK::ERROR => true,
            SK::STATEMENT => !node
                .parent()
                .is_some_and(|p| p.kind() == SK::DECLARE_SECTION),
            _ => false,
        };
        let (s, e) = cst::sig_range(node);
        // A construct around compared statements (a routine's option) is
        // not in their sequence.
        if !takes_place || starts.iter().any(|&x| s <= x && x < e) {
            continue;
        }
        found.push((
            s,
            Gap {
                before: starts.iter().filter(|&&x| x < s).count(),
                start: s,
                line: side.line_of(node),
                what: what.clone(),
            },
        ));
    }
    found.sort_by_key(|g| g.0);
    found.into_iter().map(|(_, g)| g).collect()
}

/// One position in a side's sequence: a statement (its index, pairing key
/// and whether it could not be read) or a gap.
#[derive(Clone, Copy, Debug)]
enum Slot<'k> {
    Item(usize, &'k str, bool),
    Gap(usize),
}

impl<'k> Slot<'k> {
    fn key(&self) -> Option<&'k str> {
        match self {
            Slot::Item(_, k, _) => Some(k),
            Slot::Gap(_) => None,
        }
    }
}

/// A statement (of side A or B) that lines up with a gap on the other side.
#[derive(Clone, Copy, Debug)]
struct Beside {
    item_a: bool,
    item: usize,
    gap: usize,
}

/// The slots of a side: its items in order, with each gap before the item
/// it precedes.
fn slots<'k>(keys: &'k [String], items: &[Item], gaps: &[Gap]) -> Vec<Slot<'k>> {
    let mut out = Vec::new();
    let mut g = gaps.iter().enumerate().peekable();
    for (i, k) in keys.iter().enumerate() {
        while let Some((gi, _)) = g.next_if(|(_, x)| x.before <= i) {
            out.push(Slot::Gap(gi));
        }
        out.push(Slot::Item(i, k, items[i].err.is_some()));
    }
    out.extend(g.map(|(gi, _)| Slot::Gap(gi)));
    out
}

/// Pairs the statements of two sides whose numbers differ. Without gaps:
/// the longest common subsequence of pairing keys. With gaps: an alignment
/// of the slots with the most matches of two statements with the same key,
/// then the most matches of two gaps, then the most matches of a gap against
/// one statement (a T-SQL statement converted into a PostgreSQL loop block,
/// or replaced by a not-converted placeholder) or of a statement that could
/// not be read against any statement. Only what every best alignment agrees
/// on is kept: two statements are paired, or a statement is put beside a
/// gap, when every best alignment does so. A statement that best alignments
/// place differently is left unpaired and reported, never compared with a
/// neighbour of its counterpart.
fn align(a: &[Slot], b: &[Slot]) -> Alignment {
    // IF and loop markers (`ctl-…` keys) are aligned like gaps are: a
    // statement that could sit inside a loop or after it is not paired.
    let gap = |s: &[Slot]| {
        s.iter().any(|x| match x {
            Slot::Gap(_) => true,
            Slot::Item(_, k, _) => k.starts_with("ctl-"),
        })
    };
    if !gap(a) && !gap(b) {
        let ka: Vec<&str> = a.iter().filter_map(Slot::key).collect();
        let kb: Vec<&str> = b.iter().filter_map(Slot::key).collect();
        return Alignment {
            pairs: crate::normalize::lcs_pairs(&ka, &kb),
            ..Alignment::default()
        };
    }
    align_certain(a, b)
}

/// The alignment search of `align`: only what every best alignment agrees
/// on.
fn align_certain(a: &[Slot], b: &[Slot]) -> Alignment {
    align_certain_within(a, b, ALIGN_CELLS)
}

/// `align_certain` with the cell bound as a parameter.
fn align_certain_within(a: &[Slot], b: &[Slot], cells: usize) -> Alignment {
    let (n, m) = (a.len(), b.len());
    if n.saturating_mul(m) > cells {
        return Alignment {
            over_bound: true,
            ..Alignment::default()
        };
    }
    // A match of keys outweighs any number of gap matches, and a gap
    // against a gap any number of the others. With `ALIGN_CELLS` the
    // scores stay far below `u64::MAX`.
    let tier = (n + m + 1) as u64;
    let w = |x: &Slot, y: &Slot| match (x, y) {
        (Slot::Item(_, k, r), Slot::Item(_, l, q)) => match () {
            _ if k == l => Some(tier * tier),
            _ if *r || *q => Some(1),
            _ => None,
        },
        (Slot::Gap(_), Slot::Gap(_)) => Some(tier),
        _ => Some(1),
    };
    // f: best score of a[..i] against b[..j]; g: of a[i..] against b[j..].
    // Flat row-major buffers of (n + 1) * (m + 1) cells each.
    let cols = m + 1;
    let at = |i: usize, j: usize| i * cols + j;
    let mut f = vec![0u64; (n + 1) * cols];
    for i in 1..=n {
        for j in 1..=m {
            let d = w(&a[i - 1], &b[j - 1]).map_or(0, |x| f[at(i - 1, j - 1)] + x);
            f[at(i, j)] = d.max(f[at(i - 1, j)]).max(f[at(i, j - 1)]);
        }
    }
    let mut g = vec![0u64; (n + 1) * cols];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let d = w(&a[i], &b[j]).map_or(0, |x| g[at(i + 1, j + 1)] + x);
            g[at(i, j)] = d.max(g[at(i + 1, j)]).max(g[at(i, j + 1)]);
        }
    }
    let (f, g) = (
        |i: usize, j: usize| f[at(i, j)],
        |i: usize, j: usize| g[at(i, j)],
    );
    let best = f(n, m);
    let usable =
        |i: usize, j: usize| w(&a[i], &b[j]).is_some_and(|x| f(i, j) + x + g(i + 1, j + 1) == best);
    let mut out = Alignment::default();
    // Every best alignment matches slot `i` of a side, and with one partner.
    for is_a in [true, false] {
        let (len, other) = if is_a { (n, m) } else { (m, n) };
        for i in 0..len {
            let at = |k: usize| if is_a { (i, k) } else { (k, i) };
            let skipped = (0..=other).any(|k| {
                let (x, y) = at(k);
                if is_a {
                    f(x, y) + g(x + 1, y) == best
                } else {
                    f(x, y) + g(x, y + 1) == best
                }
            });
            let partners: Vec<usize> = (0..other)
                .filter(|&k| {
                    let (x, y) = at(k);
                    usable(x, y)
                })
                .collect();
            let mine = if is_a { &a[i] } else { &b[i] };
            let Slot::Item(item, ..) = *mine else {
                continue;
            };
            let theirs = |k: usize| if is_a { b[k] } else { a[k] };
            match (skipped, partners.as_slice()) {
                (false, &[k]) => match theirs(k) {
                    Slot::Item(j, ..) => {
                        if is_a {
                            out.pairs.push((item, j));
                        }
                    }
                    Slot::Gap(gi) => out.beside.push(Beside {
                        item_a: is_a,
                        item,
                        gap: gi,
                    }),
                },
                (_, []) => {}
                _ => out.ambiguous.push((is_a, item)),
            }
        }
    }
    out
}

/// Above this many cells the alignment is not searched and nothing is
/// paired; the statements are reported as not paired for that reason
/// (`Alignment::over_bound`), never as equal.
const ALIGN_CELLS: usize = 16_000_000;

/// How two sides' statements were paired (`align`).
#[derive(Debug, Default)]
struct Alignment {
    pairs: Vec<(usize, usize)>,
    /// The search was skipped because it exceeds `ALIGN_CELLS`.
    over_bound: bool,
    /// Statements every best alignment puts against a gap.
    beside: Vec<Beside>,
    /// Statements best alignments place differently: (side A, index).
    ambiguous: Vec<(bool, usize)>,
    /// Statements whose traced counterpart is out of order: (side A, index).
    moved: Vec<(bool, usize)>,
}

fn start(it: &Item) -> usize {
    if is_ctl(it) {
        return it.nodes.last().map_or(0, |n| cst::sig_range(n).0);
    }
    it.nodes
        .iter()
        .map(|n| cst::sig_range(n).0)
        .min()
        .unwrap_or(0)
}

/// The anchors a position of a side sits in most closely: of the anchors
/// whose span on that side holds it, those with the shortest span (several
/// when one input statement gave several pieces of output).
fn innermost(anchors: &[Anchor], side_a: bool, at: usize) -> Vec<usize> {
    let span = |x: &Anchor| if side_a { x.a } else { x.b };
    let holding: Vec<usize> = (0..anchors.len())
        .filter(|&k| {
            let (s, e) = span(&anchors[k]);
            s <= at && at < e
        })
        .collect();
    let Some(len) = holding
        .iter()
        .map(|&k| span(&anchors[k]).1 - span(&anchors[k]).0)
        .min()
    else {
        return Vec::new();
    };
    holding
        .into_iter()
        .filter(|&k| span(&anchors[k]).1 - span(&anchors[k]).0 == len)
        .collect()
}

/// [`innermost`] for many positions of one side: the answers for every
/// stretch between two span boundaries, made once by a sweep over the
/// boundaries, so a lookup is a binary search instead of a scan of all anchors
/// (`traced` asked once per statement). The answers are the ones `innermost`
/// gives, in the same order.
struct InnermostIndex {
    /// Boundaries (span starts and ends), ascending and distinct.
    points: Vec<usize>,
    /// For the stretch from `points[i]` to the next boundary: the anchors
    /// holding it with the shortest span, by anchor number.
    holding: Vec<Vec<usize>>,
}

impl InnermostIndex {
    fn new(anchors: &[Anchor], side_a: bool) -> InnermostIndex {
        let span = |x: &Anchor| if side_a { x.a } else { x.b };
        // (position, adds first? no: removals and additions at one point are
        // both applied before the stretch that starts there is recorded).
        let mut events: Vec<(usize, bool, usize)> = Vec::new();
        for (k, x) in anchors.iter().enumerate() {
            let (s, e) = span(x);
            if s < e {
                events.push((s, true, k));
                events.push((e, false, k));
            }
        }
        events.sort_unstable();
        let mut points = Vec::new();
        let mut holding = Vec::new();
        let mut active: std::collections::BTreeSet<(usize, usize)> =
            std::collections::BTreeSet::new();
        let mut i = 0;
        while i < events.len() {
            let at = events[i].0;
            while i < events.len() && events[i].0 == at {
                let (_, add, k) = events[i];
                let (s, e) = span(&anchors[k]);
                if add {
                    active.insert((e - s, k));
                } else {
                    active.remove(&(e - s, k));
                }
                i += 1;
            }
            points.push(at);
            holding.push(match active.iter().next() {
                None => Vec::new(),
                Some(&(len, _)) => active
                    .iter()
                    .take_while(|&&(l, _)| l == len)
                    .map(|&(_, k)| k)
                    .collect(),
            });
        }
        InnermostIndex { points, holding }
    }

    /// The same answer as `innermost(anchors, side_a, at)`.
    fn at(&self, at: usize) -> Vec<usize> {
        match self.points.partition_point(|&p| p <= at) {
            0 => Vec::new(),
            n => self.holding[n - 1].clone(),
        }
    }
}

/// Pairs statements through a conversion's trace: two statements can pair
/// only when they sit in the same anchor (the input statement and the
/// output written from it). Statements linked through shared anchors form a
/// group; a group of one statement per side is a pair, a larger group is
/// aligned on its own (only what every best alignment agrees on). A
/// statement in no anchor, or alone in its group, has no counterpart. Pairs
/// must keep the order of both sides: pairs that cross another pair are
/// dropped, since comparing statements one by one says nothing about a
/// changed order.
fn traced(
    ia: &[Item],
    ib: &[Item],
    ka: &[String],
    kb: &[String],
    gaps: &[Vec<Gap>; 2],
    anchors: &[Anchor],
) -> Alignment {
    let (n, m) = (ia.len(), ib.len());
    let (index_a, index_b) = (
        InnermostIndex::new(anchors, true),
        InnermostIndex::new(anchors, false),
    );
    let at_a: Vec<Vec<usize>> = ia.iter().map(|x| index_a.at(start(x))).collect();
    let at_b: Vec<Vec<usize>> = ib.iter().map(|x| index_b.at(start(x))).collect();
    // Union-find over A items, B items and anchors.
    let mut up: Vec<usize> = (0..n + m + anchors.len()).collect();
    fn root(up: &mut [usize], mut x: usize) -> usize {
        while up[x] != x {
            up[x] = up[up[x]];
            x = up[x];
        }
        x
    }
    for (base, at) in [(0, &at_a), (n, &at_b)] {
        for (i, ks) in at.iter().enumerate() {
            for &k in ks {
                let (x, y) = (root(&mut up, base + i), root(&mut up, n + m + k));
                up[x] = y;
            }
        }
    }
    let mut groups: BTreeMap<usize, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    for (base, at) in [(0, &at_a), (n, &at_b)] {
        for (i, ks) in at.iter().enumerate() {
            if !ks.is_empty() {
                let g = groups.entry(root(&mut up, base + i)).or_default();
                if base == 0 { &mut g.0 } else { &mut g.1 }.push(i);
            }
        }
    }
    let mut out = Alignment::default();
    for (ga, gb) in groups.values() {
        match (ga.as_slice(), gb.as_slice()) {
            ([], _) | (_, []) => {}
            (&[i], &[j]) => out.pairs.push((i, j)),
            _ => {
                let sa: Vec<Slot> = ga
                    .iter()
                    .map(|&i| Slot::Item(i, &ka[i], ia[i].err.is_some()))
                    .collect();
                let sb: Vec<Slot> = gb
                    .iter()
                    .map(|&j| Slot::Item(j, &kb[j], ib[j].err.is_some()))
                    .collect();
                let g = align_certain(&sa, &sb);
                out.pairs.extend(g.pairs);
                out.ambiguous.extend(g.ambiguous);
                out.over_bound |= g.over_bound;
            }
        }
    }
    // Pairs out of order with another pair are not kept.
    let crossing = crossing_pairs(&out.pairs);
    let mut kept = Vec::new();
    for (p, c) in out.pairs.iter().zip(crossing) {
        if c {
            out.moved.push((true, p.0));
            out.moved.push((false, p.1));
        } else {
            kept.push(*p);
        }
    }
    kept.sort_unstable();
    out.pairs = kept;
    // A statement left unpaired whose anchor holds a gap of the other side:
    // its counterpart is in that gap.
    for (is_a, at) in [(true, &at_a), (false, &at_b)] {
        let other = if is_a { &gaps[1] } else { &gaps[0] };
        // The anchors each gap of the other side sits in, once.
        let in_gap: Vec<Vec<usize>> = other
            .iter()
            .map(|g| if is_a { &index_b } else { &index_a }.at(g.start))
            .collect();
        let mut paired = vec![false; at.len()];
        for p in &out.pairs {
            if let Some(x) = paired.get_mut(if is_a { p.0 } else { p.1 }) {
                *x = true;
            }
        }
        let mut moved = vec![false; at.len()];
        for m in out.moved.iter().filter(|m| m.0 == is_a) {
            if let Some(x) = moved.get_mut(m.1) {
                *x = true;
            }
        }
        for (i, ks) in at.iter().enumerate() {
            if ks.is_empty() || paired[i] || moved[i] {
                continue;
            }
            let near: Vec<usize> = (0..other.len())
                .filter(|&g| in_gap[g].iter().any(|k| ks.contains(k)))
                .collect();
            if let [g] = near.as_slice() {
                out.ambiguous.retain(|x| *x != (is_a, i));
                out.beside.push(Beside {
                    item_a: is_a,
                    item: i,
                    gap: *g,
                });
            }
        }
    }
    out
}

/// For each pair: whether another pair is out of order with it (one index
/// smaller and the other larger). Same answer as comparing every two pairs,
/// from prefix maxima and suffix minima over the first index.
fn crossing_pairs(pairs: &[(usize, usize)]) -> Vec<bool> {
    let mut order: Vec<usize> = (0..pairs.len()).collect();
    order.sort_by_key(|&k| pairs[k].0);
    // Greatest second index among pairs with a smaller first index, and
    // least among those with a larger one.
    let mut below = vec![None::<usize>; pairs.len()];
    let mut above = vec![None::<usize>; pairs.len()];
    let mut best: Option<usize> = None;
    let mut g = 0;
    while g < order.len() {
        let mut e = g;
        while e < order.len() && pairs[order[e]].0 == pairs[order[g]].0 {
            below[order[e]] = best;
            e += 1;
        }
        for &k in &order[g..e] {
            best = Some(best.map_or(pairs[k].1, |b| b.max(pairs[k].1)));
        }
        g = e;
    }
    let mut best: Option<usize> = None;
    let mut e = order.len();
    while e > 0 {
        let mut g = e;
        while g > 0 && pairs[order[g - 1]].0 == pairs[order[e - 1]].0 {
            g -= 1;
            above[order[g]] = best;
        }
        for &k in &order[g..e] {
            best = Some(best.map_or(pairs[k].1, |b| b.min(pairs[k].1)));
        }
        e = g;
    }
    (0..pairs.len())
        .map(|k| {
            below[k].is_some_and(|m| m > pairs[k].1) || above[k].is_some_and(|m| m < pairs[k].1)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn pair_items(
    a: &Analyzed,
    b: &Analyzed,
    ia: &[Item],
    ib: &[Item],
    gaps: &[Vec<Gap>; 2],
    anchors: &[Anchor],
    wit: Option<&Witnessing>,
    allowance: &Allowance,
    out: &mut Outcome,
) -> Vec<(usize, usize)> {
    let ka: Vec<String> = ia.iter().map(|x| key(&x.term)).collect();
    let kb: Vec<String> = ib.iter().map(|x| key(&x.term)).collect();
    let Alignment {
        pairs,
        over_bound,
        beside,
        ambiguous,
        moved,
    } = if !anchors.is_empty() {
        // Markers fall into their IF or loop's anchor; `same_branches`
        // below still drops any pair across branches.
        traced(ia, ib, &ka, &kb, gaps, anchors)
    } else if ia.iter().chain(ib).any(is_ctl) {
        align_flow(ia, ib, &ka, &kb, gaps)
    } else if ia.len() == ib.len() {
        Alignment {
            pairs: (0..ia.len()).map(|i| (i, i)).collect(),
            ..Alignment::default()
        }
    } else {
        let (sa, sb) = (slots(&ka, ia, &gaps[0]), slots(&kb, ib, &gaps[1]));
        align(&sa, &sb)
    };
    let (pairs, elsewhere) = same_branches(ia, ib, pairs);
    let (na, nb) = (side_name(a), side_name(b));
    for (side, items, name, is_a) in [(a, ia, &na, true), (b, ib, &nb, false)] {
        let mut paired = vec![false; items.len()];
        for p in &pairs {
            if let Some(x) = paired.get_mut(if is_a { p.0 } else { p.1 }) {
                *x = true;
            }
        }
        let is_paired = |i: usize| paired.get(i).copied().unwrap_or(false);
        let frames = branches(items);
        for (i, it) in items.iter().enumerate() {
            if is_paired(i) {
                continue;
            }
            // An ELSE or END whose IF or loop is not paired: the IF or
            // loop's own reason names its line.
            if frames[i].1.is_some_and(|o| !is_paired(o)) {
                continue;
            }
            let gap = beside.iter().find(|x| x.item_a == is_a && x.item == i);
            let across = elsewhere
                .iter()
                .any(|p| if is_a { p.0 == i } else { p.1 == i });
            // The IF or loop around it, when that one is not paired.
            let around = frames[i].0.filter(|&f| !is_paired(f));
            out.unknown_reasons.push(match gap {
                _ if across => format!(
                    "{name} line {}: statement is not paired: the statement it lines up with sits in another IF or loop branch",
                    line(side, &it.nodes)
                ),
                _ if around.is_some() && !ambiguous.contains(&(is_a, i)) => format!(
                    "{name} line {}: statement is not paired: the IF or loop around it (line {}) is not paired",
                    line(side, &it.nodes),
                    line(side, &items[around.unwrap_or(i)].nodes)
                ),
                Some(x) => {
                    let (gname, g) = if is_a {
                        (&nb, &gaps[1][x.gap])
                    } else {
                        (&na, &gaps[0][x.gap])
                    };
                    // With a trace the gap was written from this very
                    // statement: the reason names the gap's line, so it
                    // lands on the output piece that left the statement
                    // uncompared, not on every piece written from it (a
                    // declaration moved to the top of the block is compared
                    // on its own).
                    if is_a && !anchors.is_empty() {
                        format!(
                            "{gname} line {}: the statement at {name} line {} is not paired: its counterpart may be in this {}, which is not compared",
                            g.line,
                            line(side, &it.nodes),
                            g.what
                        )
                    } else {
                    format!(
                        "{name} line {}: statement is not paired: its counterpart may be in {} at {gname} line {}, which is not compared",
                        line(side, &it.nodes),
                        g.what,
                        g.line
                    )
                    }
                }
                None if moved.contains(&(is_a, i)) => format!(
                    "{name} line {}: statement is not paired: the conversion put it in another order among the statements it is paired with",
                    line(side, &it.nodes)
                ),
                None if ambiguous.contains(&(is_a, i)) => format!(
                    "{name} line {}: statement is not paired: the statements around it line up with the other side in more than one way",
                    line(side, &it.nodes)
                ),
                None if over_bound => format!(
                    "{name} line {}: statement is not paired: the statements are too many to line up exactly (align.bound)",
                    line(side, &it.nodes)
                ),
                None => format!(
                    "{name} line {}: statement has no counterpart on the other side",
                    line(side, &it.nodes)
                ),
            });
        }
    }
    // A witness is searched only for the one pair that is not proven
    // equal: two changed statements can compensate each other (`x := p + 1;
    // x := x * 2` against `x := p + 2; x := (x - 1) * 2`).
    let all_paired = pairs.len() == ia.len() && pairs.len() == ib.len();
    let unequal = pairs
        .iter()
        .filter(|&&(i, j)| {
            ia[i].err.is_some()
                || ib[j].err.is_some()
                || !compare::compare_across(
                    &ia[i].term,
                    &ib[j].term,
                    a.artifact.dialect,
                    b.artifact.dialect,
                )
                .mismatches
                .is_empty()
        })
        .count();
    let wit = wit.filter(|_| all_paired && unequal == 1);
    for (n, &(i, j)) in pairs.iter().enumerate() {
        if allowance.exhausted() {
            // The pairs from here on are not compared: each statement says
            // so, because a pair with no finding reads as equal.
            let why = budget_reason(allowance);
            for &(i, j) in &pairs[n..] {
                for (side, it) in [(a, &ia[i]), (b, &ib[j])] {
                    out.unknown_reasons.push(format!(
                        "{} line {}: statement is {why}",
                        side_name(side),
                        line(side, &it.nodes)
                    ));
                }
            }
            break;
        }
        // The other statements are only read for a witness search.
        let (oa, ob) = match wit {
            Some(_) => (other_terms(ia, i), other_terms(ib, j)),
            None => (Vec::new(), Vec::new()),
        };
        compare_pair(
            a,
            b,
            &ia[i],
            &ib[j],
            wit.map(|w| (w, [&oa[..], &ob[..]])),
            out,
        );
        // One unit for the pair, so that the allowance runs out between two
        // pairs even where the meter sees little. `compare_pair` also spends
        // one `PairCompares` unit, which the end of `compare_units` takes
        // too: a pair therefore costs 2 in all.
        allowance.take(1);
    }
    pairs
}

/// One entry of a statement sequence in the IF and loop structure: a
/// statement, an IF or loop with its branches, or a gap.
enum Entry {
    Leaf(usize),
    Flow(Flow),
    Gap(usize),
}

/// An IF or loop: its marker, its branches (the ELSE marker that starts
/// each one after the first) and its END marker.
struct Flow {
    open: usize,
    parts: Vec<(Option<usize>, Vec<Entry>)>,
    end: Option<usize>,
}

/// The sequence of items from `*k` up to the ELSE or END that ends it (or
/// the end of the items), with the gaps that sit in it.
fn flow_seq(items: &[Item], gaps: &[Gap], k: &mut usize, g: &mut usize) -> Vec<Entry> {
    let mut out = Vec::new();
    loop {
        while *g < gaps.len() && gaps[*g].before <= *k {
            out.push(Entry::Gap(*g));
            *g += 1;
        }
        let Some(it) = items.get(*k) else {
            return out;
        };
        match it.term.head() {
            "ctl-else" | "ctl-catch" | "ctl-end" => return out,
            "ctl-if" | "ctl-while" | "ctl-try" | "ctl-block" => {
                let open = *k;
                *k += 1;
                let mut parts = vec![(None, flow_seq(items, gaps, k, g))];
                // The marker that starts each further branch: ELSE of an IF,
                // CATCH of a TRY.
                let sep = match it.term.head() {
                    "ctl-if" => "ctl-else",
                    "ctl-try" => "ctl-catch",
                    _ => "",
                };
                while items.get(*k).is_some_and(|x| x.term.is(sep)) {
                    let e = *k;
                    *k += 1;
                    parts.push((Some(e), flow_seq(items, gaps, k, g)));
                }
                let end = items
                    .get(*k)
                    .is_some_and(|x| x.term.is("ctl-end"))
                    .then(|| {
                        *k += 1;
                        *k - 1
                    });
                out.push(Entry::Flow(Flow { open, parts, end }));
            }
            _ => {
                out.push(Entry::Leaf(*k));
                *k += 1;
            }
        }
    }
}

/// Pairs statements level by level of the IF and loop structure: the
/// statements and IF/loop blocks of a sequence are aligned as `align` does
/// (an IF or loop stands as one statement keyed by its kind and number of
/// branches), and the branches of two paired blocks are aligned with each
/// other. A statement is only ever paired inside the branch its counterpart
/// sits in.
fn align_flow(
    ia: &[Item],
    ib: &[Item],
    ka: &[String],
    kb: &[String],
    gaps: &[Vec<Gap>; 2],
) -> Alignment {
    let (mut k, mut g) = (0, 0);
    let mut sa = flow_seq(ia, &gaps[0], &mut k, &mut g);
    // Stray ELSE or END markers (not produced by `lower`) stand alone.
    while k < ia.len() {
        sa.push(Entry::Leaf(k));
        k += 1;
        sa.extend(flow_seq(ia, &gaps[0], &mut k, &mut g));
    }
    let (mut k, mut g) = (0, 0);
    let mut sb = flow_seq(ib, &gaps[1], &mut k, &mut g);
    while k < ib.len() {
        sb.push(Entry::Leaf(k));
        k += 1;
        sb.extend(flow_seq(ib, &gaps[1], &mut k, &mut g));
    }
    let mut out = Alignment::default();
    level(&sa, &sb, ia, ib, ka, kb, &mut out);
    out
}

/// The slots of one level: a statement, or an IF or loop standing as its
/// marker's item, keyed by `keys` (one per entry).
fn level_slots<'k>(seq: &[Entry], keys: &'k [String], items: &[Item]) -> Vec<Slot<'k>> {
    seq.iter()
        .zip(keys)
        .map(|(e, k)| match e {
            Entry::Gap(gi) => Slot::Gap(*gi),
            Entry::Leaf(i) => Slot::Item(*i, k.as_str(), items[*i].err.is_some()),
            Entry::Flow(f) => Slot::Item(f.open, k.as_str(), false),
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn level(
    sa: &[Entry],
    sb: &[Entry],
    ia: &[Item],
    ib: &[Item],
    ka: &[String],
    kb: &[String],
    out: &mut Alignment,
) {
    let flow_key =
        |f: &Flow, items: &[Item]| format!("{}/{}", items[f.open].term.head(), f.parts.len());
    let keys_a: Vec<String> = sa
        .iter()
        .map(|e| match e {
            Entry::Leaf(i) => ka[*i].clone(),
            Entry::Flow(f) => flow_key(f, ia),
            Entry::Gap(_) => String::new(),
        })
        .collect();
    let keys_b: Vec<String> = sb
        .iter()
        .map(|e| match e {
            Entry::Leaf(i) => kb[*i].clone(),
            Entry::Flow(f) => flow_key(f, ib),
            Entry::Gap(_) => String::new(),
        })
        .collect();
    let (la, lb) = (level_slots(sa, &keys_a, ia), level_slots(sb, &keys_b, ib));
    let count = |s: &[Slot]| s.iter().filter(|x| matches!(x, Slot::Item(..))).count();
    let al = if count(&la) == count(&lb) {
        let ia_: Vec<usize> = la
            .iter()
            .filter_map(|s| match s {
                Slot::Item(i, ..) => Some(*i),
                Slot::Gap(_) => None,
            })
            .collect();
        let ib_: Vec<usize> = lb
            .iter()
            .filter_map(|s| match s {
                Slot::Item(i, ..) => Some(*i),
                Slot::Gap(_) => None,
            })
            .collect();
        Alignment {
            pairs: ia_.into_iter().zip(ib_).collect(),
            ..Alignment::default()
        }
    } else {
        // Flow keys (`ctl-if/2`) make `align` weigh every best alignment,
        // as gaps do.
        align(&la, &lb)
    };
    out.beside.extend(al.beside);
    out.ambiguous.extend(al.ambiguous);
    out.over_bound |= al.over_bound;
    let entry = |seq: &'_ [Entry], i: usize| -> Option<usize> {
        seq.iter().position(|e| match e {
            Entry::Leaf(x) => *x == i,
            Entry::Flow(f) => f.open == i,
            Entry::Gap(_) => false,
        })
    };
    for (i, j) in al.pairs {
        out.pairs.push((i, j));
        let (Some(ea), Some(eb)) = (entry(sa, i), entry(sb, j)) else {
            continue;
        };
        if let (Entry::Flow(fa), Entry::Flow(fb)) = (&sa[ea], &sb[eb]) {
            if fa.parts.len() != fb.parts.len()
                || ia[fa.open].term.head() != ib[fb.open].term.head()
            {
                continue;
            }
            for ((ma, pa), (mb, pb)) in fa.parts.iter().zip(&fb.parts) {
                if let (Some(x), Some(y)) = (ma, mb) {
                    out.pairs.push((*x, *y));
                }
                level(pa, pb, ia, ib, ka, kb, out);
            }
            if let (Some(x), Some(y)) = (fa.end, fb.end) {
                out.pairs.push((x, y));
            }
        }
    }
}

/// Where each item sits in the IF and loop structure (`lower::CtlKind`):
/// the marker that opens its branch (an IF, ELSE or WHILE marker), and for
/// an ELSE or END marker the IF or WHILE it belongs to.
fn branches(items: &[Item]) -> Vec<(Option<usize>, Option<usize>)> {
    // (opener, the marker that opens the current branch)
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let frame = stack.last().map(|x| x.1);
        match it.term.head() {
            "ctl-if" | "ctl-while" | "ctl-try" | "ctl-block" => {
                out.push((frame, None));
                stack.push((i, i));
            }
            "ctl-else" | "ctl-catch" => match stack.pop() {
                Some((opener, _)) => {
                    out.push((stack.last().map(|x| x.1), Some(opener)));
                    stack.push((opener, i));
                }
                None => out.push((None, None)),
            },
            "ctl-end" => match stack.pop() {
                Some((opener, _)) => out.push((stack.last().map(|x| x.1), Some(opener))),
                None => out.push((None, None)),
            },
            _ => out.push((frame, None)),
        }
    }
    out
}

/// Keeps the pairs whose items sit in branches that are paired with each
/// other (and ELSE and END markers whose IF or WHILE markers are paired):
/// a statement inside an IF is never compared with one outside it, or in
/// the other branch, so equal pairs compare the control flow too. Returns
/// the kept pairs and the dropped ones.
type Pairs = Vec<(usize, usize)>;

fn same_branches(ia: &[Item], ib: &[Item], mut pairs: Pairs) -> (Pairs, Pairs) {
    if !ia.iter().chain(ib).any(is_ctl) {
        return (pairs, Vec::new());
    }
    let (fa, fb) = (branches(ia), branches(ib));
    pairs.sort_unstable();
    let mut kept: BTreeMap<usize, usize> = BTreeMap::new();
    let mut dropped = Vec::new();
    // Openers come before what they open, so they are decided first.
    let linked = |x: Option<usize>, y: Option<usize>, kept: &BTreeMap<usize, usize>| match (x, y) {
        (None, None) => true,
        (Some(x), Some(y)) => kept.get(&x) == Some(&y),
        _ => false,
    };
    for (i, j) in pairs {
        if linked(fa[i].0, fb[j].0, &kept) && linked(fa[i].1, fb[j].1, &kept) {
            kept.insert(i, j);
        } else {
            dropped.push((i, j));
        }
    }
    (kept.into_iter().collect(), dropped)
}

/// What matching the two statements' table names relies on. Across
/// dialects: case folding, and default schemas mapping to each other. In one
/// dialect: only a default schema written on one side and left out on the
/// other (`dbo.t` against `t`).
fn name_assumptions(a: &Analyzed, b: &Analyzed, x: &Item, y: &Item) -> Vec<Assumption> {
    let mut v = Vec::new();
    let defaults = |it: &Item| -> Vec<(String, String)> {
        it.names
            .iter()
            .filter_map(|(k, d)| d.clone().map(|d| (k.clone(), d)))
            .collect()
    };
    let (dx, dy) = (defaults(x), defaults(y));
    if a.dialect() != b.dialect() {
        if !x.names.is_empty() || !y.names.is_empty() {
            v.push(asm::make(asm::IDENT_FOLD));
        }
        if !dx.is_empty() || !dy.is_empty() {
            v.push(asm::make(asm::DEFAULT_SCHEMA));
        }
    } else {
        if dx
            .iter()
            .any(|(k, d)| dy.iter().any(|(k2, d2)| k == k2 && d != d2))
        {
            v.push(asm::make(asm::DEFAULT_SCHEMA));
        }
        if a.dialect().lexical().folding == sqldiff_syntax::IdentFolding::Collation
            && respelled(a, b, x, y)
        {
            v.push(asm::make(asm::TSQL_CI_NAMES));
        }
    }
    v
}

/// Whether a name or variable is spelled in more than one case across the
/// two statements (`Orders` and `orders`). Terms fold names, which T-SQL only
/// does under a case-insensitive catalog collation. Counted over both sides
/// together, so a side that mixes spellings, or two sides that swap them,
/// also count.
fn respelled(a: &Analyzed, b: &Analyzed, x: &Item, y: &Item) -> bool {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let toks = x
        .nodes
        .iter()
        .flat_map(|n| crate::normalize::norm_tokens(n, a.dialect()))
        .chain(
            y.nodes
                .iter()
                .flat_map(|n| crate::normalize::norm_tokens(n, b.dialect())),
        );
    for t in toks {
        match seen.get(&t.loose) {
            Some(s) if *s != t.strict => return true,
            Some(_) => {}
            None => {
                seen.insert(t.loose, t.strict);
            }
        }
    }
    false
}

fn compare_pair(
    a: &Analyzed,
    b: &Analyzed,
    x: &Item,
    y: &Item,
    wit: Option<(&Witnessing, [&[&Term]; 2])>,
    out: &mut Outcome,
) {
    // Counting only: one unit per pair compared.
    sqldiff_model::work::spend(sqldiff_model::work::Site::PairCompares, 1);
    let (na, nb) = (side_name(a), side_name(b));
    let la = location(a, &x.nodes);
    let lb = location(b, &y.nodes);
    let anchor = |t: &Term| crate::normalize::hash_strs(std::iter::once(t.to_string().as_str()));
    let push = |out: &mut Outcome,
                rule: &str,
                class: ChangeClass,
                verdict: Verdict,
                witness: String,
                asms: Vec<String>| {
        out.findings.push(Finding {
            fingerprint: fingerprint(&FingerprintInput {
                object: &a.object,
                class,
                rule,
                anchor_a: &anchor(&x.term),
                anchor_b: &anchor(&y.term),
            }),
            rule: rule.to_string(),
            class,
            severity: class.default_severity(),
            verdict,
            witness,
            a: Some(la.clone()),
            b: Some(lb.clone()),
            assumptions: asms,
        });
    };
    if (is_ctl(x) || is_ctl(y)) && x.term.head() != y.term.head() {
        let what = |it: &Item| match it.term.head() {
            "ctl-if" => "an IF condition",
            "ctl-while" => "a WHILE condition",
            "ctl-try" => "the start of a TRY part",
            "ctl-catch" => "the start of a CATCH block or exception handler",
            "ctl-rethrow" => "a rethrow of the caught error",
            "ctl-else" => "the start of an ELSE branch",
            "ctl-end" => "the end of an IF or loop",
            "ctl-break" => "a loop exit",
            "ctl-block" => "the start of a block a GOTO leaves",
            "ctl-exit" => "a jump out of a block",
            "ctl-continue" => "a CONTINUE",
            "ctl-call" => "a call",
            _ => "a statement",
        };
        push(
            out,
            "equiv.unproven",
            ChangeClass::Semantic,
            Verdict::Unknown,
            format!(
                "Statements (A line {}, B line {}) could not be shown equivalent: the control flow differs: A has {} where B has {}.",
                la.start_line,
                lb.start_line,
                what(x),
                what(y)
            ),
            Vec::new(),
        );
        return;
    }
    if let Some(e) = x
        .err
        .as_ref()
        .map(|e| (e, &na, line(a, &x.nodes)))
        .or(y.err.as_ref().map(|e| (e, &nb, line(b, &y.nodes))))
    {
        if x.term != y.term {
            push(
                out,
                "equiv.unsupported",
                ChangeClass::Semantic,
                Verdict::Unknown,
                format!(
                    "Statement equivalence was not checked (A line {}, B line {}): on {} line {}: {}.",
                    la.start_line, lb.start_line, e.1, e.2, e.0
                ),
                Vec::new(),
            );
            return;
        }
    }
    let c = compare::compare_across(&x.term, &y.term, a.artifact.dialect, b.artifact.dialect);
    // Equal terms say nothing about columns the catalogs type differently
    // (`Canon::column_pairs`). A difference the terms show stays one.
    if c.mismatches.is_empty() {
        if let Some(why) = x.columns.as_ref().or(y.columns.as_ref()) {
            push(
                out,
                "equiv.unproven",
                ChangeClass::Semantic,
                Verdict::Unknown,
                format!(
                    "Statements (A line {}, B line {}) could not be shown equivalent: {why}.",
                    la.start_line, lb.start_line
                ),
                Vec::new(),
            );
            return;
        }
    }
    let mut asms: Vec<Assumption> = x.asm.clone();
    for s in name_assumptions(a, b, x, y) {
        if !asms.iter().any(|z| z.id == s.id) {
            asms.push(s);
        }
    }
    for s in y.asm.iter().chain(c.assumptions.iter()) {
        if !asms.iter().any(|z| z.id == s.id) {
            asms.push(s.clone());
        }
    }
    let ids: Vec<String> = asms.iter().map(|s| s.id.clone()).collect();
    if c.mismatches.is_empty() {
        out.equal += 1;
        for r in c.refinements {
            out.refine(r);
        }
        if x.term.is("raw") {
            // Same dialect, same tokens.
        } else {
            out.structural += 1;
        }
        for s in asms {
            out.assume(s);
        }
        for d in x.disc.iter().chain(&y.disc) {
            out.normalize(format!("proven from the catalog: {d}"));
        }
        return;
    }
    let mut explained = Vec::new();
    let mut unexplained = Vec::new();
    let mut excluded = None;
    for m in &c.mismatches {
        let filtered = compare::excluded_witness(m, &x.term, &y.term);
        match compare::explain(m, &na, &nb).filter(|_| filtered.is_none()) {
            Some(e) => {
                if !explained
                    .iter()
                    .any(|(_, r, _): &(ChangeClass, &str, String)| *r == e.1)
                {
                    explained.push(e);
                }
            }
            None => unexplained.push(m),
        }
        excluded = excluded.or(filtered);
    }
    if !explained.is_empty() {
        for s in &asms {
            out.assume(s.clone());
        }
        for (class, rule, witness) in explained {
            push(out, rule, class, Verdict::Different, witness, ids.clone());
        }
        return;
    }
    if let Some((w, later)) = wit {
        match xwit::search(&x.term, &y.term, &w.a, &w.b, later) {
            Ok(found) => {
                let mut extra = found.assumptions;
                if !w.certain {
                    extra.push(edit::witness_path());
                }
                for s in extra {
                    if !asms.iter().any(|z| z.id == s.id) {
                        asms.push(s);
                    }
                }
                for s in &asms {
                    out.assume(s.clone());
                }
                let ids = asms.iter().map(|s| s.id.clone()).collect();
                push(
                    out,
                    "equiv.witness",
                    ChangeClass::Semantic,
                    Verdict::Different,
                    format!(
                        "Statements (A line {}, B line {}) differ. {}.",
                        la.start_line, lb.start_line, found.witness
                    ),
                    ids,
                );
                return;
            }
            Err(e) => {
                if std::env::var_os("SQLDIFF_DEBUG_TERMS").is_some() {
                    eprintln!("witness: {e}");
                }
            }
        }
    }
    let m = unexplained[0];
    let mut what = excluded.unwrap_or_else(|| {
        compare::describe_unknown(m, &na, &nb).unwrap_or_else(|| compare::mismatch_text(m))
    });
    if let Some(why) = x.breaks.as_ref().or(y.breaks.as_ref()) {
        what = format!("{what}; {why}");
    }
    push(
        out,
        "equiv.unproven",
        ChangeClass::Semantic,
        Verdict::Unknown,
        format!(
            "Statements (A line {}, B line {}) could not be shown equivalent: {what}{}.",
            la.start_line,
            lb.start_line,
            if unexplained.len() > 1 {
                format!(" (+{} more)", unexplained.len() - 1)
            } else {
                String::new()
            }
        ),
        Vec::new(),
    );
}

/// Declared types of the `DECLARE` statements behind an item, in order.
fn declared_types(it: &Item, side: &Analyzed) -> Vec<Option<ast::Type>> {
    it.nodes
        .iter()
        .filter_map(|n| match ast::parse_stmt(&ast::tokens(n), side.dialect()) {
            Ok(ast::Stmt::Declare { ty, .. }) => Some(ty.map(|t| ast::Type {
                name: t.name.to_ascii_uppercase(),
                args: t.args,
            })),
            _ => None,
        })
        .collect()
}

/// Same dialect: re-examines statements the structural diff could only call
/// "modified". Equal ones are dropped (counted as structural), and ones with a
/// known behavioural difference become "different" with a witness.
pub fn refine_modified(
    a: &Analyzed,
    b: &Analyzed,
    sa: &Schema,
    sb: &Schema,
    findings: &mut Vec<Finding>,
    out: &mut Outcome,
) {
    if !findings
        .iter()
        .any(|f| f.rule == "stmt.modified" && f.verdict == Verdict::Unknown)
    {
        return;
    }
    let ua = lower::lower_against(a, b.dialect());
    let ub = lower::lower_against(b, a.dialect());
    let ia = items(&ua, sa, sb, true, ub.dialect);
    let ib = items(&ub, sb, sa, true, ua.dialect);
    sqldiff_model::work::spend(
        sqldiff_model::work::Site::ItemsBuilt,
        (ia.len() + ib.len()) as u64,
    );
    // The first item (not a marker) one of whose nodes starts at each byte
    // offset: a finding names its statement by that offset, and a scan of
    // all items per finding was quadratic in a long script.
    let by_start = |items: &[Item]| -> BTreeMap<usize, usize> {
        let mut m = BTreeMap::new();
        for (i, it) in items.iter().enumerate() {
            // IF and loop markers are not statements: an END or ELSE marker
            // starts where its whole IF does, which a finding on the IF names.
            if is_ctl(it) {
                continue;
            }
            for n in &it.nodes {
                m.entry(cst::sig_range(n).0).or_insert(i);
            }
        }
        m
    };
    let (starts_a, starts_b) = (by_start(&ia), by_start(&ib));
    let find = |starts: &BTreeMap<usize, usize>, side: Side, f: &Finding| -> Option<usize> {
        let loc = if side == Side::A {
            f.a.as_ref()?
        } else {
            f.b.as_ref()?
        };
        starts.get(&loc.byte_start).copied()
    };
    let mut keep = Vec::new();
    for f in findings.drain(..) {
        if f.rule != "stmt.modified" || f.verdict != Verdict::Unknown {
            keep.push(f);
            continue;
        }
        let (Some(i), Some(j)) = (find(&starts_a, Side::A, &f), find(&starts_b, Side::B, &f))
        else {
            keep.push(f);
            continue;
        };
        if declared_types(&ia[i], a) != declared_types(&ib[j], b) {
            // The terms leave out the declared type, which converts the value.
            keep.push(f);
            continue;
        }
        let prefixes = |it: &Item| -> Vec<bool> {
            it.nodes.iter().flat_map(second::string_prefixes).collect()
        };
        if prefixes(&ia[i]) != prefixes(&ib[j]) {
            // The terms read N'x' and 'x' as one string, which is right
            // across dialects; in one dialect the type of a literal, and
            // whether a character survives, depends on the prefix.
            keep.push(f);
            continue;
        }
        let mut sub = Outcome::default();
        compare_pair(a, b, &ia[i], &ib[j], None, &mut sub);
        if std::env::var_os("SQLDIFF_DEBUG_TERMS").is_some() {
            eprintln!(
                "A: {}{}",
                ia[i].term,
                ia[i]
                    .err
                    .as_ref()
                    .map(|e| format!("  [{e}]"))
                    .unwrap_or_default()
            );
            eprintln!(
                "B: {}{}",
                ib[j].term,
                ib[j]
                    .err
                    .as_ref()
                    .map(|e| format!("  [{e}]"))
                    .unwrap_or_default()
            );
            for g in &sub.findings {
                eprintln!("=> {} {:?} {}", g.rule, g.verdict, g.witness);
            }
        }
        let settled = crate::coverage::Receipt::Judged {
            rule: "statement equivalence",
            a: f.a.as_ref().map(crate::coverage::Part::at),
            b: f.b.as_ref().map(crate::coverage::Part::at),
        };
        if sub.findings.is_empty() {
            out.receipts.push(settled);
            out.structural += 1;
            for s in sub.assumptions {
                out.assume(s);
            }
            for nrm in sub.normalizations {
                out.normalize(nrm);
            }
            out.passed_over |= sub.passed_over || sub.noted.iter().any(|v| !v.is_empty());
            for r in sub.refinements {
                out.refine(r);
            }
        } else if sub.findings.iter().any(|g| g.verdict == Verdict::Different) {
            out.receipts.push(settled);
            for s in sub.assumptions {
                out.assume(s);
            }
            keep.extend(
                sub.findings
                    .into_iter()
                    .filter(|g| g.verdict == Verdict::Different),
            );
        } else {
            keep.push(f);
        }
    }
    *findings = keep;
}

#[cfg(test)]
mod lower_tests;
#[cfg(test)]
mod view_tests;

#[cfg(test)]
mod crossing_tests {
    use super::crossing_pairs;

    /// Compares every two pairs, as the code did before `crossing_pairs`.
    fn brute(pairs: &[(usize, usize)]) -> Vec<bool> {
        pairs
            .iter()
            .map(|&(i, j)| {
                pairs
                    .iter()
                    .any(|&(x, y)| (x < i && y > j) || (x > i && y < j))
            })
            .collect()
    }

    #[test]
    fn crossing_pairs_agree_with_comparing_every_two() {
        // A small deterministic generator of pair lists with repeated
        // indexes on either side.
        let mut seed = 12345u64;
        let mut next = |m: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) % m) as usize
        };
        for _ in 0..500 {
            let n = next(12);
            let pairs: Vec<(usize, usize)> = (0..n).map(|_| (next(6), next(6))).collect();
            assert_eq!(crossing_pairs(&pairs), brute(&pairs), "{pairs:?}");
        }
    }
}

#[cfg(test)]
mod innermost_tests {
    use super::{innermost, Anchor, InnermostIndex};

    /// The index gives what the scan gave, at every position, for spans that
    /// nest, tie, touch, repeat and are empty.
    #[test]
    fn the_index_agrees_with_the_scan() {
        let mut seed = 987654321u64;
        let mut next = |m: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) % m) as usize
        };
        for round in 0..400 {
            let n = next(14);
            let span = |next: &mut dyn FnMut(u64) -> usize| {
                let s = next(20);
                (s, s + next(8))
            };
            let anchors: Vec<Anchor> = (0..n)
                .map(|_| Anchor {
                    a: span(&mut next),
                    b: span(&mut next),
                })
                .collect();
            for side_a in [true, false] {
                let index = InnermostIndex::new(&anchors, side_a);
                for at in 0..32 {
                    assert_eq!(
                        index.at(at),
                        innermost(&anchors, side_a, at),
                        "round {round} side_a {side_a} at {at}: {anchors:?}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod align_bound_tests {
    use super::*;

    fn items(keys: &'static [&'static str]) -> Vec<Slot<'static>> {
        keys.iter()
            .enumerate()
            .map(|(i, k)| Slot::Item(i, k, false))
            .collect()
    }

    #[test]
    fn over_the_cell_bound_nothing_is_paired_and_it_says_so() {
        let a = items(&["x", "y", "z"]);
        let mut b = items(&["x", "z"]);
        b.push(Slot::Gap(0));
        let within = align_certain_within(&a, &b, 100);
        assert!(!within.over_bound);
        assert!(!within.pairs.is_empty());
        let over = align_certain_within(&a, &b, 8);
        assert!(over.over_bound);
        assert!(over.pairs.is_empty() && over.beside.is_empty());
    }
}
