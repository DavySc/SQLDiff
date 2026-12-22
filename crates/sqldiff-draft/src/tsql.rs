//! T-SQL → PostgreSQL and T-SQL → Db2 for i rules (token level over the
//! lossless CST). One walk serves both targets: statements, expressions and
//! refusals are shared, and the target decides the spelling (PL/pgSQL or SQL
//! PL) and the notes. Db2 for i output relies on the corrected vendor facts
//! in docs/vendor-facts-verification.md; facts that were never checked on a
//! real system (V4, V9, V15, parts of V14) only ever appear as assumptions.
//!
//! Each rule either converts faithfully, converts and records the assumption
//! it needs (a note), or refuses, in which case the unit is kept as a comment
//! and marked not converted. Behavioural checks are left to the engine.

use std::collections::{BTreeMap, BTreeSet};

use sqldiff_syntax::{Dialect, SyntaxElement, SyntaxKind, SyntaxNode};
use SyntaxKind::*;

use sqldiff_equiv::catalog::record::SourceReads;
use sqldiff_equiv::catalog::ParamMode;
use sqldiff_equiv::classify::{pg_rolls_back, rollback_rethrow};

use crate::tok::{
    any_sig, count_tokens, find_word, lead_words, matching, next_sig, prev_sig, sig, snake,
    split_commas, tokens, trimmed, T,
};
use sqldiff_units::out::Out;
use sqldiff_units::{Note, Status};

mod bits;
mod geography;
mod paging;
mod temporal;
mod trigger;

const INDENT: usize = 2;

const BIT_SMALLINT: &str = "BIT becomes SMALLINT, which keeps comparisons with 1 and 0: T-SQL stores any non-zero value as 1, SMALLINT stores it as given (literals are written as 0 or 1). Equal if only 0, 1 and NULL are written.";

/// Rule id of a refusal because of where the unit stands.
const CONTEXT: &str = "not-converted.context";
/// The rule of a statement refused for SQL Server metadata (`sys.*`,
/// SERVERPROPERTY, OBJECT_ID, …), so the review lists them as one group.
const METADATA: &str = "tsql.server-metadata";

/// The idiom rules (`sqldiff_equiv::rules`), for what the token rules refuse.
mod rules {
    pub use sqldiff_equiv::rules::convert::{convert_nodes, Options, Piece};
    pub use sqldiff_equiv::rules::rewrite::NoFacts;
    pub use sqldiff_equiv::rules::rule::{RuleSet, Status};
}

/// The rule id of the per-statement exception blocks.
/// The PostgreSQL conditions of the errors that end a T-SQL batch (the
/// profile's batch-abort rows: conversion, lock, name resolution, cancel),
/// which an exception block of [`CONTINUE_RULE`] re-raises.
const CONTINUE_RERAISE: &str = "invalid_text_representation OR invalid_datetime_format OR datetime_field_overflow OR deadlock_detected OR serialization_failure OR lock_not_available OR undefined_table OR undefined_column OR undefined_function OR raise_exception OR query_canceled";

pub const CONTINUE_RULE: &str = "tsql.txn.continue";

thread_local! {
    static NO_CONTINUE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether neither variant switch is on (no [`without_continuation`], no
/// [`with_plain_routines`] on this thread): the draft built now is the
/// pass-1 one, which a stored draft entry stands for.
pub fn variant_switches_off() -> bool {
    !NO_CONTINUE.with(|c| c.get()) && PLAIN_AT.with(|p| p.borrow().is_empty())
}

/// Runs `f` with the exception blocks of [`continuation_points`] switched off.
pub fn without_continuation<T>(f: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            NO_CONTINUE.with(|c| c.set(false));
        }
    }
    NO_CONTINUE.with(|c| c.set(true));
    let _reset = Reset;
    f()
}

thread_local! {
    /// Sorted source offsets of the routines converted without exception
    /// blocks whatever they hold (see [`with_plain_routines`]).
    static PLAIN_AT: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `f` with the routines starting at the source offsets `at` (sorted)
/// converted without the exception blocks of [`continuation_points`], the
/// others as they would be: a variant chosen for each routine on its own.
pub fn with_plain_routines<T>(at: &[usize], f: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PLAIN_AT.with(|p| p.borrow_mut().clear());
        }
    }
    PLAIN_AT.with(|p| *p.borrow_mut() = at.to_vec());
    let _reset = Reset;
    f()
}

pub(crate) fn convert(
    root: &SyntaxNode,
    src: &str,
    to: Dialect,
    catalog: Option<SourceReads<'_>>,
    claims: crate::table_vars::ClaimReads<'_>,
    options: sqldiff_units::RuleOptions,
) -> Out {
    let mut cx = Cx {
        src,
        lines: std::cell::OnceCell::new(),
        to,
        options,
        catalog,
        claims,
        loops: Vec::new(),
        goto_open: Vec::new(),
        goto_scan: std::cell::RefCell::new(None),
        labels: 0,
        cursors: Vec::new(),
        cursor_plans: BTreeMap::new(),
        xact_abort: false,
        seen_work: false,
        tables: BTreeMap::new(),
        routine: None,
        routine_parts: Vec::new(),
        rolls_back: false,
        savepoints: Vec::new(),
        vars: BTreeMap::new(),
        notes: Vec::new(),
        trace: Vec::new(),
        stepped: 0,
        mode: Mode::Top,
        in_catch: false,
        in_try: false,
        in_cast: false,
        return_code: false,
        rows_fn: false,
        results: Vec::new(),
        rows_failed: None,
        rows_why: None,
        rs_cursors: Vec::new(),
        cursor_why: None,
        stmt_top: false,
        txn_control: false,
        wrapper: None,
        autocommit: Vec::new(),
        cont: Vec::new(),
        cont_used: false,
        no_cont: NO_CONTINUE.with(|c| c.get()),
        refusals: 0,
        decls: Vec::new(),
        rc_scratch: false,
        context: false,
        dynamic: Vec::new(),
        dynamic_from: Vec::new(),
        scope: None,
        local: std::cell::OnceCell::new(),
        catalog_types: std::cell::OnceCell::new(),
        own_tables: Vec::new(),
        bit_cols: Vec::new(),
        bit_unhandled: Vec::new(),
        bit_outer: None,
        bit_aliases: Vec::new(),
        ret_bit: false,
        ret_dt: Dt::Other,
        view_query: false,
        trigger: None,
        seq_defaults: Vec::new(),
        table_cols: Vec::new(),
        in_table_check: false,
        table_items: Vec::new(),
        left_out_indexes: Vec::new(),
        alias_types: BTreeMap::new(),
        unresolved_types: std::cell::RefCell::new(BTreeSet::new()),
        update_ctes: Vec::new(),
        stmt_ctes: Vec::new(),
        stmt_insert: false,
    };
    let mut out = Out::default();
    let els: Vec<SyntaxElement> = root.children_with_tokens().collect();
    let mut joined = 0;
    for (i, el) in els.iter().cloned().enumerate() {
        match el {
            SyntaxElement::Node(n) if n.kind() == BATCH => cx.batch(&mut out, &n),
            SyntaxElement::Node(n) if n.kind().is_unit() => {
                cx.list_unit(&mut out, &els, i, 0, &mut joined, false)
            }
            SyntaxElement::Token(t) if matches!(t.kind(), LINE_COMMENT | BLOCK_COMMENT) => {
                out.lines(0, t.text())
            }
            SyntaxElement::Token(t)
                if t.kind() == WHITESPACE
                    && t.text().contains("\n\n")
                    && !out.text.is_empty()
                    && !out.text.ends_with("\n\n") =>
            {
                out.push("\n");
            }
            _ => {}
        }
    }
    // Completeness of the trace: a unit whose text the rules changed (beyond
    // layout, terminators and letter case) names at least one rule.
    #[cfg(debug_assertions)]
    for u in &out.units {
        let a = sqldiff_units::trace_text(src.get(u.src.0..u.src.1).unwrap_or(""));
        let b = sqldiff_units::trace_text(out.text.get(u.out.0..u.out.1).unwrap_or(""));
        assert!(
            a == b || !u.trace.is_empty(),
            "the rules rewrote {:?} as {:?} without a trace step",
            src.get(u.src.0..u.src.1).unwrap_or(""),
            out.text.get(u.out.0..u.out.1).unwrap_or("")
        );
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Plain SQL script.
    Top,
    /// Body of a procedure.
    Proc,
    /// Body of a scalar function.
    Func,
    /// A T-SQL script with variables or control flow, run as a `DO` block.
    Do,
}

/// Whether a unit holds a table variable's DECLARE (`DECLARE @t [AS] TABLE
/// (…)`, as the rules recognise it) at any depth.
fn declares_table_variable(n: &SyntaxNode) -> bool {
    n.descendants()
        .any(|d| d.kind() == STATEMENT && crate::table_vars::table_variable_declare(&d))
}

/// A forward jump of one statement list, written as a labelled block.
struct GotoRegion {
    /// Index in the list of the first unit holding a `GOTO` to the label.
    start: usize,
    /// Index of the label.
    label: usize,
    /// The label, lower-cased.
    name: String,
    node: SyntaxNode,
}

#[derive(Debug, Clone)]
struct Var {
    name: String,
    string: bool,
    numeric: bool,
    /// The T-SQL type, for DATEADD.
    dt: Dt,
}

/// The variable a CALL passes for a callee's `return_code` it does not read.
const RC_SCRATCH: &str = "rc_scratch";

/// A hoisted declaration: the DECLARE statement's span and the lines it adds.
struct Decl {
    src: (usize, usize),
    lines: Vec<String>,
    notes: Vec<Note>,
    trace: Vec<sqldiff_units::Step>,
}

/// PostgreSQL built-in type names (and their spellings) that an unqualified
/// name finds in pg_catalog before any schema of the search path, the
/// pseudo-types and the `serial` family the parser reads in a column
/// definition (`x serial` is an auto-increment column, not a domain).
const PG_TYPE_NAMES: &[&str] = &[
    "_aclitem",
    "aclitem",
    "any",
    "anyarray",
    "anycompatible",
    "anycompatiblearray",
    "anycompatiblemultirange",
    "anycompatiblenonarray",
    "anycompatiblerange",
    "anyelement",
    "anyenum",
    "anymultirange",
    "anynonarray",
    "anyrange",
    "bigint",
    "bigserial",
    "bit",
    "bool",
    "boolean",
    "box",
    "bpchar",
    "bytea",
    "char",
    "character",
    "cid",
    "cidr",
    "circle",
    "cstring",
    "date",
    "datemultirange",
    "daterange",
    "decimal",
    "double",
    "event_trigger",
    "fdw_handler",
    "float",
    "float4",
    "float8",
    "gtsvector",
    "index_am_handler",
    "inet",
    "int",
    "int2",
    "int4",
    "int4multirange",
    "int4range",
    "int8",
    "int8multirange",
    "int8range",
    "integer",
    "internal",
    "interval",
    "json",
    "jsonb",
    "jsonpath",
    "language_handler",
    "line",
    "lseg",
    "macaddr",
    "macaddr8",
    "money",
    "name",
    "numeric",
    "nummultirange",
    "numrange",
    "oid",
    "opaque",
    "path",
    "pg_brin_bloom_summary",
    "pg_brin_minmax_multi_summary",
    "pg_ddl_command",
    "pg_dependencies",
    "pg_lsn",
    "pg_mcv_list",
    "pg_ndistinct",
    "pg_node_tree",
    "pg_snapshot",
    "point",
    "polygon",
    "precision",
    "real",
    "record",
    "refcursor",
    "regclass",
    "regcollation",
    "regconfig",
    "regdictionary",
    "regnamespace",
    "regoper",
    "regoperator",
    "regproc",
    "regprocedure",
    "regrole",
    "regtype",
    "serial",
    "serial2",
    "serial4",
    "serial8",
    "smallint",
    "smallserial",
    "table_am_handler",
    "text",
    "tid",
    "time",
    "timestamp",
    "timestamptz",
    "timetz",
    "trigger",
    "tsm_handler",
    "tsmultirange",
    "tsquery",
    "tsrange",
    "tstzmultirange",
    "tstzrange",
    "tsvector",
    "txid_snapshot",
    "unknown",
    "uuid",
    "varbit",
    "varchar",
    "void",
    "xid",
    "xid8",
    "xml",
];

/// An alias type created in the file: the domain it became and what a
/// column of it inherits.
#[derive(Clone)]
struct AliasType {
    /// The domain name as written in the target.
    domain: String,
    /// `Some(true)` for `NOT NULL`, `Some(false)` for `NULL`.
    not_null: Option<bool>,
    string: bool,
    numeric: bool,
    /// The base type's class, as a column, variable or parameter of the
    /// alias reads in expressions (a bit alias takes the bit rewrites).
    dt: Dt,
    /// The base type as written: converting it again at a use gives the
    /// notes the base type carries (ASM-TINYINT, ASM-BIT-BOOLEAN, …).
    base: Vec<T>,
}

struct Cx<'a> {
    src: &'a str,
    /// Line starts of `src`, built when the first refusal needs a line: the
    /// source line of a statement is found by binary search, not by counting
    /// newlines from the start of the file for each one.
    lines: std::cell::OnceCell<sqldiff_syntax::LineIndex>,
    /// Target dialect: PostgreSQL or Db2 for i.
    to: Dialect,
    /// The options this conversion runs with.
    options: sqldiff_units::RuleOptions,
    /// The source catalog of the whole tree being converted, when there is one.
    catalog: Option<SourceReads<'a>>,
    /// The temporary table names the tree's table variables claim, by the
    /// routine that first declared one: a table variable that would take
    /// another routine's name is refused.
    claims: crate::table_vars::ClaimReads<'a>,
    /// Db2: labels of the enclosing WHILE loops (LEAVE/ITERATE need one).
    loops: Vec<String>,
    /// PostgreSQL: lower-cased T-SQL labels whose `<<goto_l>> BEGIN` block is
    /// open, so a `GOTO l` inside is an `EXIT goto_l`.
    goto_open: Vec<String>,
    /// The labels and jumps of the routine being converted, scanned once
    /// (every statement list with a label asks for them).
    goto_scan: std::cell::RefCell<Option<std::rc::Rc<GotoScan>>>,
    /// Db2: loop labels handed out in this routine or script.
    labels: usize,
    /// Db2: result-set cursors of the routine, declared after the variables.
    cursors: Vec<Decl>,
    /// PostgreSQL: the cursor loops of this routine or script, by lower-case
    /// cursor name: the plan its statements follow, or why it is refused.
    cursor_plans: BTreeMap<String, Result<CursorPlan, String>>,
    /// Db2: `SET XACT_ABORT ON` seen; the routine gets an EXIT handler that
    /// rolls back and resignals.
    xact_abort: bool,
    /// A statement that does work ran before (XACT_ABORT ON must come first).
    seen_work: bool,
    /// Table variables (lower-case name without `@`) → the temporary table
    /// they became (`SESSION.tv_…` on Db2 for i, `pg_temp.tv_…` on PostgreSQL).
    tables: BTreeMap<String, String>,
    /// Name of the routine being converted: part of its table variables'
    /// temporary table names (`classify::table_variable_table`).
    routine: Option<String>,
    /// The name parts of the procedure or function being converted, as its
    /// header writes them, unquoted (`OBJECT_NAME(@@PROCID)`).
    routine_parts: Vec<String>,
    /// The routine or script rolls back outside a CATCH that only rolls back
    /// and rethrows (PostgreSQL: a rollback empties a temporary table).
    rolls_back: bool,
    /// Savepoint names set with SAVE TRANSACTION in this routine or script.
    savepoints: Vec<String>,
    vars: BTreeMap<String, Var>,
    /// Notes of the unit being converted.
    notes: Vec<Note>,
    /// The rewrites made in the unit being converted (`step`).
    trace: Vec<sqldiff_units::Step>,
    /// How many times `step` was called, deduplicated or not: lets the
    /// expression walk see whether a branch recorded its rewrite.
    stepped: usize,
    mode: Mode,
    in_catch: bool,
    /// Inside the TRY part of a `BEGIN … EXCEPTION` block (a subtransaction).
    in_try: bool,
    /// Mapping the target type of CAST/CONVERT (string lengths default to 30 there, 1 elsewhere).
    in_cast: bool,
    /// A procedure returns a value somewhere: it gets an INOUT `return_code`.
    return_code: bool,
    /// PostgreSQL: the procedure returns a result set, so it becomes a
    /// function RETURNS TABLE (Davy's decision of 2026-10-30).
    rows_fn: bool,
    /// The result columns (name, type) of each result set converted to
    /// RETURN QUERY in the routine.
    results: Vec<Vec<(String, String)>>,
    /// Why a procedure that returns a result set cannot become a function.
    rows_failed: Option<String>,
    /// Why a procedure that returns a result set was not made a function.
    rows_why: Option<String>,
    /// PostgreSQL: the procedure returns its result sets through INOUT
    /// refcursor parameters (`result_set_1`, …): the start offset of each
    /// result statement, in source order (`cursor_plan`).
    rs_cursors: Vec<usize>,
    /// Why the result sets were not given refcursor parameters.
    cursor_why: Option<String>,
    /// The statement being converted runs exactly once whenever the
    /// routine gets that far: directly in the routine body, outside any IF,
    /// loop or TRY … CATCH.
    stmt_top: bool,
    /// PostgreSQL: the procedure body COMMITs or ROLLs BACK, which a
    /// SECURITY DEFINER procedure may not.
    txn_control: bool,
    /// PostgreSQL: where the `BEGIN TRAN` and the `COMMIT` of a transaction
    /// that wraps all the durable work of the routine or script start
    /// ([`txn_wrapper`]); both are dropped.
    wrapper: Option<(usize, usize)>,
    /// PostgreSQL: where the T-SQL body commits a statement on its own
    /// (autocommit outside an explicit transaction, [`autocommit_points`]);
    /// a COMMIT follows each of them.
    autocommit: Vec<usize>,
    /// PostgreSQL: a body without `SET XACT_ABORT ON` goes on after a failing
    /// statement ([`continuation_points`]): where each statement that can
    /// fail starts, and whether a COMMIT follows it.
    cont: Vec<(usize, bool)>,
    /// A statement of the unit was wrapped in an exception block, and the
    /// statements refused so far: with a refusal the plan is dropped (the
    /// stand-in for the refused statement stops the procedure).
    cont_used: bool,
    no_cont: bool,
    refusals: usize,
    decls: Vec<Decl>,
    /// A CALL passed `RC_SCRATCH`: the DECLARE section declares it.
    rc_scratch: bool,
    /// The unit being converted was refused because of where it stands, not
    /// for want of a rule: the idiom rules, which see statements out of
    /// context, must not take it either.
    context: bool,
    /// Variables (lower case, without `@`) whose value is run as dynamic SQL
    /// in this routine or script: `EXEC (@sql)`, `sp_executesql @sql`.
    dynamic: Vec<String>,
    /// For each variable in `dynamic`: the assignments (by text range) whose
    /// value reaches a statement that runs it and is not converted, or None
    /// when any assignment may (`drop_known_dynamic`).
    dynamic_from: Vec<(String, Option<Vec<Span>>)>,
    /// The tables of the statement being converted, for column types.
    scope: Option<Scope>,
    /// Without a tree catalog: one read from this input, made when needed.
    local: std::cell::OnceCell<sqldiff_equiv::catalog::Catalog>,
    /// The distinct column types (base name, arguments) of `type_catalog`,
    /// sorted, made when first needed: asking "is any column a bit" must
    /// not walk every column of the catalog for every expression.
    catalog_types: std::cell::OnceCell<Vec<(String, Vec<u32>)>>,
    /// The table variables and `#` tables this routine or script declared
    /// so far, for the types of their columns (names lower case).
    own_tables: Vec<sqldiff_equiv::catalog::Table>,
    /// The BIT columns of the table being created or altered (lower case).
    bit_cols: Vec<String>,
    /// PostgreSQL: places where a bit meets a number with no exact rewrite.
    bit_unhandled: Vec<String>,
    /// Edits the next `expr` call applies to its slice, around its own
    /// (a value stored in a bit, from `bit_store_text`).
    bit_outer: Option<bits::BitEdits>,
    /// Names the statement gives a bit in a select list (`IsActive AS a`),
    /// lower case: a derived table's bit column, read outside it.
    bit_aliases: Vec<String>,
    /// The function being converted returns BIT.
    ret_bit: bool,
    /// The type of the function being converted, when it is an integer
    /// (`Dt::Other` otherwise): a RETURNed fraction is truncated.
    ret_dt: Dt,
    /// The query of a view is being converted: its ORDER BY does not order
    /// the view's rows.
    view_query: bool,
    /// The trigger whose body is being converted, for one of its events.
    trigger: Option<trigger::Trig>,
    /// Db2: columns of the table being created whose T-SQL default is
    /// `NEXT VALUE FOR seq` (column, sequence), filled by a trigger.
    seq_defaults: Vec<(String, String)>,
    /// The columns of the table being created (lower case, unquoted).
    table_cols: Vec<String>,
    /// Converting a CHECK constraint: ISJSON has a rule there only.
    in_table_check: bool,
    /// The column list items of the table being created.
    table_items: Vec<Vec<T>>,
    /// Indexes the conversion left out (columnstore), lower case.
    left_out_indexes: Vec<String>,
    /// Alias types this file creates (`CREATE TYPE n FROM base`), by schema
    /// and name (lower case, `dbo` for none).
    alias_types: BTreeMap<(String, String), AliasType>,
    /// Column types read from the catalog that name a user type this file
    /// does not create (an alias type defined in another file, a CLR or
    /// table type): what a rewrite reads off the column's base type is
    /// unknown for them. Filled by `dt_cat`, taken by `guard_bits`, which
    /// refuses the statement.
    unresolved_types: std::cell::RefCell<BTreeSet<String>>,
    /// The CTEs of the `WITH … UPDATE … FROM` being converted (lower case),
    /// with the GROUP BY key their query returns (`group_key`), if any.
    update_ctes: Vec<(String, Option<Vec<String>>)>,
    /// The CTEs of the `WITH … INSERT` being converted, for what the
    /// columns it stores in a bit hold.
    stmt_ctes: Vec<bits::CteDef>,
    /// An INSERT is being converted: `t (cols) SELECT` is its target.
    stmt_insert: bool,
}

/// A refusal: the unit is kept as a comment with this reason.
struct No(String);

type R<T> = Result<T, No>;

fn no<T>(reason: impl Into<String>) -> R<T> {
    Err(No(reason.into()))
}

/// A refusal for a SQL Server-only feature the target has no counterpart
/// for (`impossible`): still not converted, reported in its own bucket.
fn impossible<T>(x: sqldiff_units::impossible::Feature, why: impl AsRef<str>) -> R<T> {
    no(sqldiff_units::impossible::reason(x, why.as_ref()))
}

impl<'a> Cx<'a> {
    fn db2(&self) -> bool {
        self.to == Dialect::Db2i
    }

    /// The target's wording: PostgreSQL or Db2 for i.
    fn pick<'s>(&self, pg: &'s str, db2: &'s str) -> &'s str {
        if self.db2() {
            db2
        } else {
            pg
        }
    }

    fn note(&mut self, status: Status, rule: &str, text: &str) {
        if !self.notes.iter().any(|n| n.rule == rule) {
            self.notes.push(Note {
                status,
                rule: rule.to_string().into(),
                text: text.to_string().into(),
            });
        }
    }

    /// Records that `rule` rewrote the input bytes `span`: every rewrite
    /// leaves a step, with or without a note (see `sqldiff_units::Step`).
    fn step(&mut self, rule: &str, span: (usize, usize)) {
        self.step_with(rule, span, None);
    }

    /// `step` with what the rule was applied with.
    fn step_with(&mut self, rule: &str, span: (usize, usize), inst: Option<String>) {
        self.stepped += 1;
        let st = sqldiff_units::Step {
            rule: rule.to_string(),
            start: span.0,
            end: span.1,
            inst,
        };
        if !self.trace.contains(&st) {
            self.trace.push(st);
        }
    }

    /// `step` over the input the significant tokens of `ts` cover; a slice
    /// of trivia alone names its first token's place.
    fn step_ts(&mut self, rule: &str, ts: &[T]) {
        let sp = crate::tok::span(ts)
            .or_else(|| ts.first().map(|t| t.pos))
            .unwrap_or((0, 0));
        self.step(rule, sp);
    }

    /// `step_ts` with what the rule was applied with.
    fn step_ts_with(&mut self, rule: &str, ts: &[T], inst: impl Into<String>) {
        let sp = crate::tok::span(ts)
            .or_else(|| ts.first().map(|t| t.pos))
            .unwrap_or((0, 0));
        self.step_with(rule, sp, Some(inst.into()));
    }

    /// `step` over a node's significant text.
    fn step_node(&mut self, rule: &str, n: &SyntaxNode) {
        self.step(rule, Self::range(n));
    }

    fn take_trace(&mut self) -> Vec<sqldiff_units::Step> {
        std::mem::take(&mut self.trace)
    }

    /// Writes the unit for `src` with the notes and steps gathered for it.
    fn emit(&mut self, out: &mut Out, src: (usize, usize), indent: usize, text: &str) {
        let notes = self.take_notes();
        let trace = self.take_trace();
        out.unit(src, indent, text, notes, trace);
    }

    /// A refusal because of the unit's context (see `context`).
    fn misplaced<T>(&mut self, reason: &str) -> R<T> {
        self.context = true;
        no(reason)
    }

    /// Why the procedure was not made a function RETURNS TABLE, as a clause.
    fn rows_why(&self) -> String {
        if self.mode != Mode::Proc || self.db2() {
            return String::new();
        }
        let mut out = String::new();
        if let Some(w) = &self.rows_why {
            out.push_str(&format!(
                ", and it was not made a function RETURNS TABLE because {w}"
            ));
        }
        if let Some(c) = &self.cursor_why {
            out.push_str(&format!(
                ", and it was not given refcursor parameters for its result sets because {c}"
            ));
        }
        out
    }

    /// Refuses a statement of a procedure that returns a result set, and
    /// with it the function it would become.
    fn rows_refuse<T>(&mut self, reason: &str) -> R<T> {
        self.rows_failed.get_or_insert_with(|| reason.to_string());
        self.misplaced(reason)
    }

    fn take_notes(&mut self) -> Vec<Note> {
        std::mem::take(&mut self.notes)
    }

    fn range(n: &SyntaxNode) -> (usize, usize) {
        sqldiff_syntax::ast::sig_range(n)
    }

    /// The original text of a node as comment lines, with the reason first.
    fn commented(&self, n: &SyntaxNode, reason: &str) -> String {
        let (s, e) = Self::range(n);
        let mut t = format!("-- [not converted] {reason}\n");
        for line in dedent(&self.src[s..e], column(self.src, s)).lines() {
            t.push_str("-- ");
            t.push_str(line);
            t.push('\n');
        }
        t
    }

    fn refuse(&mut self, out: &mut Out, n: &SyntaxNode, indent: usize, reason: &str) {
        self.refusals += 1;
        let mut text = self.commented(n, reason);
        if self.mode != Mode::Top {
            // Inside a routine or block the rest still runs: stop there
            // rather than skip the statement and carry on.
            let line = self
                .lines
                .get_or_init(|| sqldiff_syntax::LineIndex::new(self.src))
                .line_col(Self::range(n).0)
                .0;
            let msg = format!("sqldiff: statement at source line {line} was not converted");
            text.push_str(&if self.db2() {
                format!("SIGNAL SQLSTATE '75001' SET MESSAGE_TEXT = '{msg}';\n")
            } else {
                format!("RAISE EXCEPTION '{msg}';\n")
            });
        }
        let metadata = self
            .notes
            .iter()
            .any(|n| n.rule == METADATA && n.text == reason);
        self.notes.clear();
        self.trace.clear();
        let rule = if std::mem::take(&mut self.context) {
            CONTEXT
        } else if metadata {
            "not-converted.server-metadata"
        } else {
            "not-converted"
        };
        let (s, e) = Self::range(n);
        out.unit(
            (s, e),
            indent,
            &text,
            vec![Note {
                status: Status::NotConverted,
                rule: rule.into(),
                text: reason.to_string().into(),
            }],
            vec![sqldiff_units::Step {
                rule: rule.into(),
                start: s,
                end: e,
                inst: None,
            }],
        );
    }

    // ----- batches, routines, bodies -------------------------------------------

    fn batch(&mut self, out: &mut Out, b: &SyntaxNode) {
        // Every batch converts to its own block: a cursor plan made in an
        // earlier batch names a `refcursor` that this one does not declare.
        self.cursor_plans.clear();
        let units: Vec<SyntaxNode> = b.children().filter(|c| c.kind().is_unit()).collect();
        if units.iter().any(|u| u.kind() == ROUTINE) {
            // T-SQL wants CREATE PROCEDURE alone in its batch, but views and
            // tables can share one: convert every unit, never drop one.
            self.mode = Mode::Top;
            self.body_elements(out, b, 0);
            return;
        }
        if units.iter().any(procedural) {
            self.do_block(out, b);
            return;
        }
        self.mode = Mode::Top;
        self.body_elements(out, b, 0);
    }

    /// Forgets what the previous routine or script declared.
    fn reset(&mut self) {
        self.vars.clear();
        self.decls.clear();
        self.rc_scratch = false;
        self.cursors.clear();
        // A cursor is the routine's own: a later routine that FETCHes a
        // cursor it never declared must not find this one's plan.
        self.cursor_plans.clear();
        self.loops.clear();
        self.labels = 0;
        self.xact_abort = false;
        self.seen_work = false;
        self.tables.clear();
        self.own_tables.clear();
        self.routine = None;
        self.routine_parts.clear();
        self.rolls_back = false;
        self.savepoints.clear();
        self.dynamic.clear();
        self.dynamic_from.clear();
        self.wrapper = None;
        self.autocommit.clear();
        self.cont.clear();
    }

    fn do_block(&mut self, out: &mut Out, b: &SyntaxNode) {
        self.mode = Mode::Do;
        self.reset();
        self.rolls_back = pg_rolls_back(b);
        self.dynamic = dynamic_sql_vars(&tokens(b));
        self.drop_known_dynamic(b);
        if !self.db2() {
            self.wrapper = txn_wrapper(b);
            if self.wrapper.is_none() {
                self.autocommit = autocommit_points(b).unwrap_or_default();
            }
        }
        let mut body = Out::default();
        self.body_elements(&mut body, b, INDENT);
        if self.db2() {
            // A dynamic compound statement; its commit level is the job's.
            out.push("BEGIN\n");
            self.write_decls(out);
            out.append(body);
            out.push("END;\n");
        } else {
            let mut inner = Out::default();
            self.write_decls(&mut inner);
            inner.push("BEGIN\n");
            inner.append(body);
            inner.push("END\n");
            let tag = dollar_tag(&[&inner.text]);
            out.push(&format!("DO {tag}\n"));
            out.append(inner);
            out.push(&format!("{tag};\n"));
        }
        self.mode = Mode::Top;
    }

    /// The hoisted declarations. PostgreSQL: a DECLARE section before BEGIN.
    /// Db2: inside BEGIN, variables first, then cursors, then handlers.
    fn write_decls(&mut self, out: &mut Out) {
        if self.db2() {
            for d in std::mem::take(&mut self.decls)
                .into_iter()
                .chain(std::mem::take(&mut self.cursors))
            {
                out.unit(d.src, INDENT, &d.lines.join("\n"), d.notes, d.trace);
            }
            if self.xact_abort {
                out.lines(
                    INDENT,
                    "DECLARE EXIT HANDLER FOR SQLEXCEPTION\nBEGIN\n  ROLLBACK;\n  RESIGNAL;\nEND;",
                );
            }
            return;
        }
        if self.decls.is_empty() && !self.rc_scratch {
            return;
        }
        out.push("DECLARE\n");
        for d in std::mem::take(&mut self.decls) {
            out.unit(d.src, INDENT, &d.lines.join("\n"), d.notes, d.trace);
        }
        if std::mem::take(&mut self.rc_scratch) {
            out.lines(INDENT, &format!("{RC_SCRATCH} integer;"));
        }
    }

    /// A routine whose statements are wrapped in exception blocks
    /// ([`continuation_points`]) is converted again without them when any
    /// of its statements is refused: the stand-in for a refused statement
    /// stops the procedure, where T-SQL goes on.
    fn routine(&mut self, out: &mut Out, r: &SyntaxNode) {
        let (text, units) = (out.text.len(), out.units.len());
        let start = usize::from(r.text_range().start());
        if PLAIN_AT.with(|p| p.borrow().binary_search(&start).is_ok()) {
            let keep = self.no_cont;
            self.no_cont = true;
            self.routine_once(out, r);
            self.no_cont = keep;
            return;
        }
        self.cont_used = false;
        self.refusals = 0;
        self.routine_once(out, r);
        if self.cont_used && self.refusals > 0 {
            out.text.truncate(text);
            out.units.truncate(units);
            let keep = self.no_cont;
            self.no_cont = true;
            self.routine_once(out, r);
            self.no_cont = keep;
        }
    }

    fn routine_once(&mut self, out: &mut Out, r: &SyntaxNode) {
        let words = lead_words(r, 4);
        let kind = words
            .iter()
            .find(|w| ["PROC", "PROCEDURE", "FUNCTION", "VIEW", "TRIGGER"].contains(&w.as_str()))
            .cloned()
            .unwrap_or_default();
        let res = self.guard_bits(|cx| match kind.as_str() {
            "PROC" | "PROCEDURE" => cx.proc_or_func(out, r, false),
            "FUNCTION" => cx.proc_or_func(out, r, true),
            "VIEW" => cx.view(r),
            "TRIGGER" if cx.db2() => no("triggers: Db2 for i triggers are row or statement triggers with REFERENCING NEW/OLD (TABLE); inserted/deleted need a rewrite"),
            "TRIGGER" => cx.trigger(r),
            _ => no("unrecognised routine"),
        });
        match res {
            Ok(Some(_)) if self.blocked().is_some() => {
                let reason = self.blocked().unwrap();
                self.mode = Mode::Top;
                self.refuse(out, r, 0, &reason)
            }
            Ok(Some(text)) => self.emit(out, Self::range(r), 0, &text),
            Ok(None) => {}
            Err(No(reason)) => {
                self.mode = Mode::Top;
                self.refuse(out, r, 0, &reason)
            }
        }
    }

    fn view(&mut self, r: &SyntaxNode) -> R<Option<String>> {
        let ts = tokens(r);
        let body = r
            .children()
            .find(|c| c.kind() == ROUTINE_BODY)
            .ok_or(No("view without a body".into()))?;
        let name_at = ts
            .iter()
            .position(|t| t.is("VIEW"))
            .ok_or(No("view without VIEW".into()))?;
        let as_at = (name_at..ts.len())
            .find(|&i| ts[i].is("AS"))
            .ok_or(No("view without AS".into()))?;
        let head = &ts[name_at + 1..as_at];
        if let Some(w) = head.iter().position(|t| t.is("WITH")) {
            self.step_ts("tsql.view-options", &head[w..]);
            let text = format!(
                "View options such as SCHEMABINDING have no {} equivalent and were dropped; they do not change results.",
                self.to.display_name()
            );
            self.note(Status::Converted, "tsql.view-options", &text);
        }
        let name_end = head.iter().position(|t| t.is("WITH")).unwrap_or(head.len());
        let name = self.expr(&head[..name_end]).trim().to_string();
        // `CREATE|ALTER VIEW name [WITH …] AS` becomes `CREATE OR REPLACE VIEW name AS`.
        self.step_ts("tsql.routine.view", &ts[..=as_at]);
        if ts.iter().take(name_at).any(|t| t.is("ALTER")) && !self.db2() {
            self.note(
                Status::Assumptions,
                "ASM-VIEW-REPLACE",
                "ALTER VIEW becomes CREATE OR REPLACE VIEW, which only works if the new column list starts with the old columns.",
            );
        }
        self.mode = Mode::Top;
        let stmt = body
            .children()
            .find(|c| c.kind() == STATEMENT)
            .ok_or(No("view body is not a query".into()))?;
        let qt = tokens(&stmt);
        let outer = std::mem::replace(&mut self.scope, scope_of(&qt));
        let aliases = self.bit_aliases_of(&qt);
        let outer_aliases = std::mem::replace(&mut self.bit_aliases, aliases);
        let was = std::mem::replace(&mut self.view_query, true);
        let q = self.select(&qt);
        self.view_query = was;
        self.scope = outer;
        self.bit_aliases = outer_aliases;
        let (q, _) = q?;
        Ok(Some(format!("CREATE OR REPLACE VIEW {name} AS\n{q};")))
    }

    fn proc_or_func(&mut self, out: &mut Out, r: &SyntaxNode, func: bool) -> R<Option<String>> {
        self.reset();
        self.routine = sqldiff_syntax::ast::routine_name(r);
        self.routine_parts = sqldiff_syntax::ast::routine_name_parts(r);
        self.rolls_back = pg_rolls_back(r);
        self.ret_bit = false;
        self.ret_dt = Dt::Other;
        self.return_code = false;
        self.rows_fn = false;
        self.results.clear();
        self.rows_failed = None;
        self.rows_why = None;
        self.rs_cursors.clear();
        self.cursor_why = None;
        self.txn_control = false;
        // The one full token list of the routine: the body's tokens are
        // dropped as soon as nothing reads them, so only the header stays.
        let mut all = tokens(r);
        self.dynamic = dynamic_sql_vars(&all);
        let mode = std::mem::replace(&mut self.mode, if func { Mode::Func } else { Mode::Proc });
        self.drop_known_dynamic(r);
        self.mode = mode;
        let body_at = all.len()
            - r.children()
                .find(|c| c.kind() == ROUTINE_BODY)
                .map_or(0, |b| count_tokens(&b));
        all.truncate(body_at);
        all.shrink_to_fit();
        let ts = &all[..];
        let kw = ts
            .iter()
            .position(|t| t.is("PROC") || t.is("PROCEDURE") || t.is("FUNCTION"))
            .ok_or(No("routine without PROCEDURE or FUNCTION".into()))?;
        // Name: up to the parameters, RETURNS, WITH or AS.
        let mut i = kw + 1;
        let mut name_toks = Vec::new();
        while i < ts.len() {
            let t = &ts[i];
            if t.k == VARIABLE || t.k == L_PAREN || t.is("AS") || t.is("RETURNS") || t.is("WITH") {
                break;
            }
            name_toks.push(t.clone());
            i += 1;
        }
        let name = self.expr(&name_toks).trim().to_string();
        // Parameters: up to RETURNS (functions) or a top-level WITH / AS.
        let ds = crate::tok::depths(&ts[i..]);
        let stop = (i..ts.len())
            .find(|&j| {
                ds[j - i] == 0
                    && (ts[j].is("RETURNS")
                        || ts[j].is("WITH")
                        // `@p AS int` declares a parameter; the body's AS follows something else.
                        || ts[j].is("AS")
                            && !prev_sig(ts, j).is_some_and(|q| ts[q].k == VARIABLE))
            })
            .unwrap_or(ts.len());
        let mut ptoks = trimmed(&ts[i..stop]).to_vec();
        if ptoks.first().is_some_and(|t| t.k == L_PAREN)
            && matching(&ptoks, 0) == Some(ptoks.len() - 1)
        {
            ptoks = ptoks[1..ptoks.len() - 1].to_vec();
        }
        let mut params = Vec::new();
        let mut seen_default = false;
        let mut has_output = false;
        for p in split_commas(&ptoks) {
            let p = trimmed(p);
            let Some(v) = p.first().filter(|t| t.k == VARIABLE) else {
                return no("parameter list not understood");
            };
            let ty_end = (1..p.len())
                .find(|&j| {
                    p[j].k == OP && p[j].s == "="
                        || p[j].is("OUTPUT")
                        || p[j].is("OUT")
                        || p[j].is("READONLY")
                })
                .unwrap_or(p.len());
            if p.iter().any(|t| t.is("READONLY")) {
                return no(format!(
                    "table-valued parameters (READONLY) have no {} equivalent; {}",
                    self.to.display_name(),
                    self.pick(
                        "pass an array or a temp table",
                        "pass the rows in a global temporary table"
                    )
                ));
            }
            // `@p AS int` is `@p int`.
            let ty_at = next_sig(p, 0)
                .filter(|&j| p[j].is("AS"))
                .map_or(1, |j| j + 1)
                .min(ty_end);
            let (ty, string, numeric) = self.ty(&p[ty_at..ty_end])?;
            let pname = format!("p_{}", snake(&v.s[1..]));
            self.vars.insert(
                v.s[1..].to_ascii_lowercase(),
                Var {
                    name: pname.clone(),
                    string,
                    numeric,
                    dt: self.dt_tok(&p[ty_at..ty_end]),
                },
            );
            let output = p.iter().any(|t| t.is("OUTPUT") || t.is("OUT"));
            has_output |= output;
            if output && func {
                return self.misplaced("OUTPUT parameters on a function");
            }
            let mode = match (output, self.db2() && !func) {
                (true, _) => "INOUT ",
                (false, true) => "IN ",
                (false, false) => "",
            };
            let mut text = format!("{mode}{pname} {ty}");
            self.step_ts_with("tsql.routine.param", p, text.clone());
            if let Some(eq) = p[..].iter().position(|t| t.k == OP && t.s == "=") {
                let end = (eq + 1..p.len())
                    .find(|&j| p[j].is("OUTPUT") || p[j].is("OUT"))
                    .unwrap_or(p.len());
                let v = if self.dt_tok(&p[ty_at..ty_end]) == Dt::Bit {
                    self.bit_store_text(&p[eq + 1..end])
                } else {
                    self.expr(&p[eq + 1..end]).trim().to_string()
                };
                text.push_str(&format!(" DEFAULT {v}"));
                seen_default = true;
            } else if seen_default && !self.db2() {
                self.step_ts("pg.param-default-order", p);
                self.note(
                    Status::Decision,
                    "pg.param-default-order",
                    "PostgreSQL requires every parameter after one with a default to have a default too; reorder the parameters or add defaults.",
                );
            }
            params.push(text);
        }
        let mut returns = String::new();
        if func {
            let ret = ts
                .iter()
                .position(|t| t.is("RETURNS"))
                .ok_or(No("function without RETURNS".into()))?;
            let rend = (ret + 1..ts.len())
                .find(|&j| ts[j].is("AS") || ts[j].is("WITH"))
                .unwrap_or(ts.len());
            let rt = trimmed(&ts[ret + 1..rend]);
            if rt.first().is_some_and(|t| t.is("TABLE") || t.k == VARIABLE) {
                return no(self.pick(
                    "table-valued functions: convert to RETURNS TABLE (…) with RETURN QUERY",
                    "table-valued functions: convert to RETURNS TABLE (…) with RETURN followed by the query",
                ));
            }
            let (ty, _, _) = self.ty(rt)?;
            self.ret_bit = self.dt_tok(rt) == Dt::Bit;
            self.ret_dt = self.dt_tok(rt);
            returns = format!(" RETURNS {ty}");
            self.step_ts_with("tsql.routine.returns", &ts[ret..rend], ty);
        }
        let owner = self.routine_options(&ts[stop..]);
        let header_notes = self.take_notes();
        let header_trace = self.take_trace();

        // Body.
        self.mode = if func { Mode::Func } else { Mode::Proc };
        // No body: the parser found nothing after the header (it reports why).
        let body = r.children().find(|c| c.kind() == ROUTINE_BODY).ok_or(No(
            "routine without a body: the statement is cut short or malformed".into(),
        ))?;
        if !self.db2() && !func {
            self.wrapper = txn_wrapper(&body);
            // A SECURITY DEFINER procedure may not commit.
            if self.wrapper.is_none() && !owner {
                self.autocommit = autocommit_points(&body).unwrap_or_default();
                if self.autocommit.is_empty() && !self.no_cont {
                    self.cont = continuation_points(&body).unwrap_or_default();
                }
            }
            let planned = self.rows_plan(&body, has_output);
            match &planned {
                // A function cannot commit: its one writing statement
                // commits with the caller's statement, as T-SQL commits it.
                Ok(true) => {
                    self.rows_fn = true;
                    self.autocommit.clear();
                }
                Ok(false) | Err(_) => {
                    if let Err(why) = &planned {
                        self.rows_why = Some(why.clone());
                    }
                    // The shapes a function cannot take: refcursor OUT
                    // parameters (Davy's decision D8 of 2026-11-02).
                    match self.result_cursor_plan(&body) {
                        Ok(at) => {
                            self.rs_cursors = at;
                            self.autocommit.clear();
                        }
                        Err(c) if !c.is_empty() => self.cursor_why = Some(c),
                        Err(_) => {}
                    }
                }
            }
        }
        let mut b = Out::default();
        let block = body.children().find(|c| c.kind() == BLOCK);
        match block {
            Some(blk) if body.children().count() == 1 => self.body_elements(&mut b, &blk, INDENT),
            _ => self.body_elements(&mut b, &body, INDENT),
        }
        if self.rows_fn {
            if let Some(why) = self.rows_failed.take() {
                return no(why);
            }
            if self.txn_control {
                return no("returns a result set and controls its transaction: a PostgreSQL function RETURNS TABLE cannot commit or roll back");
            }
            if self.results.len() != 1 {
                return no("returns a result set that was not converted");
            }
        }
        if !self.rs_cursors.is_empty() {
            if self.txn_control {
                return no("returns a result set and controls its transaction: a PostgreSQL cursor closes at COMMIT or ROLLBACK, and the procedure has to run in the caller's transaction block");
            }
            if self.results.len() != self.rs_cursors.len() {
                return no("returns a result set that was not converted");
            }
            for i in 1..=self.rs_cursors.len() {
                params.push(format!("INOUT result_set_{i} refcursor DEFAULT NULL"));
            }
        }
        if self.return_code && !self.db2() {
            params.push("INOUT return_code integer DEFAULT NULL".into());
        }
        self.notes = header_notes;
        self.trace = header_trace;
        let routine = if func {
            "tsql.routine.function"
        } else {
            "tsql.routine.procedure"
        };
        self.step_ts(routine, ts);
        if let Some(a) = ts[..kw].iter().position(|t| t.is("ALTER")) {
            self.step_ts("tsql.routine.alter", &ts[a..=a]);
        }
        if self.return_code {
            self.step_ts("tsql.routine.return-code", ts);
        }
        if self.db2() {
            return Ok(
                self.db2_routine(out, r, &body, b, func, &name, &params, &returns, kw, owner)
            );
        }
        if ts[..kw].iter().any(|t| t.is("ALTER")) {
            self.note(
                Status::Assumptions,
                "ASM-ROUTINE-REPLACE",
                "ALTER becomes CREATE OR REPLACE, which replaces the routine only if the parameter types are unchanged. With a changed parameter list PostgreSQL adds a second overload (calls can become ambiguous): drop the old signature first.",
            );
        }
        if self.return_code {
            self.note(
                Status::Assumptions,
                "ASM-RETURN-CODE",
                "PostgreSQL procedures cannot return a value: the T-SQL return status (0 unless RETURN n says otherwise, never NULL) becomes the INOUT parameter return_code, so callers must read return_code, and take 0 from a converted procedure that has none.",
            );
        }
        if !self.rs_cursors.is_empty() {
            self.step_ts("tsql.routine.result-set-cursors", ts);
            self.note(
                Status::Assumptions,
                "ASM-RESULTSET-REFCURSOR",
                "The procedure returns result sets, so each became an INOUT refcursor parameter (result_set_1, …) opened with OPEN … FOR: the caller must call it inside a transaction block, FETCH ALL from each cursor in the order of the parameters before it commits, treat a cursor left NULL as a result set the T-SQL procedure did not send, and accept PostgreSQL column types and that a failure while reading a cursor surfaces on FETCH.",
            );
        }
        let mut security = "";
        if owner {
            if self.txn_control {
                self.note(
                    Status::Decision,
                    "pg.security-definer-transaction",
                    "EXECUTE AS OWNER would become SECURITY DEFINER, but a SECURITY DEFINER procedure cannot COMMIT or ROLLBACK in PostgreSQL (invalid transaction termination). The procedure runs with the caller's privileges: grant them, or move the transaction control to the caller and add SECURITY DEFINER.",
                );
            } else {
                security = "\nSECURITY DEFINER";
                self.note(
                    Status::Assumptions,
                    "ASM-OWNER-PRIVILEGES",
                    "EXECUTE AS OWNER becomes SECURITY DEFINER: the statements run with the owner's privileges, so the PostgreSQL owner needs the privileges the T-SQL owner has. Unqualified names still resolve through the caller's search_path; consider SET search_path (PostgreSQL manual, \"Writing SECURITY DEFINER Functions Safely\").",
                );
            }
        }
        let decls: Vec<&str> = self
            .decls
            .iter()
            .chain(&self.cursors)
            .flat_map(|d| d.lines.iter().map(String::as_str))
            .collect();
        let tag = dollar_tag(&[&b.text, &decls.join("\n")]);
        let mut kind = if func { "FUNCTION" } else { "PROCEDURE" };
        // A result set: the rows of the function's one RETURN QUERY. Its
        // output columns are variables in the body, so a query naming a
        // column of the same name must mean the column.
        let mut pragma = "";
        if self.rows_fn {
            kind = "FUNCTION";
            let cols: Vec<String> = self.results[0]
                .iter()
                .map(|(n, t)| format!("{n} {t}"))
                .collect();
            returns = format!("\nRETURNS TABLE ({})", cols.join(", "));
            pragma = "\n#variable_conflict use_column";
            self.step_ts("tsql.routine.result-set-function", ts);
            self.note(
                Status::Assumptions,
                "ASM-RESULT-SET-FUNCTION",
                "The procedure returns a result set, so it became a function RETURNS TABLE: callers read its rows with SELECT … FROM the function where they ran EXEC, see PostgreSQL column types, and get no rows when a statement fails (SQL Server may have sent some before the error).",
            );
        }
        let header = format!(
            "CREATE OR REPLACE {kind} {name}({}){returns}\nLANGUAGE plpgsql{security}\nAS {tag}{pragma}",
            params.join(", ")
        );
        let (s, _) = Self::range(r);
        self.emit(out, (s, body.text_range().start().into()), 0, &header);
        self.write_decls(out);
        out.push("BEGIN\n");
        if self.return_code && !func {
            // T-SQL's status starts at 0: a path that ends without
            // `RETURN e` returns 0, never the caller's value.
            out.push(&format!("{}return_code := 0;\n", " ".repeat(INDENT)));
        }
        out.append(b);
        out.push(&format!("END;\n{tag};\n"));
        self.mode = Mode::Top;
        Ok(None)
    }

    /// T-SQL `WITH` routine options (header tokens after the parameters):
    /// true for EXECUTE AS OWNER. Options without an effect on results are
    /// dropped; any other one needs a decision.
    fn routine_options(&mut self, ts: &[T]) -> bool {
        let Some(w) = ts.iter().position(|t| t.is("WITH")) else {
            if let Some(r) = ts.iter().position(|t| t.is("REPLICATION")) {
                self.step_ts("tsql.routine-options", &ts[r.saturating_sub(2)..=r]);
                self.note(
                    Status::Decision,
                    "tsql.routine-options",
                    "FOR REPLICATION was dropped: it only matters to replication agents.",
                );
            }
            return false;
        };
        // The body's AS, not the one in EXECUTE AS.
        let si = sig(ts);
        let end = si
            .iter()
            .enumerate()
            .filter(|&(_, &j)| j > w)
            .find(|&(k, &j)| {
                let after_exec = k > 0 && (ts[si[k - 1]].is("EXECUTE") || ts[si[k - 1]].is("EXEC"));
                ts[j].is("AS") && !after_exec || ts[j].is("FOR")
            })
            .map_or(ts.len(), |(_, &j)| j);
        let mut owner = false;
        for opt in split_commas(&ts[w + 1..end]) {
            let rule = match sig(opt).first().map(|&j| opt[j].up()).as_deref() {
                Some("EXECUTE" | "EXEC") => "tsql.routine.execute-as",
                Some("RECOMPILE" | "ENCRYPTION" | "SCHEMABINDING") => {
                    "tsql.routine-options-dropped"
                }
                _ => "tsql.routine-options",
            };
            self.step_ts(rule, opt);
            let words: Vec<String> = sig(opt)
                .iter()
                .map(|&j| opt[j].s.to_ascii_uppercase())
                .collect();
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            match words.as_slice() {
                ["EXECUTE" | "EXEC", "AS", "OWNER"] => owner = true,
                ["EXECUTE" | "EXEC", "AS", "CALLER"] | ["CALLED", "ON", "NULL", "INPUT"] => {}
                ["RECOMPILE"] | ["ENCRYPTION"] | ["SCHEMABINDING"] => self.note(
                    Status::Converted,
                    "tsql.routine-options-dropped",
                    "WITH RECOMPILE, ENCRYPTION and SCHEMABINDING were dropped: they do not change results.",
                ),
                _ => {
                    let text = format!(
                        "The routine option WITH {} was dropped and has no equivalent here; check what it was for.",
                        words.join(" ")
                    );
                    self.note(Status::Decision, "tsql.routine-options", &text);
                }
            }
        }
        if let Some(r) = ts[end..].iter().position(|t| t.is("REPLICATION")) {
            self.step_ts("tsql.routine-options", &ts[end..=end + r]);
            self.note(
                Status::Decision,
                "tsql.routine-options",
                "FOR REPLICATION was dropped: it only matters to replication agents.",
            );
        }
        owner
    }

    /// The Db2 for i routine around a converted body: SQL PL with the commit
    /// level written out, since without it the level comes from whoever
    /// creates the routine (fact V5).
    #[allow(clippy::too_many_arguments)]
    fn db2_routine(
        &mut self,
        out: &mut Out,
        r: &SyntaxNode,
        body: &SyntaxNode,
        b: Out,
        func: bool,
        name: &str,
        params: &[String],
        returns: &str,
        kw: usize,
        owner: bool,
    ) -> Option<String> {
        let ts = tokens(r);
        if ts[..kw].iter().any(|t| t.is("ALTER")) {
            self.note(
                Status::Assumptions,
                "ASM-ROUTINE-REPLACE",
                "ALTER becomes CREATE OR REPLACE, which replaces the routine with the same name and number of parameters. With a different number of parameters Db2 for i adds a second routine beside the old one: drop the old one first.",
            );
        }
        if self.return_code {
            self.note(
                Status::Assumptions,
                "ASM-RETURN-STATUS",
                "RETURN n is kept: callers read it with GET DIAGNOSTICS v = DB2_RETURN_STATUS (or the return value of the CALL in JDBC/ODBC), not as T-SQL's EXEC @rc = ….",
            );
        }
        let mut options = String::from("LANGUAGE SQL");
        // The authority is written out too: without USRPRF it follows the
        // naming convention the routine is created under (*NAMING).
        let usrprf = if owner { "*OWNER" } else { "*USER" };
        let usrprf = format!("USRPRF = {usrprf}, DYNUSRPRF = {usrprf}");
        if owner {
            self.note(
                Status::Assumptions,
                "ASM-OWNER-PRIVILEGES",
                "EXECUTE AS OWNER becomes SET OPTION USRPRF = *OWNER: the statements run with the owner's authority added to the caller's, so the Db2 for i owner needs the privileges the T-SQL owner has.",
            );
        }
        if func {
            options.push_str(&format!("\nSET OPTION {usrprf}"));
        } else {
            if !self.cursors.is_empty() {
                options = format!("DYNAMIC RESULT SETS {}\n{options}", self.cursors.len());
            }
            options.push_str(&format!("\nSET OPTION COMMIT = *CS, {usrprf}"));
            self.note(
                Status::Assumptions,
                "ASM-DB2-COMMIT-CS",
                "The procedure is compiled with SET OPTION COMMIT = *CS: each statement is atomic and reads see only committed rows, as in T-SQL (READ COMMITTED). Without it the commit level is whatever the creating job uses (fact V5), and under *NONE nothing, not even a failed statement, is rolled back (facts V2, V4; V4 not checked on a real system). The work stays in the caller's unit of work until it commits.",
            );
        }
        let header = format!(
            "CREATE OR REPLACE {} {name} ({}){returns}\n{options}\nBEGIN",
            if func { "FUNCTION" } else { "PROCEDURE" },
            params.join(", ")
        );
        let (s, _) = Self::range(r);
        self.emit(out, (s, body.text_range().start().into()), 0, &header);
        self.write_decls(out);
        out.append(b);
        out.push("END;\n");
        self.mode = Mode::Top;
        None
    }

    /// A statement list of IF, WHILE or a handler. Db2 wants at least one
    /// statement there, so a list left with only comments (a dropped PRINT,
    /// a refused statement) gets an empty compound statement.
    fn stmts(&mut self, out: &mut Out, n: &SyntaxNode, indent: usize) {
        if !self.db2() {
            return self.body_elements(out, n, indent);
        }
        let mut b = Out::default();
        self.body_elements(&mut b, n, indent);
        fill_empty(&mut b, indent);
        out.append(b);
    }

    /// Writes the units and comments directly inside `n`, skipping its own keywords.
    ///
    /// A forward `GOTO` (see `goto_regions`) is written as a labelled block
    /// from the first unit holding a jump to the label, left with `EXIT`.
    fn body_elements(&mut self, out: &mut Out, n: &SyntaxNode, indent: usize) {
        let els: Vec<SyntaxElement> = n.children_with_tokens().collect();
        let regions = self.goto_regions(&els);
        let mut joined = 0;
        let mut open: Vec<&GotoRegion> = Vec::new();
        for (i, el) in els.iter().cloned().enumerate() {
            if let Some(r) = regions.iter().find(|r| r.label == i) {
                // The label: closes its block; the header unit covers it.
                if open.last().is_some_and(|o| o.label == r.label) {
                    open.pop();
                    self.goto_open.pop();
                    out.lines(indent + INDENT * open.len(), "END;");
                }
                continue;
            }
            let mut starting: Vec<&GotoRegion> = regions.iter().filter(|r| r.start == i).collect();
            starting.sort_by_key(|r| std::cmp::Reverse(r.label));
            for r in starting {
                let src = Self::range(&r.node);
                self.step("tsql.ctl.goto-block", src);
                let text = format!("<<goto_{}>>\nBEGIN", r.name);
                self.emit(out, src, indent + INDENT * open.len(), &text);
                open.push(r);
                self.goto_open.push(r.name.clone());
            }
            let ind = indent + INDENT * open.len();
            match el {
                SyntaxElement::Node(c) if c.kind().is_unit() => {
                    self.list_unit(out, &els, i, ind, &mut joined, !regions.is_empty())
                }
                SyntaxElement::Node(c) if c.kind().is_container() => {
                    self.body_elements(out, &c, ind)
                }
                SyntaxElement::Token(t) if matches!(t.kind(), LINE_COMMENT | BLOCK_COMMENT) => {
                    out.lines(ind, t.text())
                }
                _ => {}
            }
        }
        // A region never outlives its list: every label closes its block.
        debug_assert!(open.is_empty());
        while open.pop().is_some() {
            self.goto_open.pop();
            out.lines(indent + INDENT * open.len(), "END;");
        }
    }

    /// The forward jumps of one statement list that PL/pgSQL can express: a
    /// label of the list that occurs once in the routine, is a plain name,
    /// and is the target of at least one `GOTO`, all of them inside units of
    /// the list before the label. The region is the units from the first
    /// of them to the label. Regions that cross (neither nested nor
    /// disjoint) are dropped. Not for Db2 for i (it has GOTO), triggers or
    /// plain scripts.
    fn goto_regions(&self, els: &[SyntaxElement]) -> Vec<GotoRegion> {
        if self.db2() || self.mode == Mode::Top || self.trigger.is_some() {
            return Vec::new();
        }
        let labels: Vec<(usize, SyntaxNode)> = els
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                e.as_node()
                    .filter(|n| n.kind() == LABEL)
                    .map(|n| (i, n.clone()))
            })
            .collect();
        if labels.is_empty() {
            return Vec::new();
        }
        let Some(any) = els.iter().find_map(|e| e.as_node()) else {
            return Vec::new();
        };
        let root = any
            .ancestors()
            .find(|a| a.kind() == ROUTINE)
            .or_else(|| any.ancestors().last())
            .unwrap_or_else(|| any.clone());
        let scan = self.goto_scan_of(&root);
        // Regions nest like blocks and the output grows with the nesting: a
        // routine with more labels than the equivalence layer reads
        // (`MAX_REGIONS` there) converts none, so "not converted" with a reason.
        if scan.labels.values().sum::<usize>() > MAX_GOTO_LABELS {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (li, ln) in labels {
            let name = label_of(&ln).to_lowercase();
            let plain = !name.is_empty()
                && name.len() <= 50
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !plain || scan.labels.get(&name) != Some(&1) {
                continue;
            }
            let Some(mine) = scan.gotos.get(&name) else {
                continue;
            };
            let at = |g: &SyntaxNode| {
                els.iter().position(|e| {
                    e.as_node()
                        .is_some_and(|u| u.text_range().contains_range(g.text_range()))
                })
            };
            let starts: Vec<Option<usize>> = mine.iter().map(at).collect();
            if starts.iter().any(|s| s.map_or(true, |s| s >= li)) {
                continue;
            }
            let start = starts.into_iter().flatten().min().unwrap_or(li);
            // T-SQL creates a table variable for the whole routine, jumped
            // over or not; the conversion creates it where the DECLARE
            // stands, which the jump skips.
            let skipped = els[start..li]
                .iter()
                .filter_map(|e| e.as_node())
                .any(declares_table_variable);
            if skipped {
                continue;
            }
            out.push(GotoRegion {
                start,
                label: li,
                name,
                node: ln,
            });
        }
        // Crossing regions are dropped.
        let crossing: Vec<bool> = out
            .iter()
            .map(|a| {
                out.iter()
                    .any(|b| a.start < b.start && b.start < a.label && a.label < b.label)
                    || out
                        .iter()
                        .any(|b| b.start < a.start && a.start < b.label && b.label < a.label)
            })
            .collect();
        let mut keep = crossing.into_iter();
        out.retain(|_| !keep.next().unwrap_or(false));
        out
    }

    /// The labels and jumps under `root`, scanned once per routine.
    fn goto_scan_of(&self, root: &SyntaxNode) -> std::rc::Rc<GotoScan> {
        let r = root.text_range();
        let key = (usize::from(r.start()), usize::from(r.end()));
        if let Some(s) = self.goto_scan.borrow().as_ref() {
            if s.root == key {
                return s.clone();
            }
        }
        #[cfg(test)]
        GOTO_SCANS.with(|c| c.set(c.get() + 1));
        let mut scan = GotoScan {
            root: key,
            labels: BTreeMap::new(),
            gotos: BTreeMap::new(),
        };
        for d in root.descendants() {
            match d.kind() {
                LABEL => *scan.labels.entry(label_of(&d).to_lowercase()).or_insert(0) += 1,
                STATEMENT => {
                    let ts = tokens(&d);
                    let s = sig(&ts);
                    let first = s.first().map(|&i| ts[i].up());
                    if first.as_deref() == Some("GOTO") && s.len() >= 2 {
                        scan.gotos
                            .entry(tsql_unquote(&ts[s[1]].s).to_lowercase())
                            .or_default()
                            .push(d.clone());
                    }
                }
                _ => {}
            }
        }
        let scan = std::rc::Rc::new(scan);
        *self.goto_scan.borrow_mut() = Some(scan.clone());
        scan
    }

    /// Converts the unit `els[i]` of a list. `joined` is where the last pair
    /// converted together ended: a unit before it is already written.
    fn list_unit(
        &mut self,
        out: &mut Out,
        els: &[SyntaxElement],
        i: usize,
        indent: usize,
        joined: &mut usize,
        regions: bool,
    ) {
        let Some(n) = els[i].as_node() else { return };
        if Self::range(n).0 < *joined {
            return;
        }
        if self.trigger_guard(out, n, indent) {
            return;
        }
        // A pair converted together must not straddle the edge of a GOTO block.
        let pair = if regions { None } else { adjacent_unit(els, i) };
        if let Some(next) = pair {
            if self.idiom_pair(out, n, &next, indent) {
                *joined = Self::range(&next).1;
                return;
            }
        }
        self.unit(out, n, indent)
    }

    /// The idiom rules on `nodes`, with variables spelled as the token rules
    /// spell them (so after the DECLAREs seen so far). Also says whether a
    /// variable had no declaration.
    fn idioms(&self, nodes: &[SyntaxNode]) -> (Vec<rules::Piece>, bool) {
        let undeclared = std::cell::Cell::new(false);
        let vars = |v: &str| {
            self.declared(v).unwrap_or_else(|| {
                undeclared.set(true);
                undeclared_name(v)
            })
        };
        let opts = rules::Options {
            rules: rules::RuleSet::builtin(),
            facts: &rules::NoFacts,
            vars: &vars,
        };
        let pieces = rules::convert_nodes(nodes, Dialect::Tsql, self.to, &opts);
        (pieces, undeclared.get())
    }

    /// Two adjacent statements the idiom rules convert as one (INSERT +
    /// SCOPE_IDENTITY, sp_getapplock + its return-code check), which the
    /// token rules see apart. Only in a procedure or DO block and outside
    /// TRY/CATCH, where the rules' plain statements mean what they say.
    fn idiom_pair(&mut self, out: &mut Out, a: &SyntaxNode, b: &SyntaxNode, indent: usize) -> bool {
        if !matches!(self.mode, Mode::Proc | Mode::Do)
            || self.trigger.is_some()
            || self.in_try
            || self.in_catch
            || a.kind() != STATEMENT
            || !matches!(first_word(a).as_str(), "INSERT" | "EXEC" | "EXECUTE")
            || self.bits_in(&[a.clone(), b.clone()])
        {
            return false;
        }
        let (pieces, undeclared) = self.idioms(&[a.clone(), b.clone()]);
        match pieces.as_slice() {
            [p] if p.units.len() == 2 && p.output.is_ok() && !p.rules.is_empty() => {
                self.piece(out, p, undeclared, indent);
                true
            }
            _ => false,
        }
    }

    /// A data statement the token rules refused for want of a rule (MERGE,
    /// DELETE … JOIN), if an idiom rule converts it. Never a refusal because
    /// of context, never a statement whose meaning depends on where it stands
    /// (RETURN, THROW, transaction control, result sets), never a compound.
    fn idiom_single(&mut self, out: &mut Out, n: &SyntaxNode, indent: usize) -> bool {
        if self.context
            || self.trigger.is_some()
            || !matches!(
                first_word(n).as_str(),
                "INSERT" | "UPDATE" | "DELETE" | "MERGE"
            )
            || self.mode == Mode::Top && procedural(n)
            || self.bits_in(std::slice::from_ref(n))
        {
            return false;
        }
        let (pieces, undeclared) = self.idioms(std::slice::from_ref(n));
        match pieces.as_slice() {
            [p] if p.output.is_ok() && !p.rules.is_empty() => {
                self.notes.clear();
                self.trace.clear();
                self.piece(out, p, undeclared, indent);
                true
            }
            _ => false,
        }
    }

    fn piece(&mut self, out: &mut Out, p: &rules::Piece, undeclared: bool, indent: usize) {
        let mut notes = vec![Note {
            status: Status::Converted,
            rule: "idiom-rules".into(),
            text: format!("Converted by the idiom rules ({}).", p.rules.join(", ")).into(),
        }];
        notes.extend(p.notes.iter().map(|a| Note {
            status: unit_status(a.status),
            rule: a.rule.clone().into(),
            text: a.text.clone().into(),
        }));
        notes.extend(p.assumptions.iter().map(|(id, text)| Note {
            status: Status::Assumptions,
            rule: id.clone().into(),
            text: text.clone().into(),
        }));
        if undeclared {
            notes.push(Note {
                status: Status::Assumptions,
                rule: "ASM-UNDECLARED-VAR".into(),
                text: UNDECLARED.into(),
            });
        }
        let text = p.output.as_deref().unwrap_or_default();
        let trace = p
            .rules
            .iter()
            .map(|r| sqldiff_units::Step {
                rule: r.clone(),
                start: p.src.0,
                end: p.src.1,
                inst: None,
            })
            .collect();
        out.unit(p.src, indent, text, notes, trace);
    }

    /// How a declared T-SQL variable (or parameter) is spelled in the output.
    fn declared(&self, v: &str) -> Option<String> {
        self.vars
            .get(&v.trim_start_matches('@').to_ascii_lowercase())
            .map(|x| x.name.clone())
    }

    fn unit(&mut self, out: &mut Out, n: &SyntaxNode, indent: usize) {
        self.notes.clear();
        self.trace.clear();
        self.context = false;
        if matches!(n.kind(), IF_STMT | LOOP_STMT | TRY_CATCH) {
            self.seen_work = true;
        }
        match n.kind() {
            STATEMENT => {
                let reason = match self.stmt(n) {
                    Ok(_) if self.blocked().is_some() => self.blocked().unwrap(),
                    Ok(text) => {
                        self.dynamic_text(n);
                        let text = self.autocommit_after(n, text);
                        let text = self.continue_after(n, text);
                        return self.emit(out, Self::range(n), indent, &text);
                    }
                    Err(No(reason)) => reason,
                };
                if !self.idiom_single(out, n, indent) {
                    self.refuse(out, n, indent, &reason)
                }
            }
            BLOCK => self.body_elements(out, n, indent),
            IF_STMT if self.db2() && trancount_guard(n).is_some() => {
                // Under commitment control a unit of work is always open.
                let kw = trancount_guard(n).unwrap();
                match self.txn_db2(kw) {
                    Ok(text) => {
                        self.step_node("tsql.txn.trancount-guard", n);
                        self.emit(out, Self::range(n), indent, &format!("{text};"))
                    }
                    Err(No(reason)) => self.refuse(out, n, indent, &reason),
                }
            }
            IF_STMT if self.mode != Mode::Top => self.if_stmt(out, n, indent, false),
            LOOP_STMT if self.mode != Mode::Top => self.while_stmt(out, n, indent),
            TRY_CATCH if self.mode != Mode::Top => self.try_catch(out, n, indent),
            ROUTINE => self.routine(out, n),
            _ => self.refuse(out, n, indent, "no rule for this construct yet"),
        }
    }

    /// Dynamic SQL whose text is known before it runs (`equiv::dynamic`):
    /// the statement inside is converted by the same rules and run with
    /// `EXECUTE '<converted text>'`. The variable keeps the T-SQL text, which
    /// nothing runs any more; the engine compares the statement inside the
    /// string with the one inside the `EXECUTE`.
    fn dynamic_exec(&mut self, n: &SyntaxNode) -> R<String> {
        let (text, notes, using) = self.dynamic_inner(n).map_err(No)?;
        for x in notes {
            if x.status > Status::Converted {
                self.note(
                    x.status,
                    &x.rule,
                    &format!("In the dynamic SQL: {}", x.text),
                );
            }
        }
        if using.is_empty() {
            self.step_node("tsql.stmt.dynamic-known-text", n);
            Ok(format!("EXECUTE '{}'", text.replace('\'', "''")))
        } else {
            self.step_node("tsql.stmt.dynamic-parameters", n);
            Ok(format!(
                "EXECUTE '{}' USING {}",
                text.replace('\'', "''"),
                using.join(", ")
            ))
        }
    }

    /// The converted statement a dynamic SQL statement runs, with the notes
    /// of its conversion, or why it cannot be converted.
    /// With `sp_executesql` parameters, also the values for `USING`, in
    /// parameter order, which the text reads as `$1`, `$2`, ….
    #[allow(clippy::type_complexity)]
    fn dynamic_inner(&self, n: &SyntaxNode) -> Result<(String, Vec<Note>, Vec<String>), String> {
        use sqldiff_equiv::equiv::dynamic::{self, Text};
        if self.db2() {
            return Err(
                "dynamic SQL: not converted for Db2 for i yet; use EXECUTE IMMEDIATE after review"
                    .into(),
            );
        }
        if self.mode != Mode::Proc && self.mode != Mode::Do || self.trigger.is_some() {
            return Err("dynamic SQL outside a procedure or script block".into());
        }
        let text = match dynamic::tsql_text(n) {
            Text::Known(t) => t,
            Text::Null => {
                return Err("dynamic SQL whose text is NULL: T-SQL runs nothing and PostgreSQL EXECUTE NULL fails; remove the statement after review".into())
            }
            Text::Unknown(why) => {
                return Err(format!(
                    "dynamic SQL whose text is not known before it runs ({why}): use EXECUTE format(…) after review; the checker cannot compare it"
                ))
            }
        };
        if text.trim().is_empty() {
            return Err("dynamic SQL with empty text: T-SQL runs nothing; remove the statement after review".into());
        }
        let passed = dynamic::exec_params(n)
            .map_err(|why| format!("dynamic SQL with parameters, not converted: {why}"))?;
        let names: Vec<String> = passed
            .iter()
            .flat_map(|p| p.params.iter().map(|q| q.name.clone()))
            .collect();
        if let Some(why) = dynamic::tsql_inner_refusal_with(&text, &names) {
            return Err(format!("dynamic SQL with known text, not converted: {why}"));
        }
        // `$n` is put back where the converted parameter name stands: the
        // text may not use that name for anything else.
        let words = sqldiff_equiv::equiv::ast::tokens(
            &sqldiff_syntax::parse(&text, Dialect::Tsql).syntax(),
        );
        if let Some(q) = names.iter().find(|q| {
            words.iter().any(|w| {
                w.text
                    .trim_matches(['[', ']', '"'])
                    .eq_ignore_ascii_case(&format!("p_{}", snake(q)))
            })
        }) {
            return Err(format!("dynamic SQL with parameters, not converted: the text uses the name p_{}, which the parameter @{q} becomes", snake(q)));
        }
        // The values passed: a variable of exactly the parameter's type, so
        // that T-SQL does not convert it (PostgreSQL types `$n` by the value).
        let mut using = Vec::new();
        for (q, a) in passed.iter().flat_map(|p| p.params.iter().zip(&p.args)) {
            let [v] = a.as_slice() else {
                return Err(format!("dynamic SQL with parameters, not converted: the value of @{} is not a variable", q.name));
            };
            let var = v
                .text
                .get(1..)
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let same = v.kind == sqldiff_equiv::equiv::ast::K::Var
                && dynamic::declared_type(n, &var).is_some_and(|t| dynamic::same_type(&t, &q.ty));
            let conv = self.vars.get(&var).map(|x| x.name.clone());
            match (same, conv) {
                (true, Some(c)) => using.push(c),
                _ => return Err(format!("dynamic SQL with parameters, not converted: the value of @{} is not a variable of the parameter's own type, so T-SQL converts it as it passes it and PostgreSQL does not", q.name)),
            }
        }
        // With parameters the text is converted as the body of a procedure
        // that takes them, and they are then read as `$n`.
        let (wrapped, start) = match &passed {
            None => (text.clone(), 0),
            Some(p) => {
                let decl = p
                    .params
                    .iter()
                    .map(|q| {
                        format!(
                            "@{} {}",
                            q.name,
                            q.ty.iter()
                                .map(|t| t.text.as_str())
                                .collect::<Vec<_>>()
                                .join(" ")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let head = format!("CREATE PROCEDURE dbo.sqldiff_dynamic {decl}\nAS\nBEGIN\n");
                (format!("{head}{text}\nEND;\n"), head.len())
            }
        };
        let root = sqldiff_syntax::parse(&wrapped, Dialect::Tsql).syntax();
        let inner = convert(
            &root,
            &wrapped,
            self.to,
            self.catalog,
            self.claims,
            self.options,
        );
        let units: Vec<_> = inner
            .units
            .iter()
            .filter(|u| u.src.0 >= start && u.src.1 <= start + text.len())
            .collect();
        let [u] = units.as_slice() else {
            return Err("dynamic SQL with known text, not converted: its statement did not convert to one statement".into());
        };
        if let Some(bad) = u.notes.iter().find(|x| x.status > Status::Decision) {
            return Err(format!(
                "dynamic SQL with known text, not converted: {}",
                bad.text
            ));
        }
        let out = inner.text[u.out.0..u.out.1].trim();
        // Comment lines the rules keep (`-- SET NOCOUNT ON: …`) are not code.
        if out.lines().any(|l| l.trim_start().starts_with("--")) || out.contains('$') {
            return Err("dynamic SQL with known text, not converted: the converted statement holds comments or `$`".into());
        }
        let mut out = out.trim_end_matches(';').to_string();
        if let Some(p) = &passed {
            // `p_name` → `$n`, by token: names inside strings stay.
            let root = sqldiff_syntax::parse(&out, Dialect::Postgres).syntax();
            let mut bound = String::new();
            for e in root.descendants_with_tokens() {
                let Some(t) = e.as_token() else { continue };
                let k = p.params.iter().position(|q| {
                    t.kind() == sqldiff_syntax::SyntaxKind::IDENT
                        && t.text()
                            .eq_ignore_ascii_case(&format!("p_{}", snake(&q.name)))
                });
                match k {
                    Some(k) => bound.push_str(&format!("${}", k + 1)),
                    None => bound.push_str(t.text()),
                }
            }
            out = bound;
        }
        Ok((out, u.notes.clone(), using))
    }

    /// Takes off `self.dynamic` the variables that only known-text dynamic
    /// SQL runs: those statements now run the converted text, not the
    /// variable, so its T-SQL text no longer reaches PostgreSQL.
    fn drop_known_dynamic(&mut self, scope: &SyntaxNode) {
        self.dynamic_from.clear();
        if self.dynamic.is_empty() {
            return;
        }
        let sites: Vec<SyntaxNode> = scope
            .descendants()
            .filter(sqldiff_equiv::equiv::dynamic::is_tsql)
            .collect();
        let known: Vec<bool> = sites
            .iter()
            .map(|d| self.dynamic_inner(d).is_ok())
            .collect();
        let runs = |d: &SyntaxNode, v: &str| {
            tokens(d)
                .iter()
                .any(|t| t.k == VARIABLE && t.s[1..].eq_ignore_ascii_case(v))
        };
        // Kept while some statement that is not converted this way runs it.
        self.dynamic
            .retain(|v| sites.iter().zip(&known).any(|(d, ok)| !*ok && runs(d, v)));
        // Of its assignments, only those whose value such a statement reads
        // build T-SQL text that stays T-SQL; the rest reach only converted
        // texts. Unknown when the reading of one of those texts stops.
        let from = |v: &str| {
            let mut from = Vec::new();
            for (d, ok) in sites.iter().zip(&known) {
                if !*ok && runs(d, v) {
                    from.extend(sqldiff_equiv::equiv::dynamic::tsql_text_sources(d)?);
                }
            }
            Some(from)
        };
        self.dynamic_from = self.dynamic.iter().map(|v| (v.clone(), from(v))).collect();
    }

    /// A statement that assigns a variable later run as dynamic SQL builds
    /// T-SQL text: the rules convert the statement, not the SQL in the string,
    /// so the unit cannot count as converted.
    fn dynamic_text(&mut self, n: &SyntaxNode) {
        if self.dynamic.is_empty() {
            return;
        }
        let ts = tokens(n);
        let s = sig(&ts);
        let at: Span = (n.text_range().start().into(), n.text_range().end().into());
        // A variable of `dynamic` whose value from this statement may reach
        // a text that stays T-SQL.
        let builds = |v: &str| {
            self.dynamic_from
                .iter()
                .any(|(d, from)| d == v && from.as_ref().map_or(true, |f| f.contains(&at)))
        };
        let assigns = s.windows(2).any(|w| {
            ts[w[0]].k == VARIABLE
                && builds(&ts[w[0]].s[1..].to_ascii_lowercase())
                && ts[w[1]].k == OP
                && matches!(ts[w[1]].s.as_str(), "=" | "+=")
                && s.first().is_some_and(|&f| {
                    ts[f].is("SET") || ts[f].is("SELECT") || ts[f].is("DECLARE") || ts[f].is("WITH")
                })
        }) || s.first().is_some_and(|&f| ts[f].is("DECLARE"))
            && s.windows(2).any(|w| {
                ts[w[0]].k == VARIABLE
                    && builds(&ts[w[0]].s[1..].to_ascii_lowercase())
                    && ts[w[1]].k != COMMA
                    && s.iter()
                        .any(|&j| j > w[0] && ts[j].k == OP && ts[j].s == "=")
            });
        if assigns {
            self.note(Status::Differs, "dynamic-sql.text", "This builds the text of dynamic SQL that the routine runs with EXEC or sp_executesql. The statement was converted, the SQL inside the string was not: it is still T-SQL.");
        }
    }

    fn condition(&mut self, n: &SyntaxNode) -> String {
        self.take_bit_unhandled();
        let cond = n
            .children()
            .find(|c| c.kind() == CONDITION)
            .map(|c| {
                let mut ts = tokens(&c);
                if self.db2() {
                    ts = dummy_from(&ts, false);
                }
                // The tables its subqueries read, for the types of their
                // columns (a bit column compared with 0 or 1).
                let outer = std::mem::replace(&mut self.scope, scope_of(&ts));
                let aliases = self.bit_aliases_of(&ts);
                let outer_aliases = std::mem::replace(&mut self.bit_aliases, aliases);
                let cond = self.expr(&ts).trim().to_string();
                self.scope = outer;
                self.bit_aliases = outer_aliases;
                cond
            })
            .unwrap_or_default();
        // The engine does not compare conditions: what has no exact rewrite is refused.
        if let Some(reason) = self.bit_refusal() {
            self.note(Status::NotConverted, "pg.bit-number", &reason);
        }
        cond
    }

    /// The first line of IF or WHILE, written by `rule`.
    fn header_unit(
        &mut self,
        out: &mut Out,
        n: &SyntaxNode,
        indent: usize,
        text: &str,
        rule: &str,
    ) {
        let s = Self::range(n).0;
        let e = n
            .children()
            .find(|c| c.kind() == CONDITION)
            .map_or(s, |c| c.text_range().end().into());
        self.step(rule, (s, e.max(s + 1)));
        self.emit(out, (s, e.max(s + 1)), indent, text);
    }

    /// The reason of the first not-converted note, if the unit has one.
    fn blocked(&self) -> Option<String> {
        self.notes
            .iter()
            .find(|n| n.status == Status::NotConverted)
            .map(|n| n.text.to_string())
    }

    fn if_stmt(&mut self, out: &mut Out, n: &SyntaxNode, indent: usize, elsif: bool) {
        if !elsif && !self.db2() {
            if let Some(found) = self.rowcount_if(n) {
                match found {
                    Ok(found) => {
                        self.note(Status::Assumptions, "ASM-ROWCOUNT-FOUND", "@@ROWCOUNT right after an INSERT, UPDATE, DELETE or a SELECT that assigns variables becomes FOUND: both tell whether the statement touched or returned a row (an AFTER trigger changes neither; checked on SQL Server 2022 and PostgreSQL 18). Equal when no INSTEAD OF trigger, no BEFORE ROW trigger returning NULL and no PostgreSQL rule (CREATE RULE … DO INSTEAD) acts on the written table: T-SQL counts the statement's rows even when an INSTEAD OF trigger writes others, PostgreSQL counts only the rows its triggers let through.");
                        let cond = if found { "FOUND" } else { "NOT FOUND" };
                        self.header_unit(
                            out,
                            n,
                            indent,
                            &format!("IF {cond} THEN"),
                            "tsql.rowcount.found",
                        );
                        let branches: Vec<SyntaxNode> =
                            n.children().filter(|c| c.kind() == BRANCH).collect();
                        if let Some(b) = branches.first() {
                            self.stmts(out, b, indent + INDENT);
                        }
                        if let Some(e) = branches.get(1) {
                            out.lines(indent, "ELSE");
                            self.stmts(out, e, indent + INDENT);
                        }
                        out.lines(indent, "END IF;");
                        return;
                    }
                    Err(reason) => return self.refuse(out, n, indent, &reason),
                }
            }
        }
        let cond = self.condition(n);
        if let Some(reason) = self.blocked() {
            if elsif {
                out.lines(indent, "ELSE");
                return self.refuse(out, n, indent + INDENT, &reason);
            }
            return self.refuse(out, n, indent, &reason);
        }
        let kw = match (elsif, self.db2()) {
            (false, _) => "IF",
            (true, false) => "ELSIF",
            (true, true) => "ELSEIF",
        };
        self.header_unit(out, n, indent, &format!("{kw} {cond} THEN"), "tsql.ctl.if");
        let branches: Vec<SyntaxNode> = n.children().filter(|c| c.kind() == BRANCH).collect();
        if let Some(b) = branches.first() {
            self.stmts(out, b, indent + INDENT);
        }
        if let Some(e) = branches.get(1) {
            let inner: Vec<SyntaxNode> = e.children().filter(|c| c.kind().is_unit()).collect();
            if inner.len() == 1 && inner[0].kind() == IF_STMT {
                self.if_stmt(out, &inner[0], indent, true);
            } else {
                out.lines(indent, "ELSE");
                self.stmts(out, e, indent + INDENT);
            }
        }
        if !elsif {
            out.lines(indent, "END IF;");
        }
    }

    /// `IF @@ROWCOUNT = 0` (`<> 0`, `> 0`; `= 1` after a SELECT TOP 1)
    /// right after the statement it reads: Some(Ok(true)) for FOUND,
    /// Some(Ok(false)) for NOT FOUND, Some(Err) when the condition reads
    /// @@ROWCOUNT in a way FOUND cannot tell, None when it does not read it.
    fn rowcount_if(&self, n: &SyntaxNode) -> Option<Result<bool, String>> {
        let ts = n
            .children()
            .find(|c| c.kind() == CONDITION)
            .map(|c| tokens(&c))?;
        if !ts
            .iter()
            .any(|t| t.k == VARIABLE && t.s.eq_ignore_ascii_case("@@ROWCOUNT"))
        {
            return None;
        }
        let words: Vec<String> = ts
            .iter()
            .filter(|t| t.sig())
            .map(|t| t.s.to_ascii_uppercase())
            .collect();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let words = match words.as_slice() {
            ["(", inner @ .., ")"] => inner,
            w => w,
        };
        let test = match words {
            ["@@ROWCOUNT", "=", "0"] => Some(false),
            ["@@ROWCOUNT", "<>" | "!=" | ">", "0"] | ["@@ROWCOUNT", ">=", "1"] => Some(true),
            ["@@ROWCOUNT", "=", "1"] => None,
            _ => return Some(Err("@@ROWCOUNT other than `IF @@ROWCOUNT = 0` or `<> 0` right after the statement it reads: use GET DIAGNOSTICS n = ROW_COUNT right after the statement (no rule yet)".into())),
        };
        let mut prev = n.prev_sibling();
        while prev.as_ref().is_some_and(|p| !p.kind().is_unit()) {
            prev = prev.and_then(|p| p.prev_sibling());
        }
        let Some(prev) = prev.filter(|p| p.kind() == STATEMENT) else {
            return Some(Err("IF @@ROWCOUNT that does not follow an INSERT, UPDATE, DELETE or SELECT in the same block: the count it reads is not known here".into()));
        };
        let pts = tokens(&prev);
        let ds = crate::tok::depths(&pts);
        let top: Vec<usize> = (0..pts.len())
            .filter(|&i| pts[i].sig() && ds[i] == 0)
            .collect();
        let first = top.first().map(|&i| pts[i].up()).unwrap_or_default();
        let has = |w: &str| top.iter().any(|&i| pts[i].is(w));
        let ok = match first.as_str() {
            "INSERT" | "UPDATE" | "DELETE" => !has("OUTPUT") && !has("EXEC") && !has("EXECUTE"),
            // A SELECT that assigns variables from a table: FOUND is set when
            // it returns a row, as @@ROWCOUNT counts the rows it returns.
            "SELECT" => top
                .iter()
                .position(|&i| pts[i].is("FROM"))
                .is_some_and(|f| {
                    top[..f].windows(2).any(|w| {
                        pts[w[0]].k == VARIABLE
                            && pts[w[1]].k == OP
                            && (pts[w[1]].s == "="
                                || !self.db2() && compound_assign_op(&pts[w[1]].s).is_some())
                    })
                }),
            _ => false,
        };
        if !ok {
            return Some(Err("IF @@ROWCOUNT after a statement other than INSERT, UPDATE, DELETE (without OUTPUT) or a SELECT that assigns variables from a table: not converted".into()));
        }
        let found = match test {
            Some(f) => f,
            // `= 1` is FOUND only when the statement returns at most one row.
            None => {
                // Not WITH TIES or PERCENT, which may return more rows.
                let head: Vec<String> = sig(&pts).iter().take(6).map(|&i| pts[i].up()).collect();
                let head: Vec<&str> = head.iter().map(String::as_str).collect();
                let top1 = match head.as_slice() {
                    ["SELECT", "TOP", "(", "1", ")", rest @ ..]
                    | ["SELECT", "TOP", "1", rest @ ..] => {
                        !matches!(rest.first(), Some(&"WITH" | &"PERCENT"))
                    }
                    _ => false,
                };
                if !top1 {
                    return Some(Err("IF @@ROWCOUNT = 1 after a statement that may touch more than one row: FOUND only tells whether there was a row (no rule yet)".into()));
                }
                true
            }
        };
        Some(Ok(found))
    }

    fn while_stmt(&mut self, out: &mut Out, n: &SyntaxNode, indent: usize) {
        if !crate::tok::starts_with_word(n, "WHILE") {
            return self.refuse(out, n, indent, "loop form not supported");
        }
        if let Some(plan) = self.fetch_loop(n) {
            match plan {
                Ok(_) => {
                    self.header_unit(out, n, indent, "WHILE FOUND LOOP", "tsql.cursor.while");
                    for b in n.children().filter(|c| c.kind() == BRANCH) {
                        self.body_elements(out, &b, indent + INDENT);
                    }
                    out.lines(indent, "END LOOP;");
                    return;
                }
                Err(reason) => return self.refuse(out, n, indent, &reason),
            }
        }
        let cond = self.condition(n);
        if let Some(reason) = self.blocked() {
            return self.refuse(out, n, indent, &reason);
        }
        if self.db2() {
            // LEAVE and ITERATE name the loop they act on.
            self.labels += 1;
            let label = format!("loop_{}", self.labels);
            self.header_unit(
                out,
                n,
                indent,
                &format!("{label}: WHILE {cond} DO"),
                "tsql.ctl.while",
            );
            self.loops.push(label.clone());
            let mut body = Out::default();
            for b in n.children().filter(|c| c.kind() == BRANCH) {
                self.body_elements(&mut body, &b, indent + INDENT);
            }
            self.loops.pop();
            fill_empty(&mut body, indent + INDENT);
            out.append(body);
            out.lines(indent, &format!("END WHILE {label};"));
            return;
        }
        self.header_unit(
            out,
            n,
            indent,
            &format!("WHILE {cond} LOOP"),
            "tsql.ctl.while",
        );
        for b in n.children().filter(|c| c.kind() == BRANCH) {
            self.body_elements(out, &b, indent + INDENT);
        }
        out.lines(indent, "END LOOP;");
    }

    fn try_catch(&mut self, out: &mut Out, n: &SyntaxNode, indent: usize) {
        let try_b = n.children().find(|c| c.kind() == TRY_BLOCK);
        let catch_b = n.children().find(|c| c.kind() == CATCH_BLOCK);
        let (Some(try_b), Some(catch_b)) = (try_b, catch_b) else {
            return self.refuse(out, n, indent, "TRY without CATCH");
        };
        let s = Self::range(n).0;
        if self.db2() {
            return self.db2_try_catch(out, n, &try_b, &catch_b, indent);
        }
        // Idiom: CATCH that only rolls back and rethrows = let the error propagate.
        if rollback_rethrow(&catch_b) {
            self.note(
                Status::Assumptions,
                "idiom.rollback-rethrow",
                "CATCH only rolls back and rethrows, so the error simply propagates: PostgreSQL aborts the caller's transaction on the error, as T-SQL does with ROLLBACK + THROW (assumes the caller does not catch it and continue).",
            );
            self.step("idiom.rollback-rethrow", (s, s + 9));
            self.emit(
                out,
                (s, s + 9),
                indent,
                "-- BEGIN TRY … CATCH: ROLLBACK; THROW → error propagates",
            );
            self.body_elements(out, &try_b, indent);
            let (cs, ce) = Self::range(&catch_b);
            out.unit(
                (cs, ce),
                indent,
                "-- (CATCH removed: see above)",
                Vec::new(),
                one_step("idiom.rollback-rethrow", (cs, ce)),
            );
            return;
        }
        self.note(
            Status::Assumptions,
            "ASM-TRY-SUBTRANSACTION",
            "On an error, PostgreSQL undoes everything the TRY part did before running the handler (the block is a subtransaction); T-SQL keeps the statements that completed unless XACT_ABORT is ON or the CATCH rolls back.",
        );
        self.step_with(
            "tsql.ctl.try-catch",
            (s, s + 9),
            Some("exception-block".into()),
        );
        self.emit(out, (s, s + 9), indent, "BEGIN");
        let was_try = std::mem::replace(&mut self.in_try, true);
        self.body_elements(out, &try_b, indent + INDENT);
        self.in_try = was_try;
        out.lines(indent, "EXCEPTION WHEN OTHERS THEN");
        let was = std::mem::replace(&mut self.in_catch, true);
        self.body_elements(out, &catch_b, indent + INDENT);
        self.in_catch = was;
        out.lines(indent, "END;");
    }

    /// Db2: TRY/CATCH becomes a compound statement whose EXIT handler is the
    /// CATCH part. Unlike PostgreSQL's EXCEPTION block nothing the TRY part
    /// completed is undone, which is T-SQL's behaviour with XACT_ABORT OFF.
    fn db2_try_catch(
        &mut self,
        out: &mut Out,
        n: &SyntaxNode,
        try_b: &SyntaxNode,
        catch_b: &SyntaxNode,
        indent: usize,
    ) {
        let s = Self::range(n).0;
        let rethrow = rollback_rethrow(catch_b);
        if rethrow {
            self.note(
                Status::Assumptions,
                "idiom.rollback-rethrow",
                "CATCH only rolls back and rethrows: the handler does ROLLBACK; RESIGNAL;, which undoes the whole unit of work (the caller's too, as T-SQL's ROLLBACK does) and raises the same error. Assumes the procedure runs under commitment control (it is compiled with *CS); under *NONE the ROLLBACK undoes nothing (fact V4, not checked on a real system).",
            );
        } else {
            self.note(
                Status::Assumptions,
                "ASM-TRY-HANDLER",
                "CATCH becomes an EXIT handler for SQLEXCEPTION: what the TRY part completed stays, as in T-SQL with XACT_ABORT OFF, and the failed statement is rolled back under commitment control. SQLEXCEPTION covers every error SQLSTATE; T-SQL's CATCH skips compile and name-resolution errors at the same level.",
            );
        }
        let how = if rethrow {
            "rollback-resignal"
        } else {
            "exit-handler"
        };
        self.step_with("tsql.ctl.try-catch", (s, s + 9), Some(how.into()));
        self.emit(out, (s, s + 9), indent, "BEGIN");
        let inner = indent + INDENT;
        out.lines(inner, "DECLARE EXIT HANDLER FOR SQLEXCEPTION");
        out.lines(inner, "BEGIN");
        let was = std::mem::replace(&mut self.in_catch, true);
        if rethrow {
            let (cs, ce) = Self::range(catch_b);
            out.unit(
                (cs, ce),
                inner + INDENT,
                "ROLLBACK;\nRESIGNAL;",
                Vec::new(),
                one_step("idiom.rollback-rethrow", (cs, ce)),
            );
        } else {
            // What ERROR_MESSAGE() and ERROR_NUMBER() read, captured first:
            // any statement in the handler resets the diagnostics area.
            let words: Vec<String> = sqldiff_syntax::ast::sig_tokens(catch_b)
                .map(|t| t.text().to_ascii_uppercase())
                .collect();
            let msg = words.iter().any(|w| w == "ERROR_MESSAGE");
            let num = words.iter().any(|w| w == "ERROR_NUMBER");
            let mut items = Vec::new();
            if msg {
                out.lines(inner + INDENT, "DECLARE v_error_message VARCHAR(32740);");
                items.push("v_error_message = MESSAGE_TEXT");
            }
            if num {
                out.lines(inner + INDENT, "DECLARE v_error_number INTEGER;");
                items.push("v_error_number = DB2_RETURNED_SQLCODE");
            }
            if !items.is_empty() {
                out.lines(
                    inner + INDENT,
                    &format!("GET DIAGNOSTICS CONDITION 1 {};", items.join(", ")),
                );
            }
            self.stmts(out, catch_b, inner + INDENT);
        }
        self.in_catch = was;
        out.lines(inner, "END;");
        let was_try = std::mem::replace(&mut self.in_try, true);
        self.stmts(out, try_b, inner);
        self.in_try = was_try;
        out.lines(indent, "END;");
    }

    // ----- statements -----------------------------------------------------------

    fn stmt(&mut self, n: &SyntaxNode) -> R<String> {
        let ts = tokens(n);
        let outer = std::mem::replace(&mut self.scope, scope_of(&ts));
        let aliases = self.bit_aliases_of(&ts);
        let outer_aliases = std::mem::replace(&mut self.bit_aliases, aliases);
        let r = self.guard_bits(|cx| cx.stmt_in_scope(n));
        self.scope = outer;
        self.bit_aliases = outer_aliases;
        r
    }

    fn stmt_in_scope(&mut self, n: &SyntaxNode) -> R<String> {
        self.stmt_top = top_stmt(n);
        let mut ts = tokens(n);
        if self.db2() {
            // A query's own FROM-less SELECT is handled in `select`.
            let top = !matches!(
                ts.iter().find(|t| t.sig()).map(T::up).as_deref(),
                Some("SELECT" | "WITH")
            );
            ts = dummy_from(&ts, top);
        }
        let s = sig(&ts);
        // `PERIOD FOR SYSTEM_TIME` declares the period; `t FOR SYSTEM_TIME …` queries it.
        // A future rule must, for a table with a finite HISTORY_RETENTION_PERIOD
        // (ASM-HISTORY-RETENTION), also filter the history on `period_end >= now() - retention`:
        // SQL Server hides aged rows from these queries at once, a PostgreSQL prune job lags.
        if s.windows(3)
            .any(|p| !ts[p[0]].is("PERIOD") && ts[p[1]].is("FOR") && ts[p[2]].is("SYSTEM_TIME"))
        {
            return no(self.pick(
                "FOR SYSTEM_TIME reads the history of a system-versioned table: PostgreSQL has no temporal queries; a UNION ALL of the table and its history filtered on the period columns would do it; no rule yet",
                "FOR SYSTEM_TIME: system-versioned tables are not converted for Db2 for i yet; no rule yet",
            ));
        }
        let w = |k: usize| s.get(k).map(|&i| ts[i].up()).unwrap_or_default();
        let ind = column(self.src, Self::range(n).0);
        if self.mode == Mode::Top && procedural(n) {
            return self.misplaced(self.pick(
                "uses variables or procedural statements next to a routine in one batch; put it in its own batch so it becomes a DO block",
                "uses variables or procedural statements next to a routine in one batch; put it in its own batch so it becomes a compound (BEGIN … END) statement",
            ));
        }
        let first = w(0);
        if let Some(v) = ts.iter().find(|t| {
            t.k != STRING && t.s.contains("$(") && !(first == "ALTER" && w(1) == "DATABASE")
        }) {
            return no(format!("{}: a SQLCMD variable, so this statement is a template, not SQL; convert it in template mode (a [template] syntax for SQLCMD variables) or with the value filled in", v.s.trim()));
        }
        if !matches!(first.as_str(), "SET" | "DECLARE" | "PRINT") {
            // XACT_ABORT ON after this cannot become a routine-wide handler.
            self.seen_work = true;
        }
        let text = match first.as_str() {
            "WITH" if cte_list(&ts).is_some_and(|(_, v)| !ts[v].is("SELECT")) => {
                self.with_dml(&ts)?
            }
            "SELECT" if self.rows_fn && self.mode == Mode::Proc && select_rows(&ts) => {
                match self.result_select(&ts) {
                    Ok(q) => q,
                    Err(No(why)) => return self.rows_refuse(&why),
                }
            }
            "SELECT" | "WITH"
                if !self.rs_cursors.is_empty() && self.mode == Mode::Proc && is_cursor_result(&ts) =>
            {
                let at = Self::range(n).0;
                let Some(k) = self.rs_cursors.iter().position(|&a| a == at) else {
                    return self.misplaced("a result set the conversion did not plan");
                };
                let body_ts = Self::body_toks(&ts);
                let (q, assigns) = self.select(&select_aliases(&body_ts))?;
                if assigns {
                    return no("a SELECT that assigns variables as well as returning rows");
                }
                self.step_node("tsql.stmt.result-set-cursor", n);
                self.results.push(Vec::new());
                format!("OPEN result_set_{} FOR {q}", k + 1)
            }
            "SELECT" | "WITH" => {
                let (q, assigns) = self.select(&ts)?;
                if self.mode != Mode::Top && !assigns {
                    if self.db2() && self.mode == Mode::Proc {
                        return Ok(self.result_set(n, &q));
                    }
                    let why = format!("returns a result set: a PostgreSQL procedure cannot{}; use PERFORM if the rows are not needed", self.rows_why());
                    return self.misplaced(self.pick(
                        &why,
                        "returns a result set: only a procedure can (through a cursor WITH RETURN), not a function or a compound statement",
                    ));
                }
                q
            }
            "INSERT" | "UPDATE" | "DELETE" => self.dml(&ts)?,
            "MERGE" if self.db2() => self.merge_db2(&ts)?,
            "MERGE" => return no(self.pick(
                "MERGE: T-SQL and PostgreSQL MERGE differ (OUTPUT, BY SOURCE, concurrency); planned with the upsert canonical form",
                "MERGE: T-SQL and Db2 for i MERGE differ (OUTPUT, BY SOURCE, atomicity under *NONE); planned with the upsert canonical form",
            )),
            "SET" => self.set(&ts)?,
            "DECLARE" => self.declare(&ts, n)?,
            "PRINT" if self.db2() => {
                self.note(Status::Decision, "db2.print", "PRINT was dropped: Db2 for i has no message channel for SQL PL. Use SIGNAL with a warning SQLSTATE ('01xxx'), or write the text to a log table if callers rely on it.");
                self.step_ts_with("tsql.stmt.print", &ts, "dropped");
                let body = Self::body_toks(&ts);
                let at = *s.get(1).ok_or(No("PRINT without a value".into()))?;
                format!("-- PRINT {}: dropped", self.expr(&body[at..]).trim())
            }
            "PRINT" => {
                let at = *s.get(1).ok_or(No("PRINT without a value".into()))?;
                self.step_ts_with("tsql.stmt.print", &ts, "raise-notice");
                // PRINT shows NULL as an empty line, RAISE as <NULL>; RAISE
                // shows any value through its text.
                let end = ts
                    .iter()
                    .rposition(|t| t.sig() && t.k != SEMICOLON)
                    .map_or(ts.len(), |j| j + 1);
                let value = &ts[at..end.max(at)];
                let e = self.expr(value);
                let rest = self.expr(&ts[end.max(at)..]);
                let e = e.trim();
                let lit = matches!(sig(trimmed(value)).as_slice(), [i] if trimmed(value)[*i].k == STRING);
                let shown = if lit {
                    e.to_string()
                } else if self.expr_dt(value) == Some(Dt::Text) {
                    format!("COALESCE({e}, '')")
                } else {
                    format!("COALESCE(CAST({e} AS text), '')")
                };
                format!("RAISE NOTICE '%', {shown}{}", rest.trim())
            }
            "RETURN" => self.ret(&ts)?,
            "BREAK" | "CONTINUE" if self.db2() => {
                let Some(label) = self.loops.last() else {
                    return self.misplaced("BREAK/CONTINUE outside a WHILE loop");
                };
                let text = format!("{} {label}", if first == "BREAK" { "LEAVE" } else { "ITERATE" });
                let rule = if first == "BREAK" {
                    "tsql.stmt.break"
                } else {
                    "tsql.stmt.continue"
                };
                self.step_ts_with(rule, &ts, text.clone());
                text
            }
            "BREAK" => {
                self.step_ts("tsql.stmt.break", &ts);
                "EXIT".into()
            }
            "CONTINUE" => "CONTINUE".into(),
            "THROW" => self.throw(&ts)?,
            "RAISERROR" if self.db2() => return no("RAISERROR: severity decides whether it is an error at all; rewrite as SIGNAL (an error or a warning SQLSTATE)"),
            "RAISERROR" => self.raiserror(&ts, ind)?,
            "BEGIN" if matches!(w(1).as_str(), "TRAN" | "TRANSACTION") => self.txn("BEGIN", &ts)?,
            "COMMIT" => self.txn("COMMIT", &ts)?,
            "ROLLBACK" => self.txn("ROLLBACK", &ts)?,
            "SAVE" if self.db2() => self.save(&ts)?,
            "SAVE" => return no("SAVE TRANSACTION: use SAVEPOINT, but a PL/pgSQL body cannot; use a nested BEGIN … EXCEPTION block"),
            "EXEC" | "EXECUTE" if sqldiff_equiv::equiv::dynamic::is_tsql(n) => self.dynamic_exec(n)?,
            "OPEN" | "FETCH" | "CLOSE" | "DEALLOCATE" if !self.db2() => {
                self.cursor_stmt(n, &first, &ts)?
            }
            "EXEC" | "EXECUTE" => self.exec(&ts)?,
            "GRANT" if !self.db2() => self.grant(&ts)?,
            "CREATE" => self.create(&ts)?,
            "ALTER" if w(1) == "TABLE" => self.alter_table(&ts)?,
            "ALTER" if w(1) == "DATABASE" => self.alter_database(&ts)?,
            "GOTO" => {
                let label = s.get(1).map(|&i| tsql_unquote(&ts[i].s)).unwrap_or_default();
                let key = label.to_lowercase();
                let words = s.iter().filter(|&&i| ts[i].k != SEMICOLON).count();
                if words != 2 || !self.goto_open.contains(&key) {
                    let elsewhere = if self.trigger.is_some() {
                        Some("in a trigger")
                    } else if self.mode == Mode::Top {
                        Some("in a script without variables or control flow")
                    } else if self.db2() {
                        Some("for Db2 for i")
                    } else {
                        None
                    };
                    return no(match elsewhere {
                        Some(w) => format!("GOTO {label}: not converted {w} (a forward jump in a procedure or DO block is a labelled block left with EXIT; PL/pgSQL has no GOTO)"),
                        None => goto(n, &label),
                    });
                }
                self.step_ts("tsql.ctl.goto-exit", &ts);
                format!("EXIT goto_{key}")
            }
            ":" if w(1) == "R" && !self.db2() => {
                // The file named after `:r`, as written (quotes removed).
                let path = self.source(&ts[s[1]..]);
                let path = path[path.find([' ', '\t']).unwrap_or(path.len())..]
                    .trim()
                    .trim_end_matches(';')
                    .trim()
                    .trim_matches('"')
                    .to_string();
                if path.is_empty() || path.contains("$(") {
                    return no(sqlcmd(&w(1)));
                }
                let unix = path.replace('\\', "/");
                self.note(Status::Decision, "tsql.sqlcmd-include", &format!("`:r {path}` is a SQLCMD include, not SQL, and was dropped. The included file is converted on its own, under the same path in the output tree: run its conversion at this point (with psql: \\ir '{}').", unix.replace('\'', "''")));
                self.step_ts_with("tsql.stmt.sqlcmd-include", &ts, "dropped");
                format!("-- :r {path}: run the converted file here (psql: \\ir '{}')", unix.replace('\'', "''"))
            }
            ":" => return no(sqlcmd(&w(1))),
            "DROP" => {
                if w(1) == "INDEX" && find_word(&ts, s[1], "ON").is_some() {
                    return no(self.pick(
                        "DROP INDEX … ON table: PostgreSQL index names are per schema; drop by name",
                        "DROP INDEX … ON table: Db2 for i index names are per schema; drop by name",
                    ));
                }
                if self.db2() && w(2) == "IF" {
                    return no("DROP … IF EXISTS: not checked for Db2 for i; test for the object in QSYS2 (for example QSYS2.SYSTABLES) first");
                }
                if !self.db2() && w(1) == "TRIGGER" {
                    self.drop_trigger(&ts)?
                } else {
                    self.expr(&ts)
                }
            }
            "TRUNCATE" if ts.iter().any(|t| t.is("WITH")) => {
                return no("TRUNCATE TABLE … WITH (PARTITIONS …): no rule yet");
            }
            "TRUNCATE" if self.db2() => {
                self.note(Status::Assumptions, "ASM-DB2-TRUNCATE", "TRUNCATE TABLE gets RESTART IDENTITY, since T-SQL resets the identity seed. Not checked on a real system: whether Db2 for i can roll a TRUNCATE back as T-SQL can (IMMEDIATE certainly cannot).");
                self.step_ts("tsql.stmt.truncate", &ts);
                format!("{} RESTART IDENTITY", self.expr(&Self::body_toks(&ts)).trim_end())
            }
            "TRUNCATE" => {
                // T-SQL resets the identity to its seed; PostgreSQL keeps it
                // unless asked.
                self.step_ts("tsql.stmt.truncate", &ts);
                format!("{} RESTART IDENTITY", self.expr(&Self::body_toks(&ts)).trim_end())
            }
            "USE" => return impossible(sqldiff_units::impossible::DATABASE_LEVEL, self.pick(
                "USE: connect to the other database instead; PostgreSQL cannot switch databases in a session",
                "USE: Db2 for i has one database per system; use SET SCHEMA or qualify names with the library",
            )),
            "WAITFOR" => return no(self.pick(
                "WAITFOR: PostgreSQL's pg_sleep waits a number of seconds; WAITFOR DELAY takes a time of day as text or datetime and WAITFOR TIME a clock time; no checked rule for converting the value",
                "WAITFOR: Db2 for i SQL has no statement that waits; no rule",
            )),
            "BEGIN" if w(1) == "ATOMIC" => return impossible(sqldiff_units::impossible::IN_MEMORY_OLTP, "BEGIN ATOMIC WITH (…): the body of a natively compiled module, with its own isolation level and language; the target has no native compilation (convert it as an ordinary body by hand)"),
            "ALTER" if w(1) == "ROLE" && matches!(w(3).as_str(), "ADD" | "DROP") => return no(self.pick(
                "ALTER ROLE … ADD/DROP MEMBER: PostgreSQL's forms are GRANT role TO member and REVOKE role FROM member, but the role and the database user it names map to PostgreSQL roles only by a decision about logins and users, which has no rule",
                "ALTER ROLE … ADD/DROP MEMBER: Db2 for i has no database roles; grant to group profiles instead; no rule",
            )),
            "ALTER" if w(1) == "INDEX" => return no(self.pick(
                "ALTER INDEX (REBUILD, REORGANIZE, DISABLE, SET …): maintenance with no exact PostgreSQL counterpart (REINDEX rebuilds, nothing disables an index); no rule",
                "ALTER INDEX: maintenance with no exact Db2 for i counterpart; no rule",
            )),
            "BULK" if w(1) == "INSERT" => return impossible(sqldiff_units::impossible::BULK_INSERT, self.pick(
                "BULK INSERT: loads a file on the SQL Server host in SQL Server's file format (no escape or quote characters, multi-character and UTF-16 terminators, OEM code pages, and by default no CHECK or foreign key checks and no triggers); PostgreSQL's COPY always treats backslash (text) or its quote character (csv) as special, takes one-byte delimiters, has no UTF-16 or OEM code pages and always checks constraints and fires triggers, so no COPY loads every such file into the same rows",
                "BULK INSERT: loads a file on the SQL Server host; Db2 for i SQL has no statement that loads a file",
            )),
            "ALTER" if sqldiff_units::impossible::of_ddl(&[w(1).as_str(), w(2).as_str()]).is_some() => {
                let x = sqldiff_units::impossible::of_ddl(&[w(1).as_str(), w(2).as_str()]).unwrap();
                return impossible(x, format!("ALTER {} {}: SQL Server only; {} has nothing to convert it to", w(1), w(2), self.to.display_name()));
            }
            "REVERT" => return no("REVERT ends an EXECUTE AS context, which is not converted; no rule"),
            _ => return no("no rule for this statement yet"),
        };
        let text = dedent(text.trim_end(), ind);
        Ok(
            if text.trim_start().starts_with("--") || text.ends_with(';') {
                text
            } else {
                format!("{text};")
            },
        )
    }

    /// The statement without its terminator. A block comment just before
    /// it stays (a template's directive stands in as one); a line comment
    /// there cannot, since the terminator would end up inside it.
    fn body_toks(ts: &[T]) -> Vec<T> {
        let mut v: Vec<T> = trimmed(ts).to_vec();
        while v
            .last()
            .is_some_and(|t| t.k == SEMICOLON || !t.sig() && t.k != BLOCK_COMMENT)
        {
            v.pop();
        }
        v
    }

    /// The operator token of a select-list item that assigns a variable:
    /// `@v = e`, or for PostgreSQL `@v op= e` ([`compound_assign_op`]). The
    /// index is into `item`. Db2 for i output reads only `=` as before.
    fn assign_item(&self, item: &[T]) -> Option<usize> {
        let s = sig(item);
        let (&v, &op) = (s.first()?, s.get(1)?);
        (item[v].k == VARIABLE
            && item[op].k == OP
            && (item[op].s == "=" || !self.db2() && compound_assign_op(&item[op].s).is_some()))
        .then_some(op)
    }

    /// A query, and whether it assigns variables (`SELECT @a = …`).
    ///
    /// For PostgreSQL an item `@v op= e` (`+= -= *= /= %= &= |= ^=`) is
    /// converted as `@v = @v op (e)`, which it is by definition
    /// (eval/builtins/2026-12-21-select-compound-assign/); `^=` is refused,
    /// as PostgreSQL's `^` is a power. T-SQL assigns the items
    /// of one row from left to right, so a query whose later item reads an
    /// earlier item's variable is refused for PostgreSQL wherever it would
    /// become `SELECT … INTO` (same directory).
    ///
    /// After a WITH list (PostgreSQL) the same rules apply to the final
    /// SELECT, with the list in front of the loop's query or of `SELECT …
    /// INTO`; a CTE's use of an assigned variable counts. Refused: no FROM,
    /// and every query that would need ASM-SELECT-ASSIGN-CARDINALITY.
    fn select(&mut self, ts: &[T]) -> R<(String, bool)> {
        let ts = Self::body_toks(ts);
        // `WITH … SELECT @a = …` (PostgreSQL): the final SELECT goes through
        // the assignment rules below, and `whole` keeps the statement.
        let whole = (!self.db2() && with_assign(&ts).is_some()).then(|| ts.clone());
        let ts = match &whole {
            Some(w) => w[with_assign(w).unwrap_or(0)..].to_vec(),
            None => ts,
        };
        // The tokens of the CTE list in front of it.
        let ctes = whole.as_ref().map(|w| &w[..w.len() - ts.len()]);
        let ds = crate::tok::depths(&ts);
        let s = sig(&ts);
        if ts[s[0]].is("WITH") {
            // A view's query comes here without `stmt`'s FROM-less SELECTs fixed.
            let ts = if self.db2() {
                dummy_from(&ts, true)
            } else {
                ts
            };
            return Ok((self.with_list(&ts, ts.len())?, false));
        }
        let mut i = 1; // index into s
        let mut limit = None;
        let mut list_from = None; // first token of the select list after TOP
        let mut cut = Vec::new(); // token indices removed
        if s.get(1)
            .is_some_and(|&j| ts[j].is("DISTINCT") || ts[j].is("ALL"))
        {
            i = 2;
        }
        if let Some(&top) = s.get(i).filter(|&&j| ts[j].is("TOP")) {
            let (end, lim) = match self.top_clause(&ts, top)? {
                paging::Top::Rows { end, count } => (end, Some(count)),
                paging::Top::All { end } => (end, None),
            };
            match &lim {
                Some(l) => self.step_ts_with(paging::TOP, &ts[top..=end], self.limit(l, "")),
                None => self.step_ts(paging::TOP, &ts[top..=end]),
            }
            // A view keeps the ORDER BY next to TOP 100 PERCENT.
            if lim.is_none()
                && self.view_query
                && self.db2()
                && find_word(&ts, 0, "ORDER").is_some()
            {
                self.note_v32();
            }
            cut.extend(top..=end);
            if let Some(nx) = next_sig(&ts, end) {
                // also drop whitespace after the count
                cut.extend(end + 1..nx);
            }
            if find_word(&ts, 0, "OFFSET").is_some() {
                return no("TOP and OFFSET in one query: SQL Server rejects it (Msg 10741)");
            }
            limit = lim;
            list_from = next_sig(&ts, end);
        }
        if limit.is_some()
            && (0..ts.len()).any(|j| {
                ds[j] == 0 && (ts[j].is("UNION") || ts[j].is("EXCEPT") || ts[j].is("INTERSECT"))
            })
        {
            return no("TOP with UNION/EXCEPT/INTERSECT");
        }
        let from = find_word(&ts, 0, "FROM");
        let option = find_word(&ts, 0, "OPTION");
        if let Some(o) = option {
            self.note(
                Status::Converted,
                "tsql.query-hints",
                "OPTION (…) query hints were dropped; they affect plans, not results.",
            );
            if let Some(r) = next_sig(&ts, o).and_then(|p| matching(&ts, p)) {
                self.step_ts("tsql.query-hints", &ts[o..=r]);
                cut.extend(o..=r);
            }
        }
        // INTO a new table.
        if let Some(into) = find_word(&ts, 0, "INTO") {
            if !ts[next_sig(&ts, into).unwrap_or(into)].s.starts_with('@') {
                return no(self.pick(
                    "SELECT … INTO new_table: use CREATE TABLE … AS SELECT",
                    "SELECT … INTO new_table: use CREATE TABLE … AS (SELECT …) WITH DATA",
                ));
            }
        }
        // Assignment: SELECT @a = e, @b = f [FROM …]
        let list_start = list_from.or_else(|| s.get(i).copied()).unwrap_or(ts.len());
        let list_end = from.unwrap_or_else(|| option.unwrap_or(ts.len()));
        let items = split_commas(&ts[list_start..list_end]);
        let assigns: Vec<bool> = items
            .iter()
            .map(|it| self.assign_item(it).is_some())
            .collect();
        if assigns.iter().any(|&a| a) {
            if !assigns.iter().all(|&a| a) {
                return no("SELECT mixes variable assignment and result columns");
            }
            let mut targets = Vec::new();
            let mut exprs = Vec::new();
            // The rule of the statement, which made-up tokens are traced to.
            let rule = if from.is_none() && limit.is_none() {
                "tsql.select.assign"
            } else {
                "tsql.select.assign-into"
            };
            let mut values = Vec::new();
            let mut compound = false;
            for it in &items {
                let t = trimmed(it);
                let Some(eq) = self.assign_item(t) else {
                    return no("SELECT mixes variable assignment and result columns");
                };
                if t[eq].s == "=" {
                    values.push(t[eq + 1..].to_vec());
                } else {
                    compound = true;
                    values.push(self.compound_value(t, eq, rule)?);
                }
            }
            for (it, value) in items.iter().zip(&values) {
                let t = trimmed(it);
                targets.push(self.var_ref(&t[0]));
                let bit = self
                    .vars
                    .get(&t[0].s.trim_start_matches('@').to_ascii_lowercase())
                    .is_some_and(|v| v.dt == Dt::Bit);
                let tdt = self
                    .vars
                    .get(&t[0].s.trim_start_matches('@').to_ascii_lowercase())
                    .map_or(Dt::Other, |v| v.dt);
                let e = if bit {
                    self.bit_store_text(value)
                } else {
                    self.expr(value).trim().to_string()
                };
                exprs.push(self.store_int(tdt, value, e));
            }
            // Without FROM the list runs to the end of the statement, so a
            // clause there would end up inside the last expression.
            // `SELECT @v = 1 WHERE <false>` keeps @v (SQL Server 2022), while
            // PL/pgSQL `v := 1 WHERE <false>` sets NULL.
            if from.is_none()
                && [
                    "WHERE",
                    "GROUP",
                    "HAVING",
                    "ORDER",
                    "UNION",
                    "EXCEPT",
                    "INTERSECT",
                ]
                .iter()
                .any(|w| find_word(&ts, list_start, w).is_some())
            {
                return no(
                    "SELECT @v = … with WHERE (or another clause) and no FROM: a false condition keeps the variables in T-SQL; rewrite as IF … SET",
                );
            }
            if from.is_none() && ctes.is_some() {
                return no(
                    "WITH before a SELECT that assigns variables without FROM: not converted",
                );
            }
            if from.is_none() && limit.is_none() {
                self.step_ts("tsql.select.assign", &ts);
                let db2 = self.db2();
                return Ok((
                    targets
                        .iter()
                        .zip(&exprs)
                        .map(|(t, e)| {
                            if db2 {
                                format!("SET {t} = {e};")
                            } else {
                                format!("{t} := {e};")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                    true,
                ));
            }
            // T-SQL assigns row by row: with no row the variables keep their
            // values, with several the last row's values win, and an expression
            // that uses an assigned variable (`@s = @s + x`) accumulates.
            let assigned: Vec<String> = items
                .iter()
                .map(|it| trimmed(it)[0].s.to_ascii_lowercase())
                .collect();
            // Each item names its target once; any other use of an assigned
            // variable (in an expression, WHERE, ORDER BY, TOP, ...) may see the
            // values of earlier rows in T-SQL, while the loop's query reads it once.
            // `@v op= e` is such a use.
            // A CTE is read as part of the query, so its uses count too.
            let stmt = whole.as_deref().unwrap_or(&ts);
            let accumulates = compound
                || stmt
                    .iter()
                    .filter(|x| x.k == VARIABLE && assigned.contains(&x.s.to_ascii_lowercase()))
                    .count()
                    > items.len();
            // T-SQL assigns the items of a row from left to right, so a later
            // item reads an earlier one's new value; `SELECT … INTO` computes
            // every expression first.
            let reads_earlier = values.iter().enumerate().any(|(k, value)| {
                value
                    .iter()
                    .any(|x| x.k == VARIABLE && assigned[..k].contains(&x.s.to_ascii_lowercase()))
            });
            if reads_earlier && !self.db2() {
                return no("SELECT reads a variable an earlier item of the list assigns: T-SQL assigns from left to right and reads the new value, SELECT … INTO reads the old one; assign them in separate statements");
            }
            // The loop's own names must not meet a name of the statement: a
            // column `sqldiff_r` would be ambiguous with the record, and a column
            // `sqldiff_c1` in ORDER BY would read the loop's alias.
            let captured = stmt.iter().any(|x| {
                x.s.trim_start_matches(['@', '[', '"'])
                    .to_ascii_lowercase()
                    .starts_with("sqldiff_")
            });
            // TOP 0 or OFFSET can drop the one row an aggregate returns.
            let one_row = from.is_some()
                && limit.is_none()
                && find_word(&ts, 0, "OFFSET").is_none()
                && find_word(&ts, 0, "FETCH").is_none()
                && find_word(&ts, 0, "GROUP").is_none()
                && find_word(&ts, 0, "HAVING").is_none()
                && find_word(&ts, 0, "UNION").is_none()
                && find_word(&ts, 0, "EXCEPT").is_none()
                && find_word(&ts, 0, "INTERSECT").is_none()
                && items.iter().any(|it| has_aggregate(it));
            let rest: Vec<T> = ts[list_end..]
                .iter()
                .enumerate()
                .filter(|(k, _)| !cut.contains(&(k + list_end)))
                .map(|(_, t)| t.clone())
                .collect();
            if !self.db2() && !one_row && !accumulates && !captured {
                // A loop over the query that assigns inside its body does exactly
                // that. The variables cannot be the loop's own targets: PL/pgSQL sets
                // the target of a loop over rows to NULL when the query returns no
                // row. The loop needs a declared record, so the statement is a block
                // of its own: the declaration stays inside it and nothing is hoisted.
                let prefix = self.cte_prefix(whole.as_deref(), ctes)?;
                self.step_ts("tsql.select.assign-loop", stmt);
                let cols: Vec<String> = exprs
                    .iter()
                    .enumerate()
                    .map(|(k, e)| format!("{e} AS sqldiff_c{}", k + 1))
                    .collect();
                let mut q = format!(
                    "DECLARE\n  sqldiff_r record;\nBEGIN\n  FOR sqldiff_r IN {prefix}SELECT {} {}",
                    cols.join(", "),
                    self.expr(&rest).trim()
                );
                if let Some(l) = limit {
                    q.push_str(&self.limit(&l, " "));
                }
                q.push_str(" LOOP");
                for (k, t) in targets.iter().enumerate() {
                    q.push_str(&format!("\n    {t} := sqldiff_r.sqldiff_c{};", k + 1));
                }
                q.push_str("\n  END LOOP;\nEND;");
                return Ok((q, true));
            }
            if !one_row && ctes.is_some() {
                return no("WITH before a SELECT that assigns variables, reads one of them (or uses a name starting with sqldiff_) and can return no row or several: not converted");
            }
            if !one_row {
                let text = self.pick(
                    "The query returns at most one row. With several rows T-SQL keeps the last row's values and PostgreSQL the first; with none T-SQL keeps the old values and PostgreSQL sets NULL. A statement that reads a variable it assigns (in an expression, WHERE, ORDER BY or TOP) accumulates or filters row by row in T-SQL; here it is read once.",
                    "The query returns at most one row. With several rows T-SQL keeps the last row's values and Db2 for i raises SQLSTATE 21000; with none both keep the old values (Db2 signals NOT FOUND, a warning that does not stop the routine).",
                ).to_string();
                self.note(Status::Assumptions, "ASM-SELECT-ASSIGN-CARDINALITY", &text);
            }
            let prefix = self.cte_prefix(whole.as_deref(), ctes)?;
            self.step_ts("tsql.select.assign-into", stmt);
            let mut q = format!(
                "{prefix}SELECT {} INTO {} {}",
                exprs.join(", "),
                targets.join(", "),
                self.expr(&rest).trim()
            );
            if let Some(l) = limit {
                q.push_str(&self.limit(&l, " "));
            }
            return Ok((q.trim_end().to_string(), true));
        }
        if whole.is_some() {
            // `with_assign` saw an operator that no item assigns with.
            return no("WITH before a SELECT that neither assigns variables nor returns a result set as understood here");
        }
        let mut kept: Vec<T> = ts
            .iter()
            .enumerate()
            .filter(|(k, _)| !cut.contains(k))
            .map(|(_, t)| t.clone())
            .collect();
        if self.db2() {
            kept = dummy_from(&kept, true);
        }
        let mut q = self.expr(&kept).trim_end().to_string();
        if let Some(l) = limit {
            q.push_str(&self.limit(&l, "\n"));
        }
        Ok((q, false))
    }

    /// The value of the select-list item `@v op= e` (`op` at `item[eq]`):
    /// the tokens of `@v op (e)`, so that it converts exactly as written
    /// out. Made-up tokens are traced to `rule`; the operator stands where
    /// `op=` stood.
    fn compound_value(&mut self, item: &[T], eq: usize, rule: &'static str) -> R<Vec<T>> {
        let var = &item[0];
        let Some(op) = compound_assign_op(&item[eq].s) else {
            return no("compound assignment operator");
        };
        let rest = &item[eq + 1..];
        let rhs = trimmed(rest);
        if rhs.is_empty() {
            return no("incomplete statement");
        }
        if op == "^" {
            return no(
                "SELECT @v ^= e: T-SQL's ^ is exclusive or, PostgreSQL's is a power (use #)",
            );
        }
        let (start, end) = (item[eq].pos.0, rhs[rhs.len() - 1].pos.1);
        let space = || T::made(WHITESPACE, " ", start, rule);
        let mut value = vec![var.clone(), space()];
        let mut operator = T::made(OP, op, start, rule);
        operator.pos = item[eq].pos;
        value.push(operator);
        // A comment between the operator and the value stays.
        let lead = &rest[..rest.iter().position(T::sig).unwrap_or(0)];
        if lead.iter().all(|t| t.k == WHITESPACE) {
            value.push(space());
        } else {
            value.extend_from_slice(lead);
        }
        value.push(T::made(L_PAREN, "(", rhs[0].pos.0, rule));
        value.extend_from_slice(rhs);
        value.push(T::made(R_PAREN, ")", end, rule));
        Ok(value)
    }

    /// The converted CTE list of a statement in front of its final SELECT,
    /// with a space after it; empty without one.
    fn cte_prefix(&mut self, whole: Option<&[T]>, ctes: Option<&[T]>) -> R<String> {
        match (whole, ctes) {
            (Some(w), Some(c)) => Ok(format!("{} ", self.with_list(w, c.len())?.trim_end())),
            _ => Ok(String::new()),
        }
    }

    /// The row limit clause that replaces TOP.
    fn limit(&self, n: &str, sep: &str) -> String {
        if self.db2() {
            format!("{sep}FETCH FIRST {n} ROWS ONLY")
        } else {
            format!("{sep}LIMIT {n}")
        }
    }

    /// PostgreSQL: the columns of a procedure's result set (a SELECT), for
    /// the function RETURNS TABLE it becomes: per column, the range of its
    /// expression in `ts`, its name token and its type in the source
    /// catalog, plus the range of the select list. Only columns of the
    /// statement's tables with a catalog type are taken, each with a name;
    /// no UNION, EXCEPT or INTERSECT.
    fn result_columns(&self, ts: &[T]) -> R<ResultCols> {
        let s = sig(ts);
        for w in ["UNION", "EXCEPT", "INTERSECT"] {
            if find_word(ts, 0, w).is_some() {
                return no(format!(
                    "its result set is built with {w}, whose column types are not derived"
                ));
            }
        }
        // The select list: after SELECT, DISTINCT and TOP, up to FROM.
        let mut k = 1;
        while s
            .get(k)
            .is_some_and(|&i| ts[i].is("ALL") || ts[i].is("DISTINCT"))
        {
            k += 1;
        }
        if s.get(k).is_some_and(|&i| ts[i].is("TOP")) {
            k += 1;
            if let Some(&i) = s.get(k).filter(|&&i| ts[i].k == L_PAREN) {
                let close = matching(ts, i).unwrap_or(ts.len());
                k = s.iter().position(|&j| j > close).unwrap_or(s.len());
            } else {
                k += 1;
            }
            while s
                .get(k)
                .is_some_and(|&i| ts[i].is("PERCENT") || ts[i].is("WITH") || ts[i].is("TIES"))
            {
                k += 1;
            }
        }
        let start = *s.get(k).ok_or(No("a SELECT without columns".into()))?;
        if let Some(f) = find_word(ts, start, "FOR") {
            let what = s
                .iter()
                .find(|&&j| j > f)
                .map(|&j| ts[j].up())
                .unwrap_or_default();
            return no(format!(
                "its result set is built with FOR {what}, whose rows are not its columns"
            ));
        }
        let end = ["FROM", "WHERE", "GROUP", "HAVING", "ORDER", "FOR", "OPTION"]
            .iter()
            .filter_map(|w| find_word(ts, start, w))
            .min()
            .unwrap_or(ts.len());
        let mut cols = Vec::new();
        let mut at = start;
        for (n, item) in split_commas(&ts[start..end]).iter().enumerate() {
            let base = at;
            at += item.len() + 1;
            let si: Vec<usize> = sig(item).into_iter().map(|i| i + base).collect();
            // `name = expr`, `expr AS name`, `column name`, `column`.
            let (expr, name) = match si.as_slice() {
                [a, e, ..]
                    if matches!(ts[*a].k, IDENT | QUOTED_IDENT)
                        && ts[*e].k == OP
                        && ts[*e].s == "=" =>
                {
                    ((e + 1, si[si.len() - 1] + 1), *a)
                }
                [f, .., x, a] if ts[*x].is("AS") && matches!(ts[*a].k, IDENT | QUOTED_IDENT) => {
                    ((*f, *x), *a)
                }
                [f, .., a]
                    if matches!(ts[*a].k, IDENT | QUOTED_IDENT)
                        && name_parts(&ts[*f..*a]).is_some() =>
                {
                    ((*f, *a), *a)
                }
                [f, .., c] if name_parts(&ts[*f..=*c]).is_some() => ((*f, c + 1), *c),
                [c] if name_parts(&ts[*c..=*c]).is_some() => ((*c, c + 1), *c),
                _ => return no(format!("result column {} has no name", n + 1)),
            };
            let Some(dt) = self.column_type(&ts[expr.0..expr.1]) else {
                return no(format!(
                    "result column {} ({}) is not a column of the query's tables with a type in the source catalog, so the function cannot declare its type",
                    n + 1,
                    tsql_unquote(&ts[name].s)
                ));
            };
            cols.push((expr, name, dt));
        }
        Ok(ResultCols {
            list: (start, end),
            cols,
        })
    }

    /// PostgreSQL: the result set of a procedure that becomes a function
    /// RETURNS TABLE, `RETURN QUERY` of the SELECT with each column cast to
    /// the type its RETURNS TABLE column declares (`result_columns`).
    /// PostgreSQL requires exactly that type (checked on PostgreSQL 18.6);
    /// the cast is written in T-SQL, to the column's own type, so it changes
    /// no value and is converted like any other.
    fn result_select(&mut self, ts: &[T]) -> R<String> {
        if !self.stmt_top {
            return no("returns its result set from inside an IF, a loop or TRY … CATCH: a PostgreSQL function RETURNS TABLE returns the rows of a statement that runs exactly once");
        }
        let ts = Self::body_toks(ts);
        let ts = ts.as_slice();
        let rc = self.result_columns(ts)?;
        let rule = "tsql.routine.result-set";
        let made = |k, s: &str, at| T::made(k, s, at, rule);
        let (start, end) = rc.list;
        let mut out: Vec<T> = ts[..start].to_vec();
        let mut cols = Vec::new();
        for (n, ((e0, e1), name, dt)) in rc.cols.iter().enumerate() {
            let at = ts[*e0].pos.0;
            let ty = type_tokens(dt, at, rule);
            let (pg_ty, _, _) = self.ty_map(&ty)?;
            let pg_name = self
                .expr(std::slice::from_ref(&ts[*name]))
                .trim()
                .to_string();
            cols.push((pg_name, pg_ty));
            if n > 0 {
                out.push(made(COMMA, ",", at));
                out.push(made(WHITESPACE, " ", at));
            }
            out.push(made(IDENT, "CAST", at));
            out.push(made(L_PAREN, "(", at));
            out.extend(trimmed(&ts[*e0..*e1]).iter().cloned());
            for w in [" ", "AS", " "] {
                out.push(made(if w == " " { WHITESPACE } else { IDENT }, w, at));
            }
            out.extend(ty);
            out.push(made(R_PAREN, ")", at));
            for w in [" ", "AS", " "] {
                out.push(made(if w == " " { WHITESPACE } else { IDENT }, w, at));
            }
            out.push(ts[*name].clone());
        }
        out.push(made(WHITESPACE, " ", ts.get(end).map_or(0, |t| t.pos.0)));
        out.extend(ts[end..].iter().cloned());
        let (q, assigns) = self.select(&out)?;
        if assigns {
            return no("a SELECT that assigns variables as well as returning rows");
        }
        self.step_ts_with(rule, ts, "return-query");
        self.results.push(cols);
        Ok(format!("RETURN QUERY {q}"))
    }

    /// PostgreSQL: whether the result sets of a procedure can be returned
    /// through INOUT refcursor parameters (`result_set_1`, …, each opened
    /// with `OPEN … FOR`), and the start offset of each result statement in
    /// source order. Decision D8 (2026-11-02), for what a function RETURNS
    /// TABLE cannot take. A cursor reads its rows when they are fetched,
    /// under the snapshot of its OPEN (probed on PostgreSQL 18, eval/refcursor),
    /// so the plan needs:
    /// - every result statement is a SELECT directly in the body, so the
    ///   result sets T-SQL sends are always a prefix of the parameters and
    ///   keep their numbers;
    /// - no transaction control, which closes the cursors (and a COMMIT may
    ///   not run inside the caller's transaction block);
    /// - after the first result set only data changes, assignments, messages
    ///   and RETURN: DROP, TRUNCATE and ALTER of a table the cursor reads
    ///   fail in PostgreSQL, and a call may do either;
    /// - result queries that call nothing evaluated at FETCH instead of at
    ///   OPEN (`lazy_call`).
    fn result_cursor_plan(&self, body: &SyntaxNode) -> Result<Vec<usize>, String> {
        let stmts: Vec<SyntaxNode> = body
            .descendants()
            .filter(|n| n.kind() == STATEMENT)
            .collect();
        let sets: Vec<&SyntaxNode> = stmts
            .iter()
            .filter(|n| is_cursor_result(&tokens(n)))
            .collect();
        let Some(first) = sets.first() else {
            return Err(String::new());
        };
        for n in &sets {
            let ts = tokens(n);
            if !matches!(first_word(n).as_str(), "SELECT" | "WITH") {
                return Err("a data change returns rows with OUTPUT, which a cursor cannot".into());
            }
            if let Some(f) = find_word(&ts, 0, "FOR") {
                let what = sig(&ts)
                    .into_iter()
                    .find(|&j| j > f)
                    .map(|j| ts[j].up())
                    .unwrap_or_default();
                if matches!(what.as_str(), "JSON" | "XML" | "BROWSE") {
                    return Err(format!(
                        "a result query uses FOR {what}, which is not converted"
                    ));
                }
            }
            if !top_stmt(n) {
                return Err("a result set sits inside an IF, a loop or TRY … CATCH, so the numbers of the cursors would not follow the result sets T-SQL sends".into());
            }
            if let Some(w) = lazy_call(&ts) {
                return Err(format!("a result query uses {w}, which PostgreSQL evaluates when the rows are fetched, not when the cursor is opened"));
            }
            if find_word(&ts, 0, "OPTION").is_some() {
                return Err("a result query has an OPTION clause (query hints such as MAXRECURSION change what the statement does), which is not converted".into());
            }
        }
        let start = first.text_range().end();
        for n in &stmts {
            let ts = tokens(n);
            let s = sig(&ts);
            let w = s.first().map(|&i| ts[i].up()).unwrap_or_default();
            let second = s.get(1).map(|&i| ts[i].up()).unwrap_or_default();
            if matches!(w.as_str(), "COMMIT" | "ROLLBACK" | "SAVE")
                || w == "BEGIN" && matches!(second.as_str(), "TRAN" | "TRANSACTION")
            {
                return Err("it controls its transaction, and a PostgreSQL cursor closes at COMMIT or ROLLBACK".into());
            }
            if n.text_range().end() <= first.text_range().start()
                && !n.children().any(|c| c.kind() == STATEMENT)
            {
                // Before the first result set only what writes nothing.
                // T-SQL autocommits a write that ran before a later
                // failing statement; the procedure here runs in the
                // caller's transaction, where the error surfaces at FETCH
                // and the write is rolled back (as txn.atomicity finds).
                let assign_select = w == "SELECT" && !select_rows(&ts);
                let pure = matches!(
                    w.as_str(),
                    "SET"
                        | "DECLARE"
                        | "PRINT"
                        | "RETURN"
                        | "THROW"
                        | "RAISERROR"
                        | "IF"
                        | "ELSE"
                        | "WHILE"
                        | "BEGIN"
                        | "END"
                        | "TRY"
                        | "CATCH"
                ) || assign_select && find_word(&ts, 0, "INTO").is_none();
                if !pure {
                    return Err(format!("{w} runs before the first result set: T-SQL keeps its write when a later statement fails, while the procedure runs in the caller's transaction and PostgreSQL rolls the write back when the error surfaces on FETCH"));
                }
            }
            if n.text_range().start() >= start
                && !sets.contains(&n)
                && !n.children().any(|c| c.kind() == STATEMENT)
            {
                let assign_select = w == "SELECT" && !select_rows(&ts);
                let ok = matches!(
                    w.as_str(),
                    "INSERT"
                        | "UPDATE"
                        | "DELETE"
                        | "SET"
                        | "DECLARE"
                        | "PRINT"
                        | "RETURN"
                        | "THROW"
                        | "RAISERROR"
                ) || assign_select && find_word(&ts, 0, "INTO").is_none();
                if !ok {
                    return Err(format!("{w} follows the first result set, and a PostgreSQL cursor reads its rows later: DROP, TRUNCATE or ALTER of a table it reads fails, and a call or COMMIT may do either"));
                }
                if !matches!(
                    w.as_str(),
                    "RETURN" | "SET" | "DECLARE" | "PRINT" | "THROW" | "RAISERROR"
                ) {
                    if let Some(w) = lazy_call(&ts) {
                        return Err(format!("{w} follows the first result set"));
                    }
                }
            }
        }
        Ok(sets.iter().map(|n| Self::range(n).0).collect())
    }

    /// PostgreSQL: whether a procedure that returns a result set can become
    /// a function RETURNS TABLE (`Ok(true)`), and why not. `Ok(false)` when
    /// it returns none. The function returns the rows of one statement
    /// that runs exactly once, hands back nothing else (no OUTPUT
    /// parameters, no status but 0) and cannot commit, so the procedure
    /// writes in at most one statement outside an explicit transaction.
    fn rows_plan(&mut self, body: &SyntaxNode, has_output: bool) -> Result<bool, String> {
        let sets: Vec<SyntaxNode> = body
            .descendants()
            .filter(|n| n.kind() == STATEMENT && is_result_stmt(&tokens(n)))
            .collect();
        let [n] = sets.as_slice() else {
            return match sets.len() {
                0 => Ok(false),
                k => Err(format!("it returns {k} result sets, which T-SQL sends to the caller one by one, and a function RETURNS TABLE returns one set of rows")),
            };
        };
        if has_output {
            return Err(
                "it has OUTPUT parameters, and a function RETURNS TABLE hands back only its rows"
                    .into(),
            );
        }
        if !top_stmt(n) {
            return Err("the statement that returns the rows sits inside an IF, a loop or TRY … CATCH, and a function RETURNS TABLE returns the rows of a statement that runs exactly once".into());
        }
        for r in body
            .descendants()
            .filter(|r| r.kind() == STATEMENT && first_word(r) == "RETURN")
        {
            let ts = tokens(&r);
            let s = sig(&ts);
            if let Some(&v) = s.get(1).filter(|&&v| ts[v].k != SEMICOLON) {
                if !(ts[v].s == "0" && !s.get(2).is_some_and(|&j| ts[j].k != SEMICOLON)) {
                    return Err("it returns a status other than 0, and a function RETURNS TABLE hands back only its rows".into());
                }
            }
        }
        // The function runs in its caller's statement, so an error undoes
        // all of it and returns no rows (`equiv::result_set_atomic`): before
        // the result set nothing T-SQL commits on its own, unless the one
        // wrapping transaction spans it; after it nothing that can fail.
        let (start, end) = (n.text_range().start(), n.text_range().end());
        for d in body
            .descendants()
            .filter(|d| d.kind() == STATEMENT && d != n)
        {
            if d.text_range().end() <= start && self.wrapper.is_none() && !quiet(&d) {
                return Err("it writes before the statement that returns the rows, which T-SQL commits on its own, so the write stays when that statement fails, while a function RETURNS TABLE undoes it with the error".into());
            }
            if d.text_range().start() >= end
                && !matches!(first_word(&d).as_str(), "RETURN" | "COMMIT")
            {
                return Err("it runs statements after the one that returns the rows, and one that fails there does so after T-SQL sent the rows, while a function RETURNS TABLE then returns none".into());
            }
        }
        let ts = tokens(n);
        let outer = std::mem::replace(&mut self.scope, scope_of(&ts));
        let ts = Self::body_toks(&ts);
        let r = if first_word(n) == "SELECT" {
            self.result_columns(&ts).map(|_| ())
        } else {
            match find_word(&ts, 0, "OUTPUT") {
                Some(o) => self.output_columns(&ts, o).map(|_| ()),
                None => no("an OUTPUT clause not understood"),
            }
        };
        self.scope = outer;
        r.map_err(|No(w)| w)?;
        Ok(true)
    }

    /// Db2: a result set of a procedure becomes a cursor WITH RETURN, declared
    /// with the variables and opened where the query stood.
    fn result_set(&mut self, n: &SyntaxNode, q: &str) -> String {
        let name = format!("result_{}", self.cursors.len() + 1);
        self.note(
            Status::Assumptions,
            "ASM-DB2-RESULT-SET",
            "The result set becomes an INSENSITIVE cursor WITH RETURN TO CLIENT, opened here: its rows are fixed when it is opened, as T-SQL sends them here, and the procedure declares DYNAMIC RESULT SETS. Callers must read the result sets of the CALL; a caller that inserts them (INSERT … EXEC) has no Db2 equivalent.",
        );
        if q.to_ascii_uppercase().contains("SESSION.") {
            self.note(Status::Assumptions, "ASM-DB2-SESSION-RUNTIME", "The cursor reads a global temporary table that the procedure declares later on: assumes Db2 for i resolves SESSION tables when the cursor is opened, not when the procedure is created (not in the verified vendor facts).");
        }
        self.step_node("tsql.stmt.result-set", n);
        let notes = self.take_notes();
        let trace = self.take_trace();
        let q = dedent(q.trim_end(), column(self.src, Self::range(n).0));
        let q = crate::out::indented(2, &q);
        self.cursors.push(Decl {
            src: Self::range(n),
            lines: vec![format!(
                "DECLARE {name} INSENSITIVE CURSOR WITH RETURN TO CLIENT FOR\n{};",
                q.trim_end()
            )],
            notes,
            trace,
        });
        self.step_node("tsql.stmt.result-set", n);
        format!("OPEN {name};")
    }

    /// `WITH cte AS (…) INSERT/UPDATE/DELETE/MERGE …`. In T-SQL an UPDATE,
    /// DELETE or MERGE whose target is a CTE changes the CTE's base table;
    /// neither target can say that, so those are refused. PostgreSQL takes
    /// the WITH list in front of INSERT, and of UPDATE and DELETE on a real
    /// table, with the same meaning: the statement is converted as without
    /// it and the converted list goes in front. A FROM clause in UPDATE or
    /// DELETE is refused, since its tables may be CTEs bound as the target.
    /// Db2 for i: whether a data change statement takes a WITH list was not
    /// checked, so all of them are refused.
    fn with_dml(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let (names, verb) = cte_list(&ts).ok_or(No("unreadable WITH list".into()))?;
        if !self.db2() && find_word(&ts, verb, "OUTPUT").is_some() {
            return no("OUTPUT clause in a statement with a WITH list: not converted yet");
        }
        let what = ts[verb].up();
        if self.db2() {
            return no(format!(
                "WITH … {what}: not converted for Db2 for i (whether a data change statement takes a WITH list was not checked); rewrite with the CTE as a subquery, or against its base table"
            ));
        }
        if what == "MERGE" {
            return no("WITH … MERGE: MERGE has no PostgreSQL rule yet");
        }
        let s: Vec<usize> = sig(&ts).into_iter().filter(|&i| i >= verb).collect();
        let target = s
            .get(1)
            .map(|&j| {
                if ts[j].is("FROM") || ts[j].is("INTO") {
                    s.get(2).copied()
                } else {
                    Some(j)
                }
            })
            .unwrap_or(None);
        let base = target.and_then(|j| name_last(&ts, j));
        if base.as_ref().is_some_and(|b| names.contains(b)) {
            if what == "UPDATE" {
                return self.update_through_cte(&ts, &names, verb);
            }
            return no(format!(
                "WITH … {what} through a CTE: T-SQL changes the CTE's base table; rewrite the statement against that table"
            ));
        }
        if what != "INSERT" {
            let after = if what == "UPDATE" {
                find_word(&ts, verb, "SET").unwrap_or(verb)
            } else {
                s.get(1)
                    .map_or(verb, |&j| if ts[j].is("FROM") { j } else { verb })
            };
            if find_word(&ts, after + 1, "FROM").is_some() {
                if what != "UPDATE" {
                    return no(format!(
                        "WITH … {what} … FROM: not converted yet; the FROM tables may be CTEs, and the target one of them"
                    ));
                }
                // UPDATE … FROM: the CTEs may be other FROM items, read as
                // derived tables in both dialects (`update_join` refuses a
                // CTE as the target).
                self.update_ctes = cte_bodies(&ts)
                    .ok_or(No("unreadable WITH list".into()))?
                    .into_iter()
                    .map(|(n, body)| {
                        let key = cte_group_key(&ts[body]);
                        (n, key)
                    })
                    .collect();
            }
        }
        let prefix = self.with_list(&ts, verb);
        if what == "INSERT" {
            self.stmt_ctes = bits::cte_defs(&ts);
        }
        let body = match prefix {
            Ok(_) => self.dml(&ts[verb..]),
            Err(_) => Ok(String::new()),
        };
        self.update_ctes.clear();
        self.stmt_ctes.clear();
        let (prefix, body) = (prefix?, body?);
        Ok(format!("{} {}", prefix.trim(), body.trim_start()))
    }

    /// `WITH c AS (SELECT … FROM t [WHERE w]) UPDATE c SET col = rn, …`
    /// (rule `tsql.dml.update-cte`): T-SQL changes the rows of the base
    /// table `t` that the CTE returns, to values the CTE computes (Ola
    /// Hallengren's `ROW_NUMBER()` renumbering). PostgreSQL cannot update a
    /// CTE, so the CTE's query becomes a derived table that also returns each
    /// row's `ctid`, and the base table is updated from it by that row
    /// identity: `UPDATE t AS x SET col = c.rn FROM (SELECT ctid AS rid, …
    /// FROM t WHERE w) AS c WHERE x.ctid = c.rid`. Every base row meets its
    /// own row of the query, never another. Only the plain shape is taken: one
    /// CTE without a column list; its query one
    /// SELECT from one session-private table (a converted table variable or a
    /// `#temp` table: a catalog table may be partitioned or inherited, where
    /// `ctid` repeats, or changed by another session while the UPDATE waits,
    /// when READ COMMITTED skips the row whose `ctid` moved) with an optional WHERE, no DISTINCT, TOP,
    /// grouping, set operation, join or ORDER BY; every item a plain column
    /// or `expression AS alias`; the UPDATE with no FROM, WHERE, TOP or
    /// OUTPUT, and every SET item `column = alias`, a plain column set from a
    /// computed one. Anything else stays refused.
    fn update_through_cte(&mut self, ts: &[T], names: &[String], verb: usize) -> R<String> {
        let why = |w: &str| {
            No(format!(
                "WITH … UPDATE through a CTE: T-SQL changes the CTE's base table; {w}; rewrite the statement against that table"
            ))
        };
        let [cte] = names else {
            return Err(why("only a list of one CTE is converted"));
        };
        // `WITH c (a, b) AS (…)` renames the CTE's columns by position, which
        // this rule does not map: only `WITH c AS (…)` is converted.
        if sig(ts).get(2).map_or(true, |&i| !ts[i].is("AS")) {
            return Err(why("the CTE has a column list"));
        }
        let bodies = cte_bodies(ts).ok_or_else(|| why("the WITH list is unreadable"))?;
        let body = &ts[bodies[0].1.clone()];
        let bs = sig(body);
        if bs
            .first()
            .map(|&i| &body[i])
            .map_or(true, |t| !t.is("SELECT"))
        {
            return Err(why("the CTE's query is not a plain SELECT"));
        }
        if bs
            .get(1)
            .map(|&i| &body[i])
            .is_some_and(|t| t.is("DISTINCT") || t.is("TOP") || t.is("ALL"))
        {
            return Err(why("the CTE's query has DISTINCT, ALL or TOP"));
        }
        for w in [
            "GROUP",
            "HAVING",
            "UNION",
            "INTERSECT",
            "EXCEPT",
            "ORDER",
            "OFFSET",
            "FOR",
            "OPTION",
            "JOIN",
            "CROSS",
            "APPLY",
            "INTO",
            "WINDOW",
        ] {
            if find_word(body, 0, w).is_some() {
                return Err(why(&format!("the CTE's query has {w}")));
            }
        }
        let from = find_word(body, 0, "FROM").ok_or_else(|| why("the CTE's query has no FROM"))?;
        let wh = find_word(body, from + 1, "WHERE");
        let item = &body[from + 1..wh.unwrap_or(body.len())];
        let steps = join_steps(item).map_err(|w| why(&w))?;
        let [step] = &steps[..] else {
            return Err(why("the CTE's query reads more than one table"));
        };
        let leaf = &step.leaf;
        if !leaf.table || hinted(leaf.toks) || find_word(leaf.toks, 0, "WITH").is_some() {
            return Err(why("the CTE's source is not a plain table without hints"));
        }
        // Only a source private to the session is updated by `ctid`: a
        // converted table variable or a `#temp` table. A catalog table may be
        // partitioned or inherited on PostgreSQL (the same `ctid` in two
        // partitions) and may be changed by another session while the UPDATE
        // waits (READ COMMITTED then skips the row whose `ctid` moved).
        match leaf.name.first() {
            Some(n) if n.starts_with('@') => {
                let v = &n[1..];
                if !self.tables.contains_key(v) {
                    return Err(why(&format!(
                        "the table variable `@{v}` was not converted to a table"
                    )));
                }
            }
            Some(n) if n.starts_with('#') && leaf.name.len() == 1 => {}
            _ => {
                return Err(why(
                    "the CTE's source is not a table variable or a temporary table: a catalog table may be partitioned or inherited, where `ctid` is not a row identity, and another session may change it while the UPDATE waits",
                ));
            }
        }
        // The source's name without its alias.
        let lt = trimmed(leaf.toks);
        let ls = sig(lt);
        let mut last = *ls.last().ok_or_else(|| why("the CTE's source is empty"))?;
        if leaf.alias.is_some() {
            let k = ls.len() - 1;
            last = if k >= 2 && lt[ls[k - 1]].is("AS") {
                ls[k - 2]
            } else if k >= 1 {
                ls[k - 1]
            } else {
                return Err(why("the CTE's source is not understood"));
            };
        }
        let tgt = self.expr(&lt[..=last]).trim().to_string();
        // How the CTE's query names its table for `ctid`: its alias, else the
        // table's own name.
        let qual = match leaf.alias {
            Some(_) => self.expr(&lt[*ls.last().unwrap()..]).trim().to_string(),
            None => tgt.clone(),
        };
        // The CTE's columns: plain ones map to base columns, computed ones
        // (`expression AS alias`) are values.
        let (mut plain, mut computed): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        for it in split_commas(&body[bs[0] + 1..from]) {
            let is = sig(it);
            let as_at = is.iter().rposition(|&j| it[j].is("AS"));
            match as_at {
                Some(k) if k > 0 && k + 2 == is.len() => {
                    let a = name_parts(&it[is[k + 1]..=is[k + 1]])
                        .filter(|p| p.len() == 1)
                        .ok_or_else(|| why("a CTE column alias is not a plain name"))?;
                    if name_parts(trimmed(&it[..is[k]])).is_some() {
                        return Err(why("a CTE column renames a base column"));
                    }
                    computed.push(a[0].clone());
                }
                None => match name_parts(trimmed(it)) {
                    Some(p) if matches!(p.len(), 1 | 2) => plain.push(p[p.len() - 1].clone()),
                    _ => return Err(why("a CTE column has no name")),
                },
                _ => return Err(why("a CTE column is not a column or `expression AS alias`")),
            }
        }
        let mut all: Vec<&String> = plain.iter().chain(computed.iter()).collect();
        all.sort();
        if all.windows(2).any(|w| w[0] == w[1]) {
            return Err(why("two CTE columns share a name (SQL Server rejects it)"));
        }
        // The UPDATE: `UPDATE c SET col = alias, …` and nothing else.
        let upd = &ts[verb..];
        let us = sig(upd);
        let set = find_word(upd, 0, "SET").ok_or_else(|| why("the UPDATE has no SET"))?;
        for w in ["FROM", "WHERE", "OUTPUT", "OPTION"] {
            if find_word(upd, set, w).is_some() {
                return Err(why(&format!("the UPDATE has {w}")));
            }
        }
        if us.get(1).is_some_and(|&j| upd[j].is("TOP"))
            || name_parts(trimmed(&upd[us[0] + 1..set])).as_deref() != Some(&[cte.clone()][..])
        {
            return Err(why("the UPDATE's target is not the CTE alone"));
        }
        let mut sets: Vec<String> = Vec::new();
        for it in split_commas(&upd[set + 1..]) {
            let is = sig(it);
            let eq = is
                .iter()
                .position(|&j| it[j].k == OP && it[j].s == "=")
                .ok_or_else(|| why("a SET item is not `column = value`"))?;
            let lhs = name_parts(trimmed(&it[..is[eq]]));
            let rhs = name_parts(trimmed(&it[is[eq] + 1..]));
            let (Some(l), Some(r)) = (lhs, rhs) else {
                return Err(why("a SET item is not a column set from a column"));
            };
            let col = l.last().cloned().unwrap_or_default();
            let val = r.last().cloned().unwrap_or_default();
            let qual_ok = |p: &Vec<String>| p.len() == 1 || (p.len() == 2 && p[0] == *cte);
            if !qual_ok(&l) || !qual_ok(&r) || !plain.contains(&col) || !computed.contains(&val) {
                return Err(why(
                    "a SET item is not a plain CTE column set from a computed one",
                ));
            }
            let last_tok = |ts: &[T]| -> Vec<T> {
                let t = trimmed(ts);
                let k = *sig(t).last().unwrap();
                t[k..=k].to_vec()
            };
            let lc = self.expr(&last_tok(&it[..is[eq]])).trim().to_string();
            let rc = self.expr(&last_tok(&it[is[eq] + 1..])).trim().to_string();
            sets.push(format!("{lc} = sqldiff_c.{rc}"));
        }
        let inner = self.expr(body).trim().to_string();
        let Some(rest) = inner
            .get(..6)
            .filter(|h| h.eq_ignore_ascii_case("SELECT"))
            .map(|_| &inner[6..])
        else {
            return Err(why("the CTE's query was not converted as a SELECT"));
        };
        self.step_ts("tsql.dml.update-cte", ts);
        Ok(format!(
            "UPDATE {tgt} AS sqldiff_t SET {} FROM (SELECT {qual}.ctid AS sqldiff_rid,{rest}) AS sqldiff_c WHERE sqldiff_t.ctid = sqldiff_c.sqldiff_rid",
            sets.join(", ")
        ))
    }

    /// `ts[..end]` of a statement that starts with WITH. A recursive CTE
    /// needs WITH RECURSIVE in PostgreSQL (Db2 for i has no such keyword).
    /// T-SQL ends a recursion past MAXRECURSION (100 by default) with an
    /// error, which neither target does.
    /// RECURSIVE also lets every CTE see the ones after it, which T-SQL
    /// does not, so a list where a query names a later CTE is refused.
    fn with_list(&mut self, ts: &[T], end: usize) -> R<String> {
        let Some((_, _, true, forward)) = cte_list_rec(ts) else {
            return Ok(self.expr(&ts[..end]));
        };
        if forward && !self.db2() {
            return no("a recursive CTE list where a query names a CTE defined after it: WITH RECURSIVE would make that name the later CTE, where T-SQL reads the table; rename or reorder the CTEs");
        }
        self.note(
            Status::Assumptions,
            "ASM-CTE-MAXRECURSION",
            &format!(
                "A recursive CTE: T-SQL stops it with an error past its recursion limit (MAXRECURSION, 100 levels by default), {} has no such limit. Equal while the recursion stays within the limit.",
                self.to.display_name()
            ),
        );
        let w = sig(ts)[0];
        self.step_ts("tsql.cte.recursive", &ts[w..=w]);
        let rest = self.expr(&ts[w + 1..end]);
        Ok(if self.db2() {
            format!("WITH{rest}")
        } else {
            format!("WITH RECURSIVE{rest}")
        })
    }

    fn dml(&mut self, ts: &[T]) -> R<String> {
        let insert = ts.iter().find(|t| t.sig()).is_some_and(|t| t.is("INSERT"));
        let was = std::mem::replace(&mut self.stmt_insert, insert);
        let r = self.dml_once(ts);
        self.stmt_insert = was;
        r
    }

    fn dml_once(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let mut ts = self.int_stores(ts);
        // A closing `OPTION (MAXRECURSION n)`: the recursion limit of the
        // statement's CTEs, which ASM-CTE-MAXRECURSION states. Dropped as
        // in a SELECT; other hints stay as written.
        if let Some(o) = find_word(&ts, 0, "OPTION") {
            if let Some(r) = next_sig(&ts, o).and_then(|p| matching(&ts, p)) {
                let hint: Vec<String> = sig(&ts[o..=r]).iter().map(|&j| ts[o + j].up()).collect();
                let last = sig(&ts).last().copied();
                if last == Some(r)
                    && hint.len() == 5
                    && hint[2] == "MAXRECURSION"
                    && hint[3].bytes().all(|b| b.is_ascii_digit())
                {
                    self.note(
                        Status::Converted,
                        "tsql.query-hints",
                        "OPTION (MAXRECURSION n) was dropped: PostgreSQL has no recursion limit (a recursive CTE carries ASM-CTE-MAXRECURSION).",
                    );
                    self.step_ts("tsql.query-hints", &ts[o..=r]);
                    ts.truncate(o);
                }
            }
        }
        let s = sig(&ts);
        if let Some(o) = find_word(&ts, 0, "OUTPUT") {
            if self.db2() {
                return no("OUTPUT clause: use SELECT … FROM FINAL TABLE (INSERT …) or OLD TABLE (DELETE …)");
            }
            return self.output_into(&ts, o);
        }
        if ts[*s.get(1).ok_or(No("incomplete statement".into()))?].is("TOP") {
            return no(self.pick(
                "TOP in INSERT/UPDATE/DELETE: restrict the rows with a key subquery and LIMIT",
                "TOP in INSERT/UPDATE/DELETE: restrict the rows with a key subquery and FETCH FIRST",
            ));
        }
        if find_word(&ts, 0, "EXEC").is_some() || find_word(&ts, 0, "EXECUTE").is_some() {
            return no("INSERT … EXEC");
        }
        let mut pre = String::new();
        let mut from = s[1];
        match ts[s[0]].up().as_str() {
            "INSERT" if !ts[s[1]].is("INTO") => {
                self.step_ts("tsql.dml.insert-into", &ts[s[0]..=s[0]]);
                pre = "INSERT INTO ".into()
            }
            "UPDATE" => {
                let set = find_word(&ts, 0, "SET");
                if let Some(f) = find_word(&ts, set.unwrap_or(0), "FROM") {
                    if self.db2() {
                        return no("UPDATE … FROM with a join: Db2 for i needs a correlated subquery or MERGE, and with several matching rows T-SQL picks one unpredictably; needs a rewrite");
                    }
                    let Some(set) = set else {
                        return no("UPDATE … FROM without a SET clause the rules can read (the assignments may be a placeholder a generator fills); convert it by hand");
                    };
                    return self.update_join(&ts, set, f);
                }
                from = s[0];
            }
            "DELETE" => {
                let start = if ts[s[1]].is("FROM") { s[1] + 1 } else { s[1] };
                if let Some(f) = find_word(&ts, start, "FROM") {
                    return self.delete_join(&ts, start, f);
                }
                if ts[s[1]].is("FROM") {
                    from = s[0];
                } else {
                    self.step_ts("tsql.dml.delete-from", &ts[s[0]..=s[0]]);
                    pre = "DELETE FROM ".into();
                }
            }
            _ => from = s[0],
        }
        if pre.is_empty() {
            return Ok(self.expr(&ts));
        }
        Ok(format!("{pre}{}", self.expr(&ts[from..]).trim_start()))
    }

    /// `INSERT/UPDATE/DELETE … OUTPUT items INTO t (cols) …` (PostgreSQL):
    /// `WITH sqldiff_output AS (<the statement> RETURNING items) INSERT INTO
    /// t (cols) SELECT cols FROM sqldiff_output`. T-SQL's `inserted` row is
    /// PostgreSQL 18's `new`, `deleted` is `old` (checked on both engines).
    /// The data-modifying CTE runs once and the INSERT gets each row it
    /// returns, as OUTPUT … INTO writes one row per changed row. Items are
    /// columns of `inserted`/`deleted`, variables and constants; the FROM
    /// list of an UPDATE or DELETE join, `*`, expressions and OUTPUT without
    /// INTO (rows returned to the caller, which a PostgreSQL procedure
    /// cannot do) are refused. The engine compares the result.
    fn output_into(&mut self, ts: &[T], o: usize) -> R<String> {
        let why = |w: &str| No(format!("OUTPUT clause: {w}"));
        let s = sig(ts);
        let verb = ts[s[0]].up();
        let ends: &[&str] = if verb == "INSERT" {
            &["VALUES", "SELECT", "DEFAULT", "EXEC", "EXECUTE"]
        } else {
            &["FROM", "WHERE", "OPTION"]
        };
        let e = ends
            .iter()
            .filter_map(|w| find_word(ts, o + 1, w))
            .min()
            .unwrap_or(ts.len());
        if verb == "INSERT" && e == ts.len() {
            return Err(why("the INSERT's rows are not a VALUES list or a query"));
        }
        if verb != "INSERT" && find_word(ts, o + 1, "FROM").is_some() {
            return Err(why(
                "an UPDATE or DELETE with a FROM list (OUTPUT may read its tables); not converted yet",
            ));
        }
        let Some(into) = find_word(ts, o + 1, "INTO").filter(|&i| i < e) else {
            if self.rows_fn && self.mode == Mode::Proc {
                return match self.output_rows(ts, o) {
                    Ok(t) => Ok(t),
                    Err(No(w)) => self.rows_refuse(&format!("OUTPUT clause: {w}")),
                };
            }
            return Err(why(&format!("OUTPUT without INTO returns the rows to the caller, and a PostgreSQL procedure cannot return a result set{}; use a function RETURNS TABLE with RETURN QUERY … RETURNING, or OUTPUT … INTO a table variable", self.rows_why())));
        };
        let target_ts = trimmed(&ts[into + 1..e]);
        let open = target_ts.iter().position(|t| t.k == L_PAREN);
        let Some(open) = open else {
            return Err(why(
                "OUTPUT … INTO without a column list: list the columns of the table it writes",
            ));
        };
        let close = matching(target_ts, open).ok_or(why("unbalanced parentheses"))?;
        if trimmed(&target_ts[close + 1..]).iter().any(|t| t.sig()) {
            return Err(why("unexpected text after the OUTPUT … INTO column list"));
        }
        let name = trimmed(&target_ts[..open]);
        match name {
            [v] if v.k == VARIABLE => {
                if !self
                    .tables
                    .contains_key(&v.s.trim_start_matches('@').to_ascii_lowercase())
                {
                    return Err(why("OUTPUT … INTO a table variable that was not converted"));
                }
            }
            [t] if t.s.starts_with('#') => {}
            _ if name_parts(name).is_some_and(|p| p.len() <= 3) => {}
            _ => return Err(why("the OUTPUT … INTO target is not a table name")),
        }
        let target_name = self.expr(name).trim().to_string();
        let mut cols = Vec::new();
        for c in split_commas(&target_ts[open + 1..close]) {
            let c = trimmed(c);
            if !name_parts(c).is_some_and(|p| p.len() == 1) {
                return Err(why(
                    "the OUTPUT … INTO column list holds something other than column names",
                ));
            }
            cols.push(self.expr(c).trim().to_string());
        }
        let items = split_commas(&ts[o + 1..into]);
        if items.len() != cols.len() {
            return Err(why(
                "OUTPUT … INTO lists a different number of items and columns",
            ));
        }
        let target = match verb.as_str() {
            "UPDATE" => trimmed(&ts[s[0] + 1..find_word(ts, 0, "SET").unwrap_or(o)]).to_vec(),
            _ => {
                let from = s[1..]
                    .iter()
                    .copied()
                    .find(|&j| !ts[j].is("INTO") && !ts[j].is("FROM"))
                    .unwrap_or(o);
                let end = (from..o)
                    .find(|&j| ts[j].k == L_PAREN || ts[j].is("WITH") || ts[j].is("OUTPUT"))
                    .unwrap_or(o);
                trimmed(&ts[from..end]).to_vec()
            }
        };
        if find_word(&ts[..o], 0, "WITH").is_some() || hinted(&ts[..o]) {
            return Err(why("table hints on the target are not converted"));
        }
        if name_parts(&target)
            .and_then(|p| p.last().cloned())
            .is_some_and(|n| n == "new" || n == "old")
        {
            return Err(why(
                "the table is named new or old, which RETURNING reads as the row images",
            ));
        }
        let mut out = Vec::new();
        for (item, col) in items.iter().zip(&cols) {
            let item = trimmed(item);
            let si = sig(item);
            // `x [AS] alias`: the alias names nothing once the row goes INTO a table.
            let n = match si.len() {
                2 if item[si[1]].k == IDENT || item[si[1]].k == QUOTED_IDENT => 1,
                3 if item[si[1]].is("AS") => 1,
                4 if item[si[3]].k != DOT && item[si[1]].k == DOT => 3,
                5 if item[si[3]].is("AS") && item[si[1]].k == DOT => 3,
                k => k,
            };
            let text = match &si[..n] {
                [q, d, c]
                    if item[*d].k == DOT
                        && (item[*q].is("INSERTED") || item[*q].is("DELETED"))
                        && matches!(item[*c].k, IDENT | QUOTED_IDENT) =>
                {
                    let image = match (item[*q].is("INSERTED"), verb.as_str()) {
                        (true, "DELETE") => return Err(why("inserted in a DELETE")),
                        (false, "INSERT") => return Err(why("deleted in an INSERT")),
                        (true, _) => "new",
                        (false, _) => "old",
                    };
                    let c = self.expr(&item[*c..=*c]);
                    format!("{image}.{}", c.trim())
                }
                [v] if (item[*v].k == VARIABLE && !item[*v].s.starts_with("@@"))
                    || matches!(item[*v].k, NUMBER | STRING)
                    || item[*v].is("NULL") =>
                {
                    self.expr(&item[*v..=*v]).trim().to_string()
                }
                _ => return Err(why(
                    "an item other than a column of inserted or deleted, a variable or a constant",
                )),
            };
            out.push(format!("{text} AS {col}"));
        }
        let rest: Vec<T> = ts[..o].iter().chain(&ts[e..]).cloned().collect();
        let body = self.dml(&rest)?;
        self.step_ts_with("tsql.dml.output-into", &ts[o..e], "returning");
        let cols = cols.join(", ");
        Ok(format!(
            "WITH sqldiff_output AS (\n  {}\n  RETURNING {}\n)\nINSERT INTO {target_name} ({cols})\nSELECT {cols} FROM sqldiff_output",
            body.trim(),
            out.join(", ")
        ))
    }

    /// PostgreSQL: the items of an OUTPUT clause without INTO, for the
    /// function RETURNS TABLE a procedure becomes: per item, `new` or `old`,
    /// the index of its column token, of its name token and the column's
    /// type in the source catalog; plus where the clause ends. Only columns
    /// of `inserted` and `deleted` are taken, of a table whose columns the
    /// catalog holds, without table hints.
    fn output_columns(&self, ts: &[T], o: usize) -> R<(Vec<OutputCol>, usize)> {
        let s = sig(ts);
        let verb = ts[s[0]].up();
        let ends: &[&str] = if verb == "INSERT" {
            &["VALUES", "SELECT", "DEFAULT", "EXEC", "EXECUTE"]
        } else {
            &["FROM", "WHERE", "OPTION"]
        };
        let e = ends
            .iter()
            .filter_map(|w| find_word(ts, o + 1, w))
            .min()
            .unwrap_or(ts.len());
        if verb == "INSERT" && e == ts.len() {
            return no("the INSERT's rows are not a VALUES list or a query");
        }
        if verb != "INSERT" && find_word(ts, o + 1, "FROM").is_some() {
            return no("an UPDATE or DELETE with a FROM list (OUTPUT may read its tables); not converted yet");
        }
        let target = match verb.as_str() {
            "UPDATE" => trimmed(&ts[s[0] + 1..find_word(ts, 0, "SET").unwrap_or(o)]).to_vec(),
            _ => {
                let from = s[1..]
                    .iter()
                    .copied()
                    .find(|&j| !ts[j].is("INTO") && !ts[j].is("FROM"))
                    .unwrap_or(o);
                let end = (from..o)
                    .find(|&j| ts[j].k == L_PAREN || ts[j].is("WITH") || ts[j].is("OUTPUT"))
                    .unwrap_or(o);
                trimmed(&ts[from..end]).to_vec()
            }
        };
        if find_word(&ts[..o], 0, "WITH").is_some() || hinted(&ts[..o]) {
            return no("table hints on the target are not converted");
        }
        let parts = name_parts(&target).ok_or(No("the target is not a table name".into()))?;
        if parts.last().is_some_and(|n| n == "new" || n == "old") {
            return no("the table is named new or old, which RETURNING reads as the row images");
        }
        let table = self
            .catalog_table(&parts)
            .filter(|t| t.columns_known)
            .ok_or(No("the source catalog does not hold the columns of the table it changes, so the function cannot declare their types".into()))?;
        let mut items = Vec::new();
        let mut at = o + 1;
        for (n, item) in split_commas(&ts[o + 1..e]).iter().enumerate() {
            let base = at;
            at += item.len() + 1;
            let si: Vec<usize> = sig(item).into_iter().map(|i| i + base).collect();
            let named = |a: usize| matches!(ts[a].k, IDENT | QUOTED_IDENT);
            let (q, d, c, name) = match si.as_slice() {
                [q, d, c] => (*q, *d, *c, *c),
                [q, d, c, x, a] if ts[*x].is("AS") && named(*a) => (*q, *d, *c, *a),
                [q, d, c, a] if named(*a) => (*q, *d, *c, *a),
                _ => {
                    return no(format!(
                        "item {}: only a column of inserted or deleted is returned",
                        n + 1
                    ))
                }
            };
            if ts[d].k != DOT || !(ts[q].is("INSERTED") || ts[q].is("DELETED")) || !named(c) {
                return no(format!(
                    "item {}: only a column of inserted or deleted is returned",
                    n + 1
                ));
            }
            let image = match (ts[q].is("INSERTED"), verb.as_str()) {
                (true, "DELETE") => return no("inserted in a DELETE"),
                (false, "INSERT") => return no("deleted in an INSERT"),
                (true, _) => "new",
                (false, _) => "old",
            };
            let cname = tsql_unquote(&ts[c].s);
            let Some(col) = table.column(
                Dialect::Tsql,
                &sqldiff_equiv::catalog::Ident::plain(cname.clone()),
            ) else {
                return no(format!(
                    "item {}: {cname} is not a column of the table",
                    n + 1
                ));
            };
            items.push(OutputCol {
                image,
                col: c,
                name,
                ty: col.data_type.clone(),
            });
        }
        Ok((items, e))
    }

    /// PostgreSQL: OUTPUT without INTO in a procedure that becomes a function
    /// RETURNS TABLE: `RETURN QUERY <dml> RETURNING CAST(new.c AS type), …`,
    /// each item cast to its column's type, which the function declares
    /// (`output_columns`, `result_select`).
    fn output_rows(&mut self, ts: &[T], o: usize) -> R<String> {
        if !self.stmt_top {
            return no("returns its rows from inside an IF, a loop or TRY … CATCH: a PostgreSQL function RETURNS TABLE returns the rows of a statement that runs exactly once");
        }
        let (oc, e) = self.output_columns(ts, o)?;
        let rule = "tsql.routine.result-set";
        let mut items = Vec::new();
        let mut cols = Vec::new();
        for it in &oc {
            let ty = type_tokens(&it.ty, ts[it.col].pos.0, rule);
            let (pg_ty, _, _) = self.ty_map(&ty)?;
            let c = self.expr(&ts[it.col..=it.col]);
            items.push(format!("CAST({}.{} AS {pg_ty})", it.image, c.trim()));
            let pg_name = self.expr(&ts[it.name..=it.name]).trim().to_string();
            cols.push((pg_name, pg_ty));
        }
        let rest: Vec<T> = ts[..o].iter().chain(&ts[e..]).cloned().collect();
        let body = self.dml(&rest)?;
        self.step_ts_with(rule, &ts[o..e], "returning");
        self.results.push(cols);
        Ok(format!(
            "RETURN QUERY {}\n  RETURNING {}",
            body.trim(),
            items.join(", ")
        ))
    }

    /// `DELETE t FROM <tables> WHERE w` (or `DELETE FROM t FROM …`): T-SQL
    /// deletes each row of `t` for which the FROM list has at least one row
    /// that satisfies the join and WHERE conditions, once however many rows
    /// match. When the FROM tables are joined by inner and cross joins alone
    /// (and commas) and `t` names exactly one of them, the joins flatten to
    /// the other tables and the conjunction of all conditions, which is
    /// exactly PostgreSQL's `DELETE FROM t USING <others> WHERE …` and Db2
    /// for i's `DELETE FROM t WHERE EXISTS (SELECT 1 FROM <others> WHERE …)`.
    /// Outer joins, APPLY, join hints, nested ON and a target that is not
    /// named by one FROM table are refused.
    fn delete_join(&mut self, ts: &[T], start: usize, from: usize) -> R<String> {
        let why = |w: &str| {
            No(format!(
                "DELETE … FROM … JOIN: {w}; {}",
                self.pick(
                    "rewrite with USING or a key subquery",
                    "rewrite with EXISTS or a key subquery",
                )
            ))
        };
        let target = name_parts(trimmed(&ts[start..from]))
            .ok_or_else(|| why("the target is not a plain table name or alias"))?;
        let end = ["WHERE", "OPTION"]
            .iter()
            .filter_map(|w| find_word(ts, from + 1, w))
            .min()
            .unwrap_or(ts.len());
        if find_word(ts, from + 1, "OPTION").is_some() {
            return Err(why("query hints (OPTION) are not converted"));
        }
        let mut leaves: Vec<Leaf> = Vec::new();
        let mut conds: Vec<&[T]> = Vec::new();
        for item in split_commas(&ts[from + 1..end]) {
            join_chain(item, &mut leaves, &mut conds).map_err(|w| why(&w))?;
        }
        let hits: Vec<usize> = (0..leaves.len())
            .filter(|&i| leaves[i].binds(&target))
            .collect();
        let [hit] = hits[..] else {
            return Err(why(if hits.is_empty() {
                "the target is not one of the FROM tables by alias or one-part name"
            } else {
                "the target matches more than one FROM table"
            }));
        };
        if !leaves[hit].table {
            return Err(why("the target is not a table"));
        }
        if end < ts.len() {
            conds.push(&ts[end + 1..]);
        }
        if self.db2() && leaves.len() > 1 {
            // Inside EXISTS an unqualified name resolves to the inner tables
            // first, while T-SQL rejects a name that two FROM tables have. So
            // every unqualified name must be in exactly one table by the
            // catalog; without one, it has to be qualified.
            for c in &conds {
                if c.iter().any(|t| t.is("SELECT")) {
                    return Err(why("a subquery in the conditions"));
                }
                for name in bare_columns(c) {
                    if self.column_owners(&leaves, &name) != Some(1) {
                        return Err(why(&format!(
                            "the unqualified column `{name}` could belong to more than one table (qualify it with its table alias)"
                        )));
                    }
                }
            }
        }
        let tgt = self.expr(trimmed(leaves[hit].toks)).trim().to_string();
        let others: Vec<String> = (0..leaves.len())
            .filter(|&i| i != hit)
            .map(|i| self.leaf_text(&leaves[i]))
            .collect();
        let conds: Vec<String> = conds
            .iter()
            .map(|c| format!("({})", self.expr(trimmed(c)).trim()))
            .collect();
        let filter = if conds.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conds.join(" AND "))
        };
        let how = match (others.is_empty(), self.db2()) {
            (true, _) => "plain",
            (false, false) => "using",
            (false, true) => "exists",
        };
        self.step_ts_with("tsql.dml.delete-join", ts, how);
        Ok(match (others.is_empty(), self.db2()) {
            (true, _) => format!("DELETE FROM {tgt}{filter}"),
            (false, false) => format!("DELETE FROM {tgt} USING {}{filter}", others.join(", ")),
            (false, true) => format!(
                "DELETE FROM {tgt} WHERE EXISTS (SELECT 1 FROM {}{filter})",
                others.join(", ")
            ),
        })
    }

    /// `UPDATE x SET … FROM <tables> [WHERE w]` (rule T4): T-SQL changes
    /// the rows of the FROM table `x` names that the joins and WHERE keep,
    /// with values from the row they meet. PostgreSQL's `UPDATE t [AS] x SET
    /// … FROM <others> WHERE …` must not repeat the target in FROM, so the
    /// target leaves the FROM list and the condition of the inner join that
    /// tied it to its neighbour moves to WHERE: `(t ⋈k s) ⟕ u` is `t ⋈k (s ⟕
    /// u)` as long as no other join condition names `t`, which PostgreSQL
    /// rejects anyway. The target must head a comma item or a join chain, or
    /// follow its head through an inner or cross join; only inner, LEFT and
    /// cross joins are taken. When a target row meets several rows, both
    /// dialects pick one unpredictably, so the source catalog must show that
    /// every table is fixed by a unique key matched in full (`unique_join`).
    fn update_join(&mut self, ts: &[T], set: usize, from: usize) -> R<String> {
        let why = |w: &str| {
            No(format!(
                "UPDATE … FROM with a join: {w}; rewrite with the target alone in UPDATE and the other tables in FROM"
            ))
        };
        let upd = sig(ts)[0];
        let target = name_parts(trimmed(&ts[upd + 1..set]))
            .filter(|p| p.len() <= 2)
            .ok_or_else(|| {
                why("the target is not a table name, a schema-qualified one or an alias")
            })?;
        if find_word(ts, from + 1, "OPTION").is_some() {
            return Err(why("query hints (OPTION) are not converted"));
        }
        let end = find_word(ts, from + 1, "WHERE").unwrap_or(ts.len());
        let mut chains: Vec<Vec<Step>> = Vec::new();
        for item in split_commas(&ts[from + 1..end]) {
            chains.push(join_steps(item).map_err(|w| why(&w))?);
        }
        let mut hits: Vec<(usize, usize)> = Vec::new();
        for (i, c) in chains.iter().enumerate() {
            for (j, st) in c.iter().enumerate() {
                if update_binds(&st.leaf, &target).map_err(|w| why(&w))? {
                    hits.push((i, j));
                }
            }
        }
        if hits.len() > 1 {
            return Err(why("the target matches more than one FROM table"));
        }
        for st in chains.iter().flatten() {
            if let Some(v) = st.leaf.name[..].first().and_then(|n| n.strip_prefix('@')) {
                if !self.tables.contains_key(v) {
                    return Err(why(&format!(
                        "the table variable `@{v}` was not converted to a table"
                    )));
                }
            }
        }
        if chains.iter().flatten().any(|st| {
            !st.leaf.is_openjson()
                && (find_word(st.leaf.toks, 0, "WITH").is_some() || hinted(st.leaf.toks))
        }) {
            return Err(why("table hints are not converted"));
        }
        let mut moved: Vec<&[T]> = Vec::new();
        // The target's name parts, its key (alias or last name part), and
        // its text in the output.
        let (tname, tkey, tgt) = if let [(ci, li)] = hits[..] {
            let c = &mut chains[ci];
            if !c[li].leaf.table {
                return Err(why("the target is not a table"));
            }
            if self.update_cte(&c[li].leaf.name).is_some() {
                return Err(why(
                    "the target is a CTE (T-SQL changes the CTE's base table); rewrite the statement against that table",
                ));
            }
            let inner = |k: Join| matches!(k, Join::Inner | Join::Cross);
            let tleaf = match li {
                0 if c.len() == 1 => chains.remove(ci).remove(0).leaf,
                0 if inner(c[1].kind) => {
                    moved.extend(c[1].on);
                    let t = c.remove(0).leaf;
                    c[0].kind = Join::First;
                    c[0].on = None;
                    t
                }
                1 if inner(c[1].kind) => {
                    moved.extend(c[1].on);
                    c.remove(1).leaf
                }
                _ => {
                    return Err(why(
                        "the target is not joined first, by an inner or cross join",
                    ))
                }
            };
            let tkey = tleaf
                .alias
                .clone()
                .or_else(|| tleaf.name.last().cloned())
                .unwrap_or_default();
            let tgt = self.expr(trimmed(tleaf.toks)).trim().to_string();
            (tleaf.name, tkey, tgt)
        } else {
            // The target is not in FROM: SQL Server joins it to the FROM
            // tables, in scope in SET and WHERE but not in ON, as PostgreSQL
            // does (checked on SQL Server 2022). A FROM item that shows the
            // target's name next to it is refused: PostgreSQL rejects the
            // name twice, and the binding was not checked.
            let key = target.last().cloned().unwrap_or_default();
            if chains.iter().flatten().any(|st| {
                st.leaf.alias.as_ref() == Some(&key)
                    || (st.leaf.alias.is_none() && st.leaf.name.last() == Some(&key))
            }) {
                return Err(why(&format!(
                    "the target is not in FROM, and a FROM item is also named `{key}`"
                )));
            }
            let tgt = self.expr(trimmed(&ts[upd + 1..set])).trim().to_string();
            (target.clone(), key, tgt)
        };
        // The conditions left in FROM must not name the target.
        let target_cols = self.table_columns(&tname);
        for st in chains.iter().flatten() {
            let Some(on) = st.on else { continue };
            if qualifies(on, &tkey) {
                return Err(why(&format!(
                    "a join condition other than the target's own names the target `{tkey}`"
                )));
            }
            for name in bare_columns(on) {
                if target_cols
                    .as_ref()
                    .map_or(true, |cols| cols.contains(&name))
                {
                    return Err(why(&format!(
                        "`{name}` in a join condition may be a column of the target (qualify it with its table alias)"
                    )));
                }
            }
        }
        let wh: Option<&[T]> = (end < ts.len()).then(|| &ts[end + 1..]);
        self.unique_join(&tkey, &chains, &moved, wh, &ts[set + 1..from])
            .map_err(|w| why(&w))?;
        if chains.iter().flatten().any(|st| st.leaf.is_openjson()) {
            self.note(
                Status::Assumptions,
                "ASM-OPENJSON-ONE-ROW",
                "The JSON document the UPDATE reads with OPENJSON is one object, not an array: each target row then meets at most one row of it (with several, SQL Server and PostgreSQL each pick one unpredictably).",
            );
        }

        self.step_ts("tsql.dml.update-from", ts);
        // SET list: PostgreSQL takes no table name before a column.
        let mut set_toks: Vec<T> = Vec::new();
        for (k, item) in split_commas(&ts[set + 1..from]).into_iter().enumerate() {
            if k > 0 {
                let at = item.first().map_or(0, |t| t.pos.0);
                set_toks.push(T::made(COMMA, ",", at, "tsql.dml.update-from"));
            }
            let s = sig(item);
            let lhs_end = s
                .iter()
                .position(|&j| item[j].k == OP)
                .ok_or_else(|| why("a SET item that is not `column = value`"))?;
            let lhs: Vec<usize> = s[..lhs_end].to_vec();
            let skip = match name_parts(trimmed(&item[..s[lhs_end]])) {
                Some(p) if p.len() == 1 => 0,
                Some(p) if p.len() == 2 && p[0] == tkey => 2,
                _ => return Err(why("a SET column that is not a column of the target")),
            };
            for (j, t) in item.iter().enumerate() {
                if skip > 0 && lhs[..skip].contains(&j) {
                    continue;
                }
                set_toks.push(t.clone());
            }
        }
        let sets = self.expr(&set_toks).trim().to_string();
        let mut text = format!("UPDATE {tgt} SET {sets}");
        let others: Vec<String> = chains
            .iter()
            .filter(|c| !c.is_empty())
            .map(|c| {
                let mut o = String::new();
                for st in c {
                    o.push_str(match st.kind {
                        Join::First => "",
                        Join::Inner => " JOIN ",
                        Join::Left => " LEFT JOIN ",
                        Join::Cross => " CROSS JOIN ",
                    });
                    o.push_str(&self.leaf_text(&st.leaf));
                    if let Some(on) = st.on {
                        o.push_str(" ON ");
                        o.push_str(self.expr(trimmed(on)).trim());
                    }
                }
                o
            })
            .collect();
        if !others.is_empty() {
            text.push_str(&format!(" FROM {}", others.join(", ")));
        }
        let mut conds: Vec<String> = moved
            .iter()
            .map(|c| self.expr(trimmed(c)).trim().to_string())
            .collect();
        if let Some(w) = wh {
            conds.push(self.expr(trimmed(w)).trim().to_string());
        }
        match conds.len() {
            0 => {}
            1 => text.push_str(&format!(" WHERE {}", conds[0])),
            _ => {
                let c: Vec<String> = conds.iter().map(|c| format!("({c})")).collect();
                text.push_str(&format!(" WHERE {}", c.join(" AND ")));
            }
        }
        Ok(text)
    }

    /// Whether every table of an UPDATE … FROM meets at most one row per
    /// target row: walking out from the target, a table is settled once
    /// equalities fix every column of one of its unique keys (by the source
    /// catalog) to columns of settled tables, variables or literals. A LEFT
    /// JOIN's table counts only the equalities of its own ON condition; an
    /// inner-joined one those of WHERE and every inner join's ON condition.
    fn unique_join(
        &self,
        target: &str,
        chains: &[Vec<Step>],
        moved: &[&[T]],
        wh: Option<&[T]>,
        sets: &[T],
    ) -> Result<(), String> {
        let mut all: Vec<&[T]> = moved.to_vec();
        all.extend(wh);
        for st in chains.iter().flatten() {
            if matches!(st.kind, Join::Inner) {
                all.extend(st.on);
            }
        }
        let all_eqs: Vec<(Vec<String>, Vec<String>)> =
            all.iter().flat_map(|c| equalities(c)).collect();
        let leaves: Vec<&Step> = chains.iter().flatten().collect();
        let key_of = |l: &Leaf| {
            l.alias
                .clone()
                .or_else(|| l.name.last().cloned())
                .unwrap_or_default()
        };
        let mut bound = vec![target.to_string()];
        loop {
            let mut progress = false;
            for st in &leaves {
                let k = key_of(&st.leaf);
                if bound.contains(&k) {
                    continue;
                }
                let own;
                let eqs = match (st.kind, st.on) {
                    (Join::Left, Some(on)) => {
                        own = equalities(on);
                        &own
                    }
                    _ => &all_eqs,
                };
                let fixed = |side: &[String]| match side {
                    [] => true,
                    [q, _] => bound.contains(q),
                    _ => false,
                };
                let mut cols = Vec::new();
                for (x, y) in eqs {
                    for (col, other) in [(x, y), (y, x)] {
                        if matches!(col.as_slice(), [q, _] if *q == k) && fixed(other) {
                            cols.push(col[1].clone());
                        }
                    }
                }
                // A CTE or a derived table: its GROUP BY columns, matched
                // in full; a table: a key of the catalog.
                let grouped = |key: Option<&Vec<String>>| {
                    key.is_some_and(|k| k.iter().all(|c| cols.contains(c)))
                };
                // OPENJSON: one row for an object (ASM-OPENJSON-ONE-ROW).
                let unique = if st.leaf.is_openjson() {
                    true
                } else if !st.leaf.table {
                    derived_query(st.leaf.toks).is_some_and(|q| grouped(cte_group_key(q).as_ref()))
                } else {
                    match self.update_cte(&st.leaf.name) {
                        Some(key) => grouped(key),
                        None => self.has_unique_key(&st.leaf.name, &cols),
                    }
                };
                if unique {
                    bound.push(k);
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }
        // Several matches give the same values when SET reads only the
        // target and columns pinned by `= <number or variable>` in WHERE or
        // an inner join (`SET t.Selected = s.Selected … WHERE s.Selected =
        // 1`). The engine checks the column types.
        let pinned: Vec<Vec<String>> = all.iter().flat_map(|c| pinned_columns(c)).collect();
        let one_value = split_commas(sets).iter().all(|item| {
            let item = trimmed(item);
            let Some(eq) = (0..item.len()).find(|&i| item[i].k == OP && item[i].s == "=") else {
                return false;
            };
            let rhs = &item[eq + 1..];
            bare_columns(rhs).is_empty()
                && sig(rhs).into_iter().all(|i| {
                    let t = &rhs[i];
                    if t.is("SELECT") {
                        return false;
                    }
                    if !(matches!(t.k, IDENT | QUOTED_IDENT)
                        && next_sig(rhs, i).is_some_and(|j| rhs[j].k == DOT))
                    {
                        return true;
                    }
                    let q = tsql_unquote(&t.s).to_ascii_lowercase();
                    let c = next_sig(rhs, i)
                        .and_then(|j| next_sig(rhs, j))
                        .map(|j| tsql_unquote(&rhs[j].s).to_ascii_lowercase());
                    let three = next_sig(rhs, i)
                        .and_then(|j| next_sig(rhs, j))
                        .and_then(|j| next_sig(rhs, j))
                        .is_some_and(|j| rhs[j].k == DOT);
                    !three
                        && (q.eq_ignore_ascii_case(target)
                            || c.is_some_and(|c| pinned.iter().any(|p| p[0] == q && p[1] == c)))
                })
        });
        if one_value {
            return Ok(());
        }
        match leaves.iter().find(|st| !bound.contains(&key_of(&st.leaf))) {
            None => Ok(()),
            Some(st) => Err(format!(
                "the source catalog does not show that a target row meets at most one row of `{}` (a unique key matched in full by equalities); with several, T-SQL and PostgreSQL each pick one unpredictably",
                key_of(&st.leaf)
            )),
        }
    }

    /// The source catalog's columns of a table (lower case).
    fn table_columns(&self, name: &[String]) -> Option<Vec<String>> {
        let t = self.catalog_table(name)?;
        t.columns_known.then(|| {
            t.columns
                .iter()
                .map(|c| c.name.to_ascii_lowercase())
                .collect()
        })
    }

    /// The CTE of the `WITH … UPDATE … FROM` being converted that a
    /// one-part FROM name reads, with its GROUP BY key if it has one.
    fn update_cte(&self, name: &[String]) -> Option<Option<&Vec<String>>> {
        let [n] = name else { return None };
        self.update_ctes
            .iter()
            .find(|(c, _)| c == n)
            .map(|(_, k)| k.as_ref())
    }

    /// Whether `cols` include every column of a primary key, a UNIQUE
    /// constraint or an unfiltered unique index of the table.
    fn has_unique_key(&self, name: &[String], cols: &[String]) -> bool {
        let Some(t) = self.catalog_table(name) else {
            return false;
        };
        t.keys
            .iter()
            .map(|k| &k.columns)
            .chain(t.indexes.iter().filter(|i| i.unique).map(|i| &i.columns))
            .any(|k| !k.is_empty() && k.iter().all(|c| cols.contains(&c.to_ascii_lowercase())))
    }

    /// Whether the table is in the catalog and none of `cols` is in any of
    /// its keys or indexes.
    fn has_no_indexed_column(&self, name: &[String], cols: &[String]) -> bool {
        let Some(t) = self.catalog_table(name) else {
            return false;
        };
        t.keys
            .iter()
            .map(|k| &k.columns)
            .chain(t.indexes.iter().map(|i| &i.columns))
            .all(|k| {
                !k.iter()
                    .any(|c| cols.iter().any(|x| x.eq_ignore_ascii_case(c)))
            })
    }

    fn catalog_table(&self, name: &[String]) -> Option<&sqldiff_equiv::catalog::Table> {
        use sqldiff_equiv::catalog::Ident;
        let cat = self.type_catalog()?;
        let name = self.image_table(name);
        let parts: Vec<Ident> = match name {
            [.., s, t] if s != "dbo" => vec![Ident::plain(s.clone()), Ident::plain(t.clone())],
            [.., t] => vec![Ident::plain(t.clone())],
            [] => return None,
        };
        cat.table(&parts)
    }

    /// How many of the DELETE's FROM tables have column `name`, by the
    /// source catalog; `None` without a catalog entry for every table.
    fn column_owners(&self, leaves: &[Leaf], name: &str) -> Option<usize> {
        use sqldiff_equiv::catalog::Ident;
        let cat = self.catalog?;
        let mut n = 0;
        for l in leaves {
            if !l.table {
                return None;
            }
            let parts: Vec<Ident> = match l.name.as_slice() {
                [.., s, t] if s != "dbo" => vec![Ident::plain(s.clone()), Ident::plain(t.clone())],
                [.., t] => vec![Ident::plain(t.clone())],
                [] => return None,
            };
            let t = cat.table_wide(&parts)?;
            n += usize::from(t.column(Dialect::Tsql, &Ident::plain(name)).is_some());
        }
        Some(n)
    }

    /// The text of a value stored in an integer target: T-SQL drops a
    /// number's fraction on assignment (eval/casts: also on INSERT, UPDATE,
    /// SET and parameters), PostgreSQL rounds it, so a value known to have
    /// a fraction is wrapped in `trunc()`. A value of unknown type is left
    /// as it is (the engine compares it). Db2 for i is not changed here.
    fn store_int(&mut self, target: Dt, value: &[T], converted: String) -> String {
        if self.db2() || !matches!(target, Dt::Int | Dt::BigInt) {
            return converted;
        }
        if self.expr_dt(value) != Some(Dt::Fraction) {
            return converted;
        }
        self.step_ts("tsql.assign.int-trunc", value);
        format!("trunc({converted})")
    }

    /// The type of column `col` of the catalog table named by `table`.
    fn target_col_dt(&self, table: &[T], col: &str) -> Option<Dt> {
        use sqldiff_equiv::catalog::Ident;
        let parts: Vec<String> = table
            .iter()
            .filter(|t| matches!(t.k, IDENT | QUOTED_IDENT))
            .map(|t| tsql_unquote(&t.s).to_ascii_lowercase())
            .collect();
        if parts.is_empty() || parts.len() > 2 {
            return None;
        }
        let entry = ScopeEntry {
            name: parts,
            alias: None,
            named: true,
        };
        let t = self.entry_table(&entry)?;
        let c = t.column(Dialect::Tsql, &Ident::plain(col))?;
        Some(self.dt_cat(&c.data_type.base, &c.data_type.args))
    }

    /// The type of column `col` of the UPDATE target `table` when the
    /// statement has a FROM: the target is an alias of a FROM item (the
    /// alias wins, as in T-SQL) or the table itself. `None` unless the
    /// statement's scope names exactly one table for it and knows its columns.
    fn scope_col_dt(&self, table: &[T], col: &str) -> Option<Dt> {
        use sqldiff_equiv::catalog::Ident;
        let names: Vec<String> = table
            .iter()
            .filter(|t| matches!(t.k, IDENT | QUOTED_IDENT))
            .map(|t| tsql_unquote(&t.s).to_ascii_lowercase())
            .collect();
        let [n] = names.as_slice() else {
            return self.target_col_dt(table, col);
        };
        let scope = self.scope.as_ref()?;
        let aliased: Vec<&ScopeEntry> = scope
            .entries
            .iter()
            .filter(|e| e.alias.as_deref() == Some(n.as_str()))
            .collect();
        if aliased.is_empty() {
            return self.target_col_dt(table, col);
        }
        let mut found: Option<(&str, Dt)> = None;
        for e in aliased {
            let t = self.entry_table(e)?;
            let c = t.column(Dialect::Tsql, &Ident::plain(col.to_string()))?;
            let dt = self.dt_cat(&c.data_type.base, &c.data_type.args);
            if found.is_some_and(|(name, d)| name != t.name || d != dt) {
                return None;
            }
            found = Some((t.name.as_str(), dt));
        }
        found.map(|(_, d)| d)
    }

    /// Wraps `value` (tokens) as `trunc(value)` tokens.
    fn wrap_trunc(value: &[T]) -> Vec<T> {
        let at = value.iter().find(|t| t.sig()).map_or(0, |t| t.pos.0);
        let rule = "tsql.assign.int-trunc";
        let mut out = vec![
            T::made(IDENT, "trunc", at, rule),
            T::made(L_PAREN, "(", at, rule),
        ];
        out.extend(value.iter().cloned());
        out.push(T::made(R_PAREN, ")", at, rule));
        out
    }

    /// Plain `UPDATE t SET c = v` and `INSERT INTO t (c) VALUES (v)`: a
    /// value with a fraction stored in an integer column is truncated
    /// (`store_int`). Other shapes are returned as they are.
    fn int_stores(&mut self, ts: Vec<T>) -> Vec<T> {
        if self.db2() {
            return ts;
        }
        let s = sig(&ts);
        let ds = crate::tok::depths(&ts);
        let top =
            |ts: &[T], w: &str, from: usize| (from..ts.len()).find(|&j| ds[j] == 0 && ts[j].is(w));
        let Some(&first) = s.first() else { return ts };
        let at = |v: &[T]| {
            v.iter()
                .find(|t| t.sig())
                .map_or(ts[first].pos.0, |t| t.pos.0)
        };
        if ts[first].is("UPDATE") {
            let Some(set) = top(&ts, "SET", 0) else {
                return ts;
            };
            if top(&ts, "OUTPUT", 0).is_some() {
                return ts;
            }
            let table = &ts[first + 1..set];
            // `UPDATE x SET … FROM t x JOIN u …`: the SET list ends at the
            // FROM, and the target `x` may be an alias (`scope_col_dt`).
            let joined = top(&ts, "FROM", set);
            let end = [joined, top(&ts, "WHERE", set)]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(ts.len());
            let mut out = ts[..=set].to_vec();
            let mut changed = false;
            for (k, item) in split_commas(&ts[set + 1..end]).into_iter().enumerate() {
                if k > 0 {
                    out.push(T::made(
                        COMMA,
                        ",",
                        item.first().map_or(0, |t| t.pos.0),
                        "tsql.assign.int-trunc",
                    ));
                }
                let it = sig(item);
                let eq = it.iter().position(|&j| item[j].k == OP && item[j].s == "=");
                match eq {
                    Some(e) if e >= 1 => {
                        let col = &item[it[e - 1]];
                        let dt = (it[..e]
                            .iter()
                            .all(|&j| matches!(item[j].k, IDENT | QUOTED_IDENT | DOT)))
                        .then(|| {
                            let c = tsql_unquote(&col.s);
                            if joined.is_some() {
                                self.scope_col_dt(table, &c)
                            } else {
                                self.target_col_dt(table, &c)
                            }
                        })
                        .flatten();
                        let value = &item[it[e] + 1..];
                        match dt {
                            Some(d)
                                if matches!(d, Dt::Int | Dt::BigInt)
                                    && self.expr_dt(value) == Some(Dt::Fraction) =>
                            {
                                self.step_ts("tsql.assign.int-trunc", value);
                                out.extend(item[..=it[e]].iter().cloned());
                                out.push(T::made(
                                    WHITESPACE,
                                    " ",
                                    at(value),
                                    "tsql.assign.int-trunc",
                                ));
                                out.extend(Self::wrap_trunc(trimmed(value)));
                                // What followed the value (a space before WHERE).
                                let tail = value.iter().rposition(|t| t.sig()).map_or(0, |p| p + 1);
                                out.extend(value[tail..].iter().cloned());
                                changed = true;
                            }
                            _ => out.extend(item.iter().cloned()),
                        }
                    }
                    _ => out.extend(item.iter().cloned()),
                }
            }
            if !changed {
                return ts;
            }
            out.extend(ts[end..].iter().cloned());
            return out;
        }
        if ts[first].is("INSERT") {
            let Some(&n1) = s.get(1) else { return ts };
            let name_at = if ts[n1].is("INTO") {
                s.get(2).copied()
            } else {
                Some(n1)
            };
            let Some(name_at) = name_at else { return ts };
            let Some(open) = (name_at..ts.len()).find(|&j| ts[j].k == L_PAREN) else {
                return ts;
            };
            let Some(close) = matching(&ts, open) else {
                return ts;
            };
            let table = &ts[name_at..open];
            if let Some(sel) = next_sig(&ts, close).filter(|&j| ts[j].is("SELECT")) {
                return self.int_stores_select(ts, name_at, open, close, sel);
            }
            let Some(values) = next_sig(&ts, close).filter(|&j| ts[j].is("VALUES")) else {
                return ts;
            };
            if table
                .iter()
                .any(|t| t.sig() && !matches!(t.k, IDENT | QUOTED_IDENT | DOT))
            {
                return ts;
            }
            // Per column: does it take a truncated value?
            let cols: Vec<Option<Dt>> = split_commas(&ts[open + 1..close])
                .iter()
                .map(|c| {
                    let c = trimmed(c);
                    match c {
                        [t] if matches!(t.k, IDENT | QUOTED_IDENT) => {
                            self.target_col_dt(table, &tsql_unquote(&t.s))
                        }
                        _ => None,
                    }
                })
                .collect();
            if !cols.iter().any(|d| matches!(d, Some(Dt::Int | Dt::BigInt))) {
                return ts;
            }
            let mut out = ts[..=values].to_vec();
            let mut changed = false;
            let mut i = values + 1;
            while i < ts.len() {
                let t = &ts[i];
                if t.k == L_PAREN {
                    let Some(r) = matching(&ts, i) else { return ts };
                    let items = split_commas(&ts[i + 1..r]);
                    if items.len() != cols.len() {
                        return ts;
                    }
                    out.push(t.clone());
                    for (k, item) in items.iter().enumerate() {
                        if k > 0 {
                            out.push(T::made(
                                COMMA,
                                ",",
                                item.first().map_or(0, |t| t.pos.0),
                                "tsql.assign.int-trunc",
                            ));
                        }
                        let v = trimmed(item);
                        if matches!(cols[k], Some(Dt::Int | Dt::BigInt))
                            && self.expr_dt(v) == Some(Dt::Fraction)
                        {
                            self.step_ts("tsql.assign.int-trunc", v);
                            out.push(T::made(WHITESPACE, " ", at(v), "tsql.assign.int-trunc"));
                            out.extend(Self::wrap_trunc(v));
                            changed = true;
                        } else {
                            out.extend(item.iter().cloned());
                        }
                    }
                    out.push(ts[r].clone());
                    i = r + 1;
                } else if t.k == COMMA || !t.sig() {
                    out.push(t.clone());
                    i += 1;
                } else {
                    return ts;
                }
            }
            return if changed { out } else { ts };
        }
        ts
    }

    /// `INSERT INTO t (a, b) SELECT x, y FROM …`: the select-list item for a
    /// column of integer type that has a fraction is truncated, as in
    /// `int_stores`. T-SQL converts each row's value when it stores it, so
    /// the rewrite must not change what the SELECT does with the unconverted
    /// value: any DISTINCT, TOP, set operator, ORDER BY, INTO or OFFSET at the
    /// top level of the SELECT, or an item with a top-level `AS` alias that
    /// ORDER BY or GROUP BY could name, leaves the statement as it is.
    fn int_stores_select(
        &mut self,
        ts: Vec<T>,
        name_at: usize,
        open: usize,
        close: usize,
        sel: usize,
    ) -> Vec<T> {
        let table = &ts[name_at..open];
        if table
            .iter()
            .any(|t| t.sig() && !matches!(t.k, IDENT | QUOTED_IDENT | DOT))
        {
            return ts;
        }
        let ds = crate::tok::depths(&ts);
        let top_words = |from: usize, ws: &[&str]| {
            (from..ts.len()).any(|j| ds[j] == 0 && ws.iter().any(|w| ts[j].is(w)))
        };
        if top_words(
            sel,
            &[
                "DISTINCT",
                "TOP",
                "UNION",
                "EXCEPT",
                "INTERSECT",
                "ORDER",
                "INTO",
                "OFFSET",
                "FOR",
            ],
        ) {
            return ts;
        }
        let cols: Vec<Option<Dt>> = split_commas(&ts[open + 1..close])
            .iter()
            .map(|c| match trimmed(c) {
                [t] if matches!(t.k, IDENT | QUOTED_IDENT) => {
                    self.target_col_dt(table, &tsql_unquote(&t.s))
                }
                _ => None,
            })
            .collect();
        if !cols.iter().any(|d| matches!(d, Some(Dt::Int | Dt::BigInt))) {
            return ts;
        }
        let end = (sel + 1..ts.len())
            .find(|&j| {
                ds[j] == 0
                    && ["FROM", "WHERE", "GROUP", "HAVING", "OPTION"]
                        .iter()
                        .any(|w| ts[j].is(w))
            })
            .unwrap_or(ts.len());
        let items = split_commas(&ts[sel + 1..end]);
        if items.len() != cols.len() {
            return ts;
        }
        let mut out = ts[..=sel].to_vec();
        let mut changed = false;
        for (k, item) in items.iter().enumerate() {
            if k > 0 {
                out.push(T::made(
                    COMMA,
                    ",",
                    item.first().map_or(0, |t| t.pos.0),
                    "tsql.assign.int-trunc",
                ));
            }
            let v = trimmed(item);
            let aliased = crate::tok::find_word(v, 0, "AS");
            let (expr, alias) = match aliased {
                Some(a) => (trimmed(&v[..a]), &v[a..]),
                None => (v, &v[v.len()..]),
            };
            if matches!(cols[k], Some(Dt::Int | Dt::BigInt))
                && !expr.is_empty()
                && self.expr_dt(expr) == Some(Dt::Fraction)
            {
                self.step_ts("tsql.assign.int-trunc", expr);
                // The leading space of the item, then trunc(expr) and the alias.
                let lead = item.len() - item.iter().skip_while(|t| !t.sig()).count();
                out.extend(item[..lead].iter().cloned());
                out.extend(Self::wrap_trunc(expr));
                if !alias.is_empty() {
                    out.push(T::made(
                        WHITESPACE,
                        " ",
                        expr.iter().find(|t| t.sig()).map_or(0, |t| t.pos.0),
                        "tsql.assign.int-trunc",
                    ));
                    out.extend(alias.iter().cloned());
                }
                let tail = item.iter().rposition(|t| t.sig()).map_or(0, |p| p + 1);
                out.extend(item[tail..].iter().cloned());
                changed = true;
            } else {
                out.extend(item.iter().cloned());
            }
        }
        out.extend(ts[end..].iter().cloned());
        if changed {
            out
        } else {
            ts
        }
    }

    fn set(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let a = &ts[*s.get(1).ok_or(No("SET without a target".into()))?];
        if a.k == VARIABLE && !a.s.starts_with("@@") {
            let op = &ts[*s.get(2).ok_or(No("SET without a value".into()))?];
            let target = self.var_ref(a);
            let value = *s.get(3).ok_or(No("SET without a value".into()))?;
            let bit = self
                .vars
                .get(&a.s[1..].to_ascii_lowercase())
                .is_some_and(|v| v.dt == Dt::Bit);
            let dt = self
                .vars
                .get(&a.s[1..].to_ascii_lowercase())
                .map_or(Dt::Other, |v| v.dt);
            let date = (op.s == "=")
                .then(|| self.date_store(dt, &ts[value..]))
                .flatten();
            let rhs = if let Some(d) = date {
                d
            } else if bit && op.s == "=" {
                self.bit_store_text(&ts[value..])
            } else {
                self.expr(&ts[value..]).trim().to_string()
            };
            // `SET @i = @x * 1.5` into an integer: T-SQL truncates.
            let fraction = self.expr_dt(&ts[value..]) == Some(Dt::Fraction);
            let rhs = if op.s == "=" {
                self.store_int(dt, &ts[value..], rhs)
            } else {
                rhs
            };
            self.step_ts_with("tsql.stmt.set-variable", &ts, op.s.clone());
            // `SET @b += 0x…` on a VARBINARY variable appends bytes.
            let bin_concat =
                op.s == "+=" && self.is_varbinary_var(&a.s) && self.binary_chain(&ts[value..]);
            if bin_concat {
                self.binary_concat_note(std::slice::from_ref(op));
            }
            let compound_trunc =
                op.s != "=" && fraction && !self.db2() && matches!(dt, Dt::Int | Dt::BigInt);
            if compound_trunc {
                self.step_ts("tsql.assign.int-trunc", &ts[value..]);
            }
            let assign = |v: String| {
                if self.db2() {
                    format!("SET {target} = {v}")
                } else {
                    format!("{target} := {v}")
                }
            };
            return match op.s.as_str() {
                "=" => Ok(assign(rhs)),
                "+=" | "-=" | "*=" | "/=" => {
                    let o = if bin_concat || (op.s == "+=" && self.is_string_var(&a.s)) {
                        "||".to_string()
                    } else {
                        op.s[..1].to_string()
                    };
                    // `SET @v -= a + b` is `@v - (a + b)`.
                    let rhs = if has_top_level_operator(&ts[value..]) {
                        format!("({rhs})")
                    } else {
                        rhs
                    };
                    let whole = format!("{target} {o} {rhs}");
                    let whole = if compound_trunc {
                        format!("trunc({whole})")
                    } else {
                        whole
                    };
                    Ok(assign(whole))
                }
                _ => no("compound assignment operator"),
            };
        }
        let opt = a.up();
        let val = s.get(2).map(|&j| ts[j].up()).unwrap_or_default();
        self.step_ts_with("tsql.stmt.set-option", &ts, format!("{opt} {val}"));
        if self.db2() {
            return self.set_option_db2(&ts, &opt, &val);
        }
        match (opt.as_str(), val.as_str()) {
            ("NOCOUNT", _) => Ok(format!("-- SET NOCOUNT {val}: no PostgreSQL equivalent needed")),
            ("XACT_ABORT", "ON") => {
                self.note(Status::Assumptions, "ASM-XACT-ABORT", "PostgreSQL always aborts the transaction on an error, which matches XACT_ABORT ON for the statements that follow.");
                Ok("-- SET XACT_ABORT ON: PostgreSQL always behaves this way".into())
            }
            ("XACT_ABORT", "OFF") if !self.cont.is_empty() => {
                Ok("-- SET XACT_ABORT OFF: the statements that can fail below each get their own exception block, as T-SQL goes on after a failing statement".into())
            }
            ("XACT_ABORT", _) => no("XACT_ABORT OFF: PostgreSQL cannot continue a transaction after an error; use BEGIN … EXCEPTION blocks around the statements that may fail"),
            ("ANSI_NULLS" | "QUOTED_IDENTIFIER" | "ANSI_PADDING" | "ANSI_WARNINGS" | "ARITHABORT" | "CONCAT_NULL_YIELDS_NULL", "ON") => {
                Ok(format!("-- SET {opt} ON: PostgreSQL always behaves this way"))
            }
            ("TRANSACTION", _) if self.mode == Mode::Top => {
                if ts.iter().any(|t| t.is("UNCOMMITTED")) {
                    self.note(Status::Assumptions, "ASM-READ-UNCOMMITTED", "PostgreSQL runs READ UNCOMMITTED as READ COMMITTED: dirty reads never happen.");
                }
                Ok(self.expr(&ts))
            }
            _ => no(format!("SET {opt}: no rule for this session option")),
        }
    }

    /// Db2: T-SQL's MERGE is close to Db2 for i's; what Db2 lacks is refused.
    fn merge_db2(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        if ts
            .iter()
            .any(|t| t.is("OUTPUT") || t.s.eq_ignore_ascii_case("$action"))
        {
            return no("MERGE … OUTPUT: use SELECT … FROM FINAL TABLE around separate statements; Db2 for i MERGE has no OUTPUT");
        }
        if s.get(1).is_some_and(|&j| ts[j].is("TOP")) {
            return no("MERGE TOP (n): restrict the source rows instead");
        }
        let mut kept = Vec::new();
        let mut k = 0;
        while k < ts.len() {
            let t = &ts[k];
            if t.is("BY") {
                match next_sig(&ts, k).map(|j| ts[j].up()).as_deref() {
                    Some("SOURCE") => return no("WHEN NOT MATCHED BY SOURCE: Db2 for i MERGE has only WHEN NOT MATCHED (fact V1); delete the unmatched target rows in a separate DELETE … WHERE NOT EXISTS, which is no longer atomic with the MERGE"),
                    Some("TARGET") => {
                        // WHEN NOT MATCHED BY TARGET = WHEN NOT MATCHED; drop "BY TARGET".
                        let j = next_sig(&ts, k).unwrap();
                        self.step_ts("tsql.merge.by-target", &ts[k..=j]);
                        while kept.last().is_some_and(|x: &T| !x.sig()) {
                            kept.pop();
                        }
                        k = j + 1;
                        continue;
                    }
                    _ => {}
                }
            }
            kept.push(t.clone());
            if k == s[0] && !s.get(1).is_some_and(|&j| ts[j].is("INTO")) {
                kept.push(T::made(WHITESPACE, " ", t.pos.1, "tsql.merge.into"));
                kept.push(T::made(IDENT, "INTO", t.pos.1, "tsql.merge.into"));
            }
            k += 1;
        }
        self.step_ts("tsql.merge", &ts);
        if self.mode == Mode::Proc {
            self.note(Status::Converted, "db2.merge", "MERGE is kept: in the procedure (compiled with *CS) it is atomic, as in T-SQL. Db2 for i honours ATOMIC only under commitment control (fact V2).");
        } else {
            self.note(Status::Assumptions, "ASM-FACT-V2", "MERGE is atomic only under commitment control: under *NONE, rows changed before an error stay changed (fact V2). Assumes the script runs with a commit level other than *NONE.");
        }
        Ok(self.expr(&kept))
    }

    /// Db2: T-SQL session options.
    fn set_option_db2(&mut self, ts: &[T], opt: &str, val: &str) -> R<String> {
        match (opt, val) {
            ("NOCOUNT", _) => Ok(format!("-- SET NOCOUNT {val}: no Db2 for i equivalent needed")),
            ("XACT_ABORT", "ON") if self.mode == Mode::Top => self.misplaced("SET XACT_ABORT ON in a plain script: Db2 for i has no session switch for it; put the statements in a procedure or compound statement, where it becomes an EXIT handler"),
            ("XACT_ABORT", "ON") if self.seen_work => no("SET XACT_ABORT ON after other statements: a Db2 handler covers the whole compound statement; move the SET to the top, or wrap the statements after it in their own BEGIN … END"),
            ("XACT_ABORT", "ON") => {
                self.xact_abort = true;
                self.note(Status::Converted, "db2.xact-abort", "SET XACT_ABORT ON becomes an EXIT handler at the top (ROLLBACK; RESIGNAL;): any error rolls back the unit of work and ends the routine with that error, as XACT_ABORT ON does.");
                if self.mode == Mode::Do {
                    self.script_commit_note();
                }
                Ok("-- SET XACT_ABORT ON: see the EXIT handler at the top".into())
            }
            ("XACT_ABORT", _) => no("XACT_ABORT OFF: a Db2 for i routine stops at an unhandled error; continuing after it needs a CONTINUE handler around the statements that may fail"),
            ("ANSI_NULLS" | "QUOTED_IDENTIFIER" | "ANSI_PADDING" | "ANSI_WARNINGS" | "ARITHABORT" | "CONCAT_NULL_YIELDS_NULL", "ON") => {
                Ok(format!("-- SET {opt} ON: Db2 for i always behaves this way"))
            }
            ("TRANSACTION", _) if self.mode == Mode::Top => {
                if ts.iter().any(|t| t.is("SNAPSHOT")) {
                    return no("SNAPSHOT isolation: Db2 for i has no row versioning; readers wait for writers (or use *CHG to read uncommitted rows)");
                }
                self.note(Status::Assumptions, "ASM-DB2-ISOLATION", "Db2 for i maps the ISO level names to its commit levels: READ UNCOMMITTED = *CHG, READ COMMITTED = *CS, REPEATABLE READ = *ALL, SERIALIZABLE = *RR. Readers and writers block each other at slightly different points than in T-SQL.");
                Ok(self.expr(ts))
            }
            _ => no(format!("SET {opt}: no rule for this session option")),
        }
    }

    /// Db2: transaction statements in a script depend on the job's commit level.
    fn script_commit_note(&mut self) {
        self.note(Status::Assumptions, "ASM-DB2-SCRIPT-COMMIT", "The script runs under commitment control (for example RUNSQLSTM COMMIT(*CS), or a connection with autocommit off). Under *NONE COMMIT and ROLLBACK do nothing and every statement is final at once (facts V4, V5; V4 not checked on a real system).");
    }

    fn declare(&mut self, ts: &[T], n: &SyntaxNode) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        if !self.db2() && s.len() > 2 && s[2..].iter().any(|&j| ts[j].is("CURSOR")) {
            return self.declare_cursor(&ts, n);
        }
        if s.len() > 2 && (ts[s[2]].is("CURSOR") || ts[s[1]].is("CURSOR")) {
            return no(self.pick(
                "cursors: declare a PL/pgSQL cursor (or use a FOR loop over the query)",
                "cursors: declare an SQL PL cursor (or use a FOR loop over the query)",
            ));
        }
        if s.len() > 2
            && (ts[s[2]].is("TABLE")
                || ts[s[2]].is("AS") && s.get(3).is_some_and(|&j| ts[j].is("TABLE")))
        {
            return self.table_variable(&ts, n);
        }
        let mut lines = Vec::new();
        let mut pending = Vec::new(); // (variable, initialiser tokens, BIT, T-SQL type)
        for item in split_commas(&ts[*s.get(1).ok_or(No("DECLARE without a name".into()))?..]) {
            let it = trimmed(item);
            let Some(v) = it.first().filter(|t| t.k == VARIABLE) else {
                return no("DECLARE form not understood");
            };
            // `@v AS int`: the AS is the first significant token after the name.
            let mut j = 1;
            while it.get(j).is_some_and(|t| !t.sig()) {
                j += 1;
            }
            if it.get(j).is_some_and(|t| t.is("AS")) {
                j += 1;
            } else {
                j = 1;
            }
            let it2: Vec<T> = it[j..].iter().filter(|t| t.sig()).cloned().collect();
            if it2.first().is_some_and(|t| t.is("TABLE")) {
                return no("table variables: declare one table variable per DECLARE");
            }
            let eq = it.iter().position(|t| t.k == OP && t.s == "=");
            let (ty, string, numeric) = self.ty(&it[j..eq.unwrap_or(it.len())])?;
            let name = format!("v_{}", snake(&v.s[1..]));
            self.vars.insert(
                v.s[1..].to_ascii_lowercase(),
                Var {
                    name: name.clone(),
                    string,
                    numeric,
                    dt: self.dt_tok(&it[j..eq.unwrap_or(it.len())]),
                },
            );
            let line = if self.db2() {
                format!("DECLARE {name} {ty};")
            } else {
                format!("{name} {ty};")
            };
            self.step_ts_with("tsql.decl.variable", it, line.clone());
            lines.push(line);
            if let Some(eq) = eq {
                let dt = self.dt_tok(&it[j..eq]);
                pending.push((name, it[eq + 1..].to_vec(), dt == Dt::Bit, dt));
            }
        }
        // Type notes belong to the hoisted declaration; initialiser notes to
        // the assignment left in place. Each note is counted once.
        let notes = self.take_notes();
        let trace = self.take_trace();
        self.decls.push(Decl {
            src: Self::range(n),
            lines,
            notes,
            trace,
        });
        let db2 = self.db2();
        let inits: Vec<String> = pending
            .iter()
            .map(|(name, init, bit, dt)| {
                let v = if let Some(d) = self.date_store(*dt, init) {
                    d
                } else if *bit {
                    self.bit_store_text(init)
                } else {
                    let e = self.expr(init).trim().to_string();
                    self.store_int(*dt, init, e)
                };
                self.step_ts_with("tsql.decl.init", init, name.clone());
                if db2 {
                    format!("SET {name} = {v};")
                } else {
                    format!("{name} := {v};")
                }
            })
            .collect();
        if inits.is_empty() {
            self.step_ts("tsql.decl.hoist", &ts);
            Ok(format!(
                "-- DECLARE {}: moved to the {}",
                split_commas(&ts[s[1]..])
                    .iter()
                    .filter_map(|it| trimmed(it).first().map(|t| t.s.clone()))
                    .collect::<Vec<_>>()
                    .join(", "),
                self.pick("DECLARE section", "top of the block")
            ))
        } else {
            Ok(inits.join("\n"))
        }
    }

    /// `DECLARE @t TABLE (…)` becomes a temporary table named after the
    /// routine and the variable (`classify::table_variable_table`), created
    /// empty where the DECLARE stands. Db2 for i: a NOT LOGGED global
    /// temporary table that keeps its rows on rollback, as a table variable
    /// does (V16). PostgreSQL: a TEMP table, dropped first so each run starts
    /// empty; a rollback empties it, so in a routine that rolls back the
    /// DECLARE needs a reviewer's decision.
    fn table_variable(&mut self, ts: &[T], n: &SyntaxNode) -> R<String> {
        let s = sig(ts);
        let v = &ts[s[1]];
        if v.k != VARIABLE || split_commas(&ts[s[1]..]).len() != 1 {
            return no("DECLARE form not understood");
        }
        // T-SQL creates a table variable once for the batch or routine: in a
        // loop it keeps its rows from one pass to the next, and in a branch
        // not taken it still exists. The output creates it when the
        // statement runs, so only a DECLARE run exactly once converts.
        let nested = n
            .ancestors()
            .skip(1)
            .take_while(|a| !matches!(a.kind(), ROUTINE_BODY | BATCH | SOURCE_FILE))
            .any(|a| {
                matches!(
                    a.kind(),
                    IF_STMT | LOOP_STMT | TRY_CATCH | TRY_BLOCK | CATCH_BLOCK | CASE_STMT | BRANCH
                )
            });
        if nested {
            return no("table variable declared inside IF, WHILE or TRY/CATCH: T-SQL creates it once for the whole routine (in a loop it keeps its rows from one pass to the next), the temporary table each time the DECLARE runs; move the DECLARE to the top of the routine");
        }
        if !self.db2() && self.mode == Mode::Func {
            return no("table variable in a function: a PostgreSQL function that creates a temporary table must be VOLATILE and cannot run on a standby; use a CTE or an array, or a procedure");
        }
        let open = (s[2]..ts.len())
            .find(|&j| ts[j].k == L_PAREN)
            .ok_or(No("table variable without columns".into()))?;
        let close = matching(ts, open).ok_or(No("unbalanced parentheses".into()))?;
        if trimmed(&ts[close + 1..]).iter().any(|t| t.sig()) {
            return no("table variable options after the column list");
        }
        let name = sqldiff_equiv::classify::table_variable_table(self.routine.as_deref(), &v.s);
        let table = format!("{}.{name}", self.pick("pg_temp", "SESSION"));
        if self.tables.values().any(|t| t.eq_ignore_ascii_case(&table)) {
            return no(format!(
                "two table variables of this routine would both become {table}; rename one"
            ));
        }
        // Every routine of the tree creates its tables in the one temporary
        // schema, dropping a table of the same name first: a name shared
        // with another routine would let one replace the other's table when
        // both are active in a session.
        if let Some(c) = self.claims.clash(&name, self.routine.as_deref()) {
            return no(format!(
                "the table variable would become {table}, the same temporary table as {c}: a routine that calls the other would replace its table; rename one of the variables or routines"
            ));
        }
        let mut cols = Vec::new();
        let pk = primary_key_columns(&ts[open + 1..close]);
        for item in split_commas(&ts[open + 1..close]) {
            cols.push(self.table_item(item, &pk)?);
        }
        self.tables
            .insert(v.s[1..].to_ascii_lowercase(), table.clone());
        self.own_table(&v.s, &ts[open + 1..close]);
        self.step_ts_with("tsql.decl.table-variable", ts, table.clone());
        if self.db2() {
            self.note(Status::Assumptions, "ASM-TABLE-VARIABLE", "The table variable becomes a NOT LOGGED global temporary table with ON ROLLBACK PRESERVE ROWS, so a rollback keeps its rows as T-SQL does (fact V16; under *NONE the ON ROLLBACK clause does not apply). It lives until the job ends rather than the batch; WITH REPLACE empties it when the code runs again. Its name carries the routine's schema and name, so no other routine of this tree creates a table of that name; assumes the routine is not re-entered (called from itself, directly or through other routines) while the table is in use, and that no routine outside the tree that can be active in the same job declares a table variable whose converted name is the same.");
            return Ok(format!(
                "DECLARE GLOBAL TEMPORARY TABLE {table} ({}\n) ON COMMIT PRESERVE ROWS NOT LOGGED ON ROLLBACK PRESERVE ROWS WITH REPLACE",
                cols.join(",")
            ));
        }
        if self.rolls_back {
            self.note(Status::Decision, "pg.table-variable-rollback", "This routine rolls back. PostgreSQL's ROLLBACK empties the temporary table of rows written since the transaction began (and drops it when it was created in that transaction), while a table variable keeps its rows. Check that the table is not read after a rollback (or recreate and refill it there).");
        }
        self.note(Status::Assumptions, "ASM-TABLE-VARIABLE", "The table variable becomes a TEMP table in pg_temp, dropped and created again where the DECLARE stands, so each run starts empty (the DROP sends a notice when there is no table yet). It lives until the session ends rather than the batch, keeps its rows on COMMIT, and its name carries the routine's schema and name, so no other routine of this tree creates a table of that name. A ROLLBACK empties it where a table variable keeps its rows: the routine itself does not roll back, so assumes no routine it calls rolls the transaction back, the routine is not re-entered (called from itself, directly or through other routines) while the table is in use, and no routine outside the tree that can be active in the same session declares a table variable whose converted name is the same.");
        Ok(format!(
            "DROP TABLE IF EXISTS {table};\nCREATE TEMP TABLE {table} ({}\n)",
            cols.join(",")
        ))
    }

    fn ret(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let val = s.get(1).map(|&j| {
            if self.mode == Mode::Func && self.ret_bit {
                self.bit_store_text(&ts[j..])
            } else {
                let v = self.expr(&ts[j..]).trim().to_string();
                if self.mode == Mode::Func && self.trigger.is_none() {
                    self.store_int(self.ret_dt, &ts[j..], v)
                } else {
                    v
                }
            }
        });
        match (self.mode, val) {
            (Mode::Func, None) if self.trigger.is_some() => {
                self.step_ts_with("tsql.stmt.return", &ts, "trigger");
                Ok("RETURN NULL".into())
            }
            (Mode::Func, Some(_)) if self.trigger.is_some() => {
                self.misplaced("RETURN with a value in a trigger")
            }
            (Mode::Func, Some(v)) => Ok(format!("RETURN {v}")),
            (Mode::Proc, Some(v)) if self.db2() => {
                self.return_code = true;
                Ok(format!("RETURN {v}"))
            }
            (Mode::Do, _) if self.db2() => self.misplaced("RETURN in a script: a Db2 for i compound statement cannot return; put a label on the block and LEAVE it"),
            // The status every procedure returns when it says nothing else.
            (Mode::Proc, Some(v)) if self.rows_fn && v == "0" => {
                self.step_ts_with("tsql.stmt.return", &ts, "status-zero");
                Ok("RETURN".into())
            }
            (Mode::Proc, Some(_)) if self.rows_fn => self.rows_refuse(
                "returns a result set and a status other than 0: a PostgreSQL function RETURNS TABLE hands back only its rows",
            ),
            (Mode::Proc, Some(v)) => {
                self.return_code = true;
                self.step_ts_with("tsql.stmt.return", &ts, "return-code");
                // A procedure cannot return NULL: T-SQL returns 0 instead.
                Ok(format!("return_code := COALESCE({v}, 0);\nRETURN;"))
            }
            (Mode::Func, None) => self.misplaced("RETURN without a value in a function"),
            (_, None) => Ok("RETURN".into()),
            (_, Some(_)) => self.misplaced("RETURN with a value outside a procedure"),
        }
    }

    fn throw(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        if s.len() == 1 {
            if self.in_catch {
                self.step_ts_with("tsql.stmt.throw", &ts, "rethrow");
                return Ok(self.pick("RAISE", "RESIGNAL").into());
            }
            return self.misplaced("THROW without arguments outside CATCH");
        }
        let args = split_commas(&ts[s[1]..]);
        if args.len() != 3 {
            return no("THROW form not understood");
        }
        let msg = self.expr(args[1]).trim().to_string();
        self.step_ts_with("tsql.stmt.throw", &ts, "raise");
        if self.db2() {
            self.note(
                Status::Assumptions,
                "ASM-THROW-ERRCODE",
                "The T-SQL error number is not carried over: callers see SQLSTATE 75000 with the same message text.",
            );
            return Ok(format!("SIGNAL SQLSTATE '75000' SET MESSAGE_TEXT = {msg}"));
        }
        self.note(
            Status::Assumptions,
            "ASM-THROW-ERRCODE",
            "The T-SQL error number is not carried over: callers see SQLSTATE P0001 with the same message.",
        );
        Ok(format!(
            "RAISE EXCEPTION USING MESSAGE = {msg}, ERRCODE = 'P0001'"
        ))
    }

    /// PostgreSQL: `RAISERROR (format, severity, state [, args]) [WITH
    /// NOWAIT]` with a literal severity. 0 to 10 is an informational message
    /// (`RAISE NOTICE`), 11 to 18 an error (`RAISE EXCEPTION`); whether the
    /// code after it still runs is the engine's to compare (T-SQL carries on
    /// after RAISERROR outside TRY, even under XACT_ABORT ON). The format
    /// may use `%s`, `%d`, `%i` and `%%` only. Checked on SQL Server 2022:
    /// a NULL argument shows as `(null)`, so each value becomes
    /// `COALESCE(value, '(null)')` (PostgreSQL would show `<NULL>`).
    /// `ind`: the statement's column, which the caller strips from every
    /// line but the first.
    fn raiserror(&mut self, ts: &[T], ind: usize) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let form = || No("RAISERROR form not understood".into());
        let open = *s.get(1).filter(|&&j| ts[j].k == L_PAREN).ok_or_else(form)?;
        let close = matching(&ts, open).ok_or_else(form)?;
        let tail: Vec<String> = ts[close + 1..]
            .iter()
            .filter(|t| t.sig())
            .map(T::up)
            .collect();
        if !tail.is_empty() && tail.join(" ") != "WITH NOWAIT" {
            return no("RAISERROR WITH LOG or SETERROR: also writes the error log or sets @@ERROR; rewrite by hand");
        }
        let args = split_commas(&ts[open + 1..close]);
        if args.len() < 3 {
            return Err(form());
        }
        let var = |cx: &Self, t: &T| -> Option<(String, Dt)> {
            let v = cx.vars.get(&t.s.get(1..)?.to_ascii_lowercase())?;
            (t.k == VARIABLE && !t.s.starts_with("@@")).then(|| (v.name.clone(), v.dt))
        };
        // A severity variable (an int) decides at run time: above 10 an
        // error, otherwise a message (negative ones too).
        let mut severity = None;
        let error = match trimmed(args[1]) {
            [t] if t.k == NUMBER => match t.s.parse::<u32>() {
                Ok(0..=10) => false,
                Ok(11..=18) => true,
                _ => return no("RAISERROR severity 19 or more: needs WITH LOG and ends the connection from 20; rewrite by hand"),
            },
            [t] if t.k == VARIABLE => match var(self, t) {
                Some((name, Dt::Int)) => {
                    severity = Some(name);
                    true
                }
                _ => return no("RAISERROR with a severity variable that is not a declared int, smallint or tinyint: not converted"),
            },
            _ => return no("RAISERROR with a severity that is not a literal or a variable: whether it is an error or a message depends on its value"),
        };
        if error && self.trigger.is_some() {
            return self.misplaced("RAISERROR of severity 11 or more in a trigger: T-SQL carries on with the trigger, PostgreSQL fails the statement that fired it");
        }
        // The PostgreSQL format, its values, and whether any value is shown.
        let mut fmt = String::new();
        let mut values = Vec::new();
        let rest = &args[3..];
        match trimmed(args[0]) {
            [t] if t.k == VARIABLE => {
                let Some((name, Dt::Text)) = var(self, t) else {
                    return no("RAISERROR with a message number or a variable that is not a declared string: rewrite by hand");
                };
                if !rest.is_empty() {
                    return no("RAISERROR with a format variable and arguments: the substitutions depend on the variable's value");
                }
                self.note(Status::Assumptions, "ASM-RAISERROR-FORMAT", "The message variable holds no % sign: T-SQL reads it as a format (a % starts a substitution), PostgreSQL shows it as it is. A NULL message shows as an empty one on both sides.");
                fmt.push('%');
                values.push(format!("COALESCE({name}, '')"));
            }
            [t] if t.k == STRING => {
                if !t.s.starts_with(['N', 'n']) && !t.s.is_ascii() {
                    return no("RAISERROR with a non-Unicode format holding characters outside ASCII: the code page decides them; write it as N'…'");
                }
                let mut rest = rest.iter();
                let mut cs = string_value(&t.s).chars().collect::<Vec<_>>().into_iter();
                while let Some(ch) = cs.next() {
                    if ch != '%' {
                        fmt.push(ch);
                        continue;
                    }
                    let spec = cs.next();
                    if spec == Some('%') {
                        fmt.push_str("%%");
                        continue;
                    }
                    if !matches!(spec, Some('s' | 'd' | 'i')) {
                        return no("RAISERROR format with a specification other than %s, %d, %i or %% (width, precision, flags, %u, %o, %x): not converted");
                    }
                    let Some(arg) = rest.next() else {
                        return no("RAISERROR format with more specifications than arguments: T-SQL shows (null) for the missing ones; pass them");
                    };
                    let string = spec == Some('s');
                    match trimmed(arg) {
                        // A constant goes into the format as its text.
                        [a] if string && a.k == STRING && (a.s.starts_with(['N', 'n']) || a.s.is_ascii()) => {
                            fmt.push_str(&string_value(&a.s).replace('%', "%%"));
                        }
                        [a] if !string && a.k == NUMBER && a.s.parse::<i32>().is_ok_and(|n| n.to_string() == a.s) => {
                            fmt.push_str(&a.s);
                        }
                        [a] => match (var(self, a), string) {
                            (Some((name, Dt::Text)), true) => {
                                fmt.push('%');
                                values.push(format!("COALESCE({name}, '(null)')"));
                            }
                            (Some((name, Dt::Int)), false) => {
                                fmt.push('%');
                                values.push(format!("COALESCE(CAST({name} AS text), '(null)')"));
                            }
                            _ => return no("RAISERROR argument that is not a declared variable or constant of the type its specification takes (%s a string, %d/%i an int): T-SQL raises error 2786"),
                        },
                        _ => return Err(form()),
                    }
                }
                if rest.next().is_some() {
                    return no("RAISERROR with more arguments than its format uses: not converted");
                }
            }
            _ => return no("RAISERROR with a message number: the text comes from sys.messages; rewrite by hand"),
        }
        let chars = fmt.chars().count();
        if !values.is_empty() || chars == 0 {
            self.note(Status::Assumptions, "ASM-RAISERROR-TEXT", "The message is 1 to 2,047 characters long: T-SQL cuts a longer one to 2,044 characters and '...', and sends an empty one as a single space; PostgreSQL keeps the text as it is.");
        } else if chars > 2047 {
            return no("RAISERROR message longer than 2,047 characters: T-SQL cuts it; shorten it");
        }
        let fmt = fmt.replace('\'', "''");
        let values: String = values.iter().map(|v| format!(", {v}")).collect();
        if let Some(sev) = severity {
            self.step_ts_with("tsql.stmt.raiserror", &ts, "raise-by-severity");
            self.note(Status::Assumptions, "ASM-RAISERROR-SEVERITY", "The severity variable is not NULL and at most 18: T-SQL raises error 2754 instead for a severity of 19 or more without WITH LOG, and for a NULL severity uses whatever value the variable held before it became NULL (SQL Server 2022).");
            self.note(Status::Assumptions, "ASM-THROW-ERRCODE", "The T-SQL error number (50000), severity and state are not carried over: callers see SQLSTATE P0001 with the same message.");
            self.note(Status::Assumptions, "ASM-RAISERROR-INFO", "Callers read the message by its text: a T-SQL informational RAISERROR also carries message number 50000, its severity and state, which a PostgreSQL notice does not.");
            let pad = " ".repeat(ind);
            return Ok(format!(
                "IF {sev} > 10 THEN\n{pad}  RAISE EXCEPTION '{fmt}'{values} USING ERRCODE = 'P0001';\n{pad}ELSE\n{pad}  RAISE NOTICE '{fmt}'{values};\n{pad}END IF;"
            ));
        }
        if error {
            self.step_ts_with("tsql.stmt.raiserror", &ts, "raise-exception");
            self.note(Status::Assumptions, "ASM-THROW-ERRCODE", "The T-SQL error number (50000), severity and state are not carried over: callers see SQLSTATE P0001 with the same message.");
            return Ok(format!(
                "RAISE EXCEPTION '{fmt}'{values} USING ERRCODE = 'P0001'"
            ));
        }
        self.step_ts_with("tsql.stmt.raiserror", &ts, "raise-notice");
        self.note(Status::Assumptions, "ASM-RAISERROR-INFO", "Callers read the message by its text: a T-SQL informational RAISERROR also carries message number 50000, its severity and state, which a PostgreSQL notice does not.");
        Ok(format!("RAISE NOTICE '{fmt}'{values}"))
    }

    /// A statement T-SQL commits on its own (autocommit under
    /// `SET XACT_ABORT ON`): a COMMIT after it, so that a failure later in
    /// the procedure leaves it durable on both sides.
    fn autocommit_after(&mut self, n: &SyntaxNode, text: String) -> String {
        let at = tokens(n).iter().find(|t| t.sig()).map(|t| t.pos.0);
        if self.db2()
            || !matches!(self.mode, Mode::Proc | Mode::Do)
            || !at.is_some_and(|a| self.autocommit.contains(&a))
        {
            return text;
        }
        self.step_node("tsql.txn.autocommit", n);
        self.note(Status::Assumptions, "ASM-NO-CALLER-TXN", "T-SQL commits this statement on its own (no transaction is open), so a COMMIT follows it: a later failure leaves it durable on both sides. That holds when the procedure is CALLed outside a transaction block (autocommit); inside a caller's transaction T-SQL leaves it to the caller, where PostgreSQL refuses the COMMIT.");
        self.txn_control = true;
        format!("{text}\nCOMMIT;")
    }

    /// A statement of a body that goes on after it fails (T-SQL without
    /// `SET XACT_ABORT ON`, [`continuation_points`]): its own exception block
    /// that reports the error as a warning and goes on, and a COMMIT after
    /// it where T-SQL commits the statement on its own. T-SQL goes on after
    /// every statement error except the ones that end the batch (conversion,
    /// deadlock and lock, missing objects, THROW/RAISERROR, cancel), so the
    /// block re-raises those ([`CONTINUE_RERAISE`], which mirror the
    /// profile's batch-abort rows) and reports every other error
    /// (`WHEN OTHERS`; `eval/xact-abort/`, SQL Server 2022).
    fn continue_after(&mut self, n: &SyntaxNode, text: String) -> String {
        let at = tokens(n).iter().find(|t| t.sig()).map(|t| t.pos.0);
        if self.db2() || !matches!(self.mode, Mode::Proc | Mode::Do) {
            return text;
        }
        let Some(&(_, commit)) = at.and_then(|a| self.cont.iter().find(|(p, _)| *p == a)) else {
            return text;
        };
        self.cont_used = true;
        self.step_node(CONTINUE_RULE, n);
        self.note(Status::Assumptions, "ASM-ERROR-CONTINUES-WARNING", "T-SQL reports a failing statement's error to the caller and goes on with the next statement; here the statement's exception block reports it as a warning and the procedure goes on. Callers that read the error (a failed call, an error message) see a warning instead.");
        let mut o = String::from("-- T-SQL (XACT_ABORT OFF): if this statement fails, the error is reported and the next statement runs, except for the errors that end the T-SQL batch (conversion, lock, missing object), which stop the procedure here too\nBEGIN\n");
        for l in text.lines() {
            o.push_str("  ");
            o.push_str(l);
            o.push('\n');
        }
        o.push_str(&format!(
            "EXCEPTION WHEN {CONTINUE_RERAISE} THEN\n  RAISE;\nWHEN OTHERS THEN\n  RAISE WARNING '%', SQLERRM;\nEND;"
        ));
        if commit {
            self.note(Status::Assumptions, "ASM-NO-CALLER-TXN", "T-SQL commits this statement on its own (no transaction is open), so a COMMIT follows it: a later failure leaves it durable on both sides. That holds when the procedure is CALLed outside a transaction block (autocommit); inside a caller's transaction T-SQL leaves it to the caller, where PostgreSQL refuses the COMMIT.");
            self.txn_control = true;
            o.push_str("\nCOMMIT;");
        }
        o
    }

    /// `ALTER DATABASE name ADD FILEGROUP fg [CONTAINS MEMORY_OPTIMIZED_DATA |
    /// FILESTREAM]` only says where data is stored, which results do not
    /// see: the target places data with tablespaces (or not at all), so
    /// nothing is created. Other database settings are server configuration.
    fn alter_database(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let w: Vec<String> = s.iter().map(|&j| ts[j].up()).collect();
        let storage = w.len() >= 6
            && w[3] == "ADD"
            && w[4] == "FILEGROUP"
            && (w.len() == 6
                || (w.len() == 8
                    && w[6] == "CONTAINS"
                    && matches!(w[7].as_str(), "MEMORY_OPTIMIZED_DATA" | "FILESTREAM")));
        if !storage {
            return impossible(sqldiff_units::impossible::DATABASE_LEVEL, self.pick(
                "ALTER DATABASE: database options and files are server configuration with no one-to-one PostgreSQL statement (ALTER DATABASE … SET, postgresql.conf); not converted",
                "ALTER DATABASE: database options and files are server configuration with no Db2 for i statement; not converted",
            ));
        }
        self.step_ts("tsql.database.filegroup", &ts);
        Ok(format!(
            "-- ALTER DATABASE … ADD FILEGROUP {}: storage only; {} places data without it",
            tsql_unquote(&ts[s[5]].s),
            self.to.display_name()
        ))
    }

    /// PostgreSQL: `GRANT p [, p] ON [OBJECT::]name TO g [, g] [WITH GRANT
    /// OPTION]` for the object privileges both grant alike on a table or view
    /// (SELECT, INSERT, UPDATE, DELETE, REFERENCES). The others differ in
    /// scope: a schema permission (`ON SCHEMA::s`) also covers objects
    /// created later in T-SQL, which PostgreSQL's `ALL TABLES IN SCHEMA`
    /// does not; a database permission (CONNECT) and EXECUTE need names and
    /// signatures T-SQL does not give.
    fn grant(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let w = |i: usize| s.get(i).map(|&j| ts[j].up()).unwrap_or_default();
        if let Some(k) = (1..s.len()).find(|&k| w(k) == "::" && w(k - 1) != "OBJECT") {
            let class = w(k - 1);
            return no(format!("GRANT … ON {class}::: SQL Server's permission on a whole {} also covers objects created later; PostgreSQL's GRANT … ON ALL TABLES IN SCHEMA covers only those that exist (and ALTER DEFAULT PRIVILEGES only those one role creates); not converted", class.to_lowercase()));
        }
        let mut i = 1;
        let mut privileges = Vec::new();
        loop {
            let p = w(i);
            match p.as_str() {
                "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "REFERENCES" => privileges.push(p),
                "EXECUTE" | "EXEC" => return no("GRANT EXECUTE: PostgreSQL grants it ON FUNCTION or ON PROCEDURE with the argument types; not converted"),
                "ALL" => return no("GRANT ALL: SQL Server's ALL is another set of permissions than PostgreSQL's ALL PRIVILEGES; grant the permissions by name"),
                _ if !ts.iter().any(|t| t.is("ON")) => return no(format!("GRANT {p}: a database permission; PostgreSQL grants database privileges ON DATABASE by name (CONNECT) or as role attributes; not converted")),
                _ => return no(format!("GRANT {p}: no one-to-one PostgreSQL privilege; not converted")),
            }
            i += 1;
            match w(i).as_str() {
                "," => i += 1,
                "(" => return no("GRANT on columns: not converted"),
                _ => break,
            }
        }
        if w(i) != "ON" {
            return no("GRANT of a database permission: not converted");
        }
        i += 1;
        let obj_at = if w(i + 1) == "::" { i + 2 } else { i };
        let Some(to) = (obj_at..s.len()).find(|&k| w(k) == "TO") else {
            return no("GRANT without TO");
        };
        if (obj_at..to)
            .any(|k| ts[s[k]].k != IDENT && ts[s[k]].k != QUOTED_IDENT && ts[s[k]].k != DOT)
        {
            return no("GRANT on something other than a table or view name");
        }
        let rest: Vec<String> = (to + 1..s.len()).map(w).collect();
        let (grantees_end, option) = match rest.iter().position(|x| x == "WITH" || x == "AS") {
            Some(p) if rest[p..] == ["WITH", "GRANT", "OPTION"] => (to + 1 + p, true),
            Some(_) => return no("GRANT … AS principal: not converted"),
            None => (to + 1 + rest.len(), false),
        };
        let mut grantees = Vec::new();
        for k in to + 1..grantees_end {
            let t = &ts[s[k]];
            match t.k {
                IDENT | QUOTED_IDENT => grantees.push(self.expr(std::slice::from_ref(t))),
                COMMA => {}
                _ => return no("GRANT to something other than principal names"),
            }
        }
        if grantees.is_empty() {
            return no("GRANT without a grantee");
        }
        let object = self.expr(&ts[s[obj_at]..=s[to - 1]]);
        self.note(Status::Assumptions, "ASM-GRANT-PRINCIPAL", "The PostgreSQL role this GRANT names stands for the same users as the T-SQL principal of that name, and no T-SQL DENY on the object outranks the grant (PostgreSQL has no DENY).");
        self.step_ts("tsql.stmt.grant", &ts);
        Ok(format!(
            "GRANT {} ON {} TO {}{}",
            privileges.join(", "),
            object.trim(),
            grantees
                .iter()
                .map(|g| g.trim().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            if option { " WITH GRANT OPTION" } else { "" }
        ))
    }

    /// PostgreSQL: `DECLARE c CURSOR … FOR query` of the standard loop
    /// (`cursor_plan`): a `refcursor` in the DECLARE section, opened with
    /// the query by the OPEN that follows.
    fn declare_cursor(&mut self, ts: &[T], n: &SyntaxNode) -> R<String> {
        let s = sig(ts);
        let raw = tsql_unquote(&ts[s[1]].s);
        let plan = self.cursor_plan(ts, n);
        self.cursor_plans
            .insert(raw.to_ascii_lowercase(), plan.clone());
        let plan = plan.map_err(No)?;
        self.step_ts_with("tsql.cursor.declare", ts, plan.name.clone());
        let notes = self.take_notes();
        let trace = self.take_trace();
        self.decls.push(Decl {
            src: Self::range(n),
            lines: vec![format!("{} refcursor;", plan.name)],
            notes,
            trace,
        });
        self.step_ts_with("tsql.cursor.declare", ts, "moved to OPEN");
        Ok(format!(
            "-- DECLARE {raw} CURSOR: {} in the DECLARE section, opened with the query below",
            plan.name
        ))
    }

    /// Whether `DECLARE c CURSOR … FOR query` is the standard loop the rules
    /// convert, read from the statements after it:
    ///
    /// ```text
    /// OPEN c; FETCH [NEXT] [FROM] c INTO @a, …;
    /// WHILE @@FETCH_STATUS = 0 BEGIN … FETCH [NEXT] [FROM] c INTO @a, …; END
    /// CLOSE c; DEALLOCATE c;
    /// ```
    ///
    /// It becomes `OPEN c FOR query; FETCH …; WHILE FOUND LOOP … END LOOP;
    /// CLOSE c;`. `FOUND` tells what `@@FETCH_STATUS = 0` tells only where a
    /// FETCH of this cursor comes right before each test: so no CONTINUE or
    /// GOTO in the body, and the body ends with the FETCH. Checked on SQL
    /// Server 2022 and PostgreSQL 18: T-SQL reads the query's variables at
    /// DECLARE (so OPEN must follow at once), and a FETCH that finds no row
    /// leaves T-SQL's variables as they were but sets PostgreSQL's to NULL
    /// (so the variables are not read after the loop before they are set
    /// again). A cursor that is not STATIC may see the loop's own writes in
    /// T-SQL; a PostgreSQL cursor reads the rows as of OPEN, so the loop must
    /// not write the tables the cursor reads or call procedures, except for
    /// changes of the row just fetched by its unique key
    /// (`equiv::cursor::keyed_writes`, keys checked against the catalog).
    fn cursor_plan(&self, ts: &[T], n: &SyntaxNode) -> Result<CursorPlan, String> {
        let s = sig(ts);
        let raw = tsql_unquote(&ts[s[1]].s);
        if !matches!(self.mode, Mode::Proc | Mode::Do | Mode::Func) || self.trigger.is_some() {
            return Err("cursor outside a procedure, function or script block".into());
        }
        let ds = crate::tok::depths(ts);
        let Some(for_at) = s[2..]
            .iter()
            .copied()
            .find(|&j| ds[j] == 0 && ts[j].is("FOR"))
        else {
            return Err("DECLARE CURSOR without FOR".into());
        };
        let (mut stat, mut local) = (false, false);
        for &j in s[2..].iter().take_while(|&&j| j < for_at) {
            match ts[j].up().as_str() {
                "CURSOR" | "FORWARD_ONLY" | "FAST_FORWARD" | "READ_ONLY" | "KEYSET" | "DYNAMIC"
                | "GLOBAL" => {}
                "LOCAL" => local = true,
                "STATIC" | "INSENSITIVE" => stat = true,
                o => {
                    return Err(format!(
                        "cursor option {o}: only forward-only, read-only cursors are converted"
                    ))
                }
            }
        }
        let query: Vec<T> = trimmed(&ts[for_at + 1..]).to_vec();
        let qs = sig(&query);
        let qd = crate::tok::depths(&query);
        if !qs
            .first()
            .is_some_and(|&j| query[j].is("SELECT") || query[j].is("WITH"))
        {
            return Err("cursor over something other than a query".into());
        }
        if qs.iter().any(|&j| qd[j] == 0 && query[j].is("FOR")) {
            return Err(
                "cursor query with FOR UPDATE, FOR READ ONLY, FOR XML or FOR JSON: not converted"
                    .into(),
            );
        }
        if n.ancestors().skip(1).any(|a| a.kind() == LOOP_STMT) {
            return Err("cursor loop inside another loop: not converted (the variables it fetches carry over to the next pass)".into());
        }
        let Some(parent) = n.parent() else {
            return Err("cursor form not understood".into());
        };
        let units: Vec<SyntaxNode> = parent
            .children()
            .filter(|c| c.kind().is_unit())
            .skip_while(|c| c != n)
            .skip(1)
            .collect();
        let shape = "the cursor is not used in the standard loop (OPEN; FETCH … INTO; WHILE @@FETCH_STATUS = 0 … ending with the same FETCH; CLOSE; DEALLOCATE)";
        let key = raw.to_ascii_lowercase();
        let is = |n: &SyntaxNode, kw: &str| {
            sig_words(n).as_slice() == [kw.to_string(), key.to_ascii_uppercase()]
        };
        // Statements between DECLARE and OPEN: T-SQL reads the query's
        // variables at DECLARE, PostgreSQL at OPEN, so none of them may be
        // set there; nor may the routine leave before OPEN.
        let Some(at_open) = units.iter().position(|u| is(u, "OPEN")) else {
            return Err(shape.into());
        };
        let qvars: Vec<String> = query
            .iter()
            .filter(|t| t.k == VARIABLE)
            .map(|t| t.s.to_ascii_lowercase())
            .collect();
        for u in &units[..at_open] {
            let ws = sig_words(u);
            if u.kind() != STATEMENT
                || ws.first().is_some_and(|w| {
                    matches!(
                        w.as_str(),
                        "RETURN" | "GOTO" | "BREAK" | "CONTINUE" | "THROW" | "RAISERROR"
                    )
                })
                || ws.iter().any(|w| w.eq_ignore_ascii_case(&key))
                || tokens(u)
                    .iter()
                    .any(|t| t.k == VARIABLE && qvars.contains(&t.s.to_ascii_lowercase()))
            {
                return Err("statements between the cursor's DECLARE and OPEN that may set the variables its query reads or leave the routine: T-SQL reads them at DECLARE, PostgreSQL at OPEN".into());
            }
        }
        let [open, first, lp, close, dealloc, after @ ..] = &units[at_open..] else {
            return Err(shape.into());
        };
        let vars = fetch_into(first, &key).ok_or(shape)?;
        if !is(open, "OPEN") || !is(close, "CLOSE") || !is(dealloc, "DEALLOCATE") {
            return Err(shape.into());
        }
        if lp.kind() != LOOP_STMT {
            return Err(shape.into());
        }
        let mut cond: Vec<String> = lp
            .children()
            .find(|c| c.kind() == CONDITION)
            .map(|c| sig_words(&c))
            .unwrap_or_default();
        while cond.first().is_some_and(|x| x == "(") && cond.last().is_some_and(|x| x == ")") {
            cond = cond[1..cond.len() - 1].to_vec();
        }
        if cond != ["@@FETCH_STATUS", "=", "0"] {
            return Err(shape.into());
        }
        let Some(body) = lp.children().find(|c| c.kind() == BRANCH) else {
            return Err(shape.into());
        };
        let inner = loop_units(&body);
        let Some((last, rest)) = inner.split_last() else {
            return Err(shape.into());
        };
        if fetch_into(last, &key).as_ref() != Some(&vars) {
            return Err("the loop body does not end with the same FETCH as before the loop: @@FETCH_STATUS and FOUND then tell different things".into());
        }
        for d in body
            .descendants()
            .filter(|d| d.kind() == STATEMENT || d.kind() == LABEL)
        {
            let w = sig_words(&d);
            let first_w = w.first().map(String::as_str).unwrap_or("");
            if matches!(first_w, "COMMIT" | "ROLLBACK" | "SAVE")
                || (first_w == "BEGIN" && w.get(1).is_some_and(|x| x.starts_with("TRAN")))
            {
                return Err("transaction control in the cursor loop: PostgreSQL closes the cursor at COMMIT or ROLLBACK, T-SQL keeps it open".into());
            }
            if d.kind() == LABEL || matches!(first_w, "CONTINUE" | "GOTO") {
                return Err("CONTINUE, GOTO or a label in the cursor loop: PostgreSQL's FOUND would then not come from the cursor's FETCH".into());
            }
            if d != *last
                && matches!(first_w, "OPEN" | "FETCH" | "CLOSE" | "DEALLOCATE")
                && w.iter().any(|x| *x == key.to_ascii_uppercase())
            {
                return Err("the cursor is fetched, opened or closed again inside its loop".into());
            }
        }
        let _ = rest;
        // After the loop, each variable is set before it is read.
        let at_top = parent.ancestors().skip(1).all(|a| {
            !matches!(
                a.kind(),
                IF_STMT | LOOP_STMT | TRY_CATCH | BRANCH | CATCH_BLOCK | TRY_BLOCK
            )
        });
        for v in &vars {
            let mentions = |u: &SyntaxNode| {
                tokens(u)
                    .iter()
                    .filter(|t| t.k == VARIABLE && t.s[1..].eq_ignore_ascii_case(v))
                    .count()
            };
            match after.iter().find(|u| mentions(u) > 0) {
                Some(u) => {
                    let w = sig_words(u);
                    let set = w.len() > 2
                        && w[0] == "SET"
                        && w[1].eq_ignore_ascii_case(&format!("@{v}"))
                        && w[2] == "="
                        && mentions(u) == 1;
                    let fetch = w.first().is_some_and(|x| x == "FETCH") && mentions(u) == 1;
                    if !set && !fetch {
                        return Err(format!("@{v} is read after the loop: T-SQL keeps the last row's value there, PostgreSQL's FETCH sets it to NULL when no row is left"));
                    }
                }
                None if !at_top => {
                    return Err(format!("@{v} may be read after the IF or block the loop sits in: T-SQL keeps the last row's value there, PostgreSQL's FETCH sets it to NULL when no row is left"));
                }
                None => {}
            }
        }
        if !stat {
            let reads = table_names(&query);
            let mut conflicts: Vec<(SyntaxNode, String)> = Vec::new();
            for d in body.descendants().filter(|d| d.kind() == STATEMENT) {
                let w = sig_words(&d);
                match w.first().map(String::as_str) {
                    Some("EXEC" | "EXECUTE") => {
                        return Err("the cursor loop calls a procedure, which may write the tables the cursor reads: a T-SQL cursor that is not STATIC may see such changes, a PostgreSQL cursor reads the rows as of OPEN; declare it STATIC to convert it".into())
                    }
                    Some("INSERT" | "UPDATE" | "DELETE" | "MERGE" | "WITH") => {
                        let names = written_tables(&tokens(&d));
                        if let Some(t) = reads.iter().find(|t| names.contains(t)) {
                            conflicts.push((d.clone(), t.clone()));
                        }
                    }
                    _ => {}
                }
            }
            // Allowed only where every such write changes the row just
            // fetched and no other (`keyed_writes`), on unique keys the
            // catalog shows.
            if let Some((_, t)) = conflicts.first() {
                let refuse = |why: String| {
                    format!("the cursor loop writes {t}, which the cursor reads: a T-SQL cursor that is not STATIC may see the change, a PostgreSQL cursor reads the rows as of OPEN; declare it STATIC to convert it ({why})")
                };
                let Some(Ok((_, _, _, q))) = sqldiff_equiv::equiv::cursor::tsql_declaration(n)
                else {
                    return Err(refuse("the cursor declaration was not read".into()));
                };
                let nodes: Vec<&SyntaxNode> = conflicts.iter().map(|(x, _)| x).collect();
                let targets: Vec<String> = vars.iter().map(|v| format!("@{v}")).collect();
                let reqs =
                    sqldiff_equiv::equiv::cursor::keyed_writes(&q, &nodes, &body, last, &targets)
                        .map_err(refuse)?;
                for r in &reqs {
                    use sqldiff_equiv::equiv::cursor::KeyKind;
                    let (ok, need) = match r.kind {
                        KeyKind::Unique => (self.has_unique_key(&r.table, &r.cols), "unique on"),
                        KeyKind::Unindexed => (
                            self.has_no_indexed_column(&r.table, &r.cols),
                            "free of a key or index on",
                        ),
                    };
                    if !ok {
                        return Err(refuse(format!(
                            "the source catalog does not show {} {need} ({})",
                            r.table.join("."),
                            r.cols.join(", ")
                        )));
                    }
                }
            }
        }
        Ok(CursorPlan {
            name: format!("cur_{}", snake(&raw)),
            raw: raw.clone(),
            query,
            vars: vars.clone(),
            stat,
            local,
            declare_at: Self::range(n),
            open_at: Self::range(open),
            fetch_at: vec![Self::range(first), Self::range(last)],
            loop_at: Self::range(lp),
        })
    }

    /// The plan of the cursor loop `n` is, if `n` is one: `WHILE
    /// @@FETCH_STATUS = 0` right after a cursor's first FETCH.
    fn fetch_loop(&self, n: &SyntaxNode) -> Option<Result<CursorPlan, String>> {
        if self.db2() {
            return None;
        }
        let at = Self::range(n);
        self.cursor_plans
            .values()
            .find(|p| p.as_ref().is_ok_and(|p| p.loop_at == at))
            .cloned()
    }

    /// The steps from index `before` on convert the cursor's query, which
    /// the DECLARE wrote and the OPEN converts: they lie in the DECLARE, not
    /// in the OPEN's unit, so they move to the DECLARE's unit (to the OPEN's
    /// place when that unit is gone).
    fn query_steps_to_declare(&mut self, before: usize, plan: &CursorPlan) {
        let moved: Vec<sqldiff_units::Step> = self.trace.drain(before..).collect();
        let (a, b) = plan.declare_at;
        let decl = self.decls.iter().position(|d| d.src == plan.declare_at);
        for mut st in moved {
            let in_decl = st.start >= a && st.end <= b;
            let target = match decl {
                Some(i) if in_decl => &mut self.decls[i].trace,
                _ => {
                    (st.start, st.end) = plan.open_at;
                    &mut self.trace
                }
            };
            if !target.contains(&st) {
                target.push(st);
            }
        }
    }

    /// PostgreSQL: OPEN, FETCH, CLOSE and DEALLOCATE of a converted cursor
    /// loop (`cursor_plan`).
    fn cursor_stmt(&mut self, n: &SyntaxNode, first: &str, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let name = sig(&ts)
            .into_iter()
            .skip(1)
            .map(|j| tsql_unquote(&ts[j].s))
            .find(|x| {
                first != "FETCH"
                    || !(x.eq_ignore_ascii_case("NEXT") || x.eq_ignore_ascii_case("FROM"))
            })
            .unwrap_or_default();
        let key = name.to_ascii_lowercase();
        let plan = match self.cursor_plans.get(&key) {
            Some(Ok(p)) => p.clone(),
            Some(Err(why)) => return no(format!("cursor {name}: {why}")),
            None => return no("cursor statement without the cursor's DECLARE before it in this routine: not converted"),
        };
        let at = Self::range(n);
        match first {
            "OPEN" if at == plan.open_at => {
                let outer = std::mem::replace(&mut self.scope, scope_of(&plan.query));
                let before = self.trace.len();
                let q = self.select(&plan.query);
                self.scope = outer;
                let (q, assigns) = q?;
                if assigns {
                    return no("cursor query that assigns variables");
                }
                // Only a converted OPEN moves the query's steps: a refused
                // one (a note says the query is not converted) leaves the
                // DECLARE's unit as it was and keeps none of them.
                if self.blocked().is_some() {
                    self.trace.truncate(before);
                } else {
                    self.query_steps_to_declare(before, &plan);
                }
                if !plan.stat {
                    self.note(Status::Assumptions, "ASM-CURSOR-SNAPSHOT", "No other session changes the tables the cursor reads while the loop runs: a T-SQL cursor that is not STATIC may see such changes, a PostgreSQL cursor reads the rows as of OPEN.");
                }
                if !plan.local {
                    self.note(Status::Assumptions, "ASM-CURSOR-GLOBAL", "No error leaves the loop early: a T-SQL cursor declared without LOCAL then stays allocated in the session, and the routine's next DECLARE of it fails; PostgreSQL closes it with the transaction.");
                }
                self.step_ts_with("tsql.cursor.open", &ts, plan.name.clone());
                Ok(format!("OPEN {} FOR {}", plan.name, q.trim()))
            }
            "FETCH" if plan.fetch_at.contains(&at) => {
                // Declared local variables only: a parameter would show the
                // NULL PostgreSQL's last FETCH leaves to the caller.
                let mut vars = Vec::new();
                for v in &plan.vars {
                    match self.vars.get(v) {
                        Some(x) if x.name.starts_with("v_") => vars.push(x.name.clone()),
                        _ => return no(format!("FETCH INTO @{v}, which is not a local variable: not converted (PostgreSQL's FETCH sets it to NULL after the last row, T-SQL keeps the last row's value)")),
                    }
                }
                self.step_ts_with("tsql.cursor.fetch", &ts, plan.name.clone());
                Ok(format!(
                    "FETCH NEXT FROM {} INTO {}",
                    plan.name,
                    vars.join(", ")
                ))
            }
            "CLOSE" => {
                self.step_ts_with("tsql.cursor.close", &ts, plan.name.clone());
                Ok(format!("CLOSE {}", plan.name))
            }
            "DEALLOCATE" => {
                self.step_ts_with("tsql.cursor.deallocate", &ts, "dropped");
                Ok(format!(
                    "-- DEALLOCATE {}: PostgreSQL frees the cursor at CLOSE",
                    plan.raw
                ))
            }
            _ => no("cursor statement outside the cursor's standard loop: not converted"),
        }
    }

    fn txn(&mut self, kw: &str, ts: &[T]) -> R<String> {
        if self.trigger.is_some() {
            return self.misplaced(trigger::TXN);
        }
        // A name after TRAN/TRANSACTION/WORK: a transaction or savepoint name.
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let name = s
            .iter()
            .position(|&j| ts[j].is("TRAN") || ts[j].is("TRANSACTION") || ts[j].is("WORK"))
            .and_then(|k| s.get(k + 1))
            .map(|&j| ts[j].s.to_ascii_lowercase());
        if kw == "ROLLBACK" {
            if let Some(n) = &name {
                if !self.db2() || !self.savepoints.contains(n) {
                    return no("ROLLBACK TRANSACTION name: rolls back to a savepoint or the named outer transaction; needs a rewrite");
                }
                if self.mode == Mode::Func {
                    return self.misplaced("transaction control inside a function");
                }
                self.savepoint_note();
                self.step_ts("tsql.txn.rollback-savepoint", &ts);
                return Ok(format!("ROLLBACK TO SAVEPOINT {n}"));
            }
        }
        let rule = match kw {
            "BEGIN" => "tsql.txn.begin",
            "COMMIT" => "tsql.txn.commit",
            _ => "tsql.txn.rollback",
        };
        self.step_ts(rule, &ts);
        if self.db2() {
            return self.txn_db2(kw);
        }
        match self.mode {
            Mode::Top => {
                if kw == "BEGIN" {
                    self.note(Status::Assumptions, "ASM-NO-NESTED-TRAN", "PostgreSQL transactions do not nest: a second BEGIN only warns, where T-SQL increments @@TRANCOUNT.");
                }
                Ok(kw.to_string())
            }
            Mode::Func => {
                self.misplaced("transaction control inside a function is not allowed in PostgreSQL")
            }
            Mode::Proc | Mode::Do => {
                if self.in_try && kw != "BEGIN" {
                    return self.misplaced("COMMIT/ROLLBACK inside TRY: the PostgreSQL block with an EXCEPTION clause is a subtransaction, and committing inside it fails at runtime; move the transaction control outside the block");
                }
                if self.in_catch {
                    return self.misplaced("ROLLBACK/COMMIT inside an exception handler is not allowed in PostgreSQL; the failed block is already rolled back");
                }
                let at = s.first().map(|&j| ts[j].pos.0);
                if let (Some(at), Some((b, c))) = (at, self.wrapper) {
                    if at == b || at == c {
                        // The CALL (or DO) is one transaction already, and
                        // inside a caller's transaction both sides leave the
                        // work to the caller: nothing to choose.
                        self.step_ts("tsql.txn.wrapper", &ts);
                        return Ok(if at == b {
                            "-- BEGIN TRANSACTION: the call is one transaction in PostgreSQL"
                        } else {
                            "-- COMMIT: the work commits with the call (or with the caller's transaction)"
                        }
                        .into());
                    }
                }
                if kw == "BEGIN" {
                    self.note(Status::Assumptions, "ASM-NO-CALLER-TXN", "BEGIN TRAN is dropped: a PostgreSQL procedure already runs inside a transaction, and the COMMITs that follow end it. That holds when the procedure is CALLed outside a transaction block (autocommit); inside a caller's transaction T-SQL nests (@@TRANCOUNT) and PostgreSQL refuses the COMMIT.");
                    return Ok("-- BEGIN TRANSACTION: implicit in PostgreSQL".into());
                }
                self.note(Status::Assumptions, "ASM-NO-CALLER-TXN", "COMMIT/ROLLBACK stays: right when the procedure is CALLed outside a transaction block (autocommit). Inside a caller's transaction T-SQL's inner COMMIT only decrements @@TRANCOUNT, where PostgreSQL refuses it (invalid transaction termination).");
                self.txn_control = true;
                Ok(kw.to_string())
            }
        }
    }

    /// Db2: transaction control. Under commitment control a unit of work is
    /// always open, so BEGIN TRAN has no statement of its own.
    fn txn_db2(&mut self, kw: &str) -> R<String> {
        match self.mode {
            Mode::Func => {
                self.misplaced("transaction control inside a function is not allowed in Db2 for i")
            }
            Mode::Top => {
                self.script_commit_note();
                if kw == "BEGIN" {
                    return Ok("-- BEGIN TRANSACTION: a unit of work is always open under commitment control".into());
                }
                Ok(kw.to_string())
            }
            Mode::Proc | Mode::Do => {
                if self.mode == Mode::Do {
                    self.script_commit_note();
                }
                self.note(Status::Decision, "db2.proc-transaction", "Under commitment control a unit of work is always open: BEGIN TRAN is dropped, and transactions do not nest (no @@TRANCOUNT). A COMMIT or ROLLBACK here ends the caller's unit of work too, where T-SQL's inner COMMIT only decrements @@TRANCOUNT.");
                if kw == "BEGIN" {
                    return Ok("-- BEGIN TRANSACTION: implicit under commitment control".into());
                }
                Ok(kw.to_string())
            }
        }
    }

    fn savepoint_note(&mut self) {
        self.note(Status::Assumptions, "ASM-FACT-V14", "Savepoints need commitment control (procedures are compiled with *CS) and cannot be reached across the boundary of an ATOMIC block (fact V14, only partly verified).");
    }

    /// Db2: `SAVE TRAN name` → `SAVEPOINT name`.
    fn save(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let Some(&j) = s.get(2) else {
            return no("SAVE TRANSACTION without a name");
        };
        if s.len() != 3 || ts[j].k == VARIABLE {
            return no("SAVE TRANSACTION with a variable name");
        }
        if self.trigger.is_some() {
            return self.misplaced(trigger::TXN);
        }
        if self.mode == Mode::Func {
            return self.misplaced("transaction control inside a function");
        }
        if self.mode == Mode::Top {
            self.script_commit_note();
        }
        let name = ts[j].s.to_ascii_lowercase();
        self.step_ts("tsql.txn.save", &ts);
        self.savepoints.push(name.clone());
        self.savepoint_note();
        Ok(format!("SAVEPOINT {name} ON ROLLBACK RETAIN CURSORS"))
    }

    fn exec(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let first = ts
            .get(*s.get(1).ok_or(No("EXEC without a target".into()))?)
            .unwrap();
        if first.k == L_PAREN || first.k == VARIABLE {
            return no("dynamic SQL / EXEC @rc = …: use EXECUTE format(…) after review; dynamic SQL is opaque to the checker");
        }
        // name: dotted run of identifiers
        let mut j = s[1];
        let mut name_end = j + 1;
        while let Some(d) = next_sig(&ts, name_end - 1).filter(|&d| ts[d].k == DOT) {
            j = next_sig(&ts, d).ok_or(No("bad name".into()))?;
            name_end = j + 1;
        }
        let raw_name: String = ts[s[1]..name_end].iter().map(|t| t.s.clone()).collect();
        if raw_name
            .rsplit('.')
            .next()
            .is_some_and(|n| tsql_unquote(n).eq_ignore_ascii_case("sp_addextendedproperty"))
        {
            self.step_ts("tsql.stmt.extended-property", &ts);
            return self.extended_property(&ts[name_end..]);
        }
        if raw_name.rsplit('.').next().is_some_and(|n| {
            n.to_ascii_lowercase().starts_with("sp_") || n.to_ascii_lowercase().starts_with("xp_")
        }) {
            return no(format!(
                "system procedures have no {} equivalent",
                self.to.display_name()
            ));
        }
        let name = self.expr(&ts[s[1]..name_end]).trim().to_string();
        let output = ts.iter().any(|t| t.is("OUTPUT") || t.is("OUT"));
        let callee = self.callee(&raw_name);
        if output && callee.is_none() {
            return no("EXEC with OUTPUT arguments: the called procedure is not in the converted tree, so its parameters are unknown; CALL with INOUT parameters into variables");
        }
        let params = callee.map(|r| r.params.as_slice());
        let mut args = Vec::new();
        let mut passed: Vec<usize> = Vec::new();
        for (k, a) in split_commas(&ts[name_end..]).into_iter().enumerate() {
            let mut a = trimmed(a);
            if a.is_empty() {
                continue;
            }
            let marked = a.last().is_some_and(|t| t.is("OUTPUT") || t.is("OUT"));
            if marked {
                a = trimmed(&a[..a.len() - 1]);
            }
            let eq = a.iter().position(|x| x.k == OP && x.s == "=");
            let named = a.first().is_some_and(|x| x.k == VARIABLE)
                && eq.is_some_and(|e| a[1..e].iter().all(|x| !x.sig()));
            let value = if named {
                trimmed(&a[eq.unwrap() + 1..])
            } else {
                a
            };
            // The parameter this argument binds to, when the callee is known.
            let mut bit_param = false;
            let mut param_dt = Dt::Other;
            if let Some(ps) = params {
                let at = if named {
                    ps.iter().position(|p| p.name.eq_ignore_ascii_case(&a[0].s))
                } else {
                    (k < ps.len()).then_some(k)
                };
                let Some(at) = at else {
                    return no(format!(
                        "EXEC: argument {} matches no parameter of {raw_name}",
                        k + 1
                    ));
                };
                passed.push(at);
                bit_param = self.dt_cat(&ps[at].data_type.base, &ps[at].data_type.args) == Dt::Bit
                    && !marked;
                if !marked {
                    param_dt = self.dt_cat(&ps[at].data_type.base, &ps[at].data_type.args);
                }
                let out_param = matches!(ps[at].mode, ParamMode::Out | ParamMode::InOut);
                if out_param != marked {
                    return no(if out_param {
                        format!("EXEC: {} of {raw_name} is an OUTPUT parameter but the call does not pass OUTPUT; a CALL would assign the argument back", ps[at].name)
                    } else {
                        format!(
                            "EXEC: OUTPUT passed for {}, which {raw_name} does not declare OUTPUT",
                            ps[at].name
                        )
                    });
                }
                if marked
                    && !(value.len() == 1
                        && value[0].k == VARIABLE
                        && self.declared(&value[0].s).is_some())
                {
                    return no("EXEC: an OUTPUT argument that is not a declared variable");
                }
            }
            if named {
                if callee.is_none() {
                    self.note(Status::Assumptions, "ASM-PARAM-NAMES", "Named arguments assume the called procedure was converted with the same p_ parameter names.");
                }
                let v = if bit_param {
                    self.bit_store_text(value)
                } else {
                    let v = self.expr(value).trim().to_string();
                    self.store_int(param_dt, value, v)
                };
                let arg = format!("p_{}", snake(&a[0].s[1..]));
                self.step_ts_with("tsql.exec.named-argument", a, arg.clone());
                args.push(format!("{arg} => {v}"));
            } else if bit_param {
                args.push(self.bit_store_text(value));
            } else {
                let v = self.expr(value).trim().to_string();
                args.push(self.store_int(param_dt, value, v));
            }
        }
        if let Some(ps) = params {
            if let Some(p) = ps.iter().enumerate().find(|(i, p)| {
                matches!(p.mode, ParamMode::Out | ParamMode::InOut) && !passed.contains(i)
            }) {
                return no(format!(
                    "EXEC: the OUTPUT parameter {} of {raw_name} is not passed; the target needs a variable for it",
                    p.1.name
                ));
            }
        }
        // A callee that returns a status got a last INOUT return_code (a
        // PL/pgSQL CALL cannot leave it out: "argument is not writable"), so
        // pass a variable nobody reads; a top-level CALL takes NULL.
        if !self.db2() && self.callee_returns_status(&raw_name) {
            let target = if matches!(self.mode, Mode::Proc | Mode::Do | Mode::Func) {
                self.rc_scratch = true;
                RC_SCRATCH
            } else {
                "NULL"
            };
            args.push(format!("return_code => {target}"));
        }
        self.step_ts("tsql.stmt.exec", &ts);
        Ok(format!("CALL {name}({})", args.join(", ")))
    }

    /// The procedure `name` (as written, possibly qualified) in the source
    /// catalog, when exactly one matches. `dbo` and no schema are the same.
    fn callee(&self, name: &str) -> Option<&'a sqldiff_equiv::catalog::Routine> {
        Self::routine_in(self.catalog?, name)
    }

    /// Whether the procedure `name` returns a status: it gets a `return_code`.
    /// Known from the tree's catalog, or else from this input's own routines.
    fn callee_returns_status(&self, name: &str) -> bool {
        self.type_catalog()
            .and_then(|c| Self::routine_in(c, name))
            .is_some_and(|r| r.returns_status)
    }

    fn routine_in<'c>(
        cat: SourceReads<'c>,
        name: &str,
    ) -> Option<&'c sqldiff_equiv::catalog::Routine> {
        let parts: Vec<String> = name.split('.').map(tsql_unquote).collect();
        let (schema, proc) = match parts.as_slice() {
            [p] => (None, p.clone()),
            [.., s, p] => (Some(s.clone()), p.clone()),
            [] => return None,
        };
        cat.procedure_named(schema.as_deref(), &proc)
    }

    /// `sp_addextendedproperty` with literal arguments → `COMMENT ON`. Only
    /// objects whose target name is certain: schemas, tables, views, routines
    /// and columns (PostgreSQL also indexes and constraints, which live in
    /// the table's schema there but not on Db2 for i).
    fn extended_property(&mut self, args: &[T]) -> R<String> {
        const NAMES: [&str; 8] = [
            "name",
            "value",
            "level0type",
            "level0name",
            "level1type",
            "level1name",
            "level2type",
            "level2name",
        ];
        let mut val: BTreeMap<&str, T> = BTreeMap::new();
        for (k, a) in split_commas(args).into_iter().enumerate() {
            let a = trimmed(a);
            let (key, v) = match a.iter().position(|x| x.k == OP && x.s == "=") {
                Some(eq) if a.first().is_some_and(|x| x.k == VARIABLE) => {
                    let key = a[0].s[1..].to_ascii_lowercase();
                    let key = NAMES.iter().find(|n| **n == key).ok_or(No(format!(
                        "sp_addextendedproperty: unknown argument {}",
                        a[0].s
                    )))?;
                    (*key, trimmed(&a[eq + 1..]))
                }
                _ => (
                    *NAMES
                        .get(k)
                        .ok_or(No("sp_addextendedproperty: too many arguments".into()))?,
                    a,
                ),
            };
            match v {
                [t] if t.k == STRING => {
                    val.insert(key, t.clone());
                }
                // A bracketed identifier is the name string: the same
                // text as the string literal of its unbracketed name.
                [t] if t.k == QUOTED_IDENT
                    && t.s.starts_with('[')
                    && key.starts_with("level")
                    && key.ends_with("name") =>
                {
                    let mut t = t.clone();
                    t.k = STRING;
                    t.s = format!("N'{}'", tsql_unquote(&t.s).replace('\'', "''"));
                    val.insert(key, t);
                }
                [t] if t.is("NULL") => {}
                _ => return no("sp_addextendedproperty with a non-literal argument: no rule yet"),
            }
        }
        let text = |k: &str| val.get(k).map(|t| string_value(&t.s));
        let ident = |k: &str| text(k).map(|n| quoted(&n));
        let kind = |k: &str| text(k).map(|t| t.to_ascii_uppercase());
        let value = val
            .get("value")
            .ok_or(No("sp_addextendedproperty without a value".into()))?
            .clone();
        let target = match (kind("level0type"), kind("level1type"), kind("level2type")) {
            (Some(s), None, None)
                if s == "SCHEMA"
                    && text("level0name").is_some_and(|n| n.eq_ignore_ascii_case("dbo")) =>
            {
                return no("sp_addextendedproperty on the dbo schema: the conversion drops dbo, so there is no schema to comment on")
            }
            (Some(s), None, None) if s == "SCHEMA" => {
                format!("SCHEMA {}", ident("level0name").unwrap_or_default())
            }
            (Some(s), Some(o), l2) if s == "SCHEMA" => {
                let schema = ident("level0name")
                    .ok_or(No("sp_addextendedproperty without a schema name".into()))?;
                // `dbo` is dropped as everywhere else (ASM-DBO-SCHEMA).
                let dbo = text("level0name").is_some_and(|n| n.eq_ignore_ascii_case("dbo"));
                let prefix = if dbo {
                    let text = self.pick(
                        "The dbo schema is dropped: objects are assumed to be found through search_path (usually the public schema).",
                        "The dbo schema is dropped: objects are assumed to be found through the default schema (CURRENT SCHEMA, or the library list with system naming).",
                    ).to_string();
                    self.note(Status::Assumptions, "ASM-DBO-SCHEMA", &text);
                    String::new()
                } else {
                    format!("{schema}.")
                };
                let obj = format!(
                    "{prefix}{}",
                    ident("level1name")
                        .ok_or(No("sp_addextendedproperty without an object name".into()))?
                );
                let sub = ident("level2name");
                match (o.as_str(), l2.as_deref(), sub) {
                    ("TABLE" | "VIEW", None, _) if self.db2() => format!("TABLE {obj}"),
                    ("TABLE" | "VIEW", None, _) => format!("{o} {obj}"),
                    ("PROCEDURE" | "FUNCTION", None, _) => format!("{o} {obj}"),
                    ("TABLE" | "VIEW", Some("COLUMN"), Some(c)) => format!("COLUMN {obj}.{c}"),
                    ("TABLE", Some("INDEX"), Some(i))
                        if !self.db2()
                            && self
                                .left_out_indexes
                                .contains(&tsql_unquote(i.trim_matches('"')).to_ascii_lowercase()) =>
                    {
                        return no(format!(
                            "sp_addextendedproperty on INDEX {i}: the conversion left the (columnstore) index out, so there is nothing to comment on"
                        ))
                    }
                    ("TABLE", Some("INDEX"), Some(i)) if !self.db2() => {
                        format!("INDEX {prefix}{i}")
                    }
                    ("TABLE", Some("CONSTRAINT"), Some(c)) if !self.db2() => {
                        format!("CONSTRAINT {c} ON {obj}")
                    }
                    _ => {
                        return no(format!(
                            "sp_addextendedproperty on {o}{}: no rule for this object kind yet",
                            l2.map(|l| format!(" {l}")).unwrap_or_default()
                        ))
                    }
                }
            }
            _ => return no("sp_addextendedproperty outside a schema: no rule yet"),
        };
        let pname = text("name").unwrap_or_default();
        let ttext = format!(
            "The extended property `{pname}` becomes the object's comment. {} keeps one unnamed comment per object, so the property name is dropped and a second property on the same object replaces the first.",
            self.to.display_name()
        );
        self.note(Status::Assumptions, "ASM-EXTPROP-COMMENT", &ttext);
        let v = self.expr(std::slice::from_ref(&value)).trim().to_string();
        Ok(format!("COMMENT ON {target} IS {v}"))
    }

    fn create(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        let s = sig(&ts);
        let w1 = ts[*s.get(1).ok_or(No("incomplete CREATE".into()))?].up();
        match w1.as_str() {
            "TABLE" => {
                // The table's own BIT columns, for its CHECK constraints.
                let cols = ts
                    .iter()
                    .position(|t| t.k == L_PAREN)
                    .and_then(|o| Some((o, matching(&ts, o)?)))
                    .map(|(o, c)| {
                        split_commas(&ts[o + 1..c])
                            .iter()
                            .filter_map(|item| {
                                let s = sig(item);
                                let (&n, &t) = (s.first()?, s.get(1)?);
                                // The type name: `name` or `schema.name`.
                                let mut ty_end = t;
                                while item.get(ty_end + 1).is_some_and(|d| d.k == DOT)
                                    && item
                                        .get(ty_end + 2)
                                        .is_some_and(|x| matches!(x.k, IDENT | QUOTED_IDENT))
                                {
                                    ty_end += 2;
                                }
                                let bit = tsql_unquote(&item[t].s).eq_ignore_ascii_case("bit")
                                    || self
                                        .alias_type(&item[t..=ty_end])
                                        .is_some_and(|a| a.dt == Dt::Bit);
                                (!constraint_item(&item[n]) && bit)
                                    .then(|| tsql_unquote(&item[n].s).to_ascii_lowercase())
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.with_bit_cols(cols, |cx| cx.create_table(&ts))
            }
            "UNIQUE" | "INDEX" | "CLUSTERED" | "NONCLUSTERED" | "COLUMNSTORE" => {
                self.create_index(ts, &w1)
            }
            "SCHEMA" => self.create_schema(&ts),
            "ROLE" => self.create_role(&ts),
            "SEQUENCE" => self.create_sequence(&ts, s[2..].to_vec()),
            "TYPE" => self.create_alias_type(&ts),
            _ => {
                let words: Vec<String> = s[1..].iter().take(2).map(|&i| ts[i].up()).collect();
                let words: Vec<&str> = words.iter().map(String::as_str).collect();
                match sqldiff_units::impossible::of_ddl(&words) {
                    Some(x) => impossible(
                        x,
                        format!(
                            "CREATE {}: SQL Server only; {} has nothing to convert it to",
                            words.join(" "),
                            self.to.display_name()
                        ),
                    ),
                    None => no(format!("CREATE {w1}: no rule yet")),
                }
            }
        }
    }

    /// `CREATE [UNIQUE] [CLUSTERED | NONCLUSTERED] INDEX …`; `w1` is the
    /// word after CREATE.
    fn create_index(&mut self, ts: Vec<T>, w1: &str) -> R<String> {
        if let Some(t) = ts
            .iter()
            .take_while(|t| !t.is("INDEX"))
            .find(|t| t.is("COLUMNSTORE") || t.is("XML") || t.is("SPATIAL"))
        {
            let why = format!(
                "{} index: {} has no counterpart; create a plain index (or none) after review",
                t.up(),
                self.to.display_name()
            );
            return if t.is("COLUMNSTORE") {
                impossible(sqldiff_units::impossible::COLUMNSTORE, why)
            } else if t.is("XML") {
                impossible(sqldiff_units::impossible::XML_INDEX, why)
            } else {
                no(why)
            };
        }
        let ts = self.strip_partition_scheme(&ts);
        let ts = self.strip_storage(&ts)?;
        let ts = self.strip_after_filter(&ts)?;
        if self.db2() {
            if let Some(w) = ts.iter().find(|t| t.is("INCLUDE") || t.is("WHERE")) {
                return no(format!("index with {}: not checked for Db2 for i; create a plain index (or an encoded vector or derived-key index) after review", w.up()));
            }
        }
        for t in ts
            .iter()
            .filter(|t| t.is("CLUSTERED") || t.is("NONCLUSTERED"))
        {
            self.step_ts("tsql.index.clustered", std::slice::from_ref(t));
        }
        let kept: Vec<T> = ts
            .iter()
            .filter(|t| !(t.is("CLUSTERED") || t.is("NONCLUSTERED")))
            .cloned()
            .collect();
        if ts.iter().any(|t| t.is("CLUSTERED")) {
            let text = self.pick(
                    "PostgreSQL has no clustered indexes: this becomes a plain index (CLUSTER can reorder the table once). Results are the same; performance may differ.",
                    "Db2 for i has no clustered indexes: this becomes a plain index. Results are the same; performance may differ.",
                ).to_string();
            self.note(Status::Assumptions, "ASM-CLUSTERED", &text);
        }
        let text = self.pick(
                "PostgreSQL index names are schema objects (T-SQL's are per table): no other index, table, view or sequence in the schema may have this name.",
                "Db2 for i index names are schema objects (T-SQL's are per table): no other index, table, view or sequence in the schema may have this name.",
            ).to_string();
        self.note(Status::Assumptions, "ASM-INDEX-NAME-SCHEMA", &text);
        if find_word(&kept, 0, "WHERE").is_some() {
            self.note(Status::Assumptions, "ASM-TSQL-FILTERED-INDEX-SET-OPTIONS", "SQL Server rejects changes to a table with a filtered index from sessions with ANSI_NULLS, QUOTED_IDENTIFIER, ANSI_PADDING, ANSI_WARNINGS, ARITHABORT or CONCAT_NULL_YIELDS_NULL OFF (or NUMERIC_ROUNDABORT ON); the target does not, so such sessions are assumed not to exist.");
        }
        // Db2 for i creates an unqualified index name in the default
        // schema; T-SQL's index belongs to its table.
        let kept = if self.db2() {
            let q = qualify_index(kept.clone());
            if self.source(&q) != self.source(&kept) {
                self.step_ts("tsql.index.qualify", &kept);
            }
            q
        } else {
            kept
        };
        // T-SQL's unique index holds one NULL (NULLs are equal keys);
        // PostgreSQL's holds any number unless NULLS NOT DISTINCT.
        let kept = if !self.db2() && w1 == "UNIQUE" {
            self.note(Status::Converted, "tsql.unique-nulls", "UNIQUE index gets NULLS NOT DISTINCT: in T-SQL a unique index treats NULLs as equal keys, so it holds one row with NULL, as NULLS NOT DISTINCT does.");
            nulls_not_distinct(kept)
        } else {
            kept
        };
        // A filtered index's WHERE on BIT columns of the ON table.
        let cols = find_word(&kept, 0, "ON")
            .map(|on| {
                let end = (on + 1..kept.len())
                    .find(|&j| kept[j].k == L_PAREN)
                    .unwrap_or(kept.len());
                self.table_bit_cols(&kept[on + 1..end])
            })
            .unwrap_or_default();
        self.with_bit_cols(cols, |cx| Ok(collapse_spaces(&cx.expr(&kept))))
    }

    /// `CREATE ROLE name` becomes `CREATE ROLE name NOLOGIN`: a PostgreSQL
    /// role has no login of its own unless it is given one (ASM-ROLE-NOLOGIN).
    /// Options (LOGIN, AUTHORIZATION, …) have no rule yet.
    fn create_role(&mut self, ts: &[T]) -> R<String> {
        if self.db2() {
            return no("CREATE ROLE: Db2 for i has no database roles; no rule");
        }
        let s = sig(ts);
        let body: Vec<usize> = s
            .iter()
            .copied()
            .filter(|&j| ts[j].k != SEMICOLON)
            .collect();
        match body.as_slice() {
            [_, _, name] => {
                let text = "CREATE ROLE becomes CREATE ROLE … NOLOGIN: the PostgreSQL role has no login, as the SQL Server database role has none, and no other role of that name exists on the target cluster (PostgreSQL roles are cluster-wide).";
                self.note(Status::Assumptions, "ASM-ROLE-NOLOGIN", text);
                self.step_ts("tsql.stmt.create-role", &ts[..=*name]);
                Ok(format!("{} NOLOGIN", self.expr(&ts[..=*name])))
            }
            _ => no("CREATE ROLE with options: no rule yet"),
        }
    }

    /// `CREATE SCHEMA s [AUTHORIZATION owner]`. T-SQL's `dbo` is the
    /// database owner, a principal the target has no counterpart of by that
    /// name: the target schema goes to the user running the script.
    /// `CREATE TYPE [schema.]name FROM base [NULL | NOT NULL]` → PostgreSQL
    /// `CREATE DOMAIN name AS base`. A T-SQL alias type is its base type
    /// under another name; the nullability it names applies to a column of
    /// the type that spells none (`column_def`), not to the domain, since a
    /// column (or variable) of the type can still be declared nullable.
    fn create_alias_type(&mut self, ts: &[T]) -> R<String> {
        if self.db2() {
            return no("CREATE TYPE … FROM: Db2 for i has distinct types, which are not assignment-compatible with their source type as a T-SQL alias type is; no rule");
        }
        let s = sig(ts);
        let mut k = 2;
        let first = *s.get(k).ok_or(No("CREATE TYPE without a name".into()))?;
        let mut parts = vec![tsql_unquote(&ts[first].s)];
        k += 1;
        while s.get(k).is_some_and(|&j| ts[j].k == DOT) {
            let n = *s.get(k + 1).ok_or(No("unfinished type name".into()))?;
            parts.push(tsql_unquote(&ts[n].s));
            k += 2;
        }
        if parts.len() > 2 {
            return no("CREATE TYPE with a name of more than two parts: no rule");
        }
        let Some(&from) = s.get(k).filter(|&&j| ts[j].is("FROM")) else {
            return no(
                "CREATE TYPE … AS TABLE / EXTERNAL NAME (a table type or a CLR type): no rule",
            );
        };
        let mut body: Vec<T> = ts[from + 1..].to_vec();
        while body.last().is_some_and(|t| !t.sig() || t.k == SEMICOLON) {
            body.pop();
        }
        let bs = sig(&body);
        let n = bs.len();
        let not_null = match n.checked_sub(2).map(|i| (&body[bs[i]], &body[bs[n - 1]])) {
            Some((a, b)) if a.is("NOT") && b.is("NULL") => {
                body.truncate(bs[n - 2]);
                Some(true)
            }
            _ if n >= 1 && body[bs[n - 1]].is("NULL") => {
                body.truncate(bs[n - 1]);
                Some(false)
            }
            _ => None,
        };
        let (base, string, numeric) = self.ty(&body)?;
        let (schema, name) = match parts.as_slice() {
            [n] => ("dbo".to_string(), n.clone()),
            [s, n] => (s.to_ascii_lowercase(), n.clone()),
            _ => unreachable!(),
        };
        let domain = if schema == "dbo" {
            self.note(Status::Assumptions, "ASM-DBO-SCHEMA", "The dbo schema is dropped: objects are assumed to be found through search_path (usually the public schema).");
            // pg_catalog is searched before the schema of an unqualified
            // name, so a domain spelled like a built-in type would never be
            // found. Quoted with a capital it is a different name.
            let lower = name.to_ascii_lowercase();
            if PG_TYPE_NAMES.contains(&lower.as_str()) {
                if name == lower {
                    return no(format!("CREATE TYPE {name}: a PostgreSQL domain named {name} is never found, since the built-in type of that name comes first on the search path; rename the type"));
                }
                format!("\"{}\"", name.replace('"', "\"\""))
            } else {
                quoted(&name)
            }
        } else {
            format!("{}.{}", quoted(&schema), quoted(&name))
        };
        self.step_ts("tsql.type.alias-domain", ts);
        self.alias_types.insert(
            (schema, name.to_ascii_lowercase()),
            AliasType {
                domain: domain.clone(),
                not_null,
                string,
                numeric,
                dt: Dt::of_tokens(&body),
                base: body.clone(),
            },
        );
        Ok(format!("CREATE DOMAIN {domain} AS {base}"))
    }

    /// The alias type a type name (one or two parts, as tokens) names, if
    /// this file created it.
    fn alias_type(&self, ts: &[T]) -> Option<&AliasType> {
        let words: Vec<String> = trimmed(ts)
            .iter()
            .filter(|t| matches!(t.k, IDENT | QUOTED_IDENT | DOT))
            .map(|t| {
                if t.k == DOT {
                    ".".into()
                } else {
                    tsql_unquote(&t.s)
                }
            })
            .collect();
        let key = match words.as_slice() {
            // An unqualified name that is a T-SQL built-in type is that type;
            // an alias of the same name is reached as `dbo.Name` only.
            [n] if KNOWN_TYPES.contains(&n.to_ascii_uppercase().as_str()) => return None,
            [n] => ("dbo".to_string(), n.to_ascii_lowercase()),
            [s, d, n] if d == "." => (s.to_ascii_lowercase(), n.to_ascii_lowercase()),
            _ => return None,
        };
        // A parenthesised length means a built-in type, not an alias.
        if trimmed(ts).iter().any(|t| t.k == L_PAREN) {
            return None;
        }
        self.alias_types.get(&key)
    }

    /// The class of a type written as tokens: an alias type reads as its
    /// base type.
    fn dt_tok(&self, ts: &[T]) -> Dt {
        self.alias_type(ts)
            .map_or_else(|| Dt::of_tokens(ts), |a| a.dt)
    }

    /// The class of a catalog column type (`base` as the catalog spells it),
    /// reading an alias type created in this file as its base type.
    fn dt_cat(&self, base: &str, args: &[u32]) -> Dt {
        if let Some(n) = self.unresolved_user_type(base, args) {
            self.unresolved_types.borrow_mut().insert(n);
            return Dt::Other;
        }
        self.dt_cat_known(base, args)
    }

    /// `dt_cat` without noting an unresolved user type.
    fn dt_cat_known(&self, base: &str, args: &[u32]) -> Dt {
        if args.is_empty() {
            let parts: Vec<String> = base.split('.').map(tsql_unquote).collect();
            let key = match parts.as_slice() {
                [n] if !KNOWN_TYPES.contains(&n.to_ascii_uppercase().as_str()) => {
                    Some(("dbo".to_string(), n.to_ascii_lowercase()))
                }
                [s, n] => Some((s.to_ascii_lowercase(), n.to_ascii_lowercase())),
                _ => None,
            };
            if let Some(a) = key.and_then(|k| self.alias_types.get(&k)) {
                return a.dt;
            }
        }
        Dt::of(base, args)
    }

    /// The name of a catalog column type (no arguments) that is neither a
    /// built-in type nor an alias type this file creates: its definition, if
    /// any, is in another file, and a conversion of this file must not
    /// guess its base type (a bit alias compared with 1 needs `= TRUE`).
    fn unresolved_user_type(&self, base: &str, args: &[u32]) -> Option<String> {
        // No type at all (a computed column) is not a user type. Db2 for i
        // keeps no alias types (`create_alias_type` refuses them) and its
        // rewrites do not read a column's base type this way.
        if self.db2() || !args.is_empty() || base.trim().is_empty() {
            return None;
        }
        let parts: Vec<String> = base.split('.').map(|p| tsql_unquote(p.trim())).collect();
        let (schema, name) = match parts.as_slice() {
            [n] => ("dbo".to_string(), n.clone()),
            [s, n] => (s.to_ascii_lowercase(), n.clone()),
            _ => return Some(parts.join(".")),
        };
        let up = name.to_ascii_uppercase();
        let builtin = KNOWN_TYPES.contains(&up.as_str())
            || [
                "ROWVERSION",
                "TIMESTAMP",
                "SQL_VARIANT",
                "HIERARCHYID",
                "GEOGRAPHY",
                "GEOMETRY",
            ]
            .contains(&up.as_str());
        if (builtin && (schema == "dbo" || schema == "sys"))
            || self
                .alias_types
                .contains_key(&(schema.clone(), name.to_ascii_lowercase()))
        {
            return None;
        }
        Some(if schema == "dbo" {
            name
        } else {
            format!("{schema}.{name}")
        })
    }

    fn create_schema(&mut self, ts: &[T]) -> R<String> {
        let s = sig(ts);
        let body: Vec<usize> = s
            .iter()
            .copied()
            .filter(|&j| ts[j].k != SEMICOLON)
            .collect();
        match body.as_slice() {
            [_, _, name] => Ok(self.expr(&ts[..=*name])),
            [_, _, name, auth, owner] if ts[*auth].is("AUTHORIZATION") => {
                if tsql_unquote(&ts[*owner].s).eq_ignore_ascii_case("dbo") {
                    self.step_ts("tsql.schema.authorization-dbo", &ts[*auth..=*owner]);
                    let text = self.pick(
                        "AUTHORIZATION dbo is dropped: PostgreSQL has no role dbo, so the schema is owned by the user running the script, which should be the database owner.",
                        "AUTHORIZATION dbo is dropped: Db2 for i has no user profile DBO, so the schema (library) is owned as the user running the script creates it.",
                    ).to_string();
                    self.note(Status::Assumptions, "ASM-SCHEMA-OWNER", &text);
                    Ok(self.expr(&ts[..=*name]))
                } else {
                    let text = format!(
                        "The schema owner {} must exist on {} and hold the privileges it holds in SQL Server.",
                        tsql_unquote(&ts[*owner].s),
                        self.to.display_name()
                    );
                    self.note(Status::Assumptions, "ASM-SCHEMA-OWNER", &text);
                    Ok(self.expr(&ts[..=*owner]))
                }
            }
            _ => no("CREATE SCHEMA with schema elements or options: no rule yet"),
        }
    }

    /// An index's `ON scheme (column)` after its column list: partitioning
    /// places rows, it does not change which rows an index holds or rejects.
    fn strip_partition_scheme(&mut self, ts: &[T]) -> Vec<T> {
        let ds = crate::tok::depths(ts);
        let mut cut = vec![false; ts.len()];
        let mut dropped = false;
        for i in 0..ts.len() {
            if ds[i] != 0 || !ts[i].is("ON") || !prev_sig(ts, i).is_some_and(|p| ts[p].k == R_PAREN)
            {
                continue;
            }
            let Some(name) = next_sig(ts, i) else {
                continue;
            };
            let Some(open) = next_sig(ts, name).filter(|&p| ts[p].k == L_PAREN) else {
                continue;
            };
            let Some(close) = matching(ts, open) else {
                continue;
            };
            cut[i..=close].iter_mut().for_each(|c| *c = true);
            self.step_ts("tsql.partition-scheme", &ts[i..=close]);
            dropped = true;
        }
        if dropped {
            self.note(Status::Converted, "tsql.partition-scheme", "The index's partition scheme (ON scheme (column)) was dropped: partitioning places rows, it does not change which rows the index holds or rejects.");
        }
        ts.iter()
            .zip(cut)
            .filter(|(_, c)| !c)
            .map(|(t, _)| t.clone())
            .collect()
    }

    /// An index's `WITH (…)` and `ON filegroup` after its filter: removed
    /// like `strip_storage` does after the column list (PostgreSQL wants
    /// WITH before WHERE, and a filegroup has no counterpart).
    fn strip_after_filter(&mut self, ts: &[T]) -> R<Vec<T>> {
        let Some(w) = find_word(ts, 0, "WHERE") else {
            return Ok(ts.to_vec());
        };
        let ds = crate::tok::depths(ts);
        let mut cut = vec![false; ts.len()];
        let mut i = w + 1;
        let mut dropped = false;
        while i < ts.len() {
            if ds[i] == 0 && ts[i].is("WITH") {
                let Some(open) = next_sig(ts, i).filter(|&p| ts[p].k == L_PAREN) else {
                    return no("index WITH option without parentheses: no rule yet");
                };
                let r = matching(ts, open).ok_or(No("unbalanced parentheses".into()))?;
                for opt in split_commas(&ts[open + 1..r]) {
                    storage_option(opt)?;
                }
                cut[i..=r].iter_mut().for_each(|c| *c = true);
                self.step_ts("tsql.storage-options", &ts[i..=r]);
                dropped = true;
                i = r + 1;
                continue;
            }
            if ds[i] == 0 && (ts[i].is("ON") || ts[i].is("FILESTREAM_ON")) {
                let nx = next_sig(ts, i).unwrap_or(i);
                if let Some(open) = next_sig(ts, nx).filter(|&p| ts[p].k == L_PAREN) {
                    let r = matching(ts, open).ok_or(No("unbalanced parentheses".into()))?;
                    cut[i..=r].iter_mut().for_each(|c| *c = true);
                    self.step_ts("tsql.storage-options", &ts[i..=r]);
                    dropped = true;
                    i = r + 1;
                    continue;
                }
                if ts[i].is("FILESTREAM_ON") {
                    return no("FILESTREAM_ON: no rule yet");
                }
                cut[i..=nx].iter_mut().for_each(|c| *c = true);
                self.step_ts("tsql.storage-options", &ts[i..=nx]);
                dropped = true;
                i = nx + 1;
                continue;
            }
            i += 1;
        }
        if dropped {
            self.note(Status::Converted, "tsql.storage-options", "Filegroup and storage options (ON [PRIMARY], WITH (…)) were dropped; they do not change results.");
        }
        Ok(ts
            .iter()
            .zip(cut)
            .filter(|(_, c)| !c)
            .map(|(t, _)| t.clone())
            .collect())
    }

    /// Removes `ON [PRIMARY]`, `TEXTIMAGE_ON x` and `WITH (…)` after the main column list.
    fn strip_storage(&mut self, ts: &[T]) -> R<Vec<T>> {
        let ds = crate::tok::depths(ts);
        let mut cut = vec![false; ts.len()];
        let mut i = 0;
        let mut dropped = false;
        while i < ts.len() {
            // After the column list, or after another storage clause (`ON
            // [PRIMARY] TEXTIMAGE_ON [PRIMARY]`).
            let after_paren = prev_sig(ts, i).is_some_and(|p| ts[p].k == R_PAREN || cut[p]);
            if ds[i] == 0 && after_paren && (ts[i].is("ON") || ts[i].is("TEXTIMAGE_ON")) {
                let mut nx = next_sig(ts, i).unwrap_or(i);
                // `ON scheme (column)`: a partition scheme with its column.
                if let Some(open) = next_sig(ts, nx).filter(|&p| ts[p].k == L_PAREN) {
                    nx = matching(ts, open).ok_or(No("unbalanced parentheses".into()))?;
                }
                cut[i..=nx].iter_mut().for_each(|c| *c = true);
                self.step_ts("tsql.storage-options", &ts[i..=nx]);
                dropped = true;
                i = nx + 1;
                continue;
            }
            if ds[i] == 0 && after_paren && ts[i].is("WITH") {
                if let Some(r) = next_sig(ts, i).and_then(|p| matching(ts, p)) {
                    let open = next_sig(ts, i).unwrap();
                    let opts = split_commas(&ts[open + 1..r]);
                    let memory = memory_optimized(&opts)?;
                    for opt in opts {
                        let o = trimmed(opt);
                        if memory
                            && o.first()
                                .is_some_and(|t| t.is("MEMORY_OPTIMIZED") || t.is("DURABILITY"))
                        {
                            continue;
                        }
                        storage_option(opt)?;
                    }
                    if memory {
                        let text = format!("The memory-optimized table (MEMORY_OPTIMIZED = ON, durable: SCHEMA_AND_DATA) becomes a plain table that keeps its rows the same way. Not the same: SQL Server runs memory-optimized tables with optimistic multi-version concurrency, so a write that conflicts with another transaction fails at once (Msg 41302 and others) and explicit transactions need SNAPSHOT isolation, where {} waits on locks; statements T-SQL does not allow on memory-optimized tables run on {}. Results are the same for code that does not depend on those errors.", self.to.display_name(), self.to.display_name());
                        self.note(Status::Assumptions, "ASM-MEMORY-OPTIMIZED", &text);
                    }
                    cut[i..=r].iter_mut().for_each(|c| *c = true);
                    self.step_ts("tsql.storage-options", &ts[i..=r]);
                    dropped = true;
                    i = r + 1;
                    continue;
                }
            }
            i += 1;
        }
        if dropped {
            self.note(Status::Converted, "tsql.storage-options", "Filegroup and storage options (ON [PRIMARY], WITH (…)) were dropped; they do not change results.");
        }
        Ok(ts
            .iter()
            .zip(cut)
            .filter(|(_, c)| !c)
            .map(|(t, _)| t.clone())
            .collect())
    }

    /// `CREATE SEQUENCE` with every bound written out: T-SQL starts an
    /// ascending sequence at the type's minimum (-2147483648 for INT), the
    /// targets at 1, so nothing is left to the target's defaults.
    fn create_sequence(&mut self, ts: &[T], rest: Vec<usize>) -> R<String> {
        let Some((&first, rest)) = rest.split_first() else {
            return no("CREATE SEQUENCE without a name");
        };
        // Name: a dotted run.
        let mut k = 0;
        let mut name_end = first;
        while rest.get(k).is_some_and(|&j| ts[j].k == DOT) {
            name_end = *rest
                .get(k + 1)
                .ok_or(No("unfinished sequence name".into()))?;
            k += 2;
        }
        let name = self.expr(&ts[first..=name_end]).trim().to_string();
        let words: Vec<&T> = rest[k..].iter().map(|&j| &ts[j]).collect();
        let mut ty = "BIGINT".to_string();
        let (mut start, mut inc, mut min, mut max) = (None, None, None, None);
        let mut cycle = false;
        let number = |w: &[&T], at: usize| -> R<(String, usize)> {
            match w.get(at..) {
                Some([op, n, ..]) if op.k == OP && op.s == "-" && n.k == NUMBER => {
                    Ok((format!("-{}", n.s), at + 2))
                }
                Some([n, ..]) if n.k == NUMBER => Ok((n.s.clone(), at + 1)),
                _ => no("CREATE SEQUENCE option without a number"),
            }
        };
        let mut i = 0;
        while i < words.len() {
            let w = words[i].up();
            match w.as_str() {
                "AS" => {
                    ty = words
                        .get(i + 1)
                        .map(|t| tsql_unquote(&t.s).to_ascii_uppercase())
                        .unwrap_or_default();
                    i += 2;
                }
                "START" | "INCREMENT" => {
                    let (n, next) = number(&words, i + 2)?;
                    if w == "START" {
                        start = Some(n)
                    } else {
                        inc = Some(n)
                    }
                    i = next;
                }
                "MINVALUE" | "MAXVALUE" => {
                    let (n, next) = number(&words, i + 1)?;
                    if w == "MINVALUE" {
                        min = Some(n)
                    } else {
                        max = Some(n)
                    }
                    i = next;
                }
                "NO" if words.get(i + 1).is_some_and(|t| {
                    t.is("MINVALUE") || t.is("MAXVALUE") || t.is("CYCLE") || t.is("CACHE")
                }) =>
                {
                    i += 2
                }
                "CYCLE" => {
                    cycle = true;
                    i += 1;
                }
                "CACHE" => {
                    i += 1;
                    if words.get(i).is_some_and(|t| t.k == NUMBER) {
                        i += 1;
                    }
                }
                _ if words[i].k == SEMICOLON => i += 1,
                _ => {
                    return no(format!(
                        "CREATE SEQUENCE option {}: no rule yet",
                        words[i].s
                    ))
                }
            }
        }
        let (target, lo, hi) = match ty.as_str() {
            "INT" | "INTEGER" => ("INTEGER", "-2147483648", "2147483647"),
            "BIGINT" => ("BIGINT", "-9223372036854775808", "9223372036854775807"),
            "SMALLINT" => ("SMALLINT", "-32768", "32767"),
            "TINYINT" => ("SMALLINT", "0", "255"),
            _ => return no(format!("CREATE SEQUENCE AS {ty}: no rule yet")),
        };
        let inc = inc.unwrap_or_else(|| "1".into());
        let min = min.unwrap_or_else(|| lo.into());
        let max = max.unwrap_or_else(|| hi.into());
        let start = start.unwrap_or_else(|| {
            if inc.starts_with('-') {
                max.clone()
            } else {
                min.clone()
            }
        });
        let text = self.pick(
            "The cache setting is left to PostgreSQL's default (CACHE 1): a larger PostgreSQL cache is per session, so values would no longer be handed out in order across sessions.",
            "NO CACHE: Db2 for i hands out values in order, as T-SQL's server-wide cache does.",
        ).to_string();
        self.note(Status::Converted, "tsql.sequence-cache", &text);
        self.step_ts_with("tsql.sequence", ts, target);
        Ok(format!(
            "CREATE SEQUENCE {name}\n    AS {}\n    START WITH {start}\n    INCREMENT BY {inc}\n    MINVALUE {min}\n    MAXVALUE {max}\n    {}{}",
            if self.db2() { target.to_string() } else { target.to_ascii_lowercase() },
            if cycle { "CYCLE" } else { "NO CYCLE" },
            if self.db2() { "\n    NO CACHE" } else { "" }
        ))
    }

    fn create_table(&mut self, ts: &[T]) -> R<String> {
        let (temporal, ts) = if ts
            .iter()
            .any(|t| t.is("SYSTEM_TIME") || t.is("SYSTEM_VERSIONING"))
        {
            if ts.iter().any(|t| t.is("MEMORY_OPTIMIZED")) && !self.db2() {
                return no("system-versioned table with MEMORY_OPTIMIZED: the versioning rule was checked on disk-based tables only; no rule yet");
            }
            let (t, ts) = self.temporal(ts)?;
            (Some(t), ts)
        } else {
            let name_t: Vec<T> = ts
                .iter()
                .take_while(|t| t.k != L_PAREN)
                .skip_while(|t| !t.is("TABLE"))
                .skip(1)
                .cloned()
                .collect();
            if let Some(table) = self.history_of_historyless(&name_t) {
                return no(format!("{} is the history table of {table}, converted without history (--temporal-historyless, ASM-TEMPORAL-HISTORYLESS): a plain table of that name would read as an empty history, so it is not created and reading it does not bind", self.expr(&name_t).trim()));
            }
            (None, ts.to_vec())
        };
        let ts = self.strip_storage(&ts)?;
        self.seq_defaults.clear();
        let open = ts
            .iter()
            .position(|t| t.k == L_PAREN)
            .ok_or(No("CREATE TABLE without columns".into()))?;
        let close = matching(&ts, open).ok_or(No("unbalanced parentheses".into()))?;
        // SQL Server takes one trailing comma after an item of the column
        // list (a script generator may write it); it is not an item itself.
        // After `(` or another comma there is no item, and the empty items
        // are refused below.
        let list_end = match (open + 1..close).rev().find(|&j| ts[j].sig()) {
            Some(j)
                if ts[j].k == COMMA
                    && prev_sig(&ts, j).is_some_and(|p| p > open && ts[p].k != COMMA) =>
            {
                j
            }
            _ => close,
        };
        let name_t: Vec<T> = ts[..open]
            .iter()
            .skip_while(|t| !t.is("TABLE"))
            .skip(1)
            .cloned()
            .collect();
        let temp = name_t.iter().any(|t| t.s.starts_with('#'));
        let name = self.expr(&name_t).trim().to_string();
        let mut cols = Vec::new();
        let pk = if self.db2() {
            primary_key_columns(&ts[open + 1..list_end])
        } else {
            Vec::new()
        };
        self.table_cols = split_commas(&ts[open + 1..list_end])
            .iter()
            .filter_map(|item| {
                let &f = sig(item).first()?;
                (!constraint_item(&item[f]) && !item[f].is("INDEX"))
                    .then(|| tsql_unquote(&item[f].s).to_ascii_lowercase())
            })
            .collect();
        self.table_items = split_commas(&ts[open + 1..list_end])
            .into_iter()
            .map(<[T]>::to_vec)
            .collect();
        let mut names = Vec::new();
        let mut indexes = Vec::new();
        for item in split_commas(&ts[open + 1..list_end]) {
            if sig(item).first().is_some_and(|&f| item[f].is("INDEX")) && !temp {
                // `INDEX name CLUSTERED COLUMNSTORE` only stores the rows
                // column by column: no key, no order, nothing enforced.
                let words: Vec<&T> = sig(item).into_iter().map(|k| &item[k]).collect();
                if !self.db2()
                    && matches!(words.as_slice(), [_, n, c, s]
                        if matches!(n.k, IDENT | QUOTED_IDENT) && c.is("CLUSTERED") && s.is("COLUMNSTORE"))
                {
                    self.step_ts("tsql.table.columnstore", item);
                    self.left_out_indexes
                        .push(tsql_unquote(&words[1].s).to_ascii_lowercase());
                    self.note(Status::Converted, "tsql.table.columnstore", &format!(
                        "The clustered columnstore index {} is left out: PostgreSQL has no columnstore storage, and the index has no key, orders nothing and enforces nothing, so no result depends on it. Statements that name the index (a comment on it, ALTER INDEX) have no counterpart.",
                        words[1].s
                    ));
                    continue;
                }
                indexes.push(self.inline_index(item, &name_t)?);
                continue;
            }
            let col = self.table_item(item, &pk)?;
            if let Some(&f) = sig(item).first().filter(|&&f| !constraint_item(&item[f])) {
                names.push((
                    tsql_unquote(&item[f].s),
                    self.expr(&item[f..=f]).trim().to_string(),
                ));
            }
            cols.push(col);
        }
        if temp {
            if let Some(&n) = sig(&name_t).first() {
                self.own_table(&name_t[n].s.clone(), &ts[open + 1..list_end]);
            }
        }
        let tail = self.expr(&ts[close + 1..]);
        if let Some(t) = temporal.filter(|t| !t.historyless) {
            let table = Ok(format!(
                "CREATE TABLE {name} ({}\n){}",
                cols.join(","),
                tail.trim_end()
            ));
            let versioning = self.versioning(&t, &name, &name_t, &names)?;
            let indexes: String = indexes.iter().map(|i| format!(";\n\n{i}")).collect();
            return table.map(|t| format!("{t};\n\n{versioning}{indexes}"));
        }
        if temp {
            let how = self.pick("temp", "declare-global-temporary");
            self.step_ts_with("tsql.table.temp", &ts[..open], how);
        }
        let triggers = self.sequence_default_triggers(&name, temp)?;
        if temp && self.db2() {
            // LOGGED: a rollback undoes the rows, as for a #temp table.
            return Ok(format!(
                "DECLARE GLOBAL TEMPORARY TABLE {name} ({}\n) ON COMMIT PRESERVE ROWS LOGGED WITH REPLACE{}",
                cols.join(","),
                tail.trim_end()
            ));
        }
        let indexes: String = indexes.iter().map(|i| format!(";\n\n{i}")).collect();
        Ok(format!(
            "CREATE {}TABLE {name} ({}\n){}{triggers}{indexes}",
            if temp { "TEMP " } else { "" },
            cols.join(","),
            tail.trim_end()
        ))
    }

    /// An index declared in CREATE TABLE (`INDEX ix [UNIQUE] [CLUSTERED |
    /// NONCLUSTERED] (cols) …`), converted as the CREATE INDEX that declares
    /// the same index after the table.
    fn inline_index(&mut self, item: &[T], table: &[T]) -> R<String> {
        let it = trimmed(item);
        let s = sig(it);
        let name = *s.get(1).ok_or(No("inline INDEX without a name".into()))?;
        let mut k = 2;
        let mut words = Vec::new();
        while let Some(&j) = s.get(k) {
            if !it[j].is("UNIQUE")
                && !it[j].is("CLUSTERED")
                && !it[j].is("NONCLUSTERED")
                && !it[j].is("COLUMNSTORE")
                && !it[j].is("HASH")
            {
                break;
            }
            if it[j].is("HASH") {
                return no("inline HASH index: no rule yet (create a plain index after review)");
            }
            words.push(it[j].clone());
            k += 1;
        }
        let at = it[s[0]].pos.0;
        let made = |w: &str| T::made(IDENT, w, at, "tsql.table.inline-index");
        let space = || T::made(WHITESPACE, " ", at, "tsql.table.inline-index");
        let mut ts = vec![made("CREATE")];
        for w in &words {
            ts.push(space());
            ts.push(w.clone());
        }
        ts.extend([
            space(),
            made("INDEX"),
            space(),
            it[name].clone(),
            space(),
            made("ON"),
            space(),
        ]);
        ts.extend(trimmed(table).iter().cloned());
        ts.push(space());
        if let Some(&rest) = s.get(k) {
            ts.extend(it[rest..].iter().cloned());
        }
        let w1 = words
            .first()
            .map(|w| w.up())
            .unwrap_or_else(|| "INDEX".into());
        let index = self.create_index(ts, &w1)?;
        self.step_ts("tsql.table.inline-index", it);
        self.note(Status::Converted, "tsql.table.inline-index", "The index declared in CREATE TABLE is created by a CREATE INDEX after the table: the same index.");
        Ok(index)
    }

    /// Db2 for i: one BEFORE INSERT trigger per column whose T-SQL default
    /// is `NEXT VALUE FOR seq` (`column_def` only takes NOT NULL columns),
    /// as statements to follow the CREATE TABLE.
    fn sequence_default_triggers(&mut self, table: &str, temp: bool) -> R<String> {
        if self.seq_defaults.is_empty() {
            return Ok(String::new());
        }
        if temp {
            return no("column DEFAULT NEXT VALUE FOR in a temporary table: Db2 for i takes no NEXT VALUE in a default, and a declared temporary table can have no trigger");
        }
        let parts = split_name(table);
        let (schema, bare) = match &parts[..] {
            [t] => (None, t.as_str()),
            [s, t] => (Some(s.as_str()), t.as_str()),
            _ => {
                return no(format!(
                    "column DEFAULT NEXT VALUE FOR in table {table}: no rule for a three-part name"
                ))
            }
        };
        let mut out = String::new();
        for (col, seq) in std::mem::take(&mut self.seq_defaults) {
            let raw = format!("{}_{}_NEXT", unquote_db2(bare), unquote_db2(&col));
            let mut trig: String = raw
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            if !trig.starts_with(|c: char| c.is_ascii_alphabetic()) {
                trig.insert_str(0, "T_");
            }
            if trig.len() > 128 {
                return no(format!("column DEFAULT NEXT VALUE FOR on {col}: the trigger name {trig} is longer than 128 characters"));
            }
            let trig = match schema {
                Some(s) => format!("{s}.{trig}"),
                None => trig,
            };
            out.push_str(&format!(
                ";\n\nCREATE TRIGGER {trig}\n    NO CASCADE BEFORE INSERT ON {table}\n    REFERENCING NEW AS N\n    FOR EACH ROW MODE DB2SQL\n    WHEN (N.{col} IS NULL)\n    SET N.{col} = NEXT VALUE FOR {seq}"
            ));
            self.note(Status::Assumptions, "ASM-SEQUENCE-DEFAULT-TRIGGER", &format!("Db2 for i takes no NEXT VALUE in a column default, so the trigger {trig} sets {col} to NEXT VALUE FOR {seq} when an INSERT leaves it out: one value per row, and none taken when the INSERT gives one, as T-SQL's default. Not the same: an INSERT that writes NULL into {col} fails in T-SQL and gets the next value here; the default's constraint name is gone, so ALTER TABLE … DROP CONSTRAINT of it becomes DROP TRIGGER {trig}."));
        }
        self.note(Status::Assumptions, "ASM-FACT-V34", "A Db2 for i BEFORE INSERT trigger can set a NOT NULL column that the INSERT leaves out (no default) from NEXT VALUE FOR, once per row of a multi-row INSERT, INSERT … SELECT and MERGE … INSERT, before the NOT NULL check (fact V34, not checked on a real system).");
        Ok(out)
    }

    /// One column definition or table constraint, keeping its leading layout.
    /// `pk`: (Db2) columns of a table-level PRIMARY KEY, which Db2 wants NOT NULL.
    fn table_item(&mut self, item: &[T], pk: &[String]) -> R<String> {
        let lead: String = item
            .iter()
            .take_while(|t| !t.sig())
            .map(|t| t.s.clone())
            .collect();
        let lead = if lead.contains('\n') {
            format!("\n{}", lead.rsplit('\n').next().unwrap_or(""))
        } else {
            "\n    ".to_string()
        };
        let it = trimmed(item);
        let Some(first) = it.first() else {
            // `(a INT,, b INT)`, `(,)`: one trailing comma after an item is
            // dropped by `create_table`; any other empty item is refused
            // rather than guessing what the targets make of it.
            return no("empty item in the column list (a stray comma)");
        };
        if constraint_item(first) {
            return Ok(format!("{lead}{}", self.constraint_def(it)?));
        }
        if first.is("INDEX") {
            return no(
                "inline INDEX in CREATE TABLE: create the index with a separate CREATE INDEX",
            );
        }
        let pk_col = pk.contains(&tsql_unquote(&first.s).to_ascii_lowercase());
        Ok(format!("{lead}{}", self.column_def(it, pk_col)?))
    }

    /// A table constraint (`[CONSTRAINT n] PRIMARY KEY CLUSTERED (a ASC)`)
    /// without what only shapes the key's index: CLUSTERED / NONCLUSTERED
    /// and a sort order in the key's column list.
    fn constraint_def(&mut self, it: &[T]) -> R<String> {
        let saved = self.in_table_check;
        self.in_table_check = it.iter().any(|t| t.is("CHECK"));
        let r = self.constraint_def_inner(it);
        self.in_table_check = saved;
        r
    }

    fn constraint_def_inner(&mut self, it: &[T]) -> R<String> {
        // The key's index: storage options (not IGNORE_DUP_KEY = ON, which
        // changes what the key accepts), a filegroup or a partition scheme.
        let it = &self.strip_constraint_storage(it)?;
        let ds = crate::tok::depths(it);
        // PRIMARY KEY (a ASC): the targets take no sort order in a key's
        // column list. The order only shapes the key's index.
        let key = it.iter().any(|t| t.is("PRIMARY") || t.is("UNIQUE"));
        let order = |j: usize| key && ds[j] == 1 && (it[j].is("ASC") || it[j].is("DESC"));
        if (0..it.len()).any(|j| order(j) && it[j].is("DESC")) {
            let text = self.pick(
                "DESC in a key's column list was dropped: PostgreSQL keys take no sort order. Results are the same; only the key's index is built ascending.",
                "DESC in a key's column list was dropped: Db2 for i keys take no sort order. Results are the same; only the key's index is built ascending.",
            ).to_string();
            self.note(Status::Converted, "tsql.key-order", &text);
        }
        for j in 0..it.len() {
            if it[j].is("CLUSTERED") || it[j].is("NONCLUSTERED") {
                self.step_ts("tsql.index.clustered", &it[j..=j]);
            } else if order(j) {
                self.step_ts("tsql.key-order", &it[j..=j]);
            }
        }
        let kept: Vec<T> = (0..it.len())
            .filter(|&j| {
                let t = &it[j];
                let before_order = !t.sig() && next_sig(it, j).is_some_and(order);
                !(t.is("CLUSTERED") || t.is("NONCLUSTERED") || order(j) || before_order)
            })
            .map(|j| it[j].clone())
            .collect();
        // T-SQL's unique constraint holds one NULL (NULLs are equal keys);
        // PostgreSQL's holds any number unless NULLS NOT DISTINCT.
        let kept = match unique_at(&kept).filter(|_| !self.db2()) {
            Some(u) => {
                self.note(Status::Converted, "tsql.unique-nulls", "UNIQUE constraint gets NULLS NOT DISTINCT: in T-SQL a unique constraint treats NULLs as equal keys, so it holds one row with NULL, as NULLS NOT DISTINCT does.");
                let pos = kept[u].pos.1;
                const RULE: &str = "tsql.index.nulls-not-distinct";
                let mut out = kept[..=u].to_vec();
                for w in ["NULLS", "NOT", "DISTINCT"] {
                    out.push(T::made(WHITESPACE, " ", pos, RULE));
                    out.push(T::made(IDENT, w, pos, RULE));
                }
                if kept.get(u + 1).is_some_and(|t| t.k != WHITESPACE) {
                    out.push(T::made(WHITESPACE, " ", pos, RULE));
                }
                out.extend(kept[u + 1..].iter().cloned());
                out
            }
            None => kept,
        };
        Ok(collapse_spaces(&self.expr(&kept)))
    }

    /// A table constraint's `WITH (…)` storage options and `ON filegroup` /
    /// `ON scheme (column)`, removed (`ON DELETE` / `ON UPDATE` stay).
    fn strip_constraint_storage(&mut self, it: &[T]) -> R<Vec<T>> {
        let ds = crate::tok::depths(it);
        let mut cut = vec![false; it.len()];
        let mut dropped = false;
        let mut i = 0;
        while i < it.len() {
            if ds[i] != 0 {
                i += 1;
                continue;
            }
            if it[i].is("WITH") {
                let open = next_sig(it, i).filter(|&p| it[p].k == L_PAREN).ok_or(No(
                    "constraint WITH option without parentheses: no rule yet".into(),
                ))?;
                let r = matching(it, open).ok_or(No("unbalanced parentheses".into()))?;
                for opt in split_commas(&it[open + 1..r]) {
                    storage_option(opt)?;
                }
                cut[i..=r].iter_mut().for_each(|c| *c = true);
                self.step_ts("tsql.storage-options", &it[i..=r]);
                dropped = true;
                i = r + 1;
                continue;
            }
            let action = next_sig(it, i).is_some_and(|k| it[k].is("DELETE") || it[k].is("UPDATE"));
            if it[i].is("ON") && !action {
                let name = next_sig(it, i).ok_or(No("ON without a filegroup".into()))?;
                let end = match next_sig(it, name).filter(|&p| it[p].k == L_PAREN) {
                    Some(open) => matching(it, open).ok_or(No("unbalanced parentheses".into()))?,
                    None => name,
                };
                cut[i..=end].iter_mut().for_each(|c| *c = true);
                self.step_ts("tsql.storage-options", &it[i..=end]);
                dropped = true;
                i = end + 1;
                continue;
            }
            i += 1;
        }
        if dropped {
            self.note(Status::Converted, "tsql.storage-options", "Filegroup, partition scheme and storage options of a key (ON [PRIMARY], ON scheme (column), WITH (…)) were dropped; they place rows and shape the key's index, they do not change results.");
        }
        Ok(it
            .iter()
            .zip(cut)
            .filter(|(_, c)| !c)
            .map(|(t, _)| t.clone())
            .collect())
    }

    /// `pk_col`: (Db2) the column is in a table-level PRIMARY KEY.
    fn column_def(&mut self, it: &[T], pk_col: bool) -> R<String> {
        let s = sig(it);
        let name = self.expr(&it[s[0]..=s[0]]);
        let Some(&ty_at) = s.get(1) else {
            return no("column without a type");
        };
        if it[ty_at].is("AS") {
            if self.db2() {
                return no("computed column: Db2 for i has no generated expression columns; use a view or a trigger");
            }
            return self.computed_column(it, ty_at);
        }
        // A qualified type name (`sys.geography`, `dbo.Phone`) is one type.
        let mut name_end = ty_at;
        while let Some(d) = next_sig(it, name_end).filter(|&d| it[d].k == DOT) {
            name_end = next_sig(it, d).ok_or(No("unfinished type name".into()))?;
        }
        let ty_end = if next_sig(it, name_end).is_some_and(|j| it[j].k == L_PAREN) {
            matching(it, next_sig(it, name_end).unwrap()).ok_or(No("unbalanced type".into()))?
        } else {
            name_end
        };
        let (ty, _, _) = self.ty(&it[ty_at..=ty_end])?;
        let mut rest: Vec<T> = Vec::new();
        let mut gen = String::new();
        let mut seq_default = false;
        let mut j = ty_end + 1;
        while j < it.len() {
            let t = &it[j];
            if t.is("IDENTITY") {
                let at_identity = j;
                let mut seed = ("1".to_string(), "1".to_string());
                if let Some(p) = next_sig(it, j).filter(|&p| it[p].k == L_PAREN) {
                    let r = matching(it, p).ok_or(No("unbalanced IDENTITY".into()))?;
                    let a = split_commas(&it[p + 1..r]);
                    if a.len() == 2 {
                        seed = (self.expr(a[0]).trim().into(), self.expr(a[1]).trim().into());
                    }
                    j = r + 1;
                } else {
                    j += 1;
                }
                gen = format!(
                    " GENERATED ALWAYS AS IDENTITY (START WITH {} INCREMENT BY {})",
                    seed.0, seed.1
                );
                self.step_ts("tsql.table.identity", &it[at_identity..j]);
                self.note(Status::Assumptions, "ASM-IDENTITY", "IDENTITY becomes GENERATED ALWAYS AS IDENTITY: explicit values need OVERRIDING SYSTEM VALUE, as T-SQL needs IDENTITY_INSERT. Values used by rolled-back inserts are lost in both.");
                continue;
            }
            if t.is("CLUSTERED") || t.is("NONCLUSTERED") || t.is("ROWGUIDCOL") {
                self.step_ts("tsql.table.column-option-dropped", &it[j..=j]);
                j += 1;
                continue;
            }
            if t.is("COLLATE") {
                // DATABASE_DEFAULT names no collation of its own: the column
                // has the database's default, as every converted PostgreSQL
                // column without a COLLATE clause has.
                if let Some(name) =
                    next_sig(it, j).filter(|&p| !self.db2() && it[p].is("DATABASE_DEFAULT"))
                {
                    self.step_ts("tsql.table.collate-database-default", &it[j..=name]);
                    j = name + 1;
                    continue;
                }
                return no(self.pick(
                    "column COLLATE: choose a PostgreSQL collation (a nondeterministic ICU collation for case-insensitive)",
                    "column COLLATE: Db2 for i compares by the program's sort sequence (SRTSEQ), not per column",
                ));
            }
            // A column's UNIQUE holds one NULL in T-SQL, as a table
            // constraint's does (`constraint_def_inner`).
            if t.is("UNIQUE") && !self.db2() {
                const RULE: &str = "tsql.index.nulls-not-distinct";
                self.note(Status::Converted, "tsql.unique-nulls", "UNIQUE constraint gets NULLS NOT DISTINCT: in T-SQL a unique constraint treats NULLs as equal keys, so it holds one row with NULL, as NULLS NOT DISTINCT does.");
                rest.push(t.clone());
                for w in ["NULLS", "NOT", "DISTINCT"] {
                    rest.push(T::made(WHITESPACE, " ", t.pos.1, RULE));
                    rest.push(T::made(IDENT, w, t.pos.1, RULE));
                }
                j += 1;
                continue;
            }
            if t.is("DEFAULT") && self.db2() {
                // Db2 defaults are constants or special registers, unparenthesised.
                let v = next_sig(it, j).ok_or(No("DEFAULT without a value".into()))?;
                let call = next_sig(it, v).filter(|&p| it[v].k == IDENT && it[p].k == L_PAREN);
                let end = match call {
                    Some(p) => matching(it, p).ok_or(No("unbalanced DEFAULT".into()))?,
                    None if it[v].k == L_PAREN => {
                        matching(it, v).ok_or(No("unbalanced DEFAULT".into()))?
                    }
                    None => v,
                };
                let mut inner = trimmed(&it[v..=end]);
                while inner.len() > 2
                    && inner[0].k == L_PAREN
                    && matching(inner, 0) == Some(inner.len() - 1)
                {
                    inner = trimmed(&inner[1..inner.len() - 1]);
                }
                let val = self.expr(inner).trim().to_string();
                if let Some(seq) = next_value_name(inner) {
                    // Db2 for i takes no NEXT VALUE in a default: a BEFORE
                    // INSERT trigger fills the column (`create_table`). The
                    // default's constraint name goes with it.
                    let s = sig(&rest);
                    if s.len() >= 2 && rest[s[s.len() - 2]].is("CONSTRAINT") {
                        rest.truncate(s[s.len() - 2]);
                    }
                    let seq = self.expr(seq).trim().to_string();
                    self.step_ts("tsql.table.sequence-default-trigger", &it[j..=end]);
                    self.seq_defaults.push((name.trim().to_string(), seq));
                    seq_default = true;
                    j = end + 1;
                    continue;
                }
                let constant = match inner {
                    [x] => matches!(x.k, NUMBER | STRING) || x.is("NULL"),
                    [m, x] => m.k == OP && m.s == "-" && x.k == NUMBER,
                    _ => false,
                };
                if !constant && val != "CURRENT TIMESTAMP" {
                    return no(format!("column DEFAULT {val}: Db2 for i defaults must be constants or special registers such as CURRENT TIMESTAMP; set the value in the INSERT or with a trigger"));
                }
                // Already converted: a token the expression walk copies as is.
                rest.push(T::made(
                    NUMBER,
                    format!("DEFAULT {val}"),
                    t.pos.0,
                    "tsql.table.column-default",
                ));
                j = end + 1;
                continue;
            }
            rest.push(t.clone());
            j += 1;
        }
        // A column of an alias type that spells neither NULL nor NOT NULL
        // takes the nullability the type was created with.
        let inherited = self
            .alias_type(&it[ty_at..=ty_end])
            .and_then(|a| a.not_null);
        let spells_null = {
            let ds = crate::tok::depths(&rest);
            let top: Vec<usize> = sig(&rest).into_iter().filter(|&k| ds[k] == 0).collect();
            top.iter()
                .enumerate()
                .any(|(n, &k)| rest[k].is("NULL") && !(n > 0 && rest[top[n - 1]].is("DEFAULT")))
        };
        let inherit_not_null = inherited == Some(true) && !spells_null;
        // NOT NULL or a PRIMARY KEY of the column itself (not inside CHECK).
        let not_null = pk_col || inherit_not_null || {
            let ds = crate::tok::depths(&rest);
            let top: Vec<usize> = sig(&rest).into_iter().filter(|&k| ds[k] == 0).collect();
            top.windows(2).any(|w| {
                (rest[w[0]].is("NOT") && rest[w[1]].is("NULL"))
                    || (rest[w[0]].is("PRIMARY") && rest[w[1]].is("KEY"))
            })
        };
        let mut rest = collapse_spaces(&self.expr(&rest));
        if self.db2()
            && (pk_col || rest.to_ascii_uppercase().contains("PRIMARY KEY"))
            && !rest.to_ascii_uppercase().contains("NOT NULL")
        {
            // T-SQL makes primary key columns NOT NULL; Db2 wants it written.
            self.step_ts("tsql.table.primary-key-not-null", it);
            rest = format!("NOT NULL {}", rest.trim());
        }
        if inherit_not_null {
            self.step_ts("tsql.table.alias-not-null", it);
            rest = format!("{} NOT NULL", rest.trim());
        }
        if seq_default && !not_null {
            // A NULL written into the column stays NULL in T-SQL; the trigger
            // would replace it with the next value.
            return no(format!("column DEFAULT NEXT VALUE FOR on the nullable column {}: Db2 for i takes no NEXT VALUE in a default, and a trigger cannot tell a NULL written into the column from a column left out", name.trim()));
        }
        if ty == "boolean"
            || self
                .alias_type(&it[ty_at..=ty_end])
                .is_some_and(|a| a.dt == Dt::Bit)
        {
            let b = bits::bool_default(&rest);
            if b != rest {
                self.step_ts("tsql.bit.boolean-default", it);
            }
            rest = b;
        }
        let rest = rest.trim();
        Ok(format!(
            "{name} {ty}{gen}{}{rest}",
            if rest.is_empty() { "" } else { " " }
        ))
    }

    /// PostgreSQL: a computed column `c AS (expr) [PERSISTED] [NOT NULL]`
    /// becomes `c type GENERATED ALWAYS AS (expr) STORED`. Only for
    /// expressions whose value and type are exact: a CASE over the row's
    /// own columns tested with IS [NOT] NULL, AND, OR, NOT, whose every
    /// result is a bit constant (`CONVERT(bit, 0)`, `CAST(1 AS bit)`).
    /// Such an expression is deterministic, so computing it when the row is
    /// written (STORED) gives what T-SQL computes when it is read.
    fn computed_column(&mut self, it: &[T], as_at: usize) -> R<String> {
        const REASON: &str =
            "computed column: use GENERATED ALWAYS AS (…) STORED after checking the expression";
        let s = sig(it);
        let name = self.expr(&it[s[0]..=s[0]]);
        let first = next_sig(it, as_at).ok_or(No(REASON.into()))?;
        // `AS expr`: the parentheses are optional in T-SQL; the expression
        // runs to PERSISTED or the end of the column. Read as `AS (expr)`.
        let bare;
        // `AS (a + 1) * b` starts with a parenthesis too: the parenthesised
        // form ends at the matching one, followed by nothing or PERSISTED.
        let wrapped = it[first].k == L_PAREN
            && matching(it, first)
                .is_some_and(|c| next_sig(it, c).map_or(true, |n| it[n].is("PERSISTED")));
        let (it, open, close) = if wrapped {
            let close = matching(it, first).ok_or(No("unbalanced computed column".into()))?;
            (it, first, close)
        } else {
            let mut end = it.len();
            let mut depth = 0i32;
            for (k, t) in it.iter().enumerate().skip(first) {
                match t.k {
                    L_PAREN => depth += 1,
                    R_PAREN => depth -= 1,
                    _ if depth == 0 && t.is("PERSISTED") => {
                        end = k;
                        break;
                    }
                    _ => {}
                }
            }
            let mut v: Vec<T> = it[..as_at + 1].to_vec();
            v.push(T::made(
                L_PAREN,
                "(",
                it[as_at].pos.0,
                "tsql.table.computed-arith",
            ));
            v.extend(it[as_at + 1..end].iter().cloned());
            v.push(T::made(
                R_PAREN,
                ")",
                it[as_at].pos.0,
                "tsql.table.computed-arith",
            ));
            let close = v.len() - 1;
            v.extend(it[end..].iter().cloned());
            bare = v;
            (&bare[..], as_at + 1, close)
        };
        // After the expression: PERSISTED, then NULL or NOT NULL, and nothing else.
        let after: Vec<&T> = sig(&it[close + 1..])
            .into_iter()
            .map(|k| &it[close + 1 + k])
            .collect();
        let (persisted, not_null) = match after.as_slice() {
            [] => (false, false),
            [p] if p.is("PERSISTED") => (true, false),
            [p, n] if p.is("PERSISTED") && n.is("NULL") => (true, false),
            [p, n, m] if p.is("PERSISTED") && n.is("NOT") && m.is("NULL") => (true, true),
            _ => {
                return no(format!(
                    "{REASON} (column options after the expression: no rule yet)"
                ))
            }
        };
        let mut e = trimmed(&it[open + 1..close]);
        while e.len() > 2 && e[0].k == L_PAREN && matching(e, 0) == Some(e.len() - 1) {
            e = trimmed(&e[1..e.len() - 1]);
        }
        if let Some((ty, expr)) = self.computed_concat(e, it[as_at].pos.0)? {
            self.step_ts("tsql.table.computed-concat", &it[as_at..]);
            self.note(Status::Assumptions, "ASM-COMPUTED-STORED", &format!(
                "A computed CONCAT column (first: {0}) becomes a STORED generated column: CONCAT reads a NULL part as an empty string, so each column part becomes COALESCE(part, ''), and the column has the type SQL Server derives for the CONCAT. T-SQL computes a column that is not PERSISTED when the row is read, PostgreSQL when the row is written; CONCAT of strings cannot fail, so both give the same value. Both refuse a value written into it. Not the same: an INSERT without a column list skips the column in T-SQL but not in PostgreSQL (the engine compares no such INSERT), and PostgreSQL accepts the keyword DEFAULT for it.",
                name.trim(),
            ));
            return Ok(format!(
                "{} {ty} GENERATED ALWAYS AS ({expr}) STORED{}",
                name.trim(),
                if not_null { " NOT NULL" } else { "" }
            ));
        }
        if let Some((ty, expr, isnull)) = self.computed_arith(e, it[as_at].pos.0, persisted)? {
            self.step_ts("tsql.table.computed-arith", &it[as_at..]);
            self.note(Status::Assumptions, "ASM-COMPUTED-STORED", &format!(
                "The computed column {0} (arithmetic over columns of the table) becomes a STORED generated column of the type SQL Server derives for it. T-SQL computes a column that is not PERSISTED when the row is read, PostgreSQL when the row is written; integer arithmetic is converted only for PERSISTED columns (SQL Server then raises an overflow error when the row is written, as PostgreSQL does), and decimal arithmetic within 38 digits cannot overflow. Both refuse a value written into it. Not the same: an INSERT without a column list skips the column in T-SQL but not in PostgreSQL (the engine compares no such INSERT), and PostgreSQL accepts the keyword DEFAULT for it.",
                name.trim(),
            ));
            return Ok(format!(
                "{} {ty} GENERATED ALWAYS AS ({expr}) STORED{}",
                name.trim(),
                if not_null || isnull { " NOT NULL" } else { "" }
            ));
        }
        if let Some((ty, expr, json)) = self.computed_iso126(e, it[as_at].pos.0)? {
            self.step_ts("tsql.table.computed-iso126", &it[as_at..]);
            self.note(Status::Assumptions, "ASM-ISO126-VALUES", &format!(
                "The computed column {0} becomes a STORED generated column that reads the text the way TRY_CONVERT(datetime2, …, 126) does, with plain immutable functions (a cast from text to timestamp is not immutable, so a generated column cannot use it): yyyy-mm-ddThh:mi:ss with an optional '.' and 1 to 7 digits gives that date and time when it is valid, anything else NULL. The same value for strings of that form, and for the strings SQL Server rejects too (ASM-ISO126-VALUES: SQL Server also reads a date alone, blanks, a bare year, month names, a space for the T, AM/PM and offsets, which become NULL here); a 7th fraction digit is cut (ASM-FRACTIONAL-SECONDS).{1} {2} Both refuse a value written into the column. Not the same: an INSERT without a column list skips {0} in T-SQL but not in PostgreSQL (the engine compares no such INSERT), and PostgreSQL accepts the keyword DEFAULT for it.",
                name.trim(),
                if json { " The JSON_VALUE inside reads as ->>: the pattern test rejects the object and array text and the strings over 4,000 characters that JSON_VALUE reads as NULL (ASM-JSON-PATH-VALUES)." } else { "" },
                if persisted { "T-SQL stores it too (PERSISTED)." } else { "T-SQL computes it when the row is read, PostgreSQL when the row is written." }
            ));
            if json {
                self.note(Status::Assumptions, "ASM-JSON-PATH-VALUES", "The JSON documents read are valid JSON objects or arrays without duplicate keys, keys written with escapes, or \\u0000 and unpaired surrogate escapes.");
            }
            return Ok(format!(
                "{} {ty} GENERATED ALWAYS AS ({expr}) STORED{}",
                name.trim(),
                if not_null { " NOT NULL" } else { "" }
            ));
        }
        if let Some((ty, expr)) = self.computed_json(e, it[as_at].pos.0)? {
            self.step_ts("tsql.table.computed-json", &it[as_at..]);
            self.note(Status::Assumptions, "ASM-JSON-PATH-VALUES", &format!(
                "The computed column {0} becomes a STORED generated column that reads the key with PostgreSQL's json operators: json_typeof tells a value (JSON_VALUE) from an object or array (JSON_QUERY), and the other kind gives NULL, as SQL Server's lax mode does. The json type keeps the text as written, so fragments and numbers read the same. The same value only for documents that are valid JSON objects or arrays without duplicate keys, keys written with escapes, \\u0000 or unpaired surrogate escapes, and for JSON_VALUE strings of at most 4,000 characters (ASM-JSON-PATH-VALUES). {1} Both refuse a value written into the column. Not the same: an INSERT without a column list skips {0} in T-SQL but not in PostgreSQL (the engine compares no such INSERT), and PostgreSQL accepts the keyword DEFAULT for it.",
                name.trim(),
                if persisted { "T-SQL stores it too (PERSISTED)." } else { "T-SQL computes it when the row is read, PostgreSQL when the row is written." }
            ));
            return Ok(format!(
                "{} {ty} GENERATED ALWAYS AS ({expr}) STORED{}",
                name.trim(),
                if not_null { " NOT NULL" } else { "" }
            ));
        }
        let es = sig(e);
        if es.len() < 2 || !e[es[0]].is("CASE") || !e[*es.last().unwrap()].is("END") {
            return no(format!(
                "{REASON} (only a CASE whose results are bit constants has a rule yet)"
            ));
        }
        // Every word and the type of every result.
        const WORDS: [&str; 10] = [
            "CASE", "WHEN", "THEN", "ELSE", "END", "IS", "NOT", "NULL", "AND", "OR",
        ];
        let mut k = 0;
        let mut results = 0;
        let mut expect_result = false;
        while k < es.len() {
            let t = &e[es[k]];
            if expect_result {
                // One bit constant, perhaps in parentheses.
                let mut a = es[k];
                let mut depth = 0;
                while e[a].k == L_PAREN {
                    depth += 1;
                    a = next_sig(e, a).ok_or(No(REASON.into()))?;
                }
                let end = bit_constant(e, a).ok_or_else(|| {
                    No(format!(
                        "{REASON} (a result that is not a bit constant: no rule yet)"
                    ))
                })?;
                let mut b = end;
                for _ in 0..depth {
                    b = next_sig(e, b)
                        .filter(|&r| e[r].k == R_PAREN)
                        .ok_or(No(REASON.into()))?;
                }
                k = es.iter().position(|&x| x > b).unwrap_or(es.len());
                results += 1;
                expect_result = false;
                continue;
            }
            match t.k {
                IDENT if WORDS.iter().any(|w| t.is(w)) => {
                    if k > 0 && t.is("CASE") {
                        return no(format!("{REASON} (a nested CASE: no rule yet)"));
                    }
                    expect_result = t.is("THEN") || t.is("ELSE");
                }
                IDENT | QUOTED_IDENT
                    if !t.s.starts_with('@')
                        && next_sig(e, es[k])
                            .map_or(true, |n| e[n].k != L_PAREN && e[n].k != DOT) =>
                {
                    // A column of this table (not a niladic function such as
                    // CURRENT_TIMESTAMP).
                    if !self
                        .table_cols
                        .contains(&tsql_unquote(&t.s).to_ascii_lowercase())
                    {
                        return no(format!(
                            "{REASON} ({} is not a column of the table: no rule yet)",
                            t.s
                        ));
                    }
                }
                L_PAREN | R_PAREN => {}
                _ => return no(format!("{REASON} ({} in the expression: no rule yet)", t.s)),
            }
            k += 1;
        }
        if results == 0 {
            return no(REASON);
        }
        let bit = [T::made(
            IDENT,
            "bit",
            it[as_at].pos.0,
            "tsql.table.computed-column",
        )];
        let (ty, _, _) = self.ty(&bit)?;
        let expr = self.expr(&it[open..=close]);
        self.step_ts("tsql.table.computed-column", &it[as_at..]);
        self.note(Status::Assumptions, "ASM-COMPUTED-STORED", &format!(
            "The computed column {0} becomes a STORED generated column: {1} The values are the same, because its expression is deterministic and reads only the row's own columns, and both refuse a value written into it. Not the same: an INSERT without a column list skips {0} in T-SQL but not in PostgreSQL (the engine compares no such INSERT), and PostgreSQL accepts the keyword DEFAULT for it.",
            name.trim(),
            if persisted { "T-SQL stores it too (PERSISTED)." } else { "T-SQL computes it when the row is read, PostgreSQL when the row is written." }
        ));
        Ok(format!(
            "{} {ty} GENERATED ALWAYS AS {} STORED{}",
            name.trim(),
            expr.trim(),
            if not_null { " NOT NULL" } else { "" }
        ))
    }

    /// `CONCAT(a, b, …)` of string literals and varying-string columns of
    /// the table: the PostgreSQL type of the result SQL Server derives (the
    /// parts' lengths added up, unbounded when one is `max`) and the
    /// expression `COALESCE(col, '') || 'lit' || …`. `None` when `e` is not
    /// a CONCAT; refused when a part is anything else, or when the result
    /// is longer than 4,000 characters (SQL Server cuts it there).
    fn computed_concat(&mut self, e: &[T], at: usize) -> R<Option<(String, String)>> {
        let es = sig(e);
        let is_concat = es.len() >= 3
            && e[es[0]].is("CONCAT")
            && e[es[1]].k == L_PAREN
            && matching(e, es[1]) == Some(*es.last().unwrap());
        if !is_concat {
            return Ok(None);
        }
        const REASON: &str = "computed column: CONCAT of anything but string literals and varying-string columns of the table has no rule yet";
        let args = split_commas(&e[es[1] + 1..*es.last().unwrap()]);
        if args.len() < 2 {
            return no(REASON);
        }
        let (mut parts, mut len, mut national) = (Vec::new(), Some(0u32), false);
        for a in args {
            let a = trimmed(a);
            match a {
                [t] if t.k == STRING => {
                    let n = t.s.starts_with(['N', 'n']);
                    let body = t.s[usize::from(n)..].trim_matches('\'').replace("''", "'");
                    national |= n;
                    len = len.map(|l| l + body.encode_utf16().count() as u32);
                    parts.push(self.expr(a).trim().to_string());
                }
                [t] if matches!(t.k, IDENT | QUOTED_IDENT) && !t.s.starts_with('@') => {
                    let (n, l) = self.string_column(t).ok_or_else(|| No(REASON.into()))?;
                    national |= n;
                    len = len.zip(l).map(|(x, y)| x + y);
                    parts.push(format!("COALESCE({}, '')", self.expr(a).trim()));
                }
                _ => return no(REASON),
            }
        }
        if len.is_some_and(|l| l > 4000) {
            return no("computed column: CONCAT longer than 4,000 characters (SQL Server cuts the result there): no rule yet");
        }
        let made = |k, s: &str| T::made(k, s, at, "tsql.table.computed-concat");
        let ty = [
            made(IDENT, if national { "nvarchar" } else { "varchar" }),
            made(L_PAREN, "("),
            match len {
                Some(l) => made(NUMBER, &l.to_string()),
                None => made(IDENT, "max"),
            },
            made(R_PAREN, ")"),
        ];
        let (ty, _, _) = self.ty(&ty)?;
        Ok(Some((ty, parts.join(" || "))))
    }

    /// The type words and arguments of a column of the table being
    /// created, lower-cased (`["decimal", "(", "9", ",", "2", ")"]`).
    fn column_type_words(&self, t: &T) -> Option<Vec<String>> {
        let key = tsql_unquote(&t.s).to_ascii_lowercase();
        let item = self.table_items.iter().find(|item| {
            let s = sig(item);
            s.first().is_some_and(|&f| {
                tsql_unquote(&item[f].s).to_ascii_lowercase() == key && !constraint_item(&item[f])
            })
        })?;
        let s = sig(item);
        let mut words = vec![tsql_unquote(&item[*s.get(1)?].s).to_ascii_lowercase()];
        if s.get(2).is_some_and(|&n| item[n].k == L_PAREN) {
            for &k in &s[2..] {
                words.push(item[k].s.to_ascii_lowercase());
                if item[k].k == R_PAREN {
                    break;
                }
            }
        }
        Some(words)
    }

    /// The type of a column of the table being created, when it is an
    /// integer, `money` or `decimal(p, s)` column.
    fn column_arith(&self, t: &T) -> Option<Arith> {
        let w = self.column_type_words(t)?;
        let w: Vec<&str> = w.iter().map(String::as_str).collect();
        match w.as_slice() {
            ["smallint"] => Some(Arith::Int(16)),
            ["int"] | ["integer"] => Some(Arith::Int(32)),
            ["bigint"] => Some(Arith::Int(64)),
            ["money"] => Some(Arith::Money),
            ["decimal" | "numeric", "(", p, ",", s, ")"] => {
                Some(Arith::Dec(p.parse().ok()?, s.parse().ok()?))
            }
            _ => None,
        }
    }

    /// The type SQL Server gives an arithmetic computed column (checked in
    /// `sys.columns`, eval/builtins/2026-11-02-o/computed-types-tsql.out), for
    /// `+`, `-` and `*` over smallint, int, bigint and decimal columns of the
    /// table and int literals: the same type for equal integer types, the
    /// wider integer for different ones, decimal(p, s) by the documented
    /// rule when it stays within 38 digits; money with money or an integer is
    /// money, with a decimal a decimal. `None` for anything else: a product
    /// of two money values, smallmoney, tinyint (T-SQL's
    /// overflows at 255, PostgreSQL has no such type) and decimal literals.
    fn arith_type(&self, e: &[T], persisted: bool) -> Option<Arith> {
        let s = sig(e);
        let (ty, used) = self.arith_sum(e, &s, 0)?;
        // A chain of operations over money is left unread (the engine does
        // not prove it either): an intermediate money value may leave the
        // money range where the result does not. `MONEY_CHAINS`.
        let ops = s
            .iter()
            .filter(|&&k| e[k].k == OP && matches!(e[k].s.as_str(), "+" | "-" | "*"))
            .count();
        let money = s.iter().any(|&k| {
            matches!(e[k].k, IDENT | QUOTED_IDENT) && self.column_arith(&e[k]) == Some(Arith::Money)
        });
        if money && ops > 1 && !sqldiff_equiv::equiv::canon::MONEY_CHAINS {
            return None;
        }
        // Integer arithmetic raises its overflow error when SQL Server
        // reads a column that is not PERSISTED, but when PostgreSQL's
        // STORED column is written: only a PERSISTED column converts
        // (decimal arithmetic within 38 digits cannot overflow).
        (used == s.len()
            && !matches!(ty, Arith::Lit(_))
            && (persisted || !matches!(ty, Arith::Int(_) | Arith::Money)))
        .then_some(ty)
    }

    fn arith_sum(&self, e: &[T], s: &[usize], mut i: usize) -> Option<(Arith, usize)> {
        let (mut ty, n) = self.arith_product(e, s, i)?;
        i = n;
        while i < s.len() && e[s[i]].k == OP && matches!(e[s[i]].s.as_str(), "+" | "-") {
            let (rhs, n) = self.arith_product(e, s, i + 1)?;
            ty = Arith::combine(ty, rhs, false)?;
            i = n;
        }
        Some((ty, i))
    }

    fn arith_product(&self, e: &[T], s: &[usize], mut i: usize) -> Option<(Arith, usize)> {
        let (mut ty, n) = self.arith_atom(e, s, i)?;
        i = n;
        while i < s.len() && e[s[i]].k == OP && e[s[i]].s == "*" {
            let (rhs, n) = self.arith_atom(e, s, i + 1)?;
            ty = Arith::combine(ty, rhs, true)?;
            i = n;
        }
        Some((ty, i))
    }

    fn arith_atom(&self, e: &[T], s: &[usize], i: usize) -> Option<(Arith, usize)> {
        let t = &e[*s.get(i)?];
        match t.k {
            NUMBER => {
                let v: i64 = t.s.parse().ok()?;
                (0..=i64::from(i32::MAX))
                    .contains(&v)
                    .then(|| (Arith::Lit(v.to_string().len() as u32), i + 1))
            }
            IDENT | QUOTED_IDENT if !t.s.starts_with('@') => Some((self.column_arith(t)?, i + 1)),
            L_PAREN => {
                let (ty, n) = self.arith_sum(e, s, i + 1)?;
                (e[*s.get(n)?].k == R_PAREN).then_some((ty, n + 1))
            }
            _ => None,
        }
    }

    /// `[ISNULL(] arithmetic [, literal)]` over the table's columns: the
    /// PostgreSQL type and expression of the generated column, and whether
    /// ISNULL made it NOT NULL (ASM-ISNULL-TYPE: the fallback fits the type
    /// of the first argument, which is checked here).
    fn computed_arith(
        &mut self,
        e: &[T],
        at: usize,
        persisted: bool,
    ) -> R<Option<(String, String, bool)>> {
        let es = sig(e);
        let isnull = es.len() >= 3
            && e[es[0]].is("ISNULL")
            && e[es[1]].k == L_PAREN
            && matching(e, es[1]) == Some(*es.last().unwrap());
        let (body, fallback) = if isnull {
            let args = split_commas(&e[es[1] + 1..*es.last().unwrap()]);
            if args.len() != 2 {
                return Ok(None);
            }
            (args[0], Some(args[1]))
        } else {
            (e, None)
        };
        let Some(ty) = self.arith_type(body, persisted) else {
            return Ok(None);
        };
        // The expression must do arithmetic, not name one column.
        if sig(body).len() < 3 && !isnull {
            return Ok(None);
        }
        let mut expr = self.expr(body).trim().to_string();
        if let Some(fb) = fallback {
            let fb = trimmed(fb);
            let fit = match (sig(fb).as_slice(), ty) {
                ([k], _) if fb[*k].k == NUMBER => ty.holds(&fb[*k].s),
                _ => false,
            };
            if !fit {
                return no("computed column: the ISNULL fallback is not a number that fits the type of the first argument");
            }
            self.note(Status::Assumptions, "ASM-ISNULL-TYPE", "The ISNULL fallback fits the type of the first argument (ISNULL converts to it, COALESCE takes the wider type).");
            expr = format!("COALESCE({expr}, {})", self.expr(fb).trim());
        }
        let made = |k, s: &str| T::made(k, s, at, "tsql.table.computed-arith");
        let mut tt = vec![made(IDENT, ty.type_name())];
        if let Arith::Dec(p, s) = ty {
            tt.extend([
                made(L_PAREN, "("),
                made(NUMBER, &p.to_string()),
                made(COMMA, ","),
                made(NUMBER, &s.to_string()),
                made(R_PAREN, ")"),
            ]);
        }
        let (pg, _, _) = self.ty(&tt)?;
        Ok(Some((pg, expr, isnull)))
    }

    /// A varying-string column of the table being created:
    /// `(national, length)`, the length `None` for `max`.
    fn string_column(&self, t: &T) -> Option<(bool, Option<u32>)> {
        let key = tsql_unquote(&t.s).to_ascii_lowercase();
        let ty: Vec<T> = self.table_items.iter().find_map(|item| {
            let s = sig(item);
            let f = *s.first()?;
            (tsql_unquote(&item[f].s).to_ascii_lowercase() == key && !constraint_item(&item[f]))
                .then(|| s[1..].iter().map(|&k| item[k].clone()).collect())
        })?;
        // `nvarchar(n)`, `varchar(n)` or `… (max)`, then column options.
        let national = match tsql_unquote(&ty.first()?.s).to_ascii_lowercase().as_str() {
            "nvarchar" => true,
            "varchar" => false,
            _ => return None,
        };
        match ty.get(1..4) {
            Some([o, v, c]) if o.k == L_PAREN && c.k == R_PAREN => {
                if v.is("MAX") {
                    Some((national, None))
                } else {
                    Some((national, Some(v.s.parse::<u32>().ok()?)))
                }
            }
            _ => None,
        }
    }

    /// `JSON_QUERY(col, '$.key')` or `JSON_VALUE(col, '$.key')` of a
    /// varying-string column of the table, in lax mode: the PostgreSQL type
    /// SQL Server gives the result (`nvarchar(max)`, `nvarchar(4000)`) and
    /// the plain `json` expression that reads the same value
    /// (ASM-JSON-PATH-VALUES). `json`, not `jsonb`, keeps a fragment's text
    /// and a number's digits as written, as SQL Server returns them. `None`
    /// when `e` is neither call; refused for other paths and sources.
    fn computed_json(&mut self, e: &[T], at: usize) -> R<Option<(String, String)>> {
        let Some((query, x, key)) = self.json_call(e)? else {
            return Ok(None);
        };
        let expr = if query {
            format!("CASE WHEN json_typeof({x} -> '{key}') IN ('object', 'array') THEN CAST({x} -> '{key}' AS text) END")
        } else {
            format!("CASE WHEN json_typeof({x} -> '{key}') NOT IN ('object', 'array') THEN {x} ->> '{key}' END")
        };
        let made = |k, s: &str| T::made(k, s, at, "tsql.table.computed-json");
        let ty = [
            made(IDENT, "nvarchar"),
            made(L_PAREN, "("),
            if query {
                made(IDENT, "max")
            } else {
                made(NUMBER, "4000")
            },
            made(R_PAREN, ")"),
        ];
        let (ty, _, _) = self.ty(&ty)?;
        Ok(Some((ty, expr)))
    }

    /// `JSON_QUERY(col, '$.key')` or `JSON_VALUE(col, '$.key')` of a
    /// varying-string column of the table, lax mode, a top-level key:
    /// (whether JSON_QUERY, `CAST(col AS json)`, key). `None` when `e` is
    /// neither call; refused for other paths and sources.
    fn json_call(&mut self, e: &[T]) -> R<Option<(bool, String, String)>> {
        let es = sig(e);
        let query = match es.first().map(|&k| &e[k]) {
            Some(t) if t.is("JSON_QUERY") => true,
            Some(t) if t.is("JSON_VALUE") => false,
            _ => return Ok(None),
        };
        if !(es.len() >= 3
            && e[es[1]].k == L_PAREN
            && matching(e, es[1]) == Some(*es.last().unwrap()))
        {
            return Ok(None);
        }
        const REASON: &str = "computed column: JSON_QUERY and JSON_VALUE are converted only for a string column of the table and a lax path '$.key' to a top-level key of letters, digits and underscores";
        let args = split_commas(&e[es[1] + 1..*es.last().unwrap()]);
        let [src, path] = args.as_slice() else {
            return no(REASON);
        };
        let ([c], [p]) = (trimmed(src), trimmed(path)) else {
            return no(REASON);
        };
        if !matches!(c.k, IDENT | QUOTED_IDENT) || c.s.starts_with('@') || p.k != STRING {
            return no(REASON);
        }
        self.string_column(c).ok_or_else(|| No(REASON.into()))?;
        let body = p.s[usize::from(p.s.starts_with(['N', 'n']))..]
            .trim_matches('\'')
            .replace("''", "'");
        let key = body
            .strip_prefix("lax ")
            .unwrap_or(&body)
            .strip_prefix("$.")
            .filter(|k| {
                let mut c = k.chars();
                c.next()
                    .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
                    && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
            })
            .ok_or_else(|| No(REASON.into()))?
            .to_string();
        let x = format!("CAST({} AS json)", self.expr(trimmed(src)).trim());
        Ok(Some((query, x, key)))
    }

    /// `TRY_CONVERT(datetime2[(7)], v, 126)` of `v` a JSON_VALUE (as
    /// `json_call` takes it) or a varying-string column of the table: the
    /// PostgreSQL type of datetime2(7) and `canon::ISO126_PG` of `v`, plain
    /// immutable functions a generated column can use. A JSON_VALUE reads
    /// as `CAST(col AS json) ->> 'key'`: the pattern test of ISO126_PG
    /// rejects the object and array text and the strings over 4,000
    /// characters JSON_VALUE reads as NULL.
    fn computed_iso126(&mut self, e: &[T], at: usize) -> R<Option<(String, String, bool)>> {
        let es = sig(e);
        if !(es.len() >= 3
            && e[es[0]].is("TRY_CONVERT")
            && e[es[1]].k == L_PAREN
            && matching(e, es[1]) == Some(*es.last().unwrap()))
        {
            return Ok(None);
        }
        const REASON: &str = "computed column: TRY_CONVERT is converted only to datetime2 or datetime2(7) with style 126, of a JSON_VALUE or a string column of the table";
        let args = split_commas(&e[es[1] + 1..*es.last().unwrap()]);
        let [ty, v, style] = args.as_slice() else {
            return no(REASON);
        };
        let ty_ok = match sig(ty)
            .iter()
            .map(|&k| &ty[k])
            .collect::<Vec<_>>()
            .as_slice()
        {
            [t] => tsql_unquote(&t.s).eq_ignore_ascii_case("datetime2"),
            [t, o, n, c] => {
                tsql_unquote(&t.s).eq_ignore_ascii_case("datetime2")
                    && o.k == L_PAREN
                    && n.s == "7"
                    && c.k == R_PAREN
            }
            _ => false,
        };
        let mut st = trimmed(style);
        while st.len() > 2 && st[0].k == L_PAREN && matching(st, 0) == Some(st.len() - 1) {
            st = trimmed(&st[1..st.len() - 1]);
        }
        if !ty_ok || !matches!(st, [n] if n.s == "126") {
            return no(REASON);
        }
        let v = trimmed(v);
        let (x, json) = match self.json_call(v)? {
            Some((false, x, key)) => (format!("{x} ->> '{key}'"), true),
            Some(_) => return no(REASON),
            None => match v {
                [c] if matches!(c.k, IDENT | QUOTED_IDENT)
                    && !c.s.starts_with('@')
                    && self.string_column(c).is_some() =>
                {
                    (self.expr(v).trim().to_string(), false)
                }
                _ => return no(REASON),
            },
        };
        let made = |k, s: &str| T::made(k, s, at, "tsql.table.computed-iso126");
        let ty = [
            made(IDENT, "datetime2"),
            made(L_PAREN, "("),
            made(NUMBER, "7"),
            made(R_PAREN, ")"),
        ];
        let (ty, _, _) = self.ty(&ty)?;
        Ok(Some((
            ty,
            sqldiff_equiv::equiv::canon::pg_template(sqldiff_equiv::equiv::canon::ISO126_PG, &x),
            json,
        )))
    }

    fn alter_table(&mut self, ts: &[T]) -> R<String> {
        let ts = Self::body_toks(ts);
        if ts
            .iter()
            .any(|t| t.is("SYSTEM_VERSIONING") || t.is("SYSTEM_TIME"))
        {
            return self.alter_versioning(&ts);
        }
        let first = sig(&ts)[0];
        // The action: what follows the table name.
        let action = sig(&ts).into_iter().skip(3).find(|&k| {
            [
                "WITH", "ADD", "CHECK", "NOCHECK", "DROP", "ALTER", "SET", "ENABLE", "DISABLE",
            ]
            .iter()
            .any(|w| ts[k].is(w))
        });
        // `WITH CHECK` / `WITH NOCHECK` before ADD or CHECK CONSTRAINT: whether
        // existing rows are checked.
        let mut checked = false;
        let mut ts = ts.to_vec();
        if let Some(w) = action.filter(|&w| ts[w].is("WITH")) {
            let n = next_sig(&ts, w).ok_or(No("ALTER TABLE … WITH".into()))?;
            if ts[n].is("NOCHECK") {
                return no(self.pick(
                    "ALTER TABLE … WITH NOCHECK: the constraint does not check the rows already there; PostgreSQL's nearest is NOT VALID (FOREIGN KEY and CHECK only); no rule yet",
                    "ALTER TABLE … WITH NOCHECK: the constraint does not check the rows already there; no rule yet for Db2 for i",
                ));
            }
            let then = next_sig(&ts, n).filter(|&m| ts[m].is("ADD") || ts[m].is("CHECK"));
            if !ts[n].is("CHECK") || then.is_none() {
                return no("ALTER TABLE … WITH: no rule for this form yet");
            }
            if self.db2() {
                return no("ALTER TABLE … WITH CHECK: no rule yet for Db2 for i");
            }
            // PostgreSQL checks the rows already there when it adds a
            // constraint, as WITH CHECK asks.
            self.step_ts("tsql.table.with-check", &ts[w..=n]);
            ts.drain(w..=n);
            checked = true;
        }
        let action = action.map(|_| {
            sig(&ts)
                .into_iter()
                .skip(3)
                .find(|&k| {
                    [
                        "ADD", "CHECK", "NOCHECK", "DROP", "ALTER", "SET", "ENABLE", "DISABLE",
                    ]
                    .iter()
                    .any(|w| ts[k].is(w))
                })
                .unwrap_or(ts.len())
        });
        if let Some(act) = action.filter(|&k| k < ts.len()) {
            let head = self.expr(&ts[..act]).trim_end().to_string();
            let after = next_sig(&ts, act);
            // `CHECK CONSTRAINT name` turns a constraint on (and, after WITH
            // CHECK, checks the rows already there); `NOCHECK` turns it off.
            if (ts[act].is("CHECK") || ts[act].is("NOCHECK"))
                && after.is_some_and(|k| ts[k].is("CONSTRAINT"))
            {
                if ts[act].is("NOCHECK") {
                    return no(self.pick(
                        "ALTER TABLE … NOCHECK CONSTRAINT: PostgreSQL cannot turn a constraint off; drop it and add it back",
                        "ALTER TABLE … NOCHECK CONSTRAINT: no rule yet for Db2 for i",
                    ));
                }
                if self.db2() {
                    return no("ALTER TABLE … CHECK CONSTRAINT: no rule yet for Db2 for i");
                }
                let names: Vec<&[T]> = split_commas(&ts[after.unwrap() + 1..]);
                let [name] = names.as_slice() else {
                    return no(
                        "ALTER TABLE … CHECK CONSTRAINT with several constraints: no rule yet",
                    );
                };
                if trimmed(name).len() != 1 || trimmed(name)[0].is("ALL") {
                    return no("ALTER TABLE … CHECK CONSTRAINT ALL: no rule yet");
                }
                // PostgreSQL constraints are always on; VALIDATE checks the
                // rows already there (nothing to do for a constraint that
                // was added with its check).
                self.step_ts("tsql.table.check-constraint", &ts[act..]);
                if !checked {
                    self.note(Status::Assumptions, "ASM-CONSTRAINT-ROWS-VALID", "CHECK CONSTRAINT becomes VALIDATE CONSTRAINT, which also checks the rows already in the table: T-SQL turns the constraint on without checking them (it stays not trusted), PostgreSQL fails if one of them breaks it.");
                }
                let n = self.expr(name).trim().to_string();
                return Ok(format!("{head} VALIDATE CONSTRAINT {n}"));
            }
            // `ADD [CONSTRAINT n] DEFAULT value FOR column`.
            if ts[act].is("ADD") {
                let mut d = after.ok_or(No("ADD without a column".into()))?;
                if ts[d].is("CONSTRAINT") {
                    d = next_sig(&ts, d)
                        .and_then(|n| next_sig(&ts, n))
                        .ok_or(No("ADD CONSTRAINT without a name".into()))?;
                }
                if ts[d].is("DEFAULT") {
                    if self.db2() {
                        return no("ALTER TABLE … ADD DEFAULT … FOR: no rule yet for Db2 for i");
                    }
                    let f = find_word(&ts, d + 1, "FOR")
                        .ok_or(No("ADD DEFAULT without FOR column".into()))?;
                    let col = trimmed(&ts[f + 1..]);
                    if col.len() != 1 || !matches!(col[0].k, IDENT | QUOTED_IDENT) {
                        return no("ALTER TABLE … ADD DEFAULT … FOR: one column only");
                    }
                    let tname = find_word(&ts, 0, "TABLE")
                        .map(|t| self.table_bit_cols(&ts[t + 1..act]))
                        .unwrap_or_default();
                    let colname = tsql_unquote(&col[0].s).to_ascii_lowercase();
                    if tname.iter().any(|b| b.eq_ignore_ascii_case(&colname)) {
                        return no("ALTER TABLE … ADD DEFAULT … FOR a BIT column: no rule yet");
                    }
                    if find_word(&ts, 0, "TABLE")
                        .is_some_and(|t| self.table_col_has_default(&ts[t + 1..act], &colname))
                    {
                        return no("ALTER TABLE … ADD DEFAULT … FOR a column that already has a default or is an identity: SQL Server refuses it (Msg 1781), PostgreSQL's SET DEFAULT would replace the default");
                    }
                    let mut value = trimmed(&ts[d + 1..f]);
                    while value.len() > 2
                        && value[0].k == L_PAREN
                        && matching(value, 0) == Some(value.len() - 1)
                    {
                        value = trimmed(&value[1..value.len() - 1]);
                    }
                    self.step_ts("tsql.table.add-default", &ts[act..]);
                    self.note(Status::Assumptions, "ASM-DEFAULT-CONSTRAINT-NAME", "The default becomes ALTER COLUMN … SET DEFAULT. Assumes the column has no default yet: SQL Server refuses a second default (Msg 1781) where SET DEFAULT replaces it. PostgreSQL defaults have no name, so a later ALTER TABLE … DROP CONSTRAINT of it finds no constraint.");
                    let v = self.expr(value).trim().to_string();
                    let c = self.expr(col).trim().to_string();
                    return Ok(format!("{head} ALTER COLUMN {c} SET DEFAULT {v}"));
                }
            }
        }
        if find_word(&ts, first + 1, "ALTER").is_some() {
            return no(self.pick(
                "ALTER COLUMN: PostgreSQL uses ALTER COLUMN … TYPE / SET NOT NULL as separate actions",
                "ALTER COLUMN: Db2 for i uses ALTER COLUMN … SET DATA TYPE / SET NOT NULL as separate actions",
            ));
        }
        if let Some(add) = find_word(&ts, 0, "ADD") {
            let nx = next_sig(&ts, add).ok_or(No("ADD without a column".into()))?;
            if ["CONSTRAINT", "PRIMARY", "UNIQUE", "FOREIGN", "CHECK"]
                .iter()
                .any(|w| ts[nx].is(w))
            {
                let name_end = find_word(&ts, 0, "ADD").unwrap_or(ts.len());
                let cols = find_word(&ts, 0, "TABLE")
                    .map(|t| self.table_bit_cols(&ts[t + 1..name_end]))
                    .unwrap_or_default();
                // Each constraint as a table constraint is (CLUSTERED and a
                // key's sort order dropped); the targets repeat ADD.
                let head = self.expr(&ts[..nx]);
                let items: Vec<Vec<T>> = split_commas(&ts[nx..])
                    .into_iter()
                    .map(|c| trimmed(c).to_vec())
                    .collect();
                let sep = self.pick(", ADD ", " ADD ");
                return self.with_bit_cols(cols, |cx| {
                    let defs: R<Vec<String>> = items.iter().map(|c| cx.constraint_def(c)).collect();
                    Ok(format!("{head}{}", defs?.join(sep)))
                });
            }
            let head = self.expr(&ts[..nx]);
            let cols: R<Vec<String>> = split_commas(&ts[nx..])
                .iter()
                .map(|c| {
                    self.step_ts("tsql.table.add-column", c);
                    self.column_def(trimmed(c), false)
                        .map(|d| format!("ADD COLUMN {d}"))
                })
                .collect();
            // Db2 lists several alterations without commas.
            let sep = self.pick(", ", " ");
            let head = head
                .trim_end()
                .trim_end_matches(|c: char| c.is_ascii_alphabetic())
                .trim_end();
            return Ok(format!("{head} {}", cols?.join(sep)));
        }
        Ok(self.expr(&ts))
    }

    // ----- expressions ----------------------------------------------------------

    /// `dbo.` (or `[dbo].`) at `i`, followed by a dot: dropped. Returns the
    /// index after the dot.
    fn drop_dbo(&mut self, ts: &[T], i: usize) -> usize {
        let dot = next_sig(ts, i).unwrap_or(i);
        let text = self.pick(
            "The dbo schema is dropped: objects are assumed to be found through search_path (usually the public schema).",
            "The dbo schema is dropped: objects are assumed to be found through the default schema (CURRENT SCHEMA, or the library list with system naming).",
        ).to_string();
        self.note(Status::Assumptions, "ASM-DBO-SCHEMA", &text);
        self.step_ts("tsql.expr.dbo-schema", &ts[i..=dot]);
        dot + 1
    }

    fn is_varbinary_var(&self, v: &str) -> bool {
        self.vars
            .get(&v.trim_start_matches('@').to_ascii_lowercase())
            .is_some_and(|x| x.dt == Dt::VarBinary)
    }

    /// `ts` is binary operands (`0x…` constants, VARBINARY variables) joined
    /// by `+` and nothing else. Only then is every `+` in it a binary
    /// concatenation: next to a number or a string, T-SQL converts the
    /// binary value instead (int and the string types rank above varbinary).
    fn binary_chain(&self, ts: &[T]) -> bool {
        let s = sig(ts);
        !s.is_empty()
            && s.len() % 2 == 1
            && s.iter().enumerate().all(|(n, &j)| {
                let t = &ts[j];
                if n % 2 == 1 {
                    return t.k == OP && t.s == "+";
                }
                match t.k {
                    NUMBER => t.s.len() >= 2 && t.s[..2].eq_ignore_ascii_case("0x"),
                    VARIABLE => self.is_varbinary_var(&t.s),
                    _ => false,
                }
            })
    }

    fn binary_concat_note(&mut self, at: &[T]) {
        self.step_ts("tsql.expr.binary-concat", at);
        self.note(Status::Assumptions, "ASM-CONCAT-NULL", "Binary + becomes ||; both give NULL when an operand is NULL (CONCAT_NULL_YIELDS_NULL ON, the default).");
    }

    fn is_string_var(&self, v: &str) -> bool {
        self.vars
            .get(&v.trim_start_matches('@').to_ascii_lowercase())
            .is_some_and(|x| x.string)
    }

    /// A variable at `t`, as the output spells it.
    fn var_ref(&mut self, t: &T) -> String {
        let v = t.s.as_str();
        let at = std::slice::from_ref(t);
        if v.starts_with("@@") {
            let up = v.to_ascii_uppercase();
            let reason = match (up.as_str(), self.db2()) {
                ("@@ROWCOUNT", false) => "@@ROWCOUNT: use GET DIAGNOSTICS n = ROW_COUNT right after the statement (or FOUND)",
                ("@@ROWCOUNT", true) => "@@ROWCOUNT: use GET DIAGNOSTICS n = ROW_COUNT right after the statement",
                ("@@ERROR", false) => "@@ERROR: PostgreSQL stops at the error instead; use BEGIN … EXCEPTION",
                ("@@ERROR", true) => "@@ERROR: a Db2 for i routine stops at the error instead; use a handler",
                ("@@TRANCOUNT", false) => "@@TRANCOUNT: PostgreSQL transactions do not nest",
                ("@@TRANCOUNT", true) => "@@TRANCOUNT: Db2 for i transactions do not nest",
                ("@@IDENTITY", false) => "@@IDENTITY: use INSERT … RETURNING",
                ("@@IDENTITY", true) => "@@IDENTITY: use IDENTITY_VAL_LOCAL() or SELECT … FROM FINAL TABLE (INSERT …)",
                ("@@FETCH_STATUS", false) => "@@FETCH_STATUS: convert the cursor loop to FOR rec IN … LOOP, or FETCH …; EXIT WHEN NOT FOUND (no rule yet)",
                ("@@PROCID", false) => "@@PROCID is the running module's SQL Server object id; PostgreSQL routines have none. Write the routine's own name (or what the id was used to look up) as a literal",
                ("@@SERVERNAME", false) => "@@SERVERNAME is the SQL Server instance name; PostgreSQL has no instance name (cluster_name and inet_server_addr() are other things)",
                ("@@SPID", false) => "@@SPID: pg_backend_pid() is a process id, not a session id that SQL Server tables hold",
                ("@@VERSION", false) => "@@VERSION: version() returns PostgreSQL's own text; code that parses SQL Server's version string must be rewritten",
                ("@@SERVICENAME", false) => "@@SERVICENAME is the SQL Server service (instance) name; PostgreSQL has no counterpart",
                (_, false) => "T-SQL global variable with no PostgreSQL equivalent",
                (_, true) => "T-SQL global variable with no Db2 for i equivalent",
            };
            let rule = format!("tsql.{}", up.trim_start_matches('@').to_ascii_lowercase());
            self.step_ts(&rule, at);
            // The instance's own name and version string are SQL Server's
            // metadata: no rule can make their PostgreSQL output equal.
            if !self.db2() && matches!(up.as_str(), "@@SERVERNAME" | "@@VERSION" | "@@SERVICENAME")
            {
                let reason = sqldiff_units::impossible::reason(
                    sqldiff_units::impossible::INSTANCE_METADATA,
                    reason,
                );
                self.note(Status::NotConverted, &rule, &reason);
            } else {
                self.note(Status::NotConverted, &rule, reason);
            }
            return v.to_string();
        }
        if let Some(name) = self.declared(v) {
            self.step_ts_with("tsql.expr.variable", at, name.clone());
            return name;
        }
        if let Some(t) = self
            .tables
            .get(&v.trim_start_matches('@').to_ascii_lowercase())
            .cloned()
        {
            self.step_ts_with("tsql.expr.table-variable", at, t.clone());
            return t;
        }
        self.note(Status::Assumptions, "ASM-UNDECLARED-VAR", UNDECLARED);
        let name = undeclared_name(v);
        self.step_ts_with("tsql.expr.undeclared-variable", at, name.clone());
        name
    }

    /// What the column operand at `j` (`c`, `t.c` or `s.t.c`) is for `+`,
    /// by the catalog; None when `j` is not a column reference.
    fn col_kind(&self, ts: &[T], j: usize) -> Option<ColKind> {
        if !matches!(ts[j].k, IDENT | QUOTED_IDENT) || ts[j].s.starts_with('@') {
            return None;
        }
        let (mut a, mut b) = (j, j);
        while let Some(d) = prev_sig(ts, a).filter(|&d| ts[d].k == DOT) {
            a = prev_sig(ts, d).filter(|&q| matches!(ts[q].k, IDENT | QUOTED_IDENT))?;
        }
        while let Some(d) = next_sig(ts, b).filter(|&d| ts[d].k == DOT) {
            b = next_sig(ts, d).filter(|&q| matches!(ts[q].k, IDENT | QUOTED_IDENT))?;
        }
        if next_sig(ts, b).is_some_and(|n| ts[n].k == L_PAREN) {
            return None;
        }
        let Some(dt) = self.column_dt(&ts[a..=b]) else {
            return Some(ColKind::Unknown);
        };
        Some(match dt {
            // bit ranks above the strings: T-SQL adds it.
            Dt::Int | Dt::BigInt | Dt::Fraction | Dt::Money | Dt::Bit => ColKind::Num,
            Dt::Text => {
                let base = self
                    .column_type(&ts[a..=b])
                    .map(|t| tsql_unquote(&t.base).to_ascii_uppercase());
                // CHAR keeps its padding in T-SQL and Db2 `||`; PostgreSQL
                // casts it to text and strips it. TEXT and NTEXT have no `+`.
                let plain = match base.as_deref() {
                    Some("VARCHAR" | "NVARCHAR" | "CHARACTER VARYING" | "SYSNAME") => true,
                    Some("CHAR" | "NCHAR" | "CHARACTER") => self.db2(),
                    _ => false,
                };
                ColKind::Text { plain }
            }
            _ => ColKind::Other,
        })
    }

    fn operand_kind(&self, ts: &[T], j: Option<usize>) -> (bool, bool) {
        let Some(j) = j else { return (false, false) };
        let t = &ts[j];
        match t.k {
            STRING => (true, false),
            NUMBER => (false, true),
            VARIABLE => self
                .vars
                .get(&t.s.trim_start_matches('@').to_ascii_lowercase())
                .map_or((false, false), |v| (v.string, v.numeric)),
            // A call to a built-in that returns a string: `CHAR(13) + CHAR(10)`.
            IDENT if next_sig(ts, j).is_some_and(|n| ts[n].k == L_PAREN) => {
                (string_builtin(ts, j), false)
            }
            // A column, written `c`, `t.c` or `s.t.c`.
            IDENT | QUOTED_IDENT if !t.s.starts_with('@') => match self.col_kind(ts, j) {
                Some(ColKind::Text { .. }) => (true, false),
                Some(ColKind::Num) => (false, true),
                _ => (false, false),
            },
            R_PAREN => {
                let open = (0..j)
                    .rev()
                    .find(|&o| ts[o].k == L_PAREN && matching(ts, o) == Some(j));
                let name = open.and_then(|o| prev_sig(ts, o));
                (name.is_some_and(|n| string_builtin(ts, n)), false)
            }
            _ => (false, false),
        }
    }

    /// `CROSS APPLY (subquery) alias` is `CROSS JOIN LATERAL (subquery)
    /// alias`; `OUTER APPLY (subquery) alias` is `LEFT JOIN LATERAL
    /// (subquery) alias ON TRUE` (PostgreSQL); a function call after APPLY
    /// (`CROSS APPLY f(x) alias`) the same way. Any APPLY not rewritten
    /// (Db2 for i has none, or the shape is not one of these) refuses the
    /// statement.
    fn apply_edits(&mut self, ts: &[T], e: &mut bits::BitEdits) {
        for i in sig(ts) {
            let outer = ts[i].k == IDENT && ts[i].is("OUTER");
            if !(outer || ts[i].k == IDENT && ts[i].is("CROSS")) {
                continue;
            }
            let Some(ap) = next_sig(ts, i).filter(|&a| ts[a].is("APPLY")) else {
                continue;
            };
            if let Some(end) = self.apply_end(ts, ap, outer) {
                e.rep
                    .insert(i, if outer { "LEFT JOIN" } else { "CROSS JOIN" }.into());
                e.rep.insert(ap, "LATERAL".into());
                if outer {
                    e.post.insert(end, " ON TRUE".into());
                }
                e.steps.push(("tsql.from.apply", i, ap));
            } else {
                let to = self.to.display_name();
                self.note(Status::NotConverted, "tsql.from.apply-refused", &format!("{} APPLY has no rule for {to}: {to} {}. Rewrite it with a lateral join by hand.", if outer { "OUTER" } else { "CROSS" }, if self.db2() { "has no APPLY" } else { "gets it only for a subquery or a function call in the FROM clause" }));
            }
        }
    }

    /// For the APPLY at `ap`: the last token of its table expression (and
    /// alias, for OUTER APPLY, which needs `ON TRUE` after it) when this
    /// is a subquery or a function call that PostgreSQL takes as LATERAL.
    fn apply_end(&self, ts: &[T], ap: usize, outer: bool) -> Option<usize> {
        if self.to != Dialect::Postgres {
            return None;
        }
        let first = next_sig(ts, ap)?;
        let open = if ts[first].k == L_PAREN {
            first
        } else {
            // `f(…)`, `s.f(…)`: a possibly qualified function name.
            let mut n = first;
            while matches!(ts[n].k, IDENT | QUOTED_IDENT) {
                let nx = next_sig(ts, n)?;
                match ts[nx].k {
                    L_PAREN => break,
                    DOT => n = next_sig(ts, nx)?,
                    _ => return None,
                }
            }
            next_sig(ts, n).filter(|&o| ts[o].k == L_PAREN)?
        };
        let close = matching(ts, open)?;
        let mut end = close;
        if outer {
            // The alias and column list, before ON TRUE.
            let mut n = next_sig(ts, end);
            if n.is_some_and(|a| ts[a].is("AS")) {
                n = n.and_then(|a| next_sig(ts, a));
            }
            // A bare alias is a name, not a word that continues the query
            // (T-SQL allows no alias after a function call).
            const NOT_AN_ALIAS: [&str; 22] = [
                "ORDER",
                "GROUP",
                "HAVING",
                "UNION",
                "EXCEPT",
                "INTERSECT",
                "INNER",
                "LEFT",
                "RIGHT",
                "FULL",
                "CROSS",
                "OUTER",
                "JOIN",
                "WHERE",
                "ON",
                "FOR",
                "OPTION",
                "WINDOW",
                "PIVOT",
                "UNPIVOT",
                "TABLESAMPLE",
                "WITH",
            ];
            if let Some(a) = n.filter(|&a| {
                matches!(ts[a].k, IDENT | QUOTED_IDENT)
                    && !is_clause_word(&ts[a].s)
                    && !(ts[a].k == IDENT && NOT_AN_ALIAS.iter().any(|w| ts[a].is(w)))
            }) {
                end = a;
                if let Some(l) = next_sig(ts, a).filter(|&l| ts[l].k == L_PAREN) {
                    end = matching(ts, l).unwrap_or(a);
                }
            }
        }
        Some(end)
    }

    fn expr(&mut self, ts: &[T]) -> String {
        let paged = self.paging(ts);
        let ts: &[T] = &paged;
        let mut edits = self.bit_edits(ts);
        self.geography_edits(ts, &mut edits);
        self.apply_edits(ts, &mut edits);
        if let Some(outer) = self.bit_outer.take() {
            edits.wrap(outer);
        }
        for &(rule, a, b) in &edits.steps {
            if let Some(at) = ts.get(a..=b) {
                self.step_ts(rule, at);
            }
        }
        let mut o = String::new();
        let mut i = 0;
        let mut done = 0;
        while i < ts.len() {
            // After the tokens output since the last step, before this one.
            for k in done..i {
                if let Some(p) = edits.post.get(&k) {
                    o.push_str(p);
                }
            }
            done = i;
            if let Some(p) = edits.pre.get(&i) {
                o.push_str(p);
            }
            if let Some(r) = edits.rep.get(&i) {
                o.push_str(r);
                i += 1;
                continue;
            }
            let (at, stepped) = (o.len(), self.stepped);
            let next = self.expr_at(ts, i, &mut o);
            // Completeness of the trace: a branch that wrote anything but
            // the input it consumed recorded the rule that did it.
            debug_assert!(
                self.stepped > stepped || o.get(at..) == Some(self.source(&ts[i..next]).as_str()),
                "the expression walk rewrote {:?} as {:?} without a trace step",
                self.source(&ts[i..next]),
                o.get(at..)
            );
            i = next;
        }
        for k in done..ts.len() {
            if let Some(p) = edits.post.get(&k) {
                o.push_str(p);
            }
        }
        o
    }

    /// The input text of a token slice (empty for made-up tokens).
    fn source(&self, ts: &[T]) -> String {
        ts.iter()
            .map(|t| self.src.get(t.pos.0..t.pos.1).unwrap_or(""))
            .collect()
    }

    /// One step of the expression walk at `ts[i]`: writes its output to
    /// `o` and returns the index of the next token to walk. Every branch
    /// that writes something else than the input it consumed records the
    /// rule that rewrote it (`expr` checks this in debug builds).
    fn expr_at(&mut self, ts: &[T], i: usize, o: &mut String) -> usize {
        let t = &ts[i];
        if let Some(rule) = t.made {
            // A token a rule added (Db2's FROM SYSIBM.SYSDUMMY1, ...).
            self.step(rule, t.pos);
        }
        if let Some((text, end)) = self.geography_static(ts, i) {
            o.push_str(&text);
            return end;
        }
        if self.db2() && matches!(t.k, IDENT | QUOTED_IDENT) && from_item_start(ts, i) {
            if let Some((text, end)) = self.table_function_db2(ts, i) {
                self.step_ts("tsql.from.table-function", &ts[i..end]);
                o.push_str(&text);
                return end;
            }
        }
        if !self.db2() && t.is("OPENJSON") && from_item_start(ts, i) {
            if let Some((text, end)) = self.openjson_pg(ts, i) {
                self.step_ts("tsql.from.openjson", &ts[i..end]);
                o.push_str(&text);
                return end;
            }
        }
        if !self.db2() && t.is("REPLACE") && prev_sig(ts, i).is_some_and(|p| ts[p].is("LIKE")) {
            if let Some((e, end)) = like_escaped_value(ts, i) {
                // Ola's `LIKE REPLACE(REPLACE(x,'[','[[]'),'_','[_]')`: x
                // with `%` the only wildcard. PostgreSQL's form escapes its
                // own escape character first.
                let x = self.expr(e).trim().to_string();
                let text = format!("replace(replace({x}, '\\', '\\\\'), '_', '\\_')");
                self.step_ts_with("tsql.expr.like-pattern", &ts[i..end], text.clone());
                o.push_str(&text);
                return end;
            }
        }
        if !self.db2() && t.k == L_PAREN {
            if let Some((setting, end)) = module_setting_test(ts, i) {
                if self.own_name_part(false).is_ok() {
                    let (rule, why) = match setting {
                        "uses_ansi_nulls" => (
                            "ASM-TSQL-ANSI-NULLS",
                            "the routine was created with ANSI_NULLS ON",
                        ),
                        _ => (
                            "ASM-TSQL-QUOTED-IDENTIFIER",
                            "the routine was created with QUOTED_IDENTIFIER ON",
                        ),
                    };
                    self.step_ts("tsql.expr.module-setting", &ts[i..end]);
                    self.note(Status::Assumptions, rule, &format!("(SELECT {setting} FROM sys.sql_modules WHERE object_id = @@PROCID) = 1 reads the running routine's own setting and becomes true: {why}, the setting every converted routine is assumed to have."));
                    o.push_str("true");
                    return end;
                }
            }
        }
        match t.k {
            INFERRED_TERMINATOR => {}
            VARIABLE => {
                let r = self.var_ref(t);
                o.push_str(&r)
            }
            // `[dbo].x` names the same schema as `dbo.x`.
            QUOTED_IDENT
                if tsql_unquote(&t.s).eq_ignore_ascii_case("dbo")
                    && next_sig(ts, i).is_some_and(|d| ts[d].k == DOT) =>
            {
                return self.drop_dbo(ts, i);
            }
            QUOTED_IDENT => {
                if tsql_unquote(&t.s).eq_ignore_ascii_case("sys")
                    && next_sig(ts, i).is_some_and(|d| ts[d].k == DOT)
                {
                    self.sys_catalog_note(ts, i);
                }
                let q = quoted(&t.s);
                if q != t.s {
                    self.step_ts("tsql.expr.quoted-ident", &ts[i..=i]);
                }
                o.push_str(&q)
            }
            NUMBER if t.s.len() >= 2 && t.s[..2].eq_ignore_ascii_case("0x") => {
                // A binary constant. PostgreSQL 16+ reads 0x… as an integer.
                let mut hex = t.s[2..].to_ascii_uppercase();
                if hex.len() % 2 == 1 {
                    hex.insert(0, '0');
                }
                let text = self.pick(
                    "0x… is a binary constant and becomes a bytea literal. T-SQL also converts it to a number where one is expected (`flags & 0x01`); there the output fails instead.",
                    "0x… is a binary constant and becomes BX'…'. T-SQL also converts it to a number where one is expected (`flags & 0x01`); there the output fails instead.",
                ).to_string();
                self.note(Status::Assumptions, "ASM-HEX-BINARY", &text);
                self.step_ts("tsql.expr.binary-literal", &ts[i..=i]);
                if self.db2() {
                    o.push_str(&format!("BX'{hex}'"));
                } else {
                    o.push_str(&format!("'\\x{hex}'::bytea"));
                }
            }
            STRING => {
                let lit = t.s.strip_prefix(['N', 'n']).unwrap_or(&t.s);
                if lit != t.s {
                    self.step_ts("tsql.expr.unicode-literal", &ts[i..=i]);
                }
                // T-SQL's end of time compared with a value (a temporal
                // table's ValidTo): written with 6 digits under
                // ASM-END-OF-TIME, as in a store (`end_of_time_store`). The
                // engine compares the two, so against anything but a
                // datetime2(7) value (a string, a shorter time) they stay
                // apart.
                let eot = !self.db2() && end_of_time(&string_value(lit)) && compared(ts, i);
                if eot {
                    self.note(Status::Assumptions, "ASM-END-OF-TIME", END_OF_TIME_NOTE);
                    self.step_ts("tsql.expr.end-of-time-literal", &ts[i..=i]);
                    o.push_str("'9999-12-31 23:59:59.999999'");
                    self.string_compare(ts, i);
                } else if !self.db2() && rounds_past_year_9999(&string_value(lit)) {
                    self.step_ts("tsql.end-of-time-literal", &ts[i..=i]);
                    self.note(Status::Differs, "tsql.end-of-time-literal", "This literal is the end of time at 100 ns precision (DATETIME2(7)). PostgreSQL keeps microseconds and rounds it up to 10000-01-01 00:00:00, so it no longer equals the largest stored value (a system-versioned table's current rows end at 9999-12-31 23:59:59.999999). Write '9999-12-31 23:59:59.999999' if it means the end of time.");
                }
                if !eot {
                    let like = !self.db2() && prev_sig(ts, i).is_some_and(|p| ts[p].is("LIKE"));
                    if like {
                        self.like_pattern(ts, i, lit, o);
                    } else {
                        o.push_str(lit);
                    }
                    self.string_compare(ts, i);
                    self.fraction_note(t, lit);
                }
            }
            // `0x01 + @b`: every operand is binary, so `+` concatenates.
            OP if t.s == "+" && self.binary_chain(ts) => {
                self.binary_concat_note(&ts[i..=i]);
                o.push_str("||");
            }
            OP if t.s == "+" => {
                let l = self.operand_kind(ts, prev_sig(ts, i));
                let r = self.operand_kind(ts, next_sig(ts, i));
                let unary = prev_sig(ts, i).map_or(true, |p| {
                    matches!(ts[p].k, OP | L_PAREN | COMMA)
                        || ts[p].k == IDENT && is_clause_word(&ts[p].s)
                });
                // `+` with a number is addition in T-SQL even next to a
                // string (int has the higher precedence: `'1' + 1` is 2), so
                // it stays `+` and fails on the target instead of becoming
                // a different value.
                let (lk, rk) = (
                    prev_sig(ts, i).and_then(|p| self.col_kind(ts, p)),
                    next_sig(ts, i).and_then(|n| self.col_kind(ts, n)),
                );
                // A column of a known type that is no plain string blocks
                // `||`; so does one of unknown type next to another column
                // (a string literal beside it makes the sum a concatenation
                // as before).
                let blocked = |k: Option<ColKind>, other: Option<ColKind>| match k {
                    Some(ColKind::Other | ColKind::Text { plain: false }) => true,
                    Some(ColKind::Unknown) => other.is_some(),
                    _ => false,
                };
                // A column of a known type that neither concatenates nor
                // adds as PostgreSQL does: the `+` stays, the unit is refused.
                let mixed = |k: Option<ColKind>| {
                    matches!(k, Some(ColKind::Other | ColKind::Text { plain: false }))
                };
                if !unary && (mixed(lk) || mixed(rk)) && !(l.1 || r.1) {
                    self.step_ts("tsql.expr.plus-mixed", &ts[i..=i]);
                    self.note(Status::NotConverted, "tsql.expr.plus-mixed", "`+` is kept: an operand is a column whose type (CHAR on PostgreSQL, TEXT, a date or time, uniqueidentifier, binary) makes `||` give another value than T-SQL's `+`, or an error. Write the conversion by hand, casting the operands as intended.");
                    o.push('+');
                } else if !unary
                    && (l.0 || r.0)
                    && !(l.1 || r.1)
                    && !blocked(lk, rk)
                    && !blocked(rk, lk)
                {
                    self.note(Status::Assumptions, "ASM-CONCAT-NULL", "String + becomes ||; both give NULL when an operand is NULL (CONCAT_NULL_YIELDS_NULL ON, the default).");
                    self.step_ts("tsql.expr.concat", &ts[i..=i]);
                    o.push_str("||");
                } else {
                    if !unary && !(l.1 || r.1) {
                        self.step_ts("tsql.expr.plus-numeric", &ts[i..=i]);
                        self.note(Status::Assumptions, "ASM-PLUS-NUMERIC", "`+` is kept as addition: the operands are assumed to be numbers. If they are strings, use || instead.");
                    }
                    o.push('+');
                }
            }
            OP if matches!(t.s.as_str(), "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=") => {
                o.push_str(&t.s);
                self.string_compare(ts, i);
            }
            IDENT if from_item_start(ts, i) && self.missing_image(ts, i).is_some() => {
                let r = self.missing_image(ts, i).unwrap();
                self.step_ts("tsql.trigger.missing-image", &ts[i..=i]);
                o.push_str(&r);
            }
            IDENT => {
                let up = t.up();
                let nx = next_sig(ts, i);
                if up == "DBO" && nx.is_some_and(|d| ts[d].k == DOT) {
                    return self.drop_dbo(ts, i);
                }
                if up == "NEXT" && !self.db2() {
                    if let Some((text, end)) = self.next_value(ts, i) {
                        self.step_ts("tsql.expr.next-value", &ts[i..=end]);
                        o.push_str(&text);
                        return end + 1;
                    }
                }
                if up == "WITH" && nx.is_some_and(|p| ts[p].k == L_PAREN) {
                    if let Some(r) = self.table_hint(ts, nx.unwrap()) {
                        self.step_ts("tsql.from.table-hint", &ts[i..=r]);
                        // drop trailing whitespace before WITH
                        while o.ends_with(' ') {
                            o.pop();
                        }
                        return r + 1;
                    }
                }
                if up == "EXISTS" && !self.db2() {
                    if let Some((text, end)) = self.catalog_exists(ts, nx) {
                        self.step_ts("tsql.catalog.exists", &ts[i..=end]);
                        o.push_str(&text);
                        return end + 1;
                    }
                }
                if up == "SYS" && nx.is_some_and(|d| ts[d].k == DOT) {
                    self.sys_catalog_note(ts, i);
                }
                if up == "STRING_AGG" {
                    if let Some((text, end)) = self.string_agg(ts, nx) {
                        self.step_ts("tsql.func.string_agg", &ts[i..=end]);
                        o.push_str(&text);
                        return end + 1;
                    }
                }
                if let Some(p) = nx.filter(|&p| ts[p].k == L_PAREN) {
                    if let Some(r) = matching(ts, p) {
                        // `dbo.CHAR(5)` is a user function, not the built-in.
                        let qualified = prev_sig(ts, i).is_some_and(|d| ts[d].k == DOT);
                        let rewritten = if qualified {
                            None
                        } else {
                            // A call the rules leave as written keeps no step
                            // of the arguments they looked at on the way.
                            let kept = self.trace.len();
                            let s = self.func(&up, &ts[p + 1..r]);
                            if s.is_none() {
                                self.trace.truncate(kept);
                            }
                            s
                        };
                        if let Some(s) = rewritten {
                            // Every rewritten built-in call is one step,
                            // named after the function.
                            let rule = format!("tsql.func.{}", up.to_ascii_lowercase());
                            self.step_ts(&rule, &ts[i..=r]);
                            o.push_str(&s);
                            return r + 1;
                        }
                        // Only a call: not a qualified name, an object
                        // name before its column list (`INSERT INTO log (…)`)
                        // or a CTE (`x (a) AS (…)`).
                        const OBJECT: [&str; 18] = [
                            "INTO",
                            "INSERT",
                            "UPDATE",
                            "TABLE",
                            "JOIN",
                            "FROM",
                            "REFERENCES",
                            "ON",
                            "VIEW",
                            "PROCEDURE",
                            "PROC",
                            "FUNCTION",
                            "EXEC",
                            "EXECUTE",
                            "MERGE",
                            "USING",
                            "AS",
                            "WITH",
                        ];
                        let call = prev_sig(ts, i).map_or(true, |q| {
                            ts[q].k != DOT && !OBJECT.iter().any(|w| ts[q].is(w))
                        }) && !next_sig(ts, r).is_some_and(|q| {
                            ts[q].is("AS") && next_sig(ts, q).is_some_and(|p| ts[p].k == L_PAREN)
                        });
                        if call {
                            self.unmapped_builtin(&t.s, &ts[p + 1..r]);
                        }
                    }
                }
                if up == "CURRENT_TIMESTAMP" {
                    let now = self.now();
                    self.step_ts("tsql.func.current_timestamp", &ts[i..=i]);
                    o.push_str(&now);
                } else if up == "LIKE" {
                    o.push_str(&t.s);
                    self.string_compare(ts, i);
                } else if let Some(rest) = t.s.strip_prefix('#') {
                    if rest.starts_with('#') {
                        let text = format!(
                            "Global temporary tables (##t) have no {} equivalent.",
                            self.to.display_name()
                        );
                        self.note(Status::NotConverted, "tsql.global-temp", &text);
                        o.push_str(&t.s);
                    } else if self.db2() {
                        self.note(Status::Assumptions, "ASM-TEMP-TABLE", "#temp tables become declared global temporary tables (SESSION.name, in QTEMP), LOGGED so a rollback undoes their changes as for #temp, with ON COMMIT PRESERVE ROWS. They live until the job ends (T-SQL drops them when the creating procedure ends); WITH REPLACE lets a second run in the same job recreate them.");
                        self.step_ts("tsql.expr.temp-table", &ts[i..=i]);
                        o.push_str("SESSION.");
                        o.push_str(rest);
                    } else {
                        self.note(Status::Assumptions, "ASM-TEMP-TABLE", "#temp tables become TEMP tables: they live until the session ends (T-SQL drops them when the creating procedure ends), so a second CREATE in the same session fails.");
                        self.step_ts("tsql.expr.temp-table", &ts[i..=i]);
                        o.push_str(rest);
                    }
                } else {
                    o.push_str(&t.s);
                }
            }
            _ => o.push_str(&t.s),
        }
        i + 1
    }

    /// A FROM table of a DELETE join; a table function gets Db2's TABLE().
    fn leaf_text(&mut self, leaf: &Leaf) -> String {
        let ts = trimmed(leaf.toks);
        if let Some(r) = self.missing_image(ts, 0) {
            self.step_ts("tsql.trigger.missing-image", &ts[..1]);
            return format!("{r}{}", self.expr(&ts[1..])).trim().to_string();
        }
        if !self.db2() && leaf.is_openjson() {
            let first = sig(ts)[0];
            if let Some((text, end)) = self.openjson_pg(ts, first) {
                self.step_ts("tsql.from.openjson", &ts[first..end]);
                return format!("{text}{}", self.expr(&ts[end..]))
                    .trim()
                    .to_string();
            }
        }
        if self.db2() && !leaf.table && !leaf.name.is_empty() {
            if let Some((call, end)) = self.table_function_db2(ts, 0) {
                self.step_ts("tsql.from.table-function", &ts[..end]);
                return format!("{call}{}", self.expr(&ts[end..]))
                    .trim()
                    .to_string();
            }
        }
        self.expr(ts).trim().to_string()
    }

    /// Db2: a table-valued function in FROM, `f(args) [AS] x`, becomes
    /// `TABLE(f(args)) [AS] x`, the form IBM i documents for a table function
    /// reference. An unaliased call gets `AS f`, the name T-SQL exposes for
    /// it. T-SQL's own rowset built-ins (OPENJSON, STRING_SPLIT, …) and `sys`
    /// functions have no rule and are left as they are, with a note. Returns
    /// the text and the index after the call.
    fn table_function_db2(&mut self, ts: &[T], i: usize) -> Option<(String, usize)> {
        let mut last = i;
        while let Some(d) = next_sig(ts, last).filter(|&d| ts[d].k == DOT) {
            last = next_sig(ts, d).filter(|&n| matches!(ts[n].k, IDENT | QUOTED_IDENT))?;
        }
        let open = next_sig(ts, last).filter(|&p| ts[p].k == L_PAREN)?;
        let close = matching(ts, open)?;
        // `t (NOLOCK)`: an old-style table hint, not a call.
        let inner: Vec<&T> = ts[open + 1..close].iter().filter(|t| t.sig()).collect();
        if !inner.is_empty()
            && inner
                .iter()
                .all(|t| t.k == COMMA || t.k == IDENT && OLD_STYLE_HINTS.iter().any(|w| t.is(w)))
        {
            return None;
        }
        let part = |j: usize| match ts[j].k {
            QUOTED_IDENT => tsql_unquote(&ts[j].s),
            _ => ts[j].s.clone(),
        };
        let builtin = last == i && {
            use sqldiff_equiv::catalog::builtins::{self, Availability};
            builtins::of(Dialect::Tsql).function(&part(i), "9999") != Availability::Unknown
        };
        if builtin || last != i && part(i).eq_ignore_ascii_case("sys") {
            let text = format!(
                "{}() in FROM is a T-SQL {} table function; no Db2 for i rule yet.",
                part(last).to_ascii_uppercase(),
                if builtin { "built-in" } else { "system" }
            );
            self.note(Status::NotConverted, "tsql.table-builtin", &text);
            return None;
        }
        let call = self.expr(&ts[i..=close]).trim().to_string();
        let aliased = next_sig(ts, close).is_some_and(|k| match ts[k].k {
            QUOTED_IDENT => true,
            IDENT => !NOT_AN_ALIAS.iter().any(|w| ts[k].is(w)),
            _ => false,
        });
        let mut text = format!("TABLE({call})");
        if !aliased {
            text.push_str(" AS ");
            text.push_str(self.expr(&ts[last..=last]).trim());
        }
        Some((text, close + 1))
    }

    /// PostgreSQL: `OPENJSON(@v) WITH (col type ['[lax|strict] $.key'], ...)
    /// [AS x]` in FROM becomes a derived table over the document's
    /// elements, the form the engine compares with OPENJSON
    /// (`sqldiff_equiv::equiv::canon`, `pg_json_rows`): each column casts
    /// `e ->> 'key'` (lax) or the strict path's value to the type T-SQL
    /// converts it to. Only a variable's document, keys spelled as plain
    /// names and the column types whose conversions agree (nvarchar, int,
    /// bigint, decimal, date, bit); anything else is left as it is, with a
    /// note. Returns the text and the index after the WITH list.
    fn openjson_pg(&mut self, ts: &[T], i: usize) -> Option<(String, usize)> {
        let refuse = |cx: &mut Self, why: &str| {
            cx.note(
                Status::NotConverted,
                "tsql.openjson",
                &format!("OPENJSON in FROM {why}; it has no PostgreSQL rule."),
            );
            None
        };
        let open = next_sig(ts, i).filter(|&p| ts[p].k == L_PAREN)?;
        let close = matching(ts, open)?;
        let args = split_commas(&ts[open + 1..close]);
        let src: Vec<&T> = args
            .first()
            .map(|a| a.iter().filter(|t| t.sig()).collect())
            .unwrap_or_default();
        let ([_], [v]) = (args.as_slice(), src.as_slice()) else {
            return refuse(self, "with a path argument");
        };
        if v.k != VARIABLE {
            return refuse(self, "reading something other than a variable");
        }
        let src = self.var_ref(v);
        let Some(with) = next_sig(ts, close).filter(|&w| ts[w].is("WITH")) else {
            return refuse(self, "without a WITH schema");
        };
        let p = next_sig(ts, with).filter(|&p| ts[p].k == L_PAREN)?;
        let end = matching(ts, p)?;
        let mut items = Vec::new();
        for c in split_commas(&ts[p + 1..end]) {
            let c: Vec<&T> = c.iter().filter(|t| t.sig()).collect();
            let (name, rest) = c.split_first()?;
            let ty_end = match rest.get(1) {
                Some(t) if t.k == L_PAREN => rest.iter().position(|t| t.k == R_PAREN)? + 1,
                _ => 1,
            };
            let ty: Vec<String> = rest
                .get(..ty_end)?
                .iter()
                .map(|t| t.s.to_ascii_uppercase())
                .collect();
            let path = match &rest[ty_end..] {
                [] => None,
                [s] if s.k == STRING => Some(string_value(&s.s)),
                _ => return refuse(self, "with AS JSON"),
            };
            let pg_ty = match ty.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["NVARCHAR", "(", "MAX", ")"] => "text".to_string(),
                ["NVARCHAR", "(", n, ")"]
                    if n.parse::<u32>().is_ok_and(|n| (1..=4000).contains(&n)) =>
                {
                    format!("varchar({n})")
                }
                ["INT"] => "integer".into(),
                ["BIGINT"] => "bigint".into(),
                ["DECIMAL" | "NUMERIC", "(", p, ")"]
                    if p.parse::<u32>().is_ok_and(|p| (1..=38).contains(&p)) =>
                {
                    format!("numeric({p}, 0)")
                }
                ["DECIMAL" | "NUMERIC", "(", p, ",", s, ")"]
                    if p.parse::<u32>().is_ok_and(|p| (1..=38).contains(&p))
                        && s.parse::<u32>().is_ok_and(|s| s <= p.parse().unwrap_or(0)) =>
                {
                    format!("numeric({p}, {s})")
                }
                ["DATE"] => "date".into(),
                ["BIT"] => "boolean".into(),
                _ => {
                    let t = rest[..ty_end]
                        .iter()
                        .map(|t| t.s.as_str())
                        .collect::<String>();
                    return refuse(self, &format!("with a {t} column"));
                }
            };
            let col = match name.k {
                QUOTED_IDENT => tsql_unquote(&name.s),
                _ => name.s.clone(),
            };
            let (strict, key) = match path.as_deref() {
                None => (false, col.as_str()),
                Some(p) => match p.strip_prefix("strict ") {
                    Some(r) => (true, r.strip_prefix("$.").unwrap_or("")),
                    None => (
                        false,
                        p.strip_prefix("lax ")
                            .unwrap_or(p)
                            .strip_prefix("$.")
                            .unwrap_or(""),
                    ),
                },
            };
            let plain = key
                .chars()
                .next()
                .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
                && key.chars().all(|x| x.is_ascii_alphanumeric() || x == '_');
            if !plain {
                return refuse(self, "with a path other than [lax|strict] $.key");
            }
            let read = if strict {
                format!("jsonb_path_query_first(e, 'strict $.\"{key}\"') #>> '{{}}'")
            } else {
                format!("e ->> '{key}'")
            };
            let out = match name.k {
                QUOTED_IDENT => quoted(&name.s),
                _ => name.s.clone(),
            };
            items.push(format!("CAST({read} AS {pg_ty}) AS {out}"));
        }
        let aliased = next_sig(ts, end).is_some_and(|k| match ts[k].k {
            QUOTED_IDENT => true,
            IDENT => !NOT_AN_ALIAS.iter().any(|w| ts[k].is(w)),
            _ => false,
        });
        self.note(
            Status::Assumptions,
            "ASM-OPENJSON-VALUES",
            "OPENJSON becomes a jsonb derived table. Equal when the document is valid JSON (an object or an array of objects) without duplicate keys, \\u0000 or unpaired surrogate escapes, and each value a column reads is null or a plain value of its type: BMP strings for nvarchar, integers in range for int and bigint, numbers without exponent for decimal, 'yyyy-mm-dd' for date, true/false/0/1 for bit.",
        );
        let j = format!("CAST({src} AS jsonb)");
        let mut text = format!(
            "(SELECT {} FROM jsonb_array_elements(CASE jsonb_typeof({j}) WHEN 'object' THEN CASE {j} WHEN '{{}}' THEN '[]' ELSE jsonb_build_array({j}) END ELSE {j} END) AS e)",
            items.join(", ")
        );
        if !aliased {
            text.push_str(" AS openjson");
        }
        Some((text, end + 1))
    }

    /// `STRING_AGG(x, sep) [WITHIN GROUP (ORDER BY …)]` → `string_agg(x, sep [ORDER BY …])`.
    fn string_agg(&mut self, ts: &[T], open: Option<usize>) -> Option<(String, usize)> {
        let open = open.filter(|&p| ts[p].k == L_PAREN)?;
        let close = matching(ts, open)?;
        let a = split_commas(&ts[open + 1..close]);
        if a.len() != 2 {
            return None;
        }
        let x = self.expr(a[0]).trim().to_string();
        let sep = self.expr(a[1]).trim().to_string();
        if self.db2() {
            self.note(Status::Assumptions, "ASM-LISTAGG", "STRING_AGG becomes LISTAGG, whose result has a maximum length (it raises an error when the list is longer) where STRING_AGG over (N)VARCHAR(MAX) has none. Equal while the lists stay short; the Db2 for i limit was not checked.");
        }
        let w = next_sig(ts, close).filter(|&j| ts[j].is("WITHIN"));
        let Some(w) = w else {
            return Some((
                format!("{}({x}, {sep})", self.pick("string_agg", "LISTAGG")),
                close,
            ));
        };
        let g = next_sig(ts, w).filter(|&j| ts[j].is("GROUP"))?;
        let p = next_sig(ts, g).filter(|&j| ts[j].k == L_PAREN)?;
        let r = matching(ts, p)?;
        let order = self.expr(&ts[p + 1..r]).trim().to_string();
        if self.db2() {
            return Some((format!("LISTAGG({x}, {sep}) WITHIN GROUP ({order})"), r));
        }
        Some((format!("string_agg({x}, {sep} {order})"), r))
    }

    fn string_compare(&mut self, ts: &[T], i: usize) {
        let is_cmp = |t: &T| {
            t.k == OP && matches!(t.s.as_str(), "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=")
                || t.is("LIKE")
        };
        let t = &ts[i];
        let hit = if is_cmp(t) {
            let l = self.operand_kind(ts, prev_sig(ts, i)).0;
            let r = self.operand_kind(ts, next_sig(ts, i)).0;
            l || r || t.is("LIKE")
        } else {
            // a string literal next to a comparison
            prev_sig(ts, i).is_some_and(|p| is_cmp(&ts[p]))
                || next_sig(ts, i).is_some_and(|n| is_cmp(&ts[n]))
        };
        if hit {
            self.step_ts("tsql.expr.string-compare", &ts[i..=i]);
            self.ci_note();
        }
    }

    /// PostgreSQL: a literal LIKE pattern in PostgreSQL's syntax
    /// (`like::tsql_to_postgres`): T-SQL's `[c]` classes become the
    /// character, escaped with `\` where PostgreSQL would read a wildcard,
    /// and T-SQL's literal `\` is doubled, since `\` is PostgreSQL's default
    /// escape. A class with no exact form, or an ESCAPE clause, is refused.
    fn like_pattern(&mut self, ts: &[T], i: usize, lit: &str, o: &mut String) {
        let at = &ts[i..=i];
        if next_sig(ts, i).is_some_and(|j| ts[j].is("ESCAPE")) {
            self.step_ts("tsql.expr.like-pattern", at);
            self.note(
                Status::NotConverted,
                "tsql.expr.like-pattern",
                "LIKE … ESCAPE: not converted yet; T-SQL's brackets and PostgreSQL's escapes interact differently with an escape character",
            );
            o.push_str(lit);
            return;
        }
        let value = string_value(lit);
        match sqldiff_equiv::equiv::like::tsql_to_postgres(&value) {
            Ok(p) if p == value => o.push_str(lit),
            Ok(p) => {
                self.step_ts_with("tsql.expr.like-pattern", at, p.clone());
                o.push_str(&format!("'{}'", p.replace('\'', "''")));
            }
            Err(why) => {
                self.step_ts("tsql.expr.like-pattern", at);
                self.note(
                    Status::NotConverted,
                    "tsql.expr.like-pattern",
                    &format!("LIKE pattern: {why}"),
                );
                o.push_str(lit);
            }
        }
    }

    /// A date and time literal with a seventh fractional digit: compared with
    /// or converted to a date and time, PostgreSQL rounds it to microseconds
    /// (checked on PostgreSQL 18: '9999-12-31 23:59:59.9999999' becomes
    /// 10000-01-01 00:00:00), where T-SQL keeps it.
    fn fraction_note(&mut self, t: &T, lit: &str) {
        if self.db2() {
            return;
        }
        let Some(body) = lit.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) else {
            return;
        };
        if sqldiff_equiv::equiv::literal::fraction_digits(body).is_some_and(|n| n > 6) {
            self.step_ts("tsql.expr.literal-fraction", std::slice::from_ref(t));
            self.note(Status::Assumptions, "ASM-LITERAL-FRACTION", "A date and time literal with 7 fractional digits: where it meets a date and time value, T-SQL keeps the 100 ns digit and PostgreSQL rounds it to microseconds ('9999-12-31 23:59:59.9999999' becomes 10000-01-01 00:00:00). Equal only if no stored value lies within half a microsecond of the literal without being equal to it (data moved with the same rounding).");
        }
    }

    /// A date or date-and-time literal assigned to a variable of T-SQL type
    /// `dt`, for Db2 for i: the ISO text of the value T-SQL stores. Db2 for i
    /// reads neither T-SQL's compact `yyyymmdd` nor `yyyymmdd hh:mm:ss` as a
    /// date or timestamp (fact V33: a date string is ISO, USA, EUR, JIS, the
    /// job's format or `yyyyddd`; a timestamp string without separators has
    /// 14 to 26 digits), so `'20200101'` would fail there at run time. None
    /// when `ts` is not one such literal or T-SQL would round it.
    fn date_store(&mut self, dt: Dt, ts: &[T]) -> Option<String> {
        use sqldiff_equiv::equiv::literal::{iso_tsql, Target};
        if !self.db2() {
            return self.end_of_time_store(dt, ts);
        }
        let target = match dt {
            Dt::Date => Target::Date,
            Dt::DateTime2(p) if p <= 7 => Target::Timestamp { digits: p },
            Dt::DateTime => Target::Datetime,
            Dt::SmallDateTime => Target::Smalldatetime,
            _ => return None,
        };
        let [i] = sig(ts)[..] else {
            return None;
        };
        let t = &ts[i];
        if t.k != STRING {
            return None;
        }
        let lit = t.s.strip_prefix(['N', 'n']).unwrap_or(&t.s);
        let body = lit.strip_prefix('\'').and_then(|x| x.strip_suffix('\''))?;
        if body.contains('\'') {
            return None;
        }
        let (text, asm) = iso_tsql(body, target)?;
        if let Some((id, why)) = asm {
            self.note(Status::Assumptions, id, why);
        }
        self.note(Status::Assumptions, "ASM-FACT-V33", "A date or timestamp literal is written in the ISO form ('yyyy-mm-dd', 'yyyy-mm-dd hh:mm:ss.n'), which Db2 for i reads as that value when it is assigned, as it does in a CAST (fact V33, not checked on a real system). T-SQL's compact 'yyyymmdd' is not a Db2 for i date or timestamp string.");
        self.step_ts("tsql.expr.datetime-literal", &ts[i..=i]);
        Some(format!("'{text}'"))
    }

    /// T-SQL's end of time '9999-12-31 23:59:59.9999999' (any spelling)
    /// assigned to a datetime2(7) variable, for PostgreSQL: its timestamp
    /// keeps 6 digits and would round it to 10000-01-01 00:00:00, so it is
    /// written '9999-12-31 23:59:59.999999' under `ASM-END-OF-TIME` (Davy,
    /// 2026-10-29: 6 digits under an assumption). Any other 7-digit literal
    /// stays as written.
    fn end_of_time_store(&mut self, dt: Dt, ts: &[T]) -> Option<String> {
        use sqldiff_equiv::equiv::literal::{iso_tsql, Target};
        if dt != Dt::DateTime2(7) {
            return None;
        }
        let [i] = sig(ts)[..] else {
            return None;
        };
        let t = &ts[i];
        if t.k != STRING {
            return None;
        }
        let lit = t.s.strip_prefix(['N', 'n']).unwrap_or(&t.s);
        let body = lit.strip_prefix('\'').and_then(|x| x.strip_suffix('\''))?;
        let (text, _) = iso_tsql(body, Target::Timestamp { digits: 7 })?;
        if text != "9999-12-31 23:59:59.9999999" {
            return None;
        }
        self.note(Status::Assumptions, "ASM-END-OF-TIME", END_OF_TIME_NOTE);
        self.step_ts("tsql.expr.end-of-time-literal", &ts[i..=i]);
        Some("'9999-12-31 23:59:59.999999'".into())
    }

    fn ci_note(&mut self) {
        let text = self.pick(
            "String comparison: T-SQL's default collation is case-insensitive, and T-SQL ignores trailing spaces when it compares; PostgreSQL compares case-sensitively and counts trailing spaces in varchar and text. Equal only if no compared value differs from another only in letter case, in trailing spaces, or in characters T-SQL's collation treats as equal (the default equates N'æ' and N'ae', N'ß' and N'ss', full- and half-width letters).",
            "String comparison: T-SQL's default collation is case-insensitive; Db2 for i compares by the sort sequence, case-sensitively with the default *HEX. Both ignore trailing blanks (fact V8). Equal only if the data's case is consistent (or the routine uses SRTSEQ(*LANGIDSHR)).",
        ).to_string();
        self.note(Status::Assumptions, "ASM-CI-COLLATION", &text);
    }

    /// `WITH (NOLOCK)` and friends after a table name. Returns the closing paren.
    fn table_hint(&mut self, ts: &[T], open: usize) -> Option<usize> {
        let r = matching(ts, open)?;
        let words: Vec<String> = ts[open + 1..r]
            .iter()
            .filter(|t| t.k == IDENT)
            .map(T::up)
            .collect();
        const READS: &[&str] = &[
            "NOLOCK",
            "READUNCOMMITTED",
            "READCOMMITTED",
            "READCOMMITTEDLOCK",
            "NOWAIT",
            "INDEX",
            "FORCESEEK",
        ];
        const LOCKS: &[&str] = &[
            "UPDLOCK",
            "HOLDLOCK",
            "ROWLOCK",
            "PAGLOCK",
            "TABLOCK",
            "TABLOCKX",
            "XLOCK",
            "SERIALIZABLE",
            "READPAST",
            "REPEATABLEREAD",
        ];
        if words.is_empty()
            || !words
                .iter()
                .all(|w| READS.contains(&w.as_str()) || LOCKS.contains(&w.as_str()))
        {
            return None;
        }
        if words.iter().any(|w| LOCKS.contains(&w.as_str())) {
            let text = self.pick(
                "Lock hints were dropped. To keep the locking, add FOR UPDATE (UPDLOCK), FOR UPDATE SKIP LOCKED (READPAST) or a stricter isolation level (HOLDLOCK/SERIALIZABLE).",
                "Lock hints were dropped. To keep the locking, add FOR UPDATE (UPDLOCK), SKIP LOCKED DATA (READPAST), an isolation clause such as WITH RR (HOLDLOCK/SERIALIZABLE), or USE AND KEEP EXCLUSIVE LOCKS (its rules on SELECT INTO were not checked, fact V15).",
            ).to_string();
            self.note(Status::Decision, "tsql.lock-hint", &text);
        } else if words
            .iter()
            .any(|w| w == "NOLOCK" || w == "READUNCOMMITTED")
        {
            let text = self.pick(
                "NOLOCK was dropped: PostgreSQL never reads uncommitted rows. Results differ only while other transactions are writing.",
                "NOLOCK was dropped: under *CS only committed rows are read; add WITH UR to the query to read uncommitted rows as NOLOCK does. Results differ only while other transactions are writing.",
            ).to_string();
            self.note(Status::Assumptions, "ASM-NOLOCK", &text);
        } else {
            self.note(
                Status::Converted,
                "tsql.plan-hint",
                "Plan hints were dropped; they do not change results.",
            );
        }
        Some(r)
    }

    /// The running procedure's own name (`OBJECT_NAME(@@PROCID)`) or schema
    /// (`OBJECT_SCHEMA_NAME(@@PROCID)`), as its header writes it, or why it
    /// is not known.
    fn own_name_part(&self, schema: bool) -> Result<String, &'static str> {
        if self.mode != Mode::Proc || self.trigger.is_some() {
            return Err("only a procedure's own name is known here (outside a module @@PROCID is 0, in a trigger it is the trigger's id, and an inlined function may see its caller's)");
        }
        let parts = &self.routine_parts;
        let Some(last) = parts.last() else {
            return Err("the routine's name could not be read");
        };
        if last.starts_with('#') {
            return Err("a temporary procedure's stored name is not the name it was created with");
        }
        if !schema {
            return Ok(last.clone());
        }
        match parts.len() {
            n if n >= 2 => Ok(parts[n - 2].clone()),
            _ => Err("the header names no schema, so the routine's schema is its creator's default schema, which the source does not show"),
        }
    }

    fn now(&mut self) -> String {
        if self.db2() {
            self.note(Status::Assumptions, "ASM-TIME-SOURCE", "Current time: both evaluate once per statement (fact V20), but Db2 for i uses the job's time zone where T-SQL uses the server clock. Equal if the job runs in the server's time zone. CURRENT TIMESTAMP has 6 fractional digits.");
            return "CURRENT TIMESTAMP".into();
        }
        self.note(Status::Assumptions, "ASM-TIME-SOURCE", "Current time: both use the statement start, but PostgreSQL uses the session time zone where T-SQL uses the server clock. Equal if the session time zone is the server's.");
        "statement_timestamp()::timestamp".into()
    }

    /// Built-in function rewrites. `None` keeps the call as written.
    fn func(&mut self, name: &str, args: &[T]) -> Option<String> {
        if self.db2() {
            return self.func_db2(name, args);
        }
        let a = split_commas(args);
        let n = a.len();
        let e = |cx: &mut Self, k: usize| cx.expr(a[k]).trim().to_string();
        Some(match (name, n) {
            ("GETDATE" | "SYSDATETIME", 0) => self.now(),
            ("GETUTCDATE" | "SYSUTCDATETIME", 0) => {
                "(statement_timestamp() AT TIME ZONE 'UTC')".into()
            }
            ("ISNULL", 2) => {
                self.note(Status::Assumptions, "ASM-ISNULL-TYPE", "ISNULL becomes COALESCE: ISNULL takes the type of its first argument (it can truncate), COALESCE the widest type. Equal unless the fallback is longer or wider than the first argument.");
                let x = e(self, 0);
                // ISNULL converts the fallback to the first argument's type.
                let y = if self.is_bit(a[0]) {
                    self.bit_store_text(a[1])
                } else {
                    e(self, 1)
                };
                format!("COALESCE({x}, {y})")
            }
            // In a CHECK constraint, under ASM-JSON-PATH-VALUES: on the
            // documents it allows both give 1; on text that is not JSON the
            // cast fails where ISJSON gives 0, and both refuse the row.
            ("ISJSON", 1) if self.in_table_check => {
                self.note(Status::Assumptions, "ASM-JSON-PATH-VALUES", "ISJSON in a CHECK constraint becomes json_typeof of the value cast to json: 1 for an object or array, 0 for other JSON, NULL for NULL. Text that is not JSON makes ISJSON 0 and the cast fail, so both refuse the row, with another error. The rows are the same when the documents are valid JSON objects or arrays without duplicate keys, keys written with escapes, or \\u0000 and unpaired surrogate escapes (ASM-JSON-PATH-VALUES).");
                let x = e(self, 0);
                sqldiff_equiv::equiv::canon::pg_template(sqldiff_equiv::equiv::canon::ISJSON_PG, &x)
            }
            // LEFT and RIGHT: PostgreSQL's left and right read a negative
            // count as "all but", where T-SQL raises (Msg 536). A literal
            // count from 0 up keeps them; otherwise substr, which raises on
            // a negative length too and agrees on every string and count
            // (trailing spaces, NULL, past the end; SQL Server 2022 against
            // PostgreSQL 18, eval/builtins/2026-10-30-lr). RIGHT reads the
            // string and the count twice, so both must be safe to.
            ("LEFT" | "RIGHT", 2) if a[1].iter().any(|t| t.sig()) => {
                let count = trimmed(a[1]);
                if let [t] = count {
                    if t.k == NUMBER && t.s.parse::<u32>().is_ok() {
                        return None;
                    }
                }
                let (x, k) = (e(self, 0), e(self, 1));
                if name == "LEFT" {
                    format!("substr({x}, 1, {k})")
                } else if simple_operand(a[0]) && length_operand(a[1]) {
                    format!("substr({x}, length({x}) - ({k}) + 1, {k})")
                } else {
                    self.note(Status::NotConverted, "tsql.right", "RIGHT with a computed string or count: PostgreSQL's right reads a negative count as \"all but\" where T-SQL raises, and the substr form reads both twice. Store them in variables, then convert.");
                    return None;
                }
            }
            // PARSENAME(x, k), k from 1 to 4: the regular-expression form
            // `parsename_pg` (equal on every name, sqldiff_core has the
            // runs). It reads x six times, so x must be safe to.
            ("PARSENAME", 2) => {
                let k = match trimmed(a[1]) {
                    [t] if t.k == NUMBER => t.s.parse::<u32>().ok().filter(|k| (1..=4).contains(k)),
                    _ => None,
                };
                let Some(k) = k.filter(|_| simple_operand(a[0])) else {
                    self.note(Status::NotConverted, "tsql.parsename", "PARSENAME of a computed name or with a part number other than a literal from 1 to 4: the PostgreSQL form reads the name several times. Store it in a variable, then convert.");
                    return None;
                };
                let x = e(self, 0);
                sqldiff_equiv::equiv::canon::pg_template(
                    &sqldiff_equiv::equiv::canon::parsename_pg(k),
                    &x,
                )
            }
            ("LEN", 1) => format!("length(rtrim({}))", e(self, 0)),
            ("DATALENGTH", 1) => {
                self.note(Status::Assumptions, "ASM-DATALENGTH", "DATALENGTH becomes octet_length: byte counts differ for NVARCHAR (UTF-16 in T-SQL, UTF-8 in PostgreSQL).");
                format!("octet_length({})", e(self, 0))
            }
            ("CHARINDEX", 2) => {
                self.ci_note();
                let (x, y) = (e(self, 0), e(self, 1));
                // CHARINDEX finds an empty needle nowhere, strpos at 1, and
                // both are NULL for a NULL argument: CHARINDEX('', 'abc') = 0
                // and CHARINDEX('', NULL) IS NULL (SQL Server 2022). A literal
                // needle shows it is not empty. Otherwise strpos is corrected
                // by one for an empty needle, which keeps NULL: NULL - 0,
                // NULL - 1 and strpos(s, NULL) - NULL are NULL. (A CASE that
                // gives 0 for an empty needle gives 0 for a NULL haystack
                // too.) The haystack is read once, the needle twice, so the
                // needle must be safe to evaluate twice.
                if nonempty_literal(a[0]) || self.nonempty_concat(a[0]) {
                    format!("strpos({y}, {x})")
                } else if simple_operand(a[0]) {
                    format!("(strpos({y}, {x}) - (length({x}) = 0)::int)")
                } else {
                    self.note(Status::NotConverted, "tsql.charindex", "CHARINDEX of a computed needle: CHARINDEX finds an empty needle nowhere (0), strpos at 1, so the needle must be tested first. Store it in a variable, then convert.");
                    return None;
                }
            }
            // CHARINDEX(x, s, start): searching from `start` is searching
            // the whole string when start < 1, and NULL when start is NULL.
            // PostgreSQL's strpos has no start, so it searches
            // substr(s, start) (the whole string for start < 1, NULL for
            // NULL) and adds start - 1 back; a position of 0 (not found) and
            // an empty needle give 0. `- 1 + greatest(start, 1)` cannot
            // overflow, as `strpos + start - 1` could for an empty needle
            // and start 2147483647. Checked against SQL Server 2022 under a
            // case-sensitive collation for 576 needle, string and start
            // combinations (NULL, empty, negative, 0, past the end, the int
            // bounds): eval/builtins/2026-10-30-am. Every argument is read
            // more than once, so each must be safe to evaluate twice.
            ("CHARINDEX", 3) => {
                if !(simple_operand(a[0]) && simple_operand(a[1]) && additive_operand(a[2])) {
                    self.note(Status::NotConverted, "tsql.charindex", "CHARINDEX with a start position whose arguments are computed: the PostgreSQL form reads each argument more than once. Store them in variables, then convert.");
                    return None;
                }
                self.ci_note();
                let (x, y, st) = (e(self, 0), e(self, 1), e(self, 2));
                format!("((strpos(substr({y}, {st}), {x}) - 1 + greatest({st}, 1)) * (strpos(substr({y}, {st}), {x}) > 0 AND length({x}) > 0)::int)")
            }
            ("NEWID", 0) => "gen_random_uuid()".into(),
            ("DB_NAME", 0) => {
                self.note(Status::Assumptions, "ASM-SAME-DATABASE-NAME", "DB_NAME() becomes current_database(): equal if the PostgreSQL database has the same name, letter for letter, as the SQL Server database.");
                "current_database()".into()
            }
            // Code points 1 to 127 are the same character in every code page and in
            // Unicode. 0 (`chr(0)` is an error), 128 to 255 (the database's code
            // page decides) and a value only known at run time stay unconverted.
            ("CHAR", 1) => {
                let text: String = a[0]
                    .iter()
                    .filter(|t| t.sig())
                    .map(|t| t.s.as_str())
                    .collect();
                match text.parse::<u8>() {
                    Ok(code @ 1..=127) => format!("chr({code})"),
                    _ => return None,
                }
            }
            // NCHAR: the same for code points 1 to 127.
            ("NCHAR", 1) => {
                let text: String = a[0]
                    .iter()
                    .filter(|t| t.sig())
                    .map(|t| t.s.as_str())
                    .collect();
                match text.parse::<u8>() {
                    Ok(code @ 1..=127) => format!("chr({code})"),
                    _ => {
                        self.note(Status::NotConverted, "tsql.nchar", "NCHAR() of a value other than a literal from 1 to 127: NCHAR returns a UTF-16 code unit (or NULL out of range), chr() a code point in the database encoding (an error for 0); not converted.");
                        return None;
                    }
                }
            }
            ("QUOTENAME", 1) => {
                self.note(Status::Assumptions, "ASM-QUOTENAME-IDENT", "QUOTENAME becomes quote_ident: both make the value usable as one identifier, but quote_ident adds double quotes only when needed and QUOTENAME returns NULL for more than 128 characters. Equal only where the result is used as a PostgreSQL identifier, never as text.");
                format!("quote_ident({})", e(self, 0))
            }
            ("RAND", 0) => {
                self.note(Status::Assumptions, "ASM-RAND-PER-QUERY", "RAND() becomes random(): T-SQL evaluates RAND() once per query, random() once per row. Equal where the statement produces a single value (an assignment or a query returning one row).");
                "random()".into()
            }
            ("DATEFROMPARTS", 3) => {
                let (y, m, d) = (e(self, 0), e(self, 1), e(self, 2));
                format!("make_date({y}, {m}, {d})")
            }
            ("IIF", 3) => {
                let bits = self.bit_results(&[a[1], a[2]]);
                let r = |cx: &mut Self, k: usize| match bits[k - 1] {
                    Some(b) => b.to_string(),
                    None => e(cx, k),
                };
                let (c, x, y) = (e(self, 0), r(self, 1), r(self, 2));
                format!("(CASE WHEN {c} THEN {x} ELSE {y} END)")
            }
            ("REPLICATE", 2) => {
                let (x, y) = (e(self, 0), e(self, 1));
                format!("repeat({x}, {y})")
            }
            ("SCOPE_IDENTITY", 0) => {
                self.note(Status::Decision, "pg.lastval", "SCOPE_IDENTITY() becomes lastval(), which also sees sequence values used by triggers and other statements in the session. Prefer INSERT … RETURNING id INTO v_id.");
                "lastval()".into()
            }
            ("ERROR_MESSAGE", 0) if self.in_catch => "SQLERRM".into(),
            ("ERROR_NUMBER", 0) if self.in_catch => {
                self.note(Status::Decision, "pg.sqlstate", "ERROR_NUMBER() becomes SQLSTATE: a five-character code, not a number, so comparisons against T-SQL error numbers must be rewritten.");
                "SQLSTATE".into()
            }
            ("CAST", 1) => {
                let at = crate::tok::find_word(a[0], 0, "AS")?;
                return self.cast_pg(&a[0][..at], &a[0][at + 1..]);
            }
            ("CONVERT", 2) => return self.cast_pg(a[1], a[0]),
            ("CONVERT", 3) => return self.convert_style(&a),
            ("DATEADD", 3) => return self.dateadd(&a),
            ("DATEPART", 2) => {
                let p = self.expr(a[0]);
                if is_weekday(&p) {
                    self.note(Status::Assumptions, "ASM-TSQL-DATEFIRST-7", "DATEPART(weekday, …) becomes EXTRACT(DOW …) + 1: Sunday is 1, as with SET DATEFIRST 7 (the us_english default). Equal if the session keeps DATEFIRST 7.");
                    return Some(format!("(EXTRACT(DOW FROM {})::int + 1)", e(self, 1)));
                }
                if let Some(part) = fraction_part(&p) {
                    return self.datepart_fraction(part, a[1]);
                }
                match date_part(&p)? {
                    // EXTRACT(SECOND …) keeps the fraction and ::int rounds it
                    // (59.9 → 60); DATEPART truncates (59).
                    "second" => format!("floor(EXTRACT(SECOND FROM {}))::int", e(self, 1)),
                    part => format!("EXTRACT({part} FROM {})::int", e(self, 1)),
                }
            }
            ("YEAR" | "MONTH" | "DAY", 1) => format!("EXTRACT({name} FROM {})::int", e(self, 0)),
            ("DATEDIFF", 3)
                if matches!(date_part(&self.expr(a[0])), Some("day" | "month" | "year")) =>
            {
                // Boundary counts, exactly as T-SQL defines them.
                let part = date_part(&self.expr(a[0])).unwrap();
                let (x, y) = (e(self, 1), e(self, 2));
                match part {
                    "day" => format!("(({y})::date - ({x})::date)"),
                    "year" => format!("(EXTRACT(YEAR FROM {y}) - EXTRACT(YEAR FROM {x}))::int"),
                    _ => format!("((EXTRACT(YEAR FROM {y}) - EXTRACT(YEAR FROM {x})) * 12 + EXTRACT(MONTH FROM {y}) - EXTRACT(MONTH FROM {x}))::int"),
                }
            }
            ("DATEDIFF", 3) if datediff_unit(&self.expr(a[0])).is_some() => {
                return self.datediff_time(&a)
            }
            ("DATEDIFF", 3) => {
                self.note(Status::NotConverted, "tsql.datediff", "DATEDIFF counts boundaries crossed (DATEDIFF(year, '2024-12-31', '2025-01-01') = 1); PostgreSQL subtraction gives elapsed time. Needs a per-unit rewrite.");
                return None;
            }
            ("OBJECT_NAME" | "OBJECT_SCHEMA_NAME", 1) if is_procid(a[0]) => {
                let part = match self.own_name_part(name == "OBJECT_SCHEMA_NAME") {
                    Ok(p) => p,
                    Err(why) => {
                        self.note(
                            Status::NotConverted,
                            &format!("tsql.{}", name.to_ascii_lowercase()),
                            &format!("{name}(@@PROCID): {why}"),
                        );
                        return None;
                    }
                };
                self.note(Status::Assumptions, "ASM-PROCID-NAME", PROCID_NAME);
                format!("'{}'", part.replace('\'', "''"))
            }
            (
                "OBJECT_ID" | "FORMAT" | "STR" | "STUFF" | "PATINDEX" | "DATENAME" | "SUSER_SNAME"
                | "XACT_STATE" | "ERROR_SEVERITY" | "ERROR_STATE" | "ERROR_LINE"
                | "ERROR_PROCEDURE",
                _,
            ) => {
                let text = match builtin_refusal(name) {
                    Some(why) => format!("{name}(): {why}"),
                    None => format!("{name}() has no rule yet."),
                };
                let rule = if server_metadata(name) {
                    METADATA.to_string()
                } else {
                    format!("tsql.{}", name.to_ascii_lowercase())
                };
                self.note(Status::NotConverted, &rule, &text);
                return None;
            }
            _ => return None,
        })
    }

    /// Db2 for i built-in rewrites. `None` keeps the call as written.
    fn func_db2(&mut self, name: &str, args: &[T]) -> Option<String> {
        let a = split_commas(args);
        let n = a.len();
        let e = |cx: &mut Self, k: usize| cx.expr(a[k]).trim().to_string();
        Some(match (name, n) {
            ("GETDATE" | "SYSDATETIME", 0) => self.now(),
            ("GETUTCDATE" | "SYSUTCDATETIME", 0) => {
                self.note(Status::Assumptions, "ASM-DB2-UTC", "UTC time becomes CURRENT TIMESTAMP - CURRENT TIMEZONE, using the job's current UTC offset; around a daylight-saving change the result can be off by the change. Db2 for i UTC helpers were not checked (fact V13).");
                "(CURRENT TIMESTAMP - CURRENT TIMEZONE)".into()
            }
            ("ISNULL", 2) => {
                self.note(Status::Assumptions, "ASM-ISNULL-TYPE", "ISNULL becomes COALESCE: ISNULL takes the type of its first argument (it can truncate), COALESCE the widest type. Equal unless the fallback is longer or wider than the first argument.");
                let x = e(self, 0);
                // ISNULL converts the fallback to the first argument's type.
                let y = if self.is_bit(a[0]) {
                    self.bit_store_text(a[1])
                } else {
                    e(self, 1)
                };
                format!("COALESCE({x}, {y})")
            }
            ("LEN", 1) => {
                self.note(Status::Assumptions, "ASM-DB2-LENGTH", "LEN becomes LENGTH(RTRIM(…)), which counts characters for single-byte and NVARCHAR (UTF-16) data but bytes for UTF-8 (CCSID 1208) columns.");
                format!("LENGTH(RTRIM({}))", e(self, 0))
            }
            ("CHARINDEX", 2) => {
                self.ci_note();
                let (x, y) = (e(self, 0), e(self, 1));
                format!("LOCATE({x}, {y})")
            }
            ("NEWID", 0) => {
                self.note(Status::Assumptions, "ASM-UUID-TEXT", "NEWID() becomes GENERATE_UUID(): a version 4 UUID as CHAR(36) in upper case, as a uniqueidentifier reads when converted to text (fact V13). It is a string, so it compares case-sensitively. Needs IBM i 7.6, or 7.4/7.5 with the Technology Refresh that added it.");
                "GENERATE_UUID()".into()
            }
            ("IIF", 3) => {
                let (c, x, y) = (e(self, 0), e(self, 1), e(self, 2));
                format!("(CASE WHEN {c} THEN {x} ELSE {y} END)")
            }
            ("REPLICATE", 2) => {
                let (x, y) = (e(self, 0), e(self, 1));
                format!("REPEAT({x}, {y})")
            }
            ("QUOTENAME", 1) => {
                self.note(Status::Assumptions, "ASM-QUOTENAME-IDENT", "QUOTENAME becomes a double-quoted identifier with embedded quotes doubled; QUOTENAME returns NULL for more than 128 characters. Equal only where the result is used as a Db2 for i identifier, never as text.");
                let x = e(self, 0);
                format!("('\"' || REPLACE({x}, '\"', '\"\"') || '\"')")
            }
            ("RAND", 0) => {
                self.note(Status::Assumptions, "ASM-RAND-PER-QUERY", "RAND() stays RAND(): T-SQL evaluates RAND() once per query, Db2 once per row. Equal where the statement produces a single value (an assignment or a query returning one row).");
                "RAND()".into()
            }
            ("SCOPE_IDENTITY", 0) => {
                self.note(Status::Assumptions, "ASM-IDENTITY-VAL-LOCAL", "SCOPE_IDENTITY() becomes IDENTITY_VAL_LOCAL(): both give the last identity value assigned at the same nesting level. Assumes the INSERT before it is a single-row INSERT … VALUES; after a multi-row INSERT the two may differ (not checked).");
                "IDENTITY_VAL_LOCAL()".into()
            }
            ("ERROR_MESSAGE", 0) if self.in_catch => "v_error_message".into(),
            ("ERROR_NUMBER", 0) if self.in_catch => {
                self.note(Status::Decision, "db2.sqlcode", "ERROR_NUMBER() becomes the SQLCODE of the error (DB2_RETURNED_SQLCODE): a Db2 number, not T-SQL's, so comparisons against T-SQL error numbers must be rewritten.");
                "v_error_number".into()
            }
            ("CAST", 1) => {
                let at = crate::tok::find_word(a[0], 0, "AS")?;
                let x = self.expr(&a[0][..at]).trim().to_string();
                self.in_cast = true;
                let ty = self.ty(&a[0][at + 1..]);
                self.in_cast = false;
                let (ty, _, numeric) = ty.ok()?;
                if numeric {
                    self.cast_note(&a[0][..at]);
                }
                format!("CAST({x} AS {ty})")
            }
            ("CONVERT", 2) => {
                self.in_cast = true;
                let ty = self.ty(a[0]);
                self.in_cast = false;
                let (ty, _, numeric) = ty.ok()?;
                if numeric {
                    self.cast_note(a[1]);
                }
                format!("CAST({} AS {ty})", e(self, 1))
            }
            ("CONVERT", 3) => {
                self.note(Status::NotConverted, "tsql.convert-style", "CONVERT with a style code: use VARCHAR_FORMAT / TIMESTAMP_FORMAT with the matching format.");
                return None;
            }
            ("DATEADD", 3) => return self.dateadd(&a),
            ("DATEPART", 2) => {
                let part = date_part(&self.expr(a[0]))?;
                format!("{}({})", part.to_ascii_uppercase(), e(self, 1))
            }
            ("DATEDIFF", 3)
                if matches!(date_part(&self.expr(a[0])), Some("day" | "month" | "year")) =>
            {
                // Boundary counts, exactly as T-SQL defines them.
                let part = date_part(&self.expr(a[0])).unwrap();
                let (x, y) = (e(self, 1), e(self, 2));
                match part {
                    "day" => format!("(DAYS({y}) - DAYS({x}))"),
                    "year" => format!("(YEAR({y}) - YEAR({x}))"),
                    _ => format!("((YEAR({y}) - YEAR({x})) * 12 + MONTH({y}) - MONTH({x}))"),
                }
            }
            ("DATEDIFF", 3) => {
                self.note(Status::NotConverted, "tsql.datediff", "DATEDIFF counts boundaries crossed (DATEDIFF(year, '2024-12-31', '2025-01-01') = 1); Db2 date subtraction gives elapsed durations. Needs a per-unit rewrite.");
                return None;
            }
            ("DATALENGTH", 1) => {
                self.note(
                    Status::NotConverted,
                    "tsql.datalength",
                    "DATALENGTH: byte counts depend on the column's CCSID; no rule yet.",
                );
                return None;
            }
            (
                "OBJECT_ID" | "FORMAT" | "STR" | "STUFF" | "PATINDEX" | "DATENAME" | "SUSER_SNAME"
                | "XACT_STATE" | "ERROR_SEVERITY" | "ERROR_STATE" | "ERROR_LINE"
                | "ERROR_PROCEDURE" | "ERROR_MESSAGE" | "ERROR_NUMBER",
                _,
            ) => {
                self.note(
                    Status::NotConverted,
                    &format!("tsql.{}", name.to_ascii_lowercase()),
                    &format!("{name}() has no rule yet."),
                );
                return None;
            }
            _ => return None,
        })
    }

    /// PostgreSQL: `NEXT VALUE FOR seq` at `ts[i]` → `nextval('seq')`, and
    /// the index of the name's last token.
    fn next_value(&mut self, ts: &[T], i: usize) -> Option<(String, usize)> {
        let v = next_sig(ts, i).filter(|&j| ts[j].is("VALUE"))?;
        let f = next_sig(ts, v).filter(|&j| ts[j].is("FOR"))?;
        let first = next_sig(ts, f)?;
        let mut end = first;
        while let Some(d) = next_sig(ts, end).filter(|&d| ts[d].k == DOT) {
            end = next_sig(ts, d)?;
        }
        let name = self.expr(&ts[first..=end]).trim().to_string();
        if ts.iter().filter(|t| t.is("NEXT")).count() > 1 {
            self.note(Status::Assumptions, "ASM-NEXT-VALUE-ONCE", "T-SQL gives every NEXT VALUE FOR of one sequence in a row the same value; PostgreSQL's nextval() advances on each call. Equal unless one statement asks for the same sequence twice.");
        }
        Some((format!("nextval('{}')", name.replace('\'', "''")), end))
    }

    /// A call kept as written must exist in the target: a T-SQL built-in the
    /// target does not have refuses the unit instead of passing through.
    /// PostgreSQL: `EXISTS (…)` at `ts[open]` that checks whether a dbo
    /// table or procedure exists (`sqldiff_equiv::equiv::objcheck`) becomes
    /// the same check on pg_catalog. The text and the closing parenthesis.
    fn catalog_exists(&mut self, ts: &[T], open: Option<usize>) -> Option<(String, usize)> {
        use sqldiff_equiv::equiv::objcheck;
        let open = open.filter(|&p| ts[p].k == L_PAREN)?;
        let close = matching(ts, open)?;
        let inner = &ts[open + 1..close];
        let text: Vec<&str> = sig(inner)
            .into_iter()
            .map(|i| inner[i].s.as_str())
            .collect();
        let root = sqldiff_syntax::parse(&text.join(" "), Dialect::Tsql).syntax();
        let toks = sqldiff_syntax::abstract_syntax::tokens(&root);
        let mut p = sqldiff_syntax::abstract_syntax::Parser::new(&toks, Dialect::Tsql);
        let q = p.select().ok()?;
        if !p.at_end() {
            return None;
        }
        let c = objcheck::tsql(&q)?;
        let what = match c.kind {
            objcheck::Kind::Table => "table (relkind r or p)",
            objcheck::Kind::Procedure => "procedure (prokind p)",
        };
        let text = format!(
            "The check whether dbo.{} exists becomes the same check on pg_catalog: a {what} of that name, compared without regard to letter case, in the default schema (current_schema()), where the converted object is created. {}.",
            c.name,
            objcheck::ASSUMPTION.1
        );
        self.note(Status::Assumptions, objcheck::ASSUMPTION.0, &text);
        Some((objcheck::postgres_text(&c), close))
    }

    /// `sys.name` at `ts[i]`: a SQL Server catalog view, dynamic management
    /// view or system function, which the target does not have.
    fn sys_catalog_note(&mut self, ts: &[T], i: usize) {
        let Some(n) = next_sig(ts, i).and_then(|d| next_sig(ts, d)) else {
            return;
        };
        if !matches!(ts[n].k, IDENT | QUOTED_IDENT) {
            return;
        }
        let name = tsql_unquote(&ts[n].s).to_ascii_lowercase();
        // System procedures (sys.sp_executesql, sys.sp_addextendedproperty)
        // and types (sys.geography) have rules of their own.
        if name.starts_with("sp_") || KNOWN_TYPES.contains(&name.to_ascii_uppercase().as_str()) {
            return;
        }
        let text = if self.db2() {
            format!("sys.{name} is SQL Server's system catalog; Db2 for i keeps its own catalog (QSYS2) with other rows and columns: rewrite this lookup by hand.")
        } else {
            format!("sys.{name}: {}", sys_catalog_refusal(&name))
        };
        let text =
            sqldiff_units::impossible::reason(sqldiff_units::impossible::INSTANCE_METADATA, &text);
        self.note(Status::NotConverted, METADATA, &text);
    }

    fn unmapped_builtin(&mut self, name: &str, args: &[T]) {
        use sqldiff_equiv::catalog::builtins::{self, Availability};
        let tsql = builtins::of(Dialect::Tsql).function(name, "9999") != Availability::Unknown;
        let target = builtins::of(self.to).function(name, "9999") != Availability::Unknown;
        if tsql && !target {
            let up = name.to_ascii_uppercase();
            // SERVERPROPERTY's property says what the check is about.
            let prop = match sig(args).as_slice() {
                [i] if up == "SERVERPROPERTY" && args[*i].k == STRING => {
                    let p = string_value(&args[*i].s);
                    serverproperty_refusal(&p).map(|why| (p, why))
                }
                _ => None,
            };
            let why = if self.db2() {
                None
            } else {
                builtin_refusal(&up)
            };
            let text = match (prop, why) {
                (Some((p, why)), _) if !self.db2() => format!("{up}('{p}'): {why}"),
                (_, Some(why)) => format!("{up}(): {why}"),
                _ => format!(
                    "{up}() is a T-SQL built-in that {} does not have; no rule yet.",
                    self.to.display_name()
                ),
            };
            let rule = if server_metadata(&up) {
                METADATA
            } else {
                "tsql.builtin"
            };
            // SQL Server's own metadata and hashes have no target
            // counterpart; every other built-in only lacks a rule.
            let text = if server_metadata(&up) {
                sqldiff_units::impossible::reason(
                    sqldiff_units::impossible::INSTANCE_METADATA,
                    &text,
                )
            } else if matches!(up.as_str(), "CHECKSUM" | "BINARY_CHECKSUM") {
                sqldiff_units::impossible::reason(sqldiff_units::impossible::HASH_FUNCTIONS, &text)
            } else {
                text
            };
            self.note(Status::NotConverted, rule, &text);
        }
    }

    /// Db2: a cast to a number of something that may be a string (fact V9).
    fn cast_note(&mut self, operand: &[T]) {
        let op = trimmed(operand);
        if let [t] = op {
            if t.k == NUMBER || self.operand_kind(op, Some(0)).1 {
                return;
            }
        }
        self.note(Status::Assumptions, "ASM-FACT-V9", "Cast to a number: T-SQL turns '' into 0, Db2 for i is expected to raise SQLSTATE 22018 (fact V9, not checked on a real system). Equal if the value is never an empty or blank string.");
    }

    /// Maps a T-SQL type to the target: (type, is string, is numeric). The
    /// mapping is one step, `tsql.type.<T-SQL type>` (`tsql.type.user-defined`
    /// for a type kept as written), with the target type.
    fn ty(&mut self, ts: &[T]) -> R<(String, bool, bool)> {
        let r = self.ty_map(ts)?;
        let t = trimmed(ts);
        let named = match t {
            [s, d, n, ..] if d.k == DOT && tsql_unquote(&s.s).eq_ignore_ascii_case("sys") => n,
            [n, ..] => n,
            [] => return Ok(r),
        };
        let up = tsql_unquote(&named.s).to_ascii_uppercase();
        let rule = if KNOWN_TYPES.contains(&up.as_str()) {
            format!("tsql.type.{}", up.to_ascii_lowercase())
        } else {
            "tsql.type.user-defined".to_string()
        };
        self.step_ts_with(&rule, t, r.0.clone());
        Ok(r)
    }

    /// Maps a T-SQL type to PostgreSQL: (type, is string, is numeric).
    fn ty_map(&mut self, ts: &[T]) -> R<(String, bool, bool)> {
        let ts = trimmed(ts);
        let Some(first) = ts.first() else {
            return no("missing type");
        };
        if let Some(a) = self.alias_type(ts) {
            let (domain, string, numeric, base) =
                (a.domain.clone(), a.string, a.numeric, a.base.clone());
            // The base type's own notes hold wherever the alias is used.
            self.ty_map(&base)?;
            return Ok((domain, string, numeric));
        }
        if let Some(d) = next_sig(ts, 0).filter(|&d| ts[d].k == DOT) {
            // `sys.geography` is the built-in type; any other schema holds a
            // user-defined type, which has no rule.
            if tsql_unquote(&first.s).eq_ignore_ascii_case("sys") && d + 1 < ts.len() {
                return self.ty_map(&ts[d + 1..]);
            }
            return no("user-defined type (schema-qualified): no rule yet");
        }
        let name = crate::tok::T {
            s: tsql_unquote(&first.s),
            ..first.clone()
        };
        let up = name.s.to_ascii_uppercase();
        let args: Vec<String> = match ts.iter().position(|t| t.k == L_PAREN) {
            Some(p) => split_commas(&ts[p + 1..matching(ts, p).unwrap_or(ts.len())])
                .iter()
                .map(|a| trimmed(a).iter().map(|t| t.s.clone()).collect::<String>())
                .collect(),
            None => Vec::new(),
        };
        let paren = |a: &[String]| {
            if a.is_empty() {
                String::new()
            } else {
                format!("({})", a.join(", "))
            }
        };
        let max = args.first().is_some_and(|a| a.eq_ignore_ascii_case("MAX"));
        if self.db2() {
            return self.ty_db2(&up, &args, max, ts);
        }
        // T-SQL defaults when the length or precision is left out.
        let len_default = if self.in_cast { "30" } else { "1" };
        let sized = |a: &[String]| {
            if a.is_empty() {
                format!("({len_default})")
            } else {
                format!("({})", a.join(", "))
            }
        };
        let frac = |cx: &mut Self, a: &[String]| -> String {
            match a.first().map(|p| p.parse::<u32>().unwrap_or(7)) {
                Some(p) if p <= 6 => format!("({p})"),
                _ => {
                    cx.note(Status::Assumptions, "ASM-FRACTIONAL-SECONDS", "T-SQL keeps 7 fractional digits (100 ns) by default; PostgreSQL keeps at most 6 (microseconds), so the last digit is rounded.");
                    String::new()
                }
            }
        };
        let num = |t: &str| (t.to_string(), false, true);
        let txt = |t: String| (t, true, false);
        Ok(match up.as_str() {
            "INT" | "INTEGER" => num("integer"),
            "BIGINT" => num("bigint"),
            "SMALLINT" => num("smallint"),
            "TINYINT" => {
                self.note(Status::Assumptions, "ASM-TINYINT", "TINYINT becomes smallint: values outside 0–255 are no longer rejected.");
                num("smallint")
            }
            "BIT" => {
                self.note(Status::Assumptions, "ASM-BIT-BOOLEAN", "BIT becomes boolean (the default mapping): code outside this conversion that reads or writes it must use FALSE/TRUE where T-SQL used 0/1.");
                ("boolean".into(), false, false)
            }
            "DECIMAL" | "NUMERIC" | "DEC" if args.is_empty() => num("numeric(18,0)"),
            "DECIMAL" | "NUMERIC" | "DEC" => (format!("numeric{}", paren(&args)), false, true),
            "MONEY" => num("numeric(19,4)"),
            "SMALLMONEY" => num("numeric(10,4)"),
            "FLOAT" => {
                if args.first().and_then(|a| a.parse::<u32>().ok()).is_some_and(|p| p <= 24) {
                    num("real")
                } else {
                    num("double precision")
                }
            }
            "REAL" => num("real"),
            "DATETIME" => {
                self.note(Status::Assumptions, "ASM-DATETIME-PRECISION", "DATETIME becomes timestamp(3): T-SQL rounds DATETIME to 1/300 s, PostgreSQL keeps milliseconds exactly.");
                ("timestamp(3)".into(), false, false)
            }
            "DATETIME2" => (format!("timestamp{}", frac(self, &args)), false, false),
            "SMALLDATETIME" => ("timestamp(0)".into(), false, false),
            "DATE" => ("date".into(), false, false),
            "TIME" => (format!("time{}", frac(self, &args)), false, false),
            "DATETIMEOFFSET" => {
                self.note(Status::Assumptions, "ASM-DATETIMEOFFSET", "DATETIMEOFFSET becomes timestamptz, which stores the instant but not the original offset.");
                (format!("timestamptz{}", paren(&args)), false, false)
            }
            "CHAR" | "NCHAR" => txt(format!("char{}", sized(&args))),
            "VARCHAR" | "NVARCHAR" if max => txt("text".into()),
            "VARCHAR" | "NVARCHAR" => txt(format!("varchar{}", sized(&args))),
            "TEXT" | "NTEXT" => txt("text".into()),
            "SYSNAME" => txt("varchar(128)".into()),
            "VARBINARY" | "BINARY" if !max => {
                self.note(Status::Assumptions, "ASM-BINARY-LENGTH", "bytea has no length limit: values longer than the T-SQL length are no longer rejected, and BINARY(n) values are no longer zero-padded.");
                ("bytea".into(), false, false)
            }
            "VARBINARY" | "BINARY" | "IMAGE" => ("bytea".into(), false, false),
            "UNIQUEIDENTIFIER" => ("uuid".into(), false, false),
            "XML" => ("xml".into(), false, false),
            "ROWVERSION" | "TIMESTAMP" => return no("ROWVERSION/TIMESTAMP: PostgreSQL has no automatic row version column; use xmin or a trigger-maintained column"),
            "GEOGRAPHY" => {
                self.note(Status::Assumptions, "ASM-POSTGIS-GEOGRAPHY", "GEOGRAPHY becomes PostGIS geography (no type modifier, so each value keeps its own SRID, as in SQL Server): the database has the postgis extension and its types are on the search path. A value is carried as it is; SQL Server's geography methods (STDistance, Lat, …) and PostGIS's functions differ, so every spatial expression is converted and checked on its own, and clients read PostGIS's formats.");
                ("geography".into(), false, false)
            }
            "HIERARCHYID" => return impossible(sqldiff_units::impossible::HIERARCHYID, "type HIERARCHYID: its values, ordering and methods (GetAncestor, IsDescendantOf, …) have no PostgreSQL counterpart (ltree is a different path type)"),
            "SQL_VARIANT" | "GEOMETRY" | "CURSOR" | "TABLE" => return no(format!("type {up} has no PostgreSQL equivalent rule yet")),
            _ => {
                self.note(Status::Assumptions, "ASM-USER-TYPE", "A type without a rule was kept as written: it must exist in PostgreSQL under that name.");
                let t: String = ts.iter().map(|t| t.s.clone()).collect();
                (self.expr_plain(&t), false, false)
            }
        })
    }

    /// Maps a T-SQL type to Db2 for i: (type, is string, is numeric).
    fn ty_db2(
        &mut self,
        up: &str,
        args: &[String],
        max: bool,
        ts: &[T],
    ) -> R<(String, bool, bool)> {
        let len_default = if self.in_cast { "30" } else { "1" };
        let sized = |a: &[String]| {
            if a.is_empty() {
                format!("({len_default})")
            } else {
                format!("({})", a.join(", "))
            }
        };
        let num = |t: &str| (t.to_string(), false, true);
        let txt = |t: String| (t, true, false);
        let other = |t: String| (t, false, false);
        let lob = |cx: &mut Self| {
            cx.note(Status::Decision, "db2.lob", "(N)VARCHAR(MAX) and (N)TEXT become CLOB/NCLOB, which cannot be compared, grouped or indexed directly. If the values stay short, choose VARCHAR(n) (up to 32739 bytes) instead.");
        };
        Ok(match up {
            "INT" | "INTEGER" => num("INTEGER"),
            "BIGINT" => num("BIGINT"),
            "SMALLINT" => num("SMALLINT"),
            "TINYINT" => {
                self.note(Status::Assumptions, "ASM-TINYINT", "TINYINT becomes SMALLINT: values outside 0–255 are no longer rejected.");
                num("SMALLINT")
            }
            "BIT" => {
                self.note(Status::Assumptions, "ASM-BIT-SMALLINT", BIT_SMALLINT);
                num("SMALLINT")
            }
            "DECIMAL" | "NUMERIC" | "DEC" if args.is_empty() => num("DECIMAL(18, 0)"),
            "DECIMAL" | "NUMERIC" | "DEC" => (format!("DECIMAL({})", args.join(", ")), false, true),
            "MONEY" => num("DECIMAL(19, 4)"),
            "SMALLMONEY" => num("DECIMAL(10, 4)"),
            "FLOAT" => {
                if args.first().and_then(|a| a.parse::<u32>().ok()).is_some_and(|p| p <= 24) {
                    num("REAL")
                } else {
                    num("DOUBLE")
                }
            }
            "REAL" => num("REAL"),
            "DATETIME" => {
                self.note(Status::Assumptions, "ASM-DATETIME-PRECISION", "DATETIME becomes TIMESTAMP(3): T-SQL rounds DATETIME to 1/300 s, Db2 for i keeps milliseconds exactly.");
                other("TIMESTAMP(3)".into())
            }
            "DATETIME2" => other(format!(
                "TIMESTAMP({})",
                args.first().map_or("7", String::as_str)
            )),
            "SMALLDATETIME" => {
                self.note(Status::Assumptions, "ASM-SMALLDATETIME", "SMALLDATETIME becomes TIMESTAMP(0): T-SQL rounds to the minute, TIMESTAMP(0) keeps the seconds.");
                other("TIMESTAMP(0)".into())
            }
            "DATE" => other("DATE".into()),
            "TIME" => {
                if args.first().map_or(true, |p| p != "0") {
                    self.note(Status::Assumptions, "ASM-DB2-TIME-FRACTION", "Db2 for i TIME has no fractional seconds, so they are dropped. Use TIMESTAMP where they matter.");
                }
                other("TIME".into())
            }
            "DATETIMEOFFSET" => return no("DATETIMEOFFSET: Db2 for i has no type with a time zone; store a UTC TIMESTAMP and the offset"),
            "CHAR" => txt(format!("CHAR{}", sized(args))),
            "NCHAR" => txt(format!("NCHAR{}", sized(args))),
            "VARCHAR" if max => {
                lob(self);
                txt("CLOB(2G)".into())
            }
            "NVARCHAR" if max => {
                lob(self);
                txt("NCLOB(1G)".into())
            }
            "VARCHAR" => txt(format!("VARCHAR{}", sized(args))),
            "NVARCHAR" => txt(format!("NVARCHAR{}", sized(args))),
            "TEXT" => {
                lob(self);
                txt("CLOB(2G)".into())
            }
            "NTEXT" => {
                lob(self);
                txt("NCLOB(1G)".into())
            }
            "SYSNAME" => txt("NVARCHAR(128)".into()),
            "VARBINARY" | "BINARY" if !max => other(format!("{up}{}", sized(args))),
            "VARBINARY" | "IMAGE" => other("BLOB(2G)".into()),
            "UNIQUEIDENTIFIER" => {
                self.note(Status::Assumptions, "ASM-UUID-CHAR", "UNIQUEIDENTIFIER becomes CHAR(36): comparisons are case-sensitive and ordering is textual (T-SQL orders GUIDs by byte groups). GENERATE_UUID() and T-SQL's text form are both upper case (fact V13).");
                txt("CHAR(36)".into())
            }
            "XML" => other("XML".into()),
            "ROWVERSION" | "TIMESTAMP" => return no("ROWVERSION/TIMESTAMP: use a row change timestamp column (TIMESTAMP GENERATED ALWAYS FOR EACH ROW ON UPDATE AS ROW CHANGE TIMESTAMP)"),
            "HIERARCHYID" => return impossible(sqldiff_units::impossible::HIERARCHYID, "type HIERARCHYID: its values, ordering and methods (GetAncestor, IsDescendantOf, …) have no Db2 for i counterpart"),
            "SQL_VARIANT" | "GEOGRAPHY" | "GEOMETRY" | "CURSOR" | "TABLE" => return no(format!("type {up} has no Db2 for i equivalent rule yet")),
            _ => {
                self.note(Status::Assumptions, "ASM-USER-TYPE", "A type without a rule was kept as written: it must exist in Db2 for i under that name.");
                let t: String = ts.iter().map(|t| t.s.clone()).collect();
                other(self.expr_plain(&t))
            }
        })
    }

    fn expr_plain(&self, s: &str) -> String {
        s.replace("dbo.", "")
    }
}

/// The T-SQL types `ty` maps by name (upper case); any other name is a
/// user-defined type, kept as written.
const KNOWN_TYPES: &[&str] = &[
    "INT",
    "INTEGER",
    "BIGINT",
    "SMALLINT",
    "TINYINT",
    "BIT",
    "DECIMAL",
    "NUMERIC",
    "DEC",
    "MONEY",
    "SMALLMONEY",
    "FLOAT",
    "REAL",
    "DATETIME",
    "DATETIME2",
    "SMALLDATETIME",
    "DATE",
    "TIME",
    "DATETIMEOFFSET",
    "CHAR",
    "NCHAR",
    "VARCHAR",
    "NVARCHAR",
    "TEXT",
    "NTEXT",
    "SYSNAME",
    "VARBINARY",
    "BINARY",
    "IMAGE",
    "UNIQUEIDENTIFIER",
    "XML",
];

/// Whether a batch-level unit needs PL/pgSQL (variables or control flow).
/// Note text for a variable used without a declaration.
const UNDECLARED: &str =
    "A variable is used without a declaration in this unit; it was renamed with the v_ prefix.";

/// A trace of one step, for a unit one rule wrote alone.
fn one_step(rule: &str, (start, end): (usize, usize)) -> Vec<sqldiff_units::Step> {
    vec![sqldiff_units::Step {
        rule: rule.into(),
        start,
        end,
        inst: None,
    }]
}

fn undeclared_name(v: &str) -> String {
    format!("v_{}", snake(v.trim_start_matches('@')))
}

/// `IF @@TRANCOUNT > 0 ROLLBACK|COMMIT [TRAN]`: the statement it guards.
fn trancount_guard(n: &SyntaxNode) -> Option<&'static str> {
    let words: Vec<String> = sqldiff_syntax::ast::sig_tokens(n)
        .map(|t| t.text().to_ascii_uppercase())
        .filter(|w| !matches!(w.as_str(), ";" | "TRAN" | "TRANSACTION" | "WORK"))
        .collect();
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        ["IF", "@@TRANCOUNT", ">", "0", "ROLLBACK"] => Some("ROLLBACK"),
        ["IF", "@@TRANCOUNT", ">", "0", "COMMIT"] => Some("COMMIT"),
        _ => None,
    }
}

/// Adds `BEGIN END;` to a statement list with no statement left in it.
fn fill_empty(b: &mut Out, indent: usize) {
    let live = b.text.lines().any(|l| {
        let l = l.trim();
        !l.is_empty() && !l.starts_with("--")
    });
    if !live {
        b.lines(indent, "BEGIN END;");
    }
}

/// Db2 for i needs a FROM: a SELECT without one (`(SELECT @id AS id)`) gets
/// `FROM SYSIBM.SYSDUMMY1`, the one-row table. Only nested SELECTs unless
/// `top`.
/// The FROM clause `dummy_from` adds; seen as a FROM when it runs again.
const DUMMY_FROM: &str = " FROM SYSIBM.SYSDUMMY1";

fn dummy_from(ts: &[T], top: bool) -> Vec<T> {
    let ds = crate::tok::depths(ts);
    let mut at = Vec::new(); // insertion points
    for (i, t) in ts.iter().enumerate() {
        let d = ds[i];
        if !t.is("SELECT") || d == 0 && !top {
            continue;
        }
        let mut end = ts.len();
        let mut from = false;
        let mut clause = None;
        for j in i + 1..ts.len() {
            if ds[j] < d || ts[j].k == R_PAREN && ds[j] == d - 1 || ts[j].k == SEMICOLON {
                end = j;
                break;
            }
            if ds[j] != d {
                continue;
            }
            let w = ts[j].up();
            if ts[j].k == IDENT && matches!(w.as_str(), "UNION" | "EXCEPT" | "INTERSECT") {
                end = j;
                break;
            }
            if ts[j].is("FROM") || ts[j].is("INTO") || ts[j].s == DUMMY_FROM {
                from = true;
                break;
            }
            if clause.is_none()
                && ts[j].k == IDENT
                && matches!(w.as_str(), "WHERE" | "GROUP" | "HAVING" | "ORDER")
            {
                clause = Some(j);
            }
        }
        if !from {
            let mut p = clause.unwrap_or(end);
            while p > i + 1 && !ts[p - 1].sig() {
                p -= 1;
            }
            at.push(p);
        }
    }
    let mut out = Vec::with_capacity(ts.len() + at.len());
    for (i, t) in ts.iter().enumerate() {
        if at.contains(&i) {
            // Copied as is by the expression walk.
            out.push(T::made(
                NUMBER,
                DUMMY_FROM,
                t.pos.0,
                "tsql.select.dummy-from",
            ));
        }
        out.push(t.clone());
    }
    if at.contains(&ts.len()) {
        let end = ts.last().map_or(0, |t| t.pos.1);
        out.push(T::made(NUMBER, DUMMY_FROM, end, "tsql.select.dummy-from"));
    }
    out
}

/// Lower-case column names of a table-level `PRIMARY KEY (…)` in a column list.
fn primary_key_columns(items: &[T]) -> Vec<String> {
    let mut out = Vec::new();
    for item in split_commas(items) {
        let it = trimmed(item);
        let s = sig(it);
        let Some(p) = s.iter().position(|&j| it[j].is("PRIMARY")) else {
            continue;
        };
        if !matches!(it[s[0]].up().as_str(), "CONSTRAINT" | "PRIMARY") {
            continue; // a column's own PRIMARY KEY
        }
        let Some(open) = (s[p]..it.len()).find(|&j| it[j].k == L_PAREN) else {
            continue;
        };
        let close = matching(it, open).unwrap_or(it.len());
        for c in split_commas(&it[open + 1..close]) {
            if let Some(t) = trimmed(c).first() {
                out.push(tsql_unquote(&t.s).to_ascii_lowercase());
            }
        }
    }
    out
}

/// A statement that commits nothing on its own: declarations, settings,
/// messages, RETURN, transaction statements and a SELECT that stores nothing.
fn quiet(n: &SyntaxNode) -> bool {
    let ts = tokens(n);
    let s = sig(&ts);
    match s.first().map(|&i| ts[i].up()).as_deref() {
        Some("DECLARE" | "SET" | "PRINT" | "THROW" | "RETURN" | "BEGIN" | "COMMIT") => true,
        Some("SELECT") => find_word(&ts, 0, "INTO").is_none(),
        _ => false,
    }
}

/// What a result query calls that PostgreSQL would run when the rows are
/// fetched, after the procedure returned, instead of when T-SQL runs the
/// SELECT: a user function (its own statements see later changes), a clock,
/// a random value, a sequence, or a session value another statement changes.
fn lazy_call(ts: &[T]) -> Option<String> {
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
    ];
    for t in ts {
        if t.k == VARIABLE && t.s.starts_with("@@") {
            return Some(t.s.clone());
        }
        if t.k == IDENT && WORDS.contains(&t.up().as_str()) {
            return Some(t.up());
        }
    }
    let user = ts.windows(4).any(|w| {
        matches!(w[0].k, IDENT | QUOTED_IDENT)
            && w[1].k == DOT
            && matches!(w[2].k, IDENT | QUOTED_IDENT)
            && w[3].k == L_PAREN
    });
    user.then(|| "a schema-qualified call (a user function)".to_string())
}

/// Whether the rows of a T-SQL procedure's statement reach the caller: a
/// SELECT that assigns nothing and stores nothing (`select_rows`), or an
/// INSERT, UPDATE or DELETE with OUTPUT but no INTO.
fn is_result_stmt(ts: &[T]) -> bool {
    let s = sig(ts);
    match s.first().map(|&i| ts[i].up()).as_deref() {
        Some("SELECT") => select_rows(ts),
        Some("INSERT" | "UPDATE" | "DELETE") => output_rows(ts),
        _ => false,
    }
}

/// Whether a T-SQL procedure statement returns rows through a cursor: a
/// SELECT that returns its rows (`select_rows`), or a WITH list in front of
/// one.
fn is_cursor_result(ts: &[T]) -> bool {
    let s = sig(ts);
    match s.first().map(|&i| ts[i].up()).as_deref() {
        Some("SELECT") => select_rows(ts),
        Some("WITH") => {
            cte_list(ts).is_some_and(|(_, v)| ts[v].is("SELECT") && select_rows(&ts[v..]))
        }
        _ => false,
    }
}

/// A plain SELECT with its `name = expr` select items written `expr AS
/// name`: T-SQL reads `name = expr` at the start of a select item as a
/// column alias, where PostgreSQL would read a comparison. Only the first
/// SELECT of a statement without WITH, UNION, EXCEPT or INTERSECT; the
/// engine compares every other form with the source as written.
fn select_aliases(ts: &[T]) -> Vec<T> {
    let s = sig(ts);
    if !s.first().is_some_and(|&i| ts[i].is("SELECT"))
        || ["UNION", "EXCEPT", "INTERSECT"]
            .iter()
            .any(|w| find_word(ts, 0, w).is_some())
    {
        return ts.to_vec();
    }
    let mut k = 1;
    while s
        .get(k)
        .is_some_and(|&i| ts[i].is("ALL") || ts[i].is("DISTINCT"))
    {
        k += 1;
    }
    if s.get(k).is_some_and(|&i| ts[i].is("TOP")) {
        k += 1;
        if let Some(&i) = s.get(k).filter(|&&i| ts[i].k == L_PAREN) {
            let close = matching(ts, i).unwrap_or(ts.len());
            k = s.iter().position(|&j| j > close).unwrap_or(s.len());
        } else {
            k += 1;
        }
        while s
            .get(k)
            .is_some_and(|&i| ts[i].is("PERCENT") || ts[i].is("WITH") || ts[i].is("TIES"))
        {
            k += 1;
        }
    }
    let Some(&start) = s.get(k) else {
        return ts.to_vec();
    };
    let end = ["FROM", "WHERE", "GROUP", "HAVING", "ORDER", "FOR", "OPTION"]
        .iter()
        .filter_map(|w| find_word(ts, start, w))
        .min()
        .unwrap_or(ts.len());
    let mut out: Vec<T> = ts[..start].to_vec();
    let mut at = start;
    let made = |k, s: &str, p| T::made(k, s, p, "tsql.stmt.result-set-cursor");
    for (n, item) in split_commas(&ts[start..end]).iter().enumerate() {
        let base = at;
        at += item.len() + 1;
        if n > 0 {
            out.push(made(COMMA, ",", ts[base].pos.0));
        }
        let si: Vec<usize> = sig(item).into_iter().map(|i| i + base).collect();
        match si.as_slice() {
            [a, e, rest @ ..]
                if !rest.is_empty()
                    && matches!(ts[*a].k, IDENT | QUOTED_IDENT)
                    && ts[*e].k == OP
                    && ts[*e].s == "=" =>
            {
                let last = si[si.len() - 1];
                let pos = ts[*a].pos.0;
                if n > 0 {
                    out.push(made(WHITESPACE, " ", pos));
                }
                out.extend(trimmed(&ts[e + 1..=last]).iter().cloned());
                out.push(made(WHITESPACE, " ", pos));
                out.push(made(IDENT, "AS", pos));
                out.push(made(WHITESPACE, " ", pos));
                out.push(ts[*a].clone());
            }
            _ => out.extend(item.iter().cloned()),
        }
    }
    let spaced = |t: Option<&T>| t.is_some_and(|t| t.k == WHITESPACE);
    if !spaced(out.last()) && !spaced(ts.get(end)) {
        out.push(made(WHITESPACE, " ", ts.get(end).map_or(0, |t| t.pos.0)));
    }
    out.extend(ts[end..].iter().cloned());
    out
}

/// The columns of a result set (`Cx::result_columns`).
struct ResultCols {
    /// The select list's token range.
    list: (usize, usize),
    /// Per column: its expression's token range, its name token, its type.
    cols: Vec<((usize, usize), usize, sqldiff_equiv::catalog::DataType)>,
}

/// An item of OUTPUT without INTO (`Cx::output_columns`).
struct OutputCol {
    image: &'static str,
    col: usize,
    name: usize,
    ty: sqldiff_equiv::catalog::DataType,
}

/// T-SQL tokens for a catalog type, made up by `rule` at offset `at`.
fn type_tokens(dt: &sqldiff_equiv::catalog::DataType, at: usize, rule: &'static str) -> Vec<T> {
    let made = |k, s: &str| T::made(k, s, at, rule);
    let mut ty = vec![made(IDENT, &dt.base)];
    if dt.max || !dt.args.is_empty() {
        ty.push(made(L_PAREN, "("));
        if dt.max {
            ty.push(made(IDENT, "MAX"));
        }
        for (j, a) in dt.args.iter().enumerate() {
            if j > 0 {
                ty.push(made(COMMA, ","));
            }
            ty.push(made(NUMBER, &a.to_string()));
        }
        ty.push(made(R_PAREN, ")"));
    }
    ty
}

/// Where the final SELECT of `WITH … SELECT @v = …` starts: it assigns
/// variables and creates no table.
fn with_assign(ts: &[T]) -> Option<usize> {
    let (_, v) = cte_list(ts)?;
    let tail = &ts[v..];
    (ts[v].is("SELECT") && !select_rows(tail) && find_word(tail, 0, "INTO").is_none()).then_some(v)
}

/// The operator `op` of a T-SQL compound assignment `op=`.
fn compound_assign_op(s: &str) -> Option<&'static str> {
    Some(match s {
        "+=" => "+",
        "-=" => "-",
        "*=" => "*",
        "/=" => "/",
        "%=" => "%",
        "&=" => "&",
        "|=" => "|",
        "^=" => "^",
        _ => return None,
    })
}

/// Whether a SELECT returns its rows: it assigns no variable (`SELECT @v =
/// …`) and has no INTO (`SELECT … INTO #t` creates a table).
fn select_rows(ts: &[T]) -> bool {
    let s = sig(ts);
    let mut k = 1;
    while s
        .get(k)
        .is_some_and(|&i| ts[i].is("ALL") || ts[i].is("DISTINCT"))
    {
        k += 1;
    }
    if s.get(k).is_some_and(|&i| ts[i].is("TOP")) {
        k += 1;
        if let Some(&i) = s.get(k).filter(|&&i| ts[i].k == L_PAREN) {
            let close = matching(ts, i).unwrap_or(ts.len());
            k = s.iter().position(|&j| j > close).unwrap_or(s.len());
        } else {
            k += 1;
        }
        while s
            .get(k)
            .is_some_and(|&i| ts[i].is("PERCENT") || ts[i].is("WITH") || ts[i].is("TIES"))
        {
            k += 1;
        }
    }
    let assigns = matches!(
        (s.get(k), s.get(k + 1)),
        (Some(&v), Some(&e)) if ts[v].k == VARIABLE && ts[e].k == OP && ts[e].s.ends_with('=')
    );
    !assigns && find_word(ts, 0, "INTO").is_none()
}

/// Whether an INSERT, UPDATE or DELETE has an OUTPUT clause without INTO.
fn output_rows(ts: &[T]) -> bool {
    let Some(o) = find_word(ts, 0, "OUTPUT") else {
        return false;
    };
    let insert = sig(ts).first().is_some_and(|&i| ts[i].is("INSERT"));
    let ends: &[&str] = if insert {
        &["VALUES", "SELECT", "DEFAULT", "EXEC", "EXECUTE"]
    } else {
        &["FROM", "WHERE", "OPTION"]
    };
    let e = ends
        .iter()
        .filter_map(|w| find_word(ts, o + 1, w))
        .min()
        .unwrap_or(ts.len());
    find_word(ts, o + 1, "INTO").filter(|&i| i < e).is_none()
}

/// Whether a statement sits directly in a routine body (its BEGIN … END
/// included), outside any IF, loop or TRY … CATCH.
fn top_stmt(n: &SyntaxNode) -> bool {
    let mut p = n.parent();
    while let Some(x) = p {
        match x.kind() {
            ROUTINE_BODY => return true,
            BLOCK => p = x.parent(),
            _ => return false,
        }
    }
    false
}

/// Where a T-SQL body commits a statement on its own, for a PostgreSQL
/// procedure or DO block, which is one transaction unless it commits: the
/// start of every statement that writes (a table, a temporary table, a
/// call, DDL) while no explicit transaction is open. Only when the body runs
/// with `SET XACT_ABORT ON` (set before anything writes, never turned off),
/// so that a failure ends the routine on both sides and what T-SQL had
/// committed stays; and only when that matters, that is when the body
/// commits at least twice (counting explicit transactions, and a loop as
/// twice). Checked on SQL Server 2022 and PostgreSQL 18.
///
/// The open transaction must be known statically: `BEGIN TRAN` and its
/// `COMMIT` in the same statement list, never nested, every IF branch and
/// loop body leaving it as it found it, no RETURN, BREAK or CONTINUE inside
/// one. Refused: ROLLBACK, SAVE, @@TRANCOUNT, XACT_STATE, TRY/CATCH (a
/// PostgreSQL block with an EXCEPTION clause cannot commit), RAISERROR
/// (it ignores XACT_ABORT), cursors, GOTO, IMPLICIT_TRANSACTIONS and
/// isolation levels (a PostgreSQL COMMIT resets them).
fn autocommit_points(body: &SyntaxNode) -> Option<Vec<usize>> {
    struct W {
        points: Vec<usize>,
        commits: usize,
    }
    fn neutral(n: &SyntaxNode) -> bool {
        match first_word(n).as_str() {
            "DECLARE" | "SET" | "PRINT" | "THROW" => true,
            "SELECT" => !tokens(n).iter().any(|t| t.is("INTO")),
            "WITH" => with_assign(&tokens(n)).is_some(),
            _ => false,
        }
    }
    fn walk(n: &SyntaxNode, depth: &mut u32, in_loop: bool, w: &mut W) -> Option<()> {
        for c in n.children() {
            match c.kind() {
                BLOCK => walk(&c, depth, in_loop, w)?,
                k if k.is_container() => walk(&c, depth, in_loop, w)?,
                IF_STMT | LOOP_STMT => {
                    let looped = in_loop || c.kind() == LOOP_STMT;
                    for b in c.children().filter(|b| b.kind() == BRANCH) {
                        let mut d = *depth;
                        walk(&b, &mut d, looped, w)?;
                        if d != *depth {
                            return None;
                        }
                    }
                }
                STATEMENT => {
                    let w0 = first_word(&c);
                    let second = tokens(&c)
                        .into_iter()
                        .filter(|t| t.sig())
                        .nth(1)
                        .map(|t| t.up())
                        .unwrap_or_default();
                    let weight = if in_loop { 2 } else { 1 };
                    match w0.as_str() {
                        "BEGIN" if matches!(second.as_str(), "TRAN" | "TRANSACTION") => {
                            if *depth > 0 {
                                return None;
                            }
                            *depth = 1;
                        }
                        "COMMIT" => {
                            if *depth != 1 {
                                return None;
                            }
                            *depth = 0;
                            w.commits += weight;
                        }
                        "RETURN" | "BREAK" | "CONTINUE" if *depth > 0 => return None,
                        "RETURN" | "BREAK" | "CONTINUE" => {}
                        _ if neutral(&c) => {}
                        _ if *depth == 0 => {
                            let at = tokens(&c).iter().find(|t| t.sig())?.pos.0;
                            w.points.push(at);
                            w.commits += weight;
                        }
                        _ => {}
                    }
                }
                _ => return None,
            }
        }
        Some(())
    }
    let banned = any_sig(
        body,
        |t| {
            [
                "ROLLBACK",
                "SAVE",
                "XACT_STATE",
                "RAISERROR",
                "CURSOR",
                "GOTO",
                "IMPLICIT_TRANSACTIONS",
                "ISOLATION",
            ]
            .iter()
            .any(|w| t.is(w))
                || t.s.eq_ignore_ascii_case("@@TRANCOUNT")
        },
        |a, b| a.is("XACT_ABORT") && b.is("OFF"),
    ) || body.descendants().any(|d| d.kind() == TRY_CATCH);
    if banned {
        return None;
    }
    // XACT_ABORT ON before the first statement that is not neutral.
    let mut top = Vec::new();
    fn flat(n: &SyntaxNode, out: &mut Vec<SyntaxNode>) {
        for c in n.children() {
            if c.kind() == BLOCK || c.kind().is_container() {
                flat(&c, out);
            } else if c.kind().is_unit() {
                out.push(c);
            }
        }
    }
    flat(body, &mut top);
    let on = top.iter().position(|n| {
        let w: Vec<String> = tokens(n)
            .iter()
            .filter(|t| t.sig() && t.k != SEMICOLON)
            .map(|t| t.up())
            .collect();
        w == ["SET", "XACT_ABORT", "ON"]
    })?;
    if top[..on]
        .iter()
        .any(|n| n.kind() != STATEMENT || !neutral(n))
    {
        return None;
    }
    let mut w = W {
        points: Vec::new(),
        commits: 0,
    };
    let mut depth = 0;
    walk(body, &mut depth, false, &mut w)?;
    (depth == 0 && w.commits >= 2 && !w.points.is_empty()).then_some(w.points)
}

/// Where a T-SQL body without `SET XACT_ABORT ON` goes on after a statement
/// fails, for a PostgreSQL procedure or DO block, which stops at the first
/// error: the start of every statement that can fail and then be skipped
/// (each gets its own exception block), and whether a COMMIT follows it
/// (the statement writes or calls, and no explicit transaction is open, so
/// T-SQL commits it on its own).
///
/// Only bodies whose error path is known: a flat statement list (BEGIN … END
/// blocks flattened) with no IF, loop, TRY/CATCH, explicit transaction,
/// cursor, GOTO, EXEC, RAISERROR/THROW, `@@ERROR`, XACT_STATE or isolation level,
/// and no `XACT_ABORT ON`. The statements that cannot fail are declarations
/// with a constant initializer, session SETs, `SET @v = constant` and PRINT;
/// a result set (SELECT without INTO or assignment) is refused. At least
/// two statements are wrapped and one of them commits, else nothing runs
/// after a failure and the plain conversion is equal. Checked on SQL Server
/// 2022 and PostgreSQL 18: `eval/xact-abort/`.
fn continuation_points(body: &SyntaxNode) -> Option<Vec<(usize, bool)>> {
    let banned = any_sig(
        body,
        |t| {
            [
                "ROLLBACK",
                "COMMIT",
                "SAVE",
                "TRAN",
                "TRANSACTION",
                "XACT_STATE",
                "RAISERROR",
                "THROW",
                "CURSOR",
                "GOTO",
                "IMPLICIT_TRANSACTIONS",
                "ISOLATION",
                "TRY",
                "WAITFOR",
                // A call's own COMMIT cannot run inside the subtransaction of
                // an exception block (2D000), and dynamic SQL has no probed
                // error continuation.
                "EXEC",
                "EXECUTE",
            ]
            .iter()
            .any(|w| t.is(w))
                || t.s.eq_ignore_ascii_case("@@TRANCOUNT")
                || t.s.eq_ignore_ascii_case("@@ERROR")
        },
        |a, b| a.is("XACT_ABORT") && b.is("ON"),
    ) || body
        .descendants()
        .any(|d| matches!(d.kind(), TRY_CATCH | IF_STMT | LOOP_STMT));
    if banned {
        return None;
    }
    fn flat(n: &SyntaxNode, out: &mut Vec<SyntaxNode>) -> Option<()> {
        for c in n.children() {
            if c.kind() == BLOCK || c.kind().is_container() {
                flat(&c, out)?;
            } else if c.kind() == STATEMENT {
                out.push(c);
            } else if c.kind().is_unit() {
                return None;
            }
        }
        Some(())
    }
    let mut units = Vec::new();
    flat(body, &mut units)?;
    let mut points = Vec::new();
    let (mut wraps, mut commits) = (0, 0);
    for c in &units {
        let toks: Vec<T> = tokens(c)
            .into_iter()
            .filter(|t| t.sig() && t.k != SEMICOLON)
            .collect();
        let w0 = toks.first()?.up();
        let at = toks.first()?.pos.0;
        // A single token (literal, variable, NULL) cannot fail.
        let constant = |from: usize| toks.len() == from + 1;
        match w0.as_str() {
            "PRINT" | "SET"
                if w0 == "PRINT" || toks.get(1).is_some_and(|t| !t.s.starts_with('@')) => {}
            "SET" if toks.len() >= 4 && constant(3) => {}
            "DECLARE" => {
                // `DECLARE @v type [= constant]`, a table variable, or an
                // initializer made of one token.
                let eq = toks.iter().position(|t| t.s == "=");
                if let Some(e) = eq {
                    if !constant(e + 1) {
                        return None;
                    }
                }
            }
            "SELECT"
                if !toks.iter().any(|t| t.is("INTO"))
                    && !toks.get(1).is_some_and(|t| t.s.starts_with('@')) =>
            {
                return None;
            }
            // A bare RETURN as the last statement ends the body anyway.
            "RETURN" if toks.len() == 1 && std::ptr::eq(c, units.last()?) => {}
            "RETURN" | "BREAK" | "CONTINUE" => return None,
            // A WITH list in front of an assigning SELECT reads only.
            "WITH" if with_assign(&toks).is_some() => {
                points.push((at, false));
                wraps += 1;
            }
            "SET" | "SELECT" => {
                points.push((at, false));
                wraps += 1;
            }
            _ => {
                points.push((at, true));
                wraps += 1;
                commits += 1;
            }
        }
    }
    (wraps >= 2 && commits >= 1).then_some(points)
}

/// The `BEGIN TRAN` and `COMMIT` (where each starts) of a body whose durable
/// work all runs inside that one transaction, so that a PostgreSQL CALL or
/// DO, which is one transaction already, behaves the same without them:
/// autocommit commits the work with the call, and inside a caller's
/// transaction both sides leave it to the caller (T-SQL's inner COMMIT only
/// decrements @@TRANCOUNT). Checked on SQL Server 2022 and PostgreSQL 18.
///
/// The body's own list (BEGIN … END blocks flattened) holds exactly one
/// `BEGIN TRAN` and, after it, one `COMMIT`; before them only declarations,
/// SET, PRINT and SELECT without INTO, after them at most `RETURN n`.
/// Nowhere else in the body: transaction control, @@TRANCOUNT, XACT_STATE,
/// TRY/CATCH, THROW, RAISERROR, EXEC, GOTO, another RETURN or a table
/// variable. A failing statement must end the transaction alike:
/// `SET XACT_ABORT ON` before the BEGIN, or only one statement inside that
/// writes (a statement fails as a whole).
fn txn_wrapper(body: &SyntaxNode) -> Option<(usize, usize)> {
    fn flat(n: &SyntaxNode, out: &mut Vec<SyntaxNode>) {
        for c in n.children() {
            if c.kind() == BLOCK || c.kind().is_container() {
                flat(&c, out);
            } else if c.kind().is_unit() {
                out.push(c);
            }
        }
    }
    let at = |n: &SyntaxNode| tokens(n).iter().find(|t| t.sig()).map(|t| t.pos.0);
    let words = |n: &SyntaxNode| -> Vec<String> {
        tokens(n)
            .iter()
            .filter(|t| t.sig())
            .take(2)
            .map(|t| t.up())
            .collect()
    };
    let is_begin = |n: &SyntaxNode| {
        let w = words(n);
        n.kind() == STATEMENT
            && w.len() == 2
            && w[0] == "BEGIN"
            && matches!(w[1].as_str(), "TRAN" | "TRANSACTION")
    };
    let neutral = |n: &SyntaxNode| {
        n.kind() == STATEMENT
            && match first_word(n).as_str() {
                "DECLARE" | "SET" | "PRINT" => true,
                "SELECT" => !tokens(n).iter().any(|t| t.is("INTO")),
                "WITH" => with_assign(&tokens(n)).is_some(),
                _ => false,
            }
    };
    let all: Vec<T> = tokens(body).into_iter().filter(|t| t.sig()).collect();
    let banned = all.iter().any(|t| {
        [
            "ROLLBACK",
            "SAVE",
            "THROW",
            "RAISERROR",
            "EXEC",
            "EXECUTE",
            "GOTO",
            "XACT_STATE",
        ]
        .iter()
        .any(|w| t.is(w))
            || t.s.eq_ignore_ascii_case("@@TRANCOUNT")
    }) || all
        .windows(2)
        .any(|w| w[0].k == VARIABLE && w[1].is("TABLE"))
        || body.descendants().any(|d| d.kind() == TRY_CATCH);
    if banned || all.iter().filter(|t| t.is("COMMIT")).count() != 1 {
        return None;
    }
    let mut top = Vec::new();
    flat(body, &mut top);
    let begins: Vec<usize> = (0..top.len()).filter(|&i| is_begin(&top[i])).collect();
    let begun = all
        .windows(2)
        .filter(|w| w[0].is("BEGIN") && (w[1].is("TRAN") || w[1].is("TRANSACTION")))
        .count();
    let [b] = begins[..] else { return None };
    let c =
        (0..top.len()).find(|&i| first_word(&top[i]) == "COMMIT" && top[i].kind() == STATEMENT)?;
    if begun != 1 || c < b {
        return None;
    }
    // After the COMMIT, a statement that fails would leave T-SQL's work
    // committed and roll PostgreSQL's back: only a last `RETURN` or
    // `RETURN <number>`.
    let ret_last = |i: usize| {
        let w: Vec<T> = tokens(&top[i])
            .into_iter()
            .filter(|t| t.sig() && t.k != SEMICOLON)
            .collect();
        i + 1 == top.len()
            && w.first().is_some_and(|t| t.is("RETURN"))
            && (w.len() == 1 || w.len() == 2 && w[1].s.bytes().all(|b| b.is_ascii_digit()))
    };
    if !(0..b).all(|i| neutral(&top[i])) || !(c + 1..top.len()).all(ret_last) {
        return None;
    }
    let xact_abort = top[..b].iter().any(|n| {
        let w: Vec<String> = tokens(n)
            .iter()
            .filter(|t| t.sig())
            .map(|t| t.up())
            .collect();
        w == ["SET", "XACT_ABORT", "ON"] || w == ["SET", "XACT_ABORT", "ON", ";"]
    }) && !all
        .windows(2)
        .any(|w| w[0].is("XACT_ABORT") && w[1].is("OFF"));
    let writes: Vec<&SyntaxNode> = top[b + 1..c].iter().filter(|n| !neutral(n)).collect();
    if !xact_abort && (writes.len() > 1 || writes.iter().any(|n| n.kind() != STATEMENT)) {
        return None;
    }
    // A RETURN before the COMMIT leaves T-SQL's transaction open.
    let returns = all.iter().filter(|t| t.is("RETURN")).count();
    if returns > usize::from(ret_last(top.len().wrapping_sub(1))) {
        return None;
    }
    Some((at(&top[b])?, at(&top[c])?))
}

/// The first keyword of a unit, upper case.
fn first_word(n: &SyntaxNode) -> String {
    tokens(n)
        .iter()
        .find(|t| t.sig())
        .map(|t| t.up())
        .unwrap_or_default()
}

/// The unit after `els[i]` when only whitespace and semicolons stand between
/// them (a comment or anything else keeps them apart).
fn adjacent_unit(els: &[SyntaxElement], i: usize) -> Option<SyntaxNode> {
    for el in &els[i + 1..] {
        match el {
            SyntaxElement::Node(n) if n.kind().is_unit() => return Some(n.clone()),
            SyntaxElement::Token(t) if matches!(t.kind(), WHITESPACE | SEMICOLON) => {}
            _ => return None,
        }
    }
    None
}

/// The unit status a rule's status stands for.
fn unit_status(s: rules::Status) -> Status {
    match s {
        rules::Status::Converted => Status::Converted,
        rules::Status::Assumptions => Status::Assumptions,
        rules::Status::Decision => Status::Decision,
        rules::Status::Differs => Status::Differs,
        rules::Status::NotConverted => Status::NotConverted,
    }
}

fn procedural(n: &SyntaxNode) -> bool {
    if matches!(n.kind(), IF_STMT | LOOP_STMT | TRY_CATCH | BLOCK) {
        return true;
    }
    let ts = tokens(n);
    let first = ts.iter().find(|t| t.sig());
    first.is_some_and(|t| {
        ["DECLARE", "PRINT", "RETURN", "THROW", "BREAK", "CONTINUE"]
            .iter()
            .any(|w| t.is(w))
    }) || {
        // `EXEC p @name = 'x'` names a parameter; only a variable as a value
        // needs a block.
        let exec = first.is_some_and(|t| t.is("EXEC") || t.is("EXECUTE"));
        ts.iter().enumerate().any(|(i, t)| {
            t.k == VARIABLE
                && !t.s.starts_with("@@")
                && !(exec && next_sig(&ts, i).is_some_and(|j| ts[j].k == OP && ts[j].s == "="))
        })
    }
}

/// One table of a DELETE's FROM list.
struct Leaf<'a> {
    toks: &'a [T],
    /// Name parts, unquoted and lowercased.
    name: Vec<String>,
    alias: Option<String>,
    /// A named table (not a derived table or a function).
    table: bool,
}

impl Leaf<'_> {
    /// `OPENJSON(…) [WITH (…)] [AS x]`.
    fn is_openjson(&self) -> bool {
        !self.table && self.name == ["openjson"]
    }

    /// Whether the DELETE target `t` names this table: by its alias, or by
    /// a one-part name equal to the last part of an unaliased table.
    fn binds(&self, t: &[String]) -> bool {
        match (&self.alias, t) {
            (Some(a), [x]) => a == x,
            (Some(_), _) => false,
            (None, [x]) => self.table && self.name.last() == Some(x),
            (None, _) => false,
        }
    }
}

/// Whether the T-SQL UPDATE target `t` (one or two name parts) is the FROM
/// table `l`. SQL Server 2022 binds the target to the FROM reference of the
/// same table, aliased or not (`UPDATE dbo.T … FROM dbo.T AS x` and
/// `UPDATE T … FROM dbo.T AS x` change the rows `x` keeps), and a one-part
/// target also to an alias or an unaliased table's last name part. Names
/// whose schema only one side states could be the same table or not (the
/// default schema decides), and a two-part target next to an alias equal to
/// its name has no checked binding: both are errors.
fn update_binds(l: &Leaf, t: &[String]) -> Result<bool, String> {
    if let ([x], Some(a)) = (t, &l.alias) {
        if a == x {
            return Ok(true);
        }
    }
    if let ([_, x], Some(a)) = (t, &l.alias) {
        if a == x {
            return Err(format!(
                "the alias `{a}` of another FROM item has the target's name"
            ));
        }
    }
    if !l.table || l.name.last() != t.last() {
        return Ok(false);
    }
    if l.name == t || (t.len() == 1 && l.alias.is_none()) {
        return Ok(true);
    }
    if l.name.len() > 2 || l.name.len() == t.len() {
        // Another schema, or a database name: another table, or one whose
        // binding was not checked.
        return if l.name.len() == t.len() {
            Ok(false)
        } else {
            Err("a FROM table with a three- or four-part name".into())
        };
    }
    Err(format!(
        "the target `{}` and the FROM table `{}` may or may not be the same table (only one states a schema)",
        t.join("."),
        l.name.join(".")
    ))
}

/// How a table joins its chain in an UPDATE's FROM list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Join {
    /// The first table of a comma item.
    First,
    Inner,
    Left,
    Cross,
}

/// One table of an UPDATE's FROM list, with the join that adds it.
struct Step<'a> {
    kind: Join,
    leaf: Leaf<'a>,
    on: Option<&'a [T]>,
}

/// Splits one comma item of a FROM list, a chain of inner, LEFT and cross
/// joins, into its tables. Anything else is an error.
fn join_steps(ts: &[T]) -> Result<Vec<Step<'_>>, String> {
    let ds = crate::tok::depths(ts);
    let s: Vec<usize> = sig(ts).into_iter().filter(|&i| ds[i] == 0).collect();
    let mut steps = Vec::new();
    let (mut start, mut kind, mut on): (usize, Join, Option<usize>) = (0, Join::First, None);
    let mut close = |a: usize, b: usize, kind: Join, on: Option<usize>| -> Result<(), String> {
        let needs_on = matches!(kind, Join::Inner | Join::Left);
        match (on, needs_on) {
            (Some(o), true) => {
                if find_word(&ts[o + 1..b], 0, "ON").is_some() {
                    return Err("nested ON clauses".into());
                }
                steps.push(Step {
                    kind,
                    leaf: leaf_or_var(&ts[a..o])?,
                    on: Some(&ts[o + 1..b]),
                });
            }
            (None, false) => steps.push(Step {
                kind,
                leaf: leaf_or_var(&ts[a..b])?,
                on: None,
            }),
            (None, true) => return Err("a JOIN without its ON".into()),
            (Some(_), false) => return Err("ON after a cross join or a comma".into()),
        }
        Ok(())
    };
    let mut k = 0;
    while k < s.len() {
        let i = s[k];
        let t = &ts[i];
        let at = |j: usize, w: &str| s.get(j).is_some_and(|&x| ts[x].is(w));
        let (next, width) = if t.is("JOIN") {
            (Join::Inner, 1)
        } else if t.is("INNER") && at(k + 1, "JOIN") {
            (Join::Inner, 2)
        } else if t.is("CROSS") && at(k + 1, "JOIN") {
            (Join::Cross, 2)
        } else if t.is("LEFT") && at(k + 1, "JOIN") {
            (Join::Left, 2)
        } else if t.is("LEFT") && at(k + 1, "OUTER") && at(k + 2, "JOIN") {
            (Join::Left, 3)
        } else if [
            "LEFT", "RIGHT", "FULL", "OUTER", "INNER", "CROSS", "APPLY", "LOOP", "HASH", "MERGE",
            "REMOTE",
        ]
        .iter()
        .any(|w| t.is(w))
            && !next_sig(ts, i).is_some_and(|j| ts[j].k == L_PAREN)
        {
            return Err("a RIGHT or FULL join, APPLY or a join hint".into());
        } else {
            if t.is("ON") && on.is_none() {
                on = Some(i);
            }
            k += 1;
            continue;
        };
        close(start, i, kind, on)?;
        start = s[k + width - 1] + 1;
        on = None;
        kind = next;
        k += width;
    }
    close(start, ts.len(), kind, on)?;
    Ok(steps)
}

/// A table written with old-style hints, `t (NOLOCK)`.
fn hinted(ts: &[T]) -> bool {
    let s = sig(ts);
    s.windows(2).any(|w| {
        ts[w[1]].k == L_PAREN
            && ts[w[0]].k != DOT
            && next_sig(ts, w[1]).is_some_and(|j| OLD_STYLE_HINTS.iter().any(|h| ts[j].is(h)))
    })
}

/// Whether a condition names `alias.` (or a subquery, which might).
fn qualifies(ts: &[T], alias: &str) -> bool {
    sig(ts).into_iter().any(|i| {
        let t = &ts[i];
        t.is("SELECT")
            || matches!(t.k, IDENT | QUOTED_IDENT)
                && tsql_unquote(&t.s).eq_ignore_ascii_case(alias)
                && next_sig(ts, i).is_some_and(|j| ts[j].k == DOT)
    })
}

/// The equalities among the top-level AND terms of a condition, each side
/// as a two-part name `[table, column]` (lower case), or empty for a
/// variable or a literal. Other terms are left out.
fn equalities(ts: &[T]) -> Vec<(Vec<String>, Vec<String>)> {
    let ds = crate::tok::depths(ts);
    let mut terms = Vec::new();
    let mut start = 0;
    for i in 0..ts.len() {
        if ds[i] == 0 && (ts[i].is("AND") || ts[i].is("OR")) {
            if ts[i].is("OR") {
                return Vec::new();
            }
            terms.push(&ts[start..i]);
            start = i + 1;
        }
    }
    terms.push(&ts[start..]);
    let side = |x: &[T]| -> Option<Vec<String>> {
        let x = trimmed(x);
        match x {
            [t] if matches!(t.k, VARIABLE | NUMBER | STRING) => Some(Vec::new()),
            // `schema.table.column` names an unaliased table, whose key is
            // its last name part (T-SQL rejects two unaliased FROM tables
            // with one last part, Msg 1013).
            _ => name_parts(x)
                .filter(|p| p.len() == 2 || p.len() == 3)
                .map(|p| p[p.len() - 2..].to_vec()),
        }
    };
    let mut out = Vec::new();
    for t in terms {
        let t = trimmed(t);
        let ops: Vec<usize> = (0..t.len()).filter(|&i| t[i].k == OP).collect();
        let [op] = ops[..] else { continue };
        if t[op].s != "=" {
            continue;
        }
        if let (Some(l), Some(r)) = (side(&t[..op]), side(&t[op + 1..])) {
            if !(l.is_empty() && r.is_empty()) {
                out.push((l, r));
            }
        }
    }
    out
}

/// The columns a condition's top-level AND terms set equal to a number or
/// a variable, each as `[table, column]` (lower case).
fn pinned_columns(ts: &[T]) -> Vec<Vec<String>> {
    let ds = crate::tok::depths(ts);
    if (0..ts.len()).any(|i| ds[i] == 0 && ts[i].is("OR")) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    for i in 0..=ts.len() {
        if i < ts.len() && !(ds[i] == 0 && ts[i].is("AND")) {
            continue;
        }
        let t = trimmed(&ts[start..i]);
        start = i + 1;
        let ops: Vec<usize> = (0..t.len()).filter(|&i| t[i].k == OP).collect();
        let [op] = ops[..] else { continue };
        if t[op].s != "=" {
            continue;
        }
        let constant = |x: &[T]| matches!(trimmed(x), [t] if matches!(t.k, VARIABLE | NUMBER));
        for (col, other) in [(&t[..op], &t[op + 1..]), (&t[op + 1..], &t[..op])] {
            if constant(other) {
                if let Some(p) = name_parts(trimmed(col)).filter(|p| p.len() == 2) {
                    out.push(p.iter().map(|x| x.to_ascii_lowercase()).collect());
                }
            }
        }
    }
    out
}

/// Unqualified column names in a condition: words that are not keywords,
/// not part of a dotted name, not a function name and not a type after AS.
fn bare_columns(ts: &[T]) -> Vec<String> {
    let mut out = Vec::new();
    for i in sig(ts) {
        let t = &ts[i];
        let quoted = t.k == QUOTED_IDENT;
        if !(t.k == IDENT || quoted) || !quoted && sqldiff_equiv::normalize::is_keyword(&t.up()) {
            continue;
        }
        let prev = prev_sig(ts, i).map(|j| &ts[j]);
        let next = next_sig(ts, i).map(|j| &ts[j]);
        if prev.is_some_and(|p| p.k == DOT || p.is("AS"))
            || next.is_some_and(|n| n.k == DOT || n.k == L_PAREN)
        {
            continue;
        }
        out.push(tsql_unquote(&t.s).to_ascii_lowercase());
    }
    out
}

/// Unquoted, lowercased parts of a dotted name; `None` if the tokens are
/// anything else.
fn name_parts(ts: &[T]) -> Option<Vec<String>> {
    let s = sig(ts);
    let mut parts = Vec::new();
    for (n, &i) in s.iter().enumerate() {
        let t = &ts[i];
        match (n % 2, t.k) {
            (0, IDENT) if !t.s.starts_with('@') => parts.push(t.s.to_ascii_lowercase()),
            (0, QUOTED_IDENT) => parts.push(tsql_unquote(&t.s).to_ascii_lowercase()),
            (1, DOT) => {}
            _ => return None,
        }
    }
    (!parts.is_empty() && s.len() % 2 == 1).then_some(parts)
}

/// Splits one comma item of a FROM list, a chain of inner and cross joins,
/// into its tables and ON conditions. Anything else is an error.
fn join_chain<'a>(
    ts: &'a [T],
    leaves: &mut Vec<Leaf<'a>>,
    conds: &mut Vec<&'a [T]>,
) -> Result<(), String> {
    let ds = crate::tok::depths(ts);
    let s: Vec<usize> = sig(ts).into_iter().filter(|&i| ds[i] == 0).collect();
    // (start, end) of each table, and of each ON condition.
    let mut start = 0;
    let mut on: Option<usize> = None;
    let mut need_on = false;
    let mut close = |a: usize, b: usize, on: Option<usize>, need_on: bool| -> Result<(), String> {
        match (on, need_on) {
            (Some(o), true) => {
                if find_word(&ts[o + 1..b], 0, "ON").is_some() {
                    return Err("nested ON clauses".into());
                }
                leaves.push(leaf(&ts[a..o])?);
                conds.push(&ts[o + 1..b]);
            }
            (None, false) => leaves.push(leaf(&ts[a..b])?),
            (None, true) => return Err("a JOIN without its ON".into()),
            (Some(_), false) => return Err("ON after a cross join or a comma".into()),
        }
        Ok(())
    };
    let mut k = 0;
    while k < s.len() {
        let i = s[k];
        let t = &ts[i];
        let word = |j: usize| s.get(j).is_some_and(|&x| ts[x].is("JOIN"));
        let (kind_on, width) = if t.is("JOIN") {
            (true, 1)
        } else if t.is("INNER") && word(k + 1) {
            (true, 2)
        } else if t.is("CROSS") && word(k + 1) {
            (false, 2)
        } else if ["LEFT", "RIGHT", "FULL", "OUTER", "INNER", "CROSS", "APPLY"]
            .iter()
            .any(|w| t.is(w))
            // LEFT(…) and RIGHT(…) are string functions.
            && !next_sig(ts, i).is_some_and(|j| ts[j].k == L_PAREN)
        {
            return Err("an outer join, APPLY or a join hint".into());
        } else {
            if t.is("ON") && on.is_none() {
                on = Some(i);
            }
            k += 1;
            continue;
        };
        close(start, i, on, need_on)?;
        start = s[k + width - 1] + 1;
        on = None;
        need_on = kind_on;
        k += width;
    }
    close(start, ts.len(), on, need_on)
}

/// One FROM table: `name [[AS] alias] [WITH (hints)]` or a derived table
/// `(SELECT …) [AS] alias`.
/// `leaf`, or a table variable (`@t [AS] alias`), named `@t` (lower case).
/// Whether the variable became a table is the caller's to check.
fn leaf_or_var(ts: &[T]) -> Result<Leaf<'_>, String> {
    let s = sig(ts);
    match s.first().map(|&i| &ts[i]) {
        Some(v) if v.k == VARIABLE && !v.s.starts_with("@@") => {
            let mut k = 1;
            if s.get(k).is_some_and(|&i| ts[i].is("AS")) {
                k += 1;
            }
            let alias = match s.get(k).map(|&i| &ts[i]) {
                None => None,
                Some(t) if t.k == IDENT && !t.is("WITH") => Some(t.s.to_ascii_lowercase()),
                Some(t) if t.k == QUOTED_IDENT => Some(tsql_unquote(&t.s).to_ascii_lowercase()),
                Some(_) => return leaf(ts),
            };
            if s.len() != k + usize::from(alias.is_some()) {
                return leaf(ts);
            }
            Ok(Leaf {
                toks: ts,
                name: vec![v.s.to_ascii_lowercase()],
                alias,
                table: true,
            })
        }
        _ => leaf(ts),
    }
}

fn leaf(ts: &[T]) -> Result<Leaf<'_>, String> {
    let bad =
        || Err("a FROM item that is not a table, a derived table or a table function".to_string());
    let s = sig(ts);
    let Some(&first) = s.first() else {
        return bad();
    };
    // Where the name (or the parenthesised query) ends.
    let (name, table, mut k) = if ts[first].k == L_PAREN {
        let close = matching(ts, first).ok_or("unbalanced parentheses")?;
        if !next_sig(ts, first).is_some_and(|j| ts[j].is("SELECT")) {
            return bad();
        }
        (
            Vec::new(),
            false,
            s.iter().position(|&i| i > close).unwrap_or(s.len()),
        )
    } else {
        let mut k = 1;
        while k + 1 < s.len() && ts[s[k]].k == DOT {
            k += 2;
        }
        let Some(name) = name_parts(&ts[first..s[k - 1] + 1]) else {
            return bad();
        };
        if s.get(k).is_some_and(|&i| ts[i].k == L_PAREN) {
            // A table-valued function call; OPENJSON's WITH list is part of it.
            let mut close = matching(ts, s[k]).ok_or("unbalanced parentheses")?;
            let after = s.iter().position(|&i| i > close).unwrap_or(s.len());
            if name == ["openjson"]
                && s.get(after).is_some_and(|&i| ts[i].is("WITH"))
                && s.get(after + 1).is_some_and(|&i| ts[i].k == L_PAREN)
            {
                close = matching(ts, s[after + 1]).ok_or("unbalanced parentheses")?;
            }
            (
                name,
                false,
                s.iter().position(|&i| i > close).unwrap_or(s.len()),
            )
        } else {
            (name, true, k)
        }
    };
    if s.get(k).is_some_and(|&i| ts[i].is("AS")) {
        k += 1;
    }
    let mut alias = None;
    if let Some(&i) = s.get(k) {
        match ts[i].k {
            IDENT if !ts[i].is("WITH") => alias = Some(ts[i].s.to_ascii_lowercase()),
            QUOTED_IDENT => alias = Some(tsql_unquote(&ts[i].s).to_ascii_lowercase()),
            _ => {}
        }
        if alias.is_some() {
            k += 1;
        }
    }
    if table && s.get(k).is_some_and(|&i| ts[i].is("WITH")) {
        let open = s
            .get(k + 1)
            .filter(|&&i| ts[i].k == L_PAREN)
            .ok_or("WITH without hints")?;
        let close = matching(ts, *open).ok_or("unbalanced parentheses")?;
        k = s.iter().position(|&i| i > close).unwrap_or(s.len());
    }
    if k != s.len() || (!table && alias.is_none() && ts[first].k == L_PAREN) {
        return bad();
    }
    Ok(Leaf {
        toks: ts,
        name,
        alias,
        table,
    })
}

/// The CTE names of a statement that starts with WITH (unquoted,
/// lowercased), and the index of the statement word after the list.
/// The CTEs of a WITH list: each name (lower case) and the tokens of its
/// query, between the parentheses.
fn cte_bodies(ts: &[T]) -> Option<Vec<(String, std::ops::Range<usize>)>> {
    let (names, verb) = cte_list(ts)?;
    let ds = crate::tok::depths(ts);
    let mut bodies = Vec::new();
    let mut open = None;
    for i in sig(&ts[..verb]) {
        match ts[i].k {
            L_PAREN
                if ds[i] == 0 && i > 0 && sig(&ts[..i]).last().is_some_and(|&j| ts[j].is("AS")) =>
            {
                open = Some(i)
            }
            R_PAREN if ds[i] == 0 => {
                if let Some(o) = open.take() {
                    bodies.push(o + 1..i);
                }
            }
            _ => {}
        }
    }
    (bodies.len() == names.len()).then(|| names.into_iter().zip(bodies).collect())
}

/// The query of a derived table `( SELECT … ) [AS] alias`, between the
/// parentheses.
fn derived_query(ts: &[T]) -> Option<&[T]> {
    let open = *sig(ts).first()?;
    if ts[open].k != L_PAREN {
        return None;
    }
    let close = matching(ts, open)?;
    Some(&ts[open + 1..close])
}

/// The GROUP BY key a CTE's query returns (`group_key`), folded.
fn cte_group_key(body: &[T]) -> Option<Vec<String>> {
    let text: Vec<&str> = sig(body).into_iter().map(|i| body[i].s.as_str()).collect();
    let root = sqldiff_syntax::parse(&text.join(" "), Dialect::Tsql).syntax();
    let toks = sqldiff_syntax::abstract_syntax::tokens(&root);
    let mut p = sqldiff_syntax::abstract_syntax::Parser::new(&toks, Dialect::Tsql);
    let q = p.select().ok()?;
    if !p.at_end() {
        return None;
    }
    let key = sqldiff_syntax::abstract_syntax::group_key(&q)?;
    Some(key.iter().map(|c| c.to_ascii_lowercase()).collect())
}

fn cte_list(ts: &[T]) -> Option<(Vec<String>, usize)> {
    cte_list_rec(ts).map(|(n, v, ..)| (n, v))
}

/// `cte_list`, whether a CTE names itself in its own query (recursion; a
/// column of the same name counts too, which only costs a note), and
/// whether a CTE's query names a CTE defined after it (qualified or not,
/// again counting columns).
fn cte_list_rec(ts: &[T]) -> Option<(Vec<String>, usize, bool, bool)> {
    let mut recursive = false;
    let mut bodies = Vec::new();
    let s = sig(ts);
    let ds = crate::tok::depths(ts);
    let s: Vec<usize> = s.into_iter().filter(|&i| ds[i] == 0).collect();
    if !ts[*s.first()?].is("WITH") {
        return None;
    }
    let mut names = Vec::new();
    let mut k = 1;
    loop {
        let name = *s.get(k)?;
        names.push(match ts[name].k {
            IDENT => ts[name].s.to_ascii_lowercase(),
            QUOTED_IDENT => tsql_unquote(&ts[name].s).to_ascii_lowercase(),
            _ => return None,
        });
        k += 1;
        if ts[*s.get(k)?].k == L_PAREN {
            k += 2; // the column list, `(` and `)` at depth 0
        }
        if !ts[*s.get(k)?].is("AS") || ts[*s.get(k + 1)?].k != L_PAREN {
            return None;
        }
        let (open, close) = (*s.get(k + 1)?, *s.get(k + 2)?);
        bodies.push(open..close);
        if names_in(&ts[open..close], names.last()?) {
            recursive = true;
        }
        k += 3;
        let next = *s.get(k)?;
        if ts[next].k != COMMA {
            let forward = bodies
                .iter()
                .enumerate()
                .any(|(i, b)| names[i + 1..].iter().any(|n| names_in(&ts[b.clone()], n)));
            return Some((names, next, recursive, forward));
        }
        k += 1;
    }
}

/// Whether a word of `ts` is `name` (unquoted, case-insensitively).
fn names_in(ts: &[T], name: &str) -> bool {
    ts.iter().any(|t| match t.k {
        IDENT => t.s.eq_ignore_ascii_case(name),
        QUOTED_IDENT => tsql_unquote(&t.s).eq_ignore_ascii_case(name),
        _ => false,
    })
}

/// The last part of the dotted name that starts at `i`, unquoted and
/// lowercased.
fn name_last(ts: &[T], i: usize) -> Option<String> {
    let mut last = i;
    while let Some(d) = next_sig(ts, last).filter(|&d| ts[d].k == DOT) {
        last = next_sig(ts, d)?;
    }
    match ts[last].k {
        IDENT => Some(ts[last].s.to_ascii_lowercase()),
        QUOTED_IDENT => Some(tsql_unquote(&ts[last].s).to_ascii_lowercase()),
        _ => None,
    }
}

/// Table hints T-SQL also takes without WITH: `FROM t (NOLOCK)`.
const OLD_STYLE_HINTS: &[&str] = &[
    "NOLOCK",
    "READUNCOMMITTED",
    "READCOMMITTED",
    "READCOMMITTEDLOCK",
    "NOWAIT",
    "UPDLOCK",
    "HOLDLOCK",
    "ROWLOCK",
    "PAGLOCK",
    "TABLOCK",
    "TABLOCKX",
    "XLOCK",
    "SERIALIZABLE",
    "READPAST",
    "REPEATABLEREAD",
    "NOEXPAND",
    "FORCESEEK",
    "FORCESCAN",
];

/// Words that can follow a FROM item without being its alias.
const NOT_AN_ALIAS: &[&str] = &[
    "WHERE",
    "GROUP",
    "ORDER",
    "HAVING",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "CROSS",
    "OUTER",
    "ON",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "OPTION",
    "FOR",
    "WINDOW",
    "PIVOT",
    "UNPIVOT",
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "SET",
    "IF",
    "ELSE",
    "END",
    "BEGIN",
    "RETURN",
    "DECLARE",
    "EXEC",
    "EXECUTE",
    "WITH",
    "WHILE",
    "COMMIT",
    "ROLLBACK",
    "PRINT",
    "THROW",
    "TRUNCATE",
    "CREATE",
    "ALTER",
    "DROP",
    "OUTPUT",
    "INTO",
];

/// Whether the name at `i` begins an item of a FROM list: it follows FROM
/// (not `DELETE FROM`, whose target is not a FROM item), JOIN, or a comma
/// of a FROM list at the same parenthesis depth.
fn from_item_start(ts: &[T], i: usize) -> bool {
    let Some(p) = prev_sig(ts, i) else {
        return false;
    };
    if ts[p].is("JOIN") {
        return true;
    }
    // Only a FROM or a comma can start a list item from here; the paren
    // depths of the whole slice are not worth computing for any other word.
    if !(ts[p].is("FROM") || ts[p].k == COMMA) {
        return false;
    }
    let ds = crate::tok::depths(ts);
    // A query's FROM: not `DELETE FROM`, nor `TRIM(' ' FROM s)` inside a call.
    let query_from = |f: usize| {
        !prev_sig(ts, f).is_some_and(|q| ts[q].is("DELETE"))
            && (ds[f] == 0
                || (0..f)
                    .rev()
                    .find(|&j| ts[j].k == L_PAREN && ds[j] == ds[f] - 1)
                    .and_then(|o| next_sig(ts, o))
                    .is_some_and(|n| ts[n].is("SELECT")))
    };
    if ts[p].is("FROM") {
        return query_from(p);
    }
    if ts[p].k != COMMA {
        return false;
    }
    for j in (0..p).rev() {
        if !ts[j].sig() || ds[j] > ds[p] {
            continue;
        }
        if ds[j] < ds[p] {
            return false;
        }
        if ts[j].is("FROM") {
            return query_from(j);
        }
        const ENDS: [&str; 17] = [
            "SELECT",
            "WHERE",
            "GROUP",
            "HAVING",
            "ORDER",
            "SET",
            "VALUES",
            "INTO",
            "UPDATE",
            "INSERT",
            "DELETE",
            "MERGE",
            "UNION",
            "EXCEPT",
            "INTERSECT",
            "OUTPUT",
            "BY",
        ];
        if ENDS.iter().any(|w| ts[j].is(w)) {
            return false;
        }
    }
    false
}

fn is_clause_word(s: &str) -> bool {
    [
        "SELECT", "WHERE", "AND", "OR", "THEN", "ELSE", "WHEN", "RETURN", "SET", "ON", "BY",
    ]
    .iter()
    .any(|w| s.eq_ignore_ascii_case(w))
}

fn date_part(p: &str) -> Option<&'static str> {
    Some(match p.trim().to_ascii_lowercase().as_str() {
        "year" | "yy" | "yyyy" => "year",
        "month" | "mm" | "m" => "month",
        "day" | "dd" | "d" => "day",
        "hour" | "hh" => "hour",
        "minute" | "mi" | "n" => "minute",
        "second" | "ss" | "s" => "second",
        _ => return None,
    })
}

/// A DATEPART part below a second that PostgreSQL converts: its name.
/// Separate from `date_part`, which also serves DATEDIFF.
fn fraction_part(p: &str) -> Option<&'static str> {
    Some(match p.trim().to_ascii_lowercase().as_str() {
        "millisecond" | "ms" => "millisecond",
        "microsecond" | "mcs" => "microsecond",
        _ => return None,
    })
}

/// A DATEDIFF part of an hour or less that PostgreSQL converts: the part's
/// name, `date_trunc`'s field and what scales the difference of the epoch
/// seconds. Separate from `date_part`, which also serves DATEPART.
fn datediff_unit(p: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match p.trim().to_ascii_lowercase().as_str() {
        "hour" | "hh" => ("hour", "hour", " / 3600"),
        "minute" | "mi" | "n" => ("minute", "minute", " / 60"),
        "second" | "ss" | "s" => ("second", "second", ""),
        "millisecond" | "ms" => ("millisecond", "milliseconds", " * 1000"),
        _ => return None,
    })
}

/// `ASM-PROCID-NAME`: `OBJECT_NAME(@@PROCID)` and `OBJECT_SCHEMA_NAME(@@PROCID)`
/// become the routine's own name and schema as literals.
const PROCID_NAME: &str = "OBJECT_NAME(@@PROCID) / OBJECT_SCHEMA_NAME(@@PROCID) become the routine's own name and schema as its header writes them: equal while SQL Server stores the routine under that name, letter for letter (it was not renamed with sp_rename, nor first created under a name of another letter case and then altered).";

/// `(SELECT uses_ansi_nulls FROM sys.sql_modules WHERE [object_id] =
/// @@PROCID) = 1` (or `uses_quoted_identifier`) at `ts[i]`, the opening
/// parenthesis: the setting and the index after the `1`.
fn module_setting_test(ts: &[T], i: usize) -> Option<(&'static str, usize)> {
    // Only the first 14 significant tokens matter: not the whole rest of the
    // slice for every parenthesis.
    let s: Vec<usize> = (i..ts.len()).filter(|&k| ts[k].sig()).take(14).collect();
    let w = |k: usize| s.get(k).map(|&j| &ts[j]);
    let word = |k: usize, x: &str| {
        w(k).is_some_and(|t| {
            matches!(t.k, IDENT | QUOTED_IDENT) && tsql_unquote(&t.s).eq_ignore_ascii_case(x)
        })
    };
    let setting = ["uses_ansi_nulls", "uses_quoted_identifier"]
        .into_iter()
        .find(|x| word(2, x))?;
    let ok = w(0).is_some_and(|t| t.k == L_PAREN)
        && w(1).is_some_and(|t| t.is("SELECT"))
        && w(3).is_some_and(|t| t.is("FROM"))
        && word(4, "sys")
        && w(5).is_some_and(|t| t.k == DOT)
        && word(6, "sql_modules")
        && w(7).is_some_and(|t| t.is("WHERE"))
        && word(8, "object_id")
        && w(9).is_some_and(|t| t.k == OP && t.s == "=")
        && w(10).is_some_and(|t| t.k == VARIABLE && t.s.eq_ignore_ascii_case("@@PROCID"))
        && w(11).is_some_and(|t| t.k == R_PAREN)
        && w(12).is_some_and(|t| t.k == OP && t.s == "=")
        && w(13).is_some_and(|t| t.k == NUMBER && t.s == "1");
    ok.then(|| (setting, s[13] + 1))
}

/// An argument that is exactly `@@PROCID`.
fn is_procid(arg: &[T]) -> bool {
    matches!(sig(arg).as_slice(), [i] if arg[*i].k == VARIABLE && arg[*i].s.eq_ignore_ascii_case("@@PROCID"))
}

/// Why a T-SQL built-in has no rule: the ones whose result describes SQL
/// Server itself, or whose target counterpart was checked and differs.
fn builtin_refusal(name: &str) -> Option<&'static str> {
    Some(match name {
        "SERVERPROPERTY" => "describes the SQL Server instance (version, edition, installed features such as In-Memory OLTP or PolyBase); the target has no such properties. Decide by hand what the check means on the target (usually: drop the branch for a SQL Server-only feature).",
        "DATABASEPROPERTYEX" => "describes a SQL Server database setting; the target has no such properties. Decide by hand what the check means on the target.",
        "OBJECT_ID" => "returns a SQL Server object id, which nothing on the target has. For an existence test on PostgreSQL write to_regclass('schema.name') IS NULL (any relation kind) or a pg_class query that checks the kind; not converted automatically, because OBJECT_ID's type argument ('U', 'P', …) does not map onto one lookup.",
        "OBJECT_NAME" | "OBJECT_SCHEMA_NAME" | "OBJECT_DEFINITION" => "looks a SQL Server object id up (often @@PROCID, the running module); the target has no object ids. Write the routine's own name as a literal.",
        "DB_ID" => "returns a SQL Server database id; the target has none that compare. Compare database names instead (current_database() on PostgreSQL).",
        "SCHEMA_NAME" => "looks a SQL Server schema id up; the target's schema ids differ. Write the schema name as a literal or use current_schema.",
        "SUSER_SNAME" | "SUSER_NAME" | "SUSER_SID" => "returns a SQL Server login (or the login of a SID such as 0x01, sa); logins have no target equivalent (PostgreSQL roles are not logins).",
        "JSON_MODIFY" => "jsonb_set is not the same function: JSON_MODIFY deletes a key when the new value is NULL, quotes a string unless it is wrapped in JSON_QUERY, appends with 'append', and treats lax and strict paths differently. No checked rule.",
        "CHECKSUM" | "BINARY_CHECKSUM" => "is SQL Server's own hash; no target function gives the same values. ABS(CHECKSUM(NEWID())) % n is a random number: rewrite it by hand (floor(random() * n)::int on PostgreSQL), knowing no conversion of a random value can be shown equal.",
        "HASHBYTES" => "hashes the bytes of the T-SQL value: UTF-16LE for NVARCHAR, the code page for VARCHAR. PostgreSQL's sha256/md5 hash UTF-8 text, so the results differ for most strings; not converted.",
        "COMPRESS" | "DECOMPRESS" => "uses SQL Server's GZIP format on varbinary; the target has no built-in that reads or writes it.",
        "SESSION_CONTEXT" => "reads SQL Server session context (sp_set_session_context); on PostgreSQL use custom settings (current_setting('app.key', true)) and set them where sp_set_session_context is called.",
        "ISJSON" => "differs from PostgreSQL's IS JSON in which values count as JSON (scalars, duplicate keys); not checked, so not converted.",
        "STRING_ESCAPE" => "has no target counterpart that escapes the same characters; not converted.",
        "DATENAME" => "returns names in the session language (SET LANGUAGE); to_char's names follow lc_time and are blank-padded unless FM is used. No checked rule.",
        "XACT_STATE" | "ERROR_SEVERITY" | "ERROR_STATE" | "ERROR_LINE" | "ERROR_PROCEDURE" => "error and transaction state has no PostgreSQL counterpart with the same values (PostgreSQL ends the transaction on an error and has no severity); rewrite the CATCH logic by hand.",
        "FORMAT" => "uses .NET format strings and culture; to_char's patterns differ. No checked rule.",
        _ => return None,
    })
}

/// T-SQL built-ins that read SQL Server's own metadata (instance, database,
/// object ids): their refusals share one rule, `tsql.server-metadata`, with
/// the `sys` views, so a reviewer finds them in one group.
fn server_metadata(name: &str) -> bool {
    matches!(
        name,
        "SERVERPROPERTY"
            | "DATABASEPROPERTYEX"
            | "OBJECT_ID"
            | "DB_ID"
            | "SCHEMA_NAME"
            | "SCHEMA_ID"
            | "OBJECTPROPERTY"
            | "OBJECTPROPERTYEX"
            | "COLUMNPROPERTY"
            | "INDEXPROPERTY"
            | "TYPE_ID"
            | "HAS_PERMS_BY_NAME"
            | "IS_ROLEMEMBER"
            | "IS_SRVROLEMEMBER"
    )
}

/// Why SERVERPROPERTY(prop) is not converted, by property (SQL Server 2022
/// documents each one under SERVERPROPERTY).
fn serverproperty_refusal(prop: &str) -> Option<&'static str> {
    Some(match prop.trim().to_ascii_lowercase().as_str() {
        "isxtpsupported" => "IsXTPSupported asks whether the instance supports In-Memory OLTP. PostgreSQL has no memory-optimized tables (a converted MEMORY_OPTIMIZED table is an ordinary table), so a branch that sets up In-Memory OLTP has no PostgreSQL meaning: decide by hand whether it runs (usually: drop it).",
        "isfulltextinstalled" => "IsFullTextInstalled asks whether SQL Server's full-text search is installed. PostgreSQL's text search (tsvector, GIN indexes) is built in but works differently: rewrite the full-text set-up by hand.",
        "ispolybaseinstalled" => "IsPolybaseInstalled asks whether PolyBase is installed. PostgreSQL reads external data through foreign data wrappers instead: rewrite the external-table set-up by hand.",
        "productversion" | "productmajorversion" | "productminorversion" | "productbuild"
        | "productbuildtype" | "productlevel" | "productupdatelevel" | "productupdatetype"
        | "productupdatereference" | "resourceversion" => "the SQL Server version or update level. PostgreSQL numbers its versions differently (server_version_num), so a version check written for SQL Server does not carry over: decide by hand which PostgreSQL versions the code needs.",
        "engineedition" | "editionid" | "edition" => "the SQL Server edition (Enterprise, Express, Azure SQL Database = 5, Managed Instance = 8, …). PostgreSQL has no editions: decide by hand which branch applies on PostgreSQL.",
        "ishadrenabled" | "isclustered" | "hadrmanagerstatus" => "whether the instance runs Always On availability groups or a failover cluster. PostgreSQL replication and failover are configured differently and have no such property: rewrite the high-availability checks by hand.",
        "servername" | "instancename" | "machinename" | "computernamephysicalnetbios" => "the SQL Server instance or machine name. PostgreSQL has no instance name (cluster_name and inet_server_addr() are other things): write the name the code needs as a value.",
        "instancedefaultbackuppath" | "instancedefaultdatapath" | "instancedefaultlogpath" => "a SQL Server default directory. PostgreSQL backups are taken outside SQL (pg_dump, pg_basebackup) and have no server-side default path.",
        "collation" | "collationid" | "lcid" | "sqlsortorder" | "sqlsortordername"
        | "sqlcharset" | "sqlcharsetname" | "comparisonstyle" => "the instance's default collation. PostgreSQL databases have their own collation and ctype (pg_database.datcollate), named differently: decide by hand what the check needs.",
        _ => return None,
    })
}

/// Why `sys.name` is not converted.
fn sys_catalog_refusal(name: &str) -> &'static str {
    match name {
        "database_principals" | "server_principals" | "database_role_members"
        | "server_role_members" | "database_permissions" | "server_permissions"
        | "sql_logins" | "login_token" | "user_token" => "SQL Server security principals and permissions. PostgreSQL roles are shared by the whole cluster and are neither SQL Server logins nor database users or roles: rewrite the security check by hand (pg_roles, pg_auth_members, has_*_privilege).",
        "server_audits" | "server_audit_specifications" | "database_audit_specifications"
        | "server_audit_specification_details" | "database_audit_specification_details" => "SQL Server Audit. PostgreSQL has no built-in audit (the pgaudit extension is configured differently): drop or rewrite the auditing set-up by hand.",
        "column_master_keys" | "column_encryption_keys" | "column_encryption_key_values"
        | "symmetric_keys" | "asymmetric_keys" | "certificates" | "credentials" => "SQL Server encryption keys, certificates and credentials (Always Encrypted, TDE). PostgreSQL has no such objects: the encryption set-up does not carry over and needs a decision.",
        "external_data_sources" | "external_file_formats" | "external_tables" => "PolyBase external data. PostgreSQL reads external data through foreign data wrappers: rewrite by hand.",
        "databases" | "master_files" | "database_files" | "configurations" | "filegroups"
        | "data_spaces" | "partition_schemes" | "partition_functions"
        | "destination_data_spaces" | "backup_devices" | "availability_groups"
        | "availability_replicas" | "availability_databases_cluster" => "SQL Server instance, storage or availability configuration. PostgreSQL keeps its own (pg_database, pg_settings, tablespaces, replication settings) with other rows and meanings: rewrite this lookup by hand.",
        n if n.starts_with("dm_") => "a dynamic management view of the running SQL Server (sessions, requests, backups, availability groups). PostgreSQL's statistics views (pg_stat_activity, pg_stat_replication, …) report other things: rewrite this lookup by hand.",
        n if n.starts_with("fn_") => "a SQL Server system function. PostgreSQL has no counterpart with the same result: rewrite by hand.",
        _ => "SQL Server's system catalog. PostgreSQL keeps its own catalog (pg_catalog, information_schema) with other rows, columns and ids. Only a check whether a dbo table or procedure exists is converted (EXISTS (SELECT * FROM sys.objects WHERE object_id = OBJECT_ID(N'dbo.X') AND type IN (N'U')), or the same through sys.schemas by name); rewrite this lookup by hand.",
    }
}

/// DATEPART's `weekday` and its abbreviations.
fn is_weekday(p: &str) -> bool {
    matches!(
        p.trim().to_ascii_lowercase().as_str(),
        "weekday" | "dw" | "w"
    )
}

/// A string literal with at least one character.
fn nonempty_literal(ts: &[T]) -> bool {
    match sig(trimmed(ts)).as_slice() {
        [i] => {
            let t = &trimmed(ts)[*i];
            t.k == STRING && !string_value(&t.s).is_empty()
        }
        _ => false,
    }
}

/// Simple operands joined by `+` or `-` (`EndPosition + 1`): safe to
/// evaluate twice.
fn additive_operand(ts: &[T]) -> bool {
    let ts = trimmed(ts);
    let ds = crate::tok::depths(ts);
    let mut parts = Vec::new();
    let mut from = 0;
    for (i, t) in ts.iter().enumerate() {
        if t.k == OP && (t.s == "+" || t.s == "-") && ds[i] == 0 {
            parts.push(&ts[from..i]);
            from = i + 1;
        }
    }
    parts.push(&ts[from..]);
    parts.iter().all(|p| simple_operand(p))
}

/// Sums and differences of simple operands and LEN or DATALENGTH of one:
/// safe to evaluate twice.
fn length_operand(ts: &[T]) -> bool {
    let ts = trimmed(ts);
    let ds = crate::tok::depths(ts);
    let mut parts = Vec::new();
    let mut from = 0;
    for (i, t) in ts.iter().enumerate() {
        if t.k == OP && (t.s == "+" || t.s == "-") && ds[i] == 0 {
            parts.push(&ts[from..i]);
            from = i + 1;
        }
    }
    parts.push(&ts[from..]);
    parts.iter().all(|p| {
        let p = trimmed(p);
        let s = sig(p);
        simple_operand(p)
            || s.len() >= 4
                && (p[s[0]].is("LEN") || p[s[0]].is("DATALENGTH"))
                && p[s[1]].k == L_PAREN
                && matching(p, s[1]) == Some(s[s.len() - 1])
                && simple_operand(&p[s[1] + 1..s[s.len() - 1]])
    })
}

/// One variable, column name or literal: safe to evaluate twice.
fn simple_operand(ts: &[T]) -> bool {
    let ts = trimmed(ts);
    let s = sig(ts);
    s.iter().enumerate().all(|(k, &i)| match ts[i].k {
        VARIABLE | STRING | NUMBER => s.len() == 1,
        IDENT | QUOTED_IDENT => k % 2 == 0,
        DOT => k % 2 == 1,
        _ => false,
    }) && !s.is_empty()
        && s.len() % 2 == 1
}

/// The numeric types an arithmetic computed column is read over.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Arith {
    /// smallint, int or bigint, by bit width.
    Int(u8),
    Dec(u32, u32),
    /// A bare int literal of this many digits (parenthesised or not): next
    /// to a decimal it is a decimal(digits, 0), not an int; next to an int
    /// it is an int (SQL Server 2022, sys.columns).
    Lit(u32),
    /// `money`: exact like a decimal(19, 4); a sum, a difference or a product
    /// with an integer stays money, with a decimal it is decimal arithmetic
    /// on a decimal(19, 4), and a product of two money values (rounded to
    /// four decimals by SQL Server, not by numeric) is not read.
    Money,
}

impl Arith {
    fn type_name(self) -> &'static str {
        match self {
            Arith::Int(16) => "smallint",
            Arith::Int(32) => "int",
            Arith::Int(_) => "bigint",
            Arith::Dec(..) => "decimal",
            Arith::Lit(_) => "int",
            Arith::Money => "money",
        }
    }

    /// An integer type as the decimal SQL Server converts it to.
    fn as_dec(self) -> Option<(u32, u32)> {
        match self {
            Arith::Int(16) => Some((5, 0)),
            Arith::Int(32) => Some((10, 0)),
            Arith::Int(_) => Some((19, 0)),
            Arith::Dec(p, s) => Some((p, s)),
            Arith::Lit(d) => Some((d, 0)),
            Arith::Money => Some((19, 4)),
        }
    }

    /// The type of `a op b`; `mul` for `*`. `None` where this rule does not
    /// read it.
    fn combine(a: Arith, b: Arith, mul: bool) -> Option<Arith> {
        use Arith::*;
        match (a, b) {
            (Lit(_), Lit(_)) => Some(Int(32)),
            (Money, Money) => (!mul).then_some(Money),
            // SQL Server converts the integer to money first: a bigint may be
            // outside the money range (10^15 * money 0 fails, numeric stores
            // 0), so only integers of at most 32 bits.
            (Money, Int(w)) | (Int(w), Money) => (w <= 32).then_some(Money),
            (Money, Lit(_)) | (Lit(_), Money) => Some(Money),
            (Lit(_), Int(w)) | (Int(w), Lit(_)) => Some(Int(w.max(32))),
            (Int(x), Int(y)) => Some(Int(x.max(y))),
            _ => {
                let ((p1, s1), (p2, s2)) = (a.as_dec()?, b.as_dec()?);
                let (p, s) = if mul {
                    (p1 + p2 + 1, s1 + s2)
                } else {
                    let s = s1.max(s2);
                    ((p1 - s1).max(p2 - s2) + s + 1, s)
                };
                (p <= 38).then_some(Dec(p, s))
            }
        }
    }

    /// Whether an unsigned number written as `text` is stored in this
    /// type without rounding or overflow.
    fn holds(self, text: &str) -> bool {
        let (int, frac) = text.split_once('.').unwrap_or((text, ""));
        if !int.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let int = int.trim_start_matches('0');
        match self {
            Arith::Int(w) => {
                frac.is_empty()
                    && int.len() <= 10
                    && int.parse::<u64>().unwrap_or(0)
                        <= match w {
                            16 => 32767,
                            32 => 2_147_483_647,
                            _ => 9_223_372_036_854_775_807,
                        }
            }
            Arith::Dec(p, s) => frac.len() as u32 <= s && int.len() as u32 <= p - s,
            Arith::Lit(_) => false,
            Arith::Money => {
                frac.len() <= 4
                    && int.len() <= 15
                    && int.parse::<u64>().unwrap_or(0) < 922_337_203_685_477
            }
        }
    }
}

/// The PostgreSQL to_char format that prints what CONVERT(varchar, x, style)
/// prints, and the text's length: the engine's table, for a date or a
/// datetime / datetime2, and for smalldatetime in styles 21 and 121 only
/// (eval/builtins/2026-12-21-styles121). Time and datetimeoffset are left out.
fn style_format(dt: Dt, style: u32) -> Option<(&'static str, u32)> {
    use sqldiff_equiv::equiv::canon::StyleTy;
    let ty = match dt {
        Dt::Date => StyleTy::Date,
        Dt::DateTime => StyleTy::DateTime,
        Dt::SmallDateTime if matches!(style, 21 | 121) => StyleTy::SmallDateTime,
        Dt::DateTime2(p) => StyleTy::DateTime2(Some(p)),
        _ => return None,
    };
    sqldiff_equiv::equiv::canon::style_format(ty, style)
}

/// A T-SQL built-in whose result is always a string, so `+` next to a call
/// to it is concatenation.
fn string_builtin(ts: &[T], i: usize) -> bool {
    let qualified = prev_sig(ts, i).is_some_and(|d| ts[d].k == DOT);
    !qualified && ["CHAR", "NCHAR", "DB_NAME"].iter().any(|w| ts[i].is(w))
}

const END_OF_TIME_NOTE: &str = "T-SQL's end of time '9999-12-31 23:59:59.9999999' is written '9999-12-31 23:59:59.999999': PostgreSQL keeps 6 fraction digits and would round it to 10000-01-01 00:00:00. Equal only if the value is just an open-end sentinel, compared with values converted the same way (such as temporal ValidTo columns), and data moved from SQL Server truncates its 7th digit rather than rounding it.";

/// Whether the token at `i` is an operand of a comparison, not the value
/// a variable is set to (`SET @v = '…'`, `@v = '…'` in a SELECT, which
/// look the same).
fn compared(ts: &[T], i: usize) -> bool {
    let cmp = |j: Option<usize>| {
        j.is_some_and(|j| {
            ts[j].k == OP
                && matches!(
                    ts[j].s.as_str(),
                    "=" | "<>" | "!=" | "<" | ">" | "<=" | ">="
                )
        })
    };
    let assigned = prev_sig(ts, i)
        .filter(|&j| ts[j].s == "=")
        .and_then(|j| prev_sig(ts, j))
        .is_some_and(|v| ts[v].k == VARIABLE);
    !assigned && (cmp(prev_sig(ts, i)) || cmp(next_sig(ts, i)))
}

/// A string literal's value that T-SQL reads as its end of time,
/// '9999-12-31 23:59:59.9999999', in any spelling it accepts (WideWorld-
/// Importers writes '99991231 23:59:59.9999999').
fn end_of_time(v: &str) -> bool {
    use sqldiff_equiv::equiv::literal::{iso_tsql, Target};
    iso_tsql(v, Target::Timestamp { digits: 7 })
        .is_some_and(|(text, _)| text == "9999-12-31 23:59:59.9999999")
}

/// A date-time text whose fractional seconds PostgreSQL's microseconds
/// round into the year 10000: `9999-12-31 23:59:59.9999995` and above.
fn rounds_past_year_9999(v: &str) -> bool {
    let v = v.trim();
    let Some(frac) = ["9999-12-31 23:59:59.", "9999-12-31T23:59:59."]
        .iter()
        .find_map(|p| v.strip_prefix(p))
    else {
        return false;
    };
    frac.len() > 6
        && frac.chars().all(|c| c.is_ascii_digit())
        && frac.starts_with("999999")
        && frac.as_bytes()[6] >= b'5'
}

/// A CREATE TABLE item that is a table constraint, not a column.
fn constraint_item(first: &T) -> bool {
    ["CONSTRAINT", "PRIMARY", "UNIQUE", "FOREIGN", "CHECK"]
        .iter()
        .any(|w| first.is(w))
}

/// `[Name]` → `Name` when it is a plain identifier, else `"Name"`.
fn quoted(s: &str) -> String {
    let inner = tsql_unquote(s);
    let plain = inner
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !sqldiff_equiv::normalize::is_keyword(&inner.to_ascii_uppercase());
    if plain {
        inner
    } else {
        format!("\"{}\"", inner.replace('"', "\"\""))
    }
}

/// One `WITH (…)` option of a table or index. Only options that change
/// performance, never results, may be dropped.
/// `CREATE INDEX name ON s.t`: the name gets the table's schema `s`,
/// unless that is dbo (dropped) or the name is qualified already.
fn qualify_index(ts: Vec<T>) -> Vec<T> {
    let Some(ix) = find_word(&ts, 0, "INDEX") else {
        return ts;
    };
    let Some(name) = next_sig(&ts, ix) else {
        return ts;
    };
    let Some(on) = next_sig(&ts, name).filter(|&j| ts[j].is("ON")) else {
        return ts;
    };
    let (Some(schema), Some(dot)) = (
        next_sig(&ts, on),
        next_sig(&ts, on).and_then(|j| next_sig(&ts, j)),
    ) else {
        return ts;
    };
    if ts[dot].k != DOT
        || next_sig(&ts, dot)
            .and_then(|j| next_sig(&ts, j))
            .is_some_and(|j| ts[j].k == DOT)
        || tsql_unquote(&ts[schema].s).eq_ignore_ascii_case("dbo")
    {
        return ts;
    }
    let mut out = ts[..name].to_vec();
    out.push(ts[schema].clone());
    out.push(ts[dot].clone());
    out.extend(ts[name..].iter().cloned());
    out
}

/// The `UNIQUE` of a table constraint (`[CONSTRAINT n] UNIQUE (cols)`): the
/// word outside every parenthesis.
fn unique_at(it: &[T]) -> Option<usize> {
    let ds = crate::tok::depths(it);
    (0..it.len()).find(|&j| ds[j] == 0 && it[j].is("UNIQUE"))
}

/// `NULLS NOT DISTINCT` put in a PostgreSQL unique index: before its
/// filter, or at its end.
fn nulls_not_distinct(ts: Vec<T>) -> Vec<T> {
    let at = find_word(&ts, 0, "WHERE").unwrap_or_else(|| {
        let last = (0..ts.len())
            .rev()
            .find(|&j| ts[j].sig() && ts[j].k != SEMICOLON);
        last.map_or(ts.len(), |j| j + 1)
    });
    let mut out = ts[..at].to_vec();
    let pos = ts
        .get(at)
        .map_or_else(|| ts.last().map_or(0, |t| t.pos.1), |t| t.pos.0);
    const RULE: &str = "tsql.index.nulls-not-distinct";
    let word = |s: &str| T::made(IDENT, s, pos, RULE);
    let space = || T::made(WHITESPACE, " ", pos, RULE);
    if !out.last().is_some_and(|t| t.k == WHITESPACE) {
        out.push(space());
    }
    for w in ["NULLS", "NOT", "DISTINCT"] {
        out.push(word(w));
        out.push(space());
    }
    if !ts[at..].iter().any(|t| t.sig() && t.k != SEMICOLON) {
        out.pop();
    }
    out.extend(ts[at..].iter().cloned());
    out
}

/// `CONVERT(bit, 0)`, `CONVERT([bit], (1))` or `CAST(0 AS bit)` starting at
/// `ts[at]`: the index of its closing parenthesis.
fn bit_constant(ts: &[T], at: usize) -> Option<usize> {
    let f = &ts[at];
    if !(f.is("CONVERT") || f.is("CAST")) {
        return None;
    }
    let open = next_sig(ts, at).filter(|&p| ts[p].k == L_PAREN)?;
    let close = matching(ts, open)?;
    let inner = &ts[open + 1..close];
    let (ty, arg) = if f.is("CONVERT") {
        match split_commas(inner)[..] {
            [ty, arg] => (ty, arg),
            _ => return None,
        }
    } else {
        let a = sig(inner).into_iter().find(|&k| inner[k].is("AS"))?;
        (&inner[a + 1..], &inner[..a])
    };
    let ty: Vec<&T> = sig(ty).into_iter().map(|k| &ty[k]).collect();
    if !matches!(ty[..], [t] if tsql_unquote(&t.s).eq_ignore_ascii_case("bit")) {
        return None;
    }
    let num: Vec<&T> = sig(arg)
        .into_iter()
        .map(|k| &arg[k])
        .filter(|t| t.k != L_PAREN && t.k != R_PAREN)
        .collect();
    matches!(num[..], [n] if n.k == NUMBER && (n.s == "0" || n.s == "1")).then_some(close)
}

/// A converted name split at the dots outside double quotes.
fn split_name(name: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    for c in name.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                parts.last_mut().unwrap().push(c);
            }
            '.' if !quoted => parts.push(String::new()),
            _ => parts.last_mut().unwrap().push(c),
        }
    }
    parts.into_iter().map(|p| p.trim().to_string()).collect()
}

/// A Db2 name part without its double quotes.
fn unquote_db2(part: &str) -> String {
    part.strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .map(|p| p.replace("\"\"", "\""))
        .unwrap_or_else(|| part.to_string())
}

/// `NEXT VALUE FOR name` (and nothing else): the name's tokens.
fn next_value_name(ts: &[T]) -> Option<&[T]> {
    let s = sig(ts);
    let [n, v, f, first, ..] = s[..] else {
        return None;
    };
    if !(ts[n].is("NEXT") && ts[v].is("VALUE") && ts[f].is("FOR")) {
        return None;
    }
    let name = &ts[first..=*s.last()?];
    name_parts(name).map(|_| name)
}

/// `WITH (MEMORY_OPTIMIZED = ON [, DURABILITY = …])`: whether the table is
/// memory-optimized with durable rows. `DURABILITY = SCHEMA_ONLY` keeps no
/// rows across a restart, which is behaviour: refused.
fn memory_optimized(opts: &[&[T]]) -> R<bool> {
    let value = |name: &str| {
        opts.iter().find_map(|o| {
            let o = trimmed(o);
            o.first()
                .filter(|t| t.is(name))
                .and_then(|_| o.iter().rev().find(|t| t.sig()))
                .map(|t| t.up())
        })
    };
    if value("MEMORY_OPTIMIZED").as_deref() != Some("ON") {
        return Ok(false);
    }
    match value("DURABILITY").as_deref() {
        None | Some("SCHEMA_AND_DATA") => Ok(true),
        Some(d) => impossible(sqldiff_units::impossible::IN_MEMORY_OLTP, format!("table option DURABILITY = {d}: SQL Server keeps none of the table's rows across a restart; a plain table keeps them")),
    }
}

fn storage_option(opt: &[T]) -> R<()> {
    let opt = trimmed(opt);
    let Some(name) = opt.first().map(|t| t.up()) else {
        return Ok(());
    };
    let value = opt
        .iter()
        .rev()
        .find(|t| t.sig())
        .map(|t| t.up())
        .unwrap_or_default();
    let harmless = matches!(
        name.as_str(),
        "DATA_COMPRESSION"
            | "XML_COMPRESSION"
            | "FILLFACTOR"
            | "PAD_INDEX"
            | "STATISTICS_NORECOMPUTE"
            | "STATISTICS_INCREMENTAL"
            | "ALLOW_ROW_LOCKS"
            | "ALLOW_PAGE_LOCKS"
            | "SORT_IN_TEMPDB"
            | "ONLINE"
            | "RESUMABLE"
            | "MAXDOP"
            | "OPTIMIZE_FOR_SEQUENTIAL_KEY"
    ) || matches!(name.as_str(), "IGNORE_DUP_KEY" | "DROP_EXISTING")
        && value == "OFF";
    if harmless {
        Ok(())
    } else {
        no(format!(
            "table or index option {name}: it changes behaviour, not just storage; no rule yet"
        ))
    }
}

/// Variables run as dynamic SQL: every variable inside `EXEC (…)` /
/// `EXECUTE (…)`, and the statement argument of `sp_executesql`.
fn dynamic_sql_vars(ts: &[T]) -> Vec<String> {
    let s = sig(ts);
    let mut vars = Vec::new();
    for (k, &i) in s.iter().enumerate() {
        let next = |n: usize| s.get(k + n).map(|&j| &ts[j]);
        if (ts[i].is("EXEC") || ts[i].is("EXECUTE")) && next(1).is_some_and(|t| t.k == L_PAREN) {
            let open = s[k + 1];
            let close = matching(ts, open).unwrap_or(ts.len() - 1);
            vars.extend(
                ts[open..close]
                    .iter()
                    .filter(|t| t.k == VARIABLE)
                    .map(|t| t.s[1..].to_ascii_lowercase()),
            );
        }
        if tsql_unquote(&ts[i].s).eq_ignore_ascii_case("sp_executesql") {
            // First argument, positional or `@stmt = @v`.
            let (a, b, c) = (next(1), next(2), next(3));
            match (a, b, c) {
                (Some(x), Some(eq), Some(v))
                    if x.k == VARIABLE
                        && x.s.eq_ignore_ascii_case("@stmt")
                        && eq.s == "="
                        && v.k == VARIABLE =>
                {
                    vars.push(v.s[1..].to_ascii_lowercase())
                }
                (Some(v), _, _) if v.k == VARIABLE => vars.push(v.s[1..].to_ascii_lowercase()),
                _ => {}
            }
        }
    }
    vars.sort();
    vars.dedup();
    vars
}

/// `REPLACE(REPLACE(x, '[', '[[]'), '_', '[_]')` at `i`: the tokens of x
/// and the index after the call. The pattern it makes matches x itself, with
/// `%` the only wildcard (`[[]` and `[_]` are the literal characters).
fn like_escaped_value(ts: &[T], i: usize) -> Option<(&[T], usize)> {
    // The arguments of the call whose name is at `at`, and the index after it.
    fn call(ts: &[T], at: usize) -> Option<(Vec<&[T]>, usize)> {
        let open = next_sig(ts, at).filter(|&j| ts[j].k == L_PAREN)?;
        let close = matching(ts, open)?;
        Some((split_commas(&ts[open + 1..close]), close + 1))
    }
    let lit =
        |x: &[T], v: &str| matches!(trimmed(x), [t] if t.k == STRING && t.s == format!("'{v}'"));
    let (outer, end) = call(ts, i)?;
    let [inner, u, ue] = outer[..] else {
        return None;
    };
    let inner = trimmed(inner);
    if !(lit(u, "_") && lit(ue, "[_]") && inner.first()?.is("REPLACE")) {
        return None;
    }
    let (args, after) = call(inner, 0)?;
    let [x, b, be] = args[..] else { return None };
    (after == inner.len() && lit(b, "[") && lit(be, "[[]")).then_some((trimmed(x), end))
}

/// The text of a T-SQL string literal (`N'it''s'` → `it's`).
fn string_value(s: &str) -> String {
    let s = s.strip_prefix(['N', 'n']).unwrap_or(s);
    s.strip_prefix('\'')
        .and_then(|x| x.strip_suffix('\''))
        .unwrap_or(s)
        .replace("''", "'")
}

fn tsql_unquote(s: &str) -> String {
    sqldiff_syntax::ast::unquote(s)
}

/// 0-based column of a byte offset.
fn column(src: &str, at: usize) -> usize {
    at - src[..at].rfind('\n').map_or(0, |p| p + 1)
}

/// A byte range of the input, start and end.
type Span = (usize, usize);

/// Removes up to `n` leading spaces from every line but the first, except
/// lines that continue a string literal: those spaces are part of its value.
fn dedent(text: &str, n: usize) -> String {
    let quoted = crate::out::quoted_breaks(text);
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 && quoted[i - 1] {
            out.push('\n');
            out.push_str(line);
        } else if i > 0 {
            out.push('\n');
            let strip = line.len() - line.trim_start_matches(' ').len();
            out.push_str(&line[strip.min(n)..]);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Collapses runs of spaces left behind by dropped words.
fn collapse_spaces(s: &str) -> String {
    let mut out = String::new();
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let lead = line.len() - line.trim_start().len();
        out.push_str(&line[..lead]);
        out.push_str(
            &line[lead..]
                .split(' ')
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    out
}

/// What a column is for the `+` rule.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ColKind {
    /// A string; `plain` when `||` gives the value `+` gives.
    Text { plain: bool },
    /// A number (a bit too: it ranks above the strings).
    Num,
    /// A known type `+` neither adds nor concatenates alike on the target.
    Other,
    /// The catalog does not give its type.
    Unknown,
}

/// A T-SQL type, as far as DATEADD needs it: the date argument decides the
/// result type, and the number must become an integer the way T-SQL makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dt {
    Date,
    /// TIME(p), DATETIME2(p), DATETIMEOFFSET(p): p fractional digits (7 by default).
    Time(u32),
    DateTime,
    SmallDateTime,
    DateTime2(u32),
    Offset(u32),
    /// INT, SMALLINT, TINYINT, or an integer literal.
    Int,
    BigInt,
    /// DECIMAL, NUMERIC, FLOAT, REAL, or a literal with a fraction.
    Fraction,
    /// MONEY, SMALLMONEY: a fraction that T-SQL rounds (not truncates) to an integer.
    Money,
    /// A string (a literal, or a CHAR/VARCHAR value).
    Text,
    Bit,
    /// VARBINARY(n) or VARBINARY(MAX): `+` concatenates.
    VarBinary,
    Other,
}

impl Dt {
    /// From a type's base name (unquoted, any case) and its arguments.
    fn of(base: &str, args: &[u32]) -> Dt {
        let p = args.first().copied().unwrap_or(7);
        match base.to_ascii_uppercase().as_str() {
            "DATE" => Dt::Date,
            "TIME" => Dt::Time(p),
            "DATETIME" => Dt::DateTime,
            "SMALLDATETIME" => Dt::SmallDateTime,
            "DATETIME2" => Dt::DateTime2(p),
            "DATETIMEOFFSET" => Dt::Offset(p),
            "INT" | "INTEGER" | "SMALLINT" | "TINYINT" => Dt::Int,
            "BIGINT" => Dt::BigInt,
            "DECIMAL" | "NUMERIC" | "DEC" | "FLOAT" | "REAL" | "DOUBLE PRECISION" => Dt::Fraction,
            "MONEY" | "SMALLMONEY" => Dt::Money,
            "CHAR" | "NCHAR" | "VARCHAR" | "NVARCHAR" | "CHARACTER" | "CHARACTER VARYING"
            | "TEXT" | "NTEXT" | "SYSNAME" => Dt::Text,
            "BIT" => Dt::Bit,
            "VARBINARY" | "BINARY VARYING" => Dt::VarBinary,
            _ => Dt::Other,
        }
    }

    /// From the tokens of a type as written (`datetime2(3)`, `[date]`).
    fn of_tokens(ts: &[T]) -> Dt {
        let ts = trimmed(ts);
        let Some(first) = ts.first() else {
            return Dt::Other;
        };
        if next_sig(ts, 0).is_some_and(|d| ts[d].k == DOT) {
            return Dt::Other;
        }
        let args: Vec<u32> = match ts.iter().position(|t| t.k == L_PAREN) {
            Some(p) => split_commas(&ts[p + 1..matching(ts, p).unwrap_or(ts.len())])
                .iter()
                .map(|a| trimmed(a).iter().map(|t| t.s.as_str()).collect::<String>())
                .map(|a| a.parse().unwrap_or(u32::MAX))
                .collect(),
            None => Vec::new(),
        };
        Dt::of(&tsql_unquote(&first.s), &args)
    }

    fn is_date(self) -> bool {
        matches!(
            self,
            Dt::Date
                | Dt::Time(_)
                | Dt::DateTime
                | Dt::SmallDateTime
                | Dt::DateTime2(_)
                | Dt::Offset(_)
        )
    }

    /// The fractional digits a value of this type keeps, for the date types.
    fn scale(self) -> u32 {
        match self {
            Dt::Time(p) | Dt::DateTime2(p) | Dt::Offset(p) => p,
            Dt::DateTime => 3,
            _ => 0,
        }
    }

    fn name(self) -> String {
        match self {
            Dt::Date => "date".into(),
            Dt::Time(p) => format!("time({p})"),
            Dt::DateTime => "datetime".into(),
            Dt::SmallDateTime => "smalldatetime".into(),
            Dt::DateTime2(p) => format!("datetime2({p})"),
            Dt::Offset(p) => format!("datetimeoffset({p})"),
            _ => "a non-date type".into(),
        }
    }
}

/// A DATEADD datepart, aliases folded as T-SQL documents them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Year,
    Quarter,
    Month,
    /// day, dayofyear and weekday all add days.
    Day,
    Week,
    Hour,
    Minute,
    Second,
    Milli,
    Micro,
    Nano,
}

impl Unit {
    fn of(p: &str) -> Option<Unit> {
        Some(match p.trim().to_ascii_lowercase().as_str() {
            "year" | "yy" | "yyyy" => Unit::Year,
            "quarter" | "qq" | "q" => Unit::Quarter,
            "month" | "mm" | "m" => Unit::Month,
            "dayofyear" | "dy" | "y" | "day" | "dd" | "d" | "weekday" | "dw" | "w" => Unit::Day,
            "week" | "wk" | "ww" => Unit::Week,
            "hour" | "hh" => Unit::Hour,
            "minute" | "mi" | "n" => Unit::Minute,
            "second" | "ss" | "s" => Unit::Second,
            "millisecond" | "ms" => Unit::Milli,
            "microsecond" | "mcs" => Unit::Micro,
            "nanosecond" | "ns" => Unit::Nano,
            _ => return None,
        })
    }

    /// Year down to week: the parts that move the calendar date.
    fn calendar(self) -> bool {
        matches!(
            self,
            Unit::Year | Unit::Quarter | Unit::Month | Unit::Day | Unit::Week
        )
    }

    fn months(self) -> bool {
        matches!(self, Unit::Year | Unit::Quarter | Unit::Month)
    }
}

/// The tables a statement reads, for the types of its column references.
struct Scope {
    entries: Vec<ScopeEntry>,
}

struct ScopeEntry {
    /// Name parts, unquoted and lowercased.
    name: Vec<String>,
    alias: Option<String>,
    /// A plain name: not a derived table, function or table variable.
    named: bool,
}

#[cfg(test)]
thread_local! {
    /// How many times a routine's labels and jumps were scanned (tests).
    static GOTO_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The labels (lower-cased, with their counts) and the `GOTO`s (by the label
/// they name) of one routine.
struct GotoScan {
    /// The byte range of the routine (or file) scanned.
    root: (usize, usize),
    labels: BTreeMap<String, usize>,
    gotos: BTreeMap<String, Vec<SyntaxNode>>,
}

/// The name a label node declares, as written.
fn label_of(n: &SyntaxNode) -> String {
    n.text()
        .to_string()
        .trim()
        .trim_end_matches(':')
        .trim()
        .to_string()
}

/// The most labels a routine may have for its forward GOTOs to be converted
/// (the engine reads no more than this many; see `sqldiff-equiv` `goto.rs`).
const MAX_GOTO_LABELS: usize = 64;

/// Why a GOTO is not converted. PL/pgSQL has no GOTO; a jump forward to a
/// label later in an enclosing statement list (Ola Hallengren's `GOTO
/// Logging`) is a labelled block left with EXIT (`goto_regions`), unless the
/// label is also reached another way (a jump from another list or from
/// after it, a label used twice, regions that cross).
fn goto(n: &SyntaxNode, label: &str) -> String {
    let at = n.text_range().start();
    let forward = n.ancestors().skip(1).any(|a| {
        a.children().any(|c| {
            c.kind() == LABEL
                && c.text_range().start() > at
                && c.text()
                    .to_string()
                    .trim()
                    .trim_end_matches(':')
                    .eq_ignore_ascii_case(label)
        })
    });
    if forward {
        format!("GOTO {label}: PL/pgSQL has no GOTO. A jump forward to a label of an enclosing list is a labelled block left with EXIT, but not here: {label} is also the target of a jump that is not in a statement list before it, of a name used twice, of blocks that cross, the region would skip a table variable's DECLARE, or the routine has more than 64 labels; not converted")
    } else {
        format!("GOTO {label}: PL/pgSQL has no GOTO, and this jump does not go forward to a label in an enclosing statement list; rewrite it as a loop or IF; not converted")
    }
}

/// Why a SQLCMD directive (`:r`, `:setvar`, `:on error`, …) is not
/// converted: it is not SQL.
fn sqlcmd(cmd: &str) -> String {
    match cmd.to_ascii_lowercase().as_str() {
        "r" => ":r includes another file: a SQLCMD directive, not SQL. The included file is converted on its own; include its conversion with psql's \\ir (or run it in order) after review".into(),
        c => format!(":{c}: a SQLCMD directive, not SQL; not converted"),
    }
}

/// PostgreSQL: a T-SQL cursor loop as the rules convert it
/// (`Cx::cursor_plan`).
#[derive(Debug, Clone)]
struct CursorPlan {
    /// The PL/pgSQL `refcursor` variable.
    name: String,
    /// The T-SQL cursor name.
    raw: String,
    /// The cursor's query (after FOR).
    query: Vec<T>,
    /// The T-SQL variables FETCH sets (lower case, without `@`).
    vars: Vec<String>,
    /// STATIC or INSENSITIVE: T-SQL reads the rows as of OPEN.
    stat: bool,
    /// LOCAL: T-SQL frees it when the routine ends.
    local: bool,
    /// The DECLARE statement: the steps that convert `query` belong to it.
    declare_at: (usize, usize),
    open_at: (usize, usize),
    /// The FETCH before the loop and the one that ends its body.
    fetch_at: Vec<(usize, usize)>,
    loop_at: (usize, usize),
}

/// The significant tokens of a node, words upper-cased.
fn sig_words(n: &SyntaxNode) -> Vec<String> {
    sig_words_t(&tokens(n))
}

fn sig_words_t(ts: &[T]) -> Vec<String> {
    ts.iter()
        .filter(|t| t.sig() && t.k != SEMICOLON)
        .map(|t| {
            if t.k == IDENT {
                tsql_unquote(&t.s).to_ascii_uppercase()
            } else {
                t.s.to_ascii_uppercase()
            }
        })
        .collect()
}

/// `FETCH [NEXT] [FROM] cursor INTO @a, @b`: the variables (lower case,
/// without `@`), when `n` is that FETCH of `cursor` (lower case).
fn fetch_into(n: &SyntaxNode, cursor: &str) -> Option<Vec<String>> {
    if n.kind() != STATEMENT {
        return None;
    }
    let w = sig_words(n);
    let mut i = 1;
    if w.first()? != "FETCH" {
        return None;
    }
    if w.get(i)? == "NEXT" {
        i += 1;
    }
    if w.get(i)? == "FROM" {
        i += 1;
    }
    if !w.get(i)?.eq_ignore_ascii_case(cursor) || w.get(i + 1)? != "INTO" {
        return None;
    }
    let mut vars = Vec::new();
    for (k, x) in w[i + 2..].iter().enumerate() {
        if k % 2 == 1 {
            if x != "," {
                return None;
            }
            continue;
        }
        let v = x.strip_prefix('@').filter(|v| !v.starts_with('@'))?;
        vars.push(v.to_ascii_lowercase());
    }
    (!vars.is_empty() && vars.iter().collect::<std::collections::BTreeSet<_>>().len() == vars.len())
        .then_some(vars)
}

/// The statements of a loop body: a BEGIN … END block's, or the one statement.
fn loop_units(branch: &SyntaxNode) -> Vec<SyntaxNode> {
    let kids: Vec<SyntaxNode> = branch.children().filter(|c| c.kind().is_unit()).collect();
    match kids.as_slice() {
        [b] if b.kind() == BLOCK => b.children().filter(|c| c.kind().is_unit()).collect(),
        _ => kids,
    }
}

/// Tables a statement names after FROM, JOIN, APPLY or USING, or as the
/// target of INSERT, UPDATE, DELETE or MERGE (last name part, lower case):
/// over-approximates the tables it reads or writes.
fn table_names(ts: &[T]) -> Vec<String> {
    let s = sig(ts);
    let mut out = Vec::new();
    for (k, &j) in s.iter().enumerate() {
        let kw = [
            "FROM", "JOIN", "APPLY", "USING", "INTO", "INSERT", "UPDATE", "DELETE", "MERGE",
        ];
        if !kw.iter().any(|w| ts[j].is(w)) {
            continue;
        }
        let mut last = None;
        let mut want_name = true;
        for &x in &s[k + 1..] {
            match ts[x].k {
                IDENT | QUOTED_IDENT if want_name => {
                    last = Some(tsql_unquote(&ts[x].s).to_ascii_lowercase());
                    want_name = false;
                }
                DOT if !want_name => want_name = true,
                _ => break,
            }
        }
        if let Some(l) = last.filter(|l| !kw.iter().any(|w| l.eq_ignore_ascii_case(w))) {
            out.push(l);
        }
    }
    out
}

/// The tables a write statement may change: the target of INSERT or MERGE;
/// for UPDATE and DELETE also the tables after FROM, since the target may
/// be an alias of one of them; for a statement with a CTE every table it
/// names.
fn written_tables(ts: &[T]) -> Vec<String> {
    let s = sig(ts);
    let Some(&first) = s.first() else {
        return Vec::new();
    };
    if ts[first].is("UPDATE") || ts[first].is("DELETE") || ts[first].is("WITH") {
        return table_names(ts);
    }
    let ds = crate::tok::depths(ts);
    // INSERT [INTO] t …, MERGE [INTO] t …: the name after the keyword.
    let head: Vec<T> = s
        .iter()
        .take_while(|&&j| {
            ds[j] == 0
                && ![
                    "SELECT", "VALUES", "USING", "EXEC", "EXECUTE", "DEFAULT", "OUTPUT",
                ]
                .iter()
                .any(|w| ts[j].is(w))
        })
        .map(|&j| ts[j].clone())
        .collect();
    table_names(&head).into_iter().take(1).collect()
}

fn scope_of(ts: &[T]) -> Option<Scope> {
    // A CTE read is no catalog table: its entries stay unknown, so its
    // columns and every unqualified name have no type.
    let ctes = match cte_list(ts) {
        Some((names, _)) => names,
        None if sig(ts).first().is_some_and(|&f| ts[f].is("WITH")) => return None,
        None => Vec::new(),
    };
    let s = sig(ts);
    let mut entries = Vec::new();
    let mut nested = Vec::new();
    let mut updates = Vec::new();
    let mut k = 0;
    while k < s.len() {
        let w = ts[s[k]].up();
        let starts = match w.as_str() {
            "FROM" | "JOIN" | "USING" | "APPLY" => true,
            "UPDATE" => {
                updates.push(entries.len());
                true
            }
            "MERGE" => {
                if s.get(k + 1).is_some_and(|&j| ts[j].is("INTO")) {
                    k += 1;
                }
                true
            }
            _ => false,
        };
        k += 1;
        if !starts {
            continue;
        }
        // One item, then more after commas.
        while let Some(&first) = s.get(k) {
            let mut name = Vec::new();
            let mut named = matches!(ts[first].k, IDENT | QUOTED_IDENT);
            if named {
                name.push(tsql_unquote(&ts[first].s).to_ascii_lowercase());
                k += 1;
                while s.get(k).is_some_and(|&j| ts[j].k == DOT) {
                    match s.get(k + 1) {
                        Some(&j) if matches!(ts[j].k, IDENT | QUOTED_IDENT) => {
                            name.push(tsql_unquote(&ts[j].s).to_ascii_lowercase());
                            k += 2;
                        }
                        _ => {
                            named = false;
                            k += 1;
                        }
                    }
                }
                if s.get(k).is_some_and(|&j| ts[j].k == L_PAREN) {
                    // A function call.
                    named = false;
                }
            }
            if !named {
                // A derived table, VALUES, a function or a table variable:
                // skip to its end.
                if let Some(&j) = s.get(k).filter(|&&j| ts[j].k == L_PAREN) {
                    let end = matching(ts, j).unwrap_or(ts.len() - 1);
                    // A derived table's own tables type the columns its
                    // query names (`d.Selected = 1` inside it).
                    if let Some(inner) = scope_of(&ts[j + 1..end]) {
                        nested.extend(inner.entries);
                    }
                    k = s.partition_point(|&x| x <= end);
                } else if let Some(&j) = s.get(k).filter(|&&j| ts[j].k == VARIABLE) {
                    // A table variable: its columns are typed when this
                    // routine declared it (`own_tables`).
                    name.push(ts[j].s.to_ascii_lowercase());
                    named = true;
                    k += 1;
                }
            }
            if s.get(k).is_some_and(|&j| ts[j].is("AS")) {
                k += 1;
            }
            let alias = s.get(k).and_then(|&j| {
                let t = &ts[j];
                (t.k == QUOTED_IDENT
                    || t.k == IDENT && !sqldiff_equiv::normalize::is_keyword(&t.up()))
                .then(|| tsql_unquote(&t.s).to_ascii_lowercase())
            });
            if alias.is_some() {
                k += 1;
            }
            entries.push(ScopeEntry { name, alias, named });
            if s.get(k).is_some_and(|&j| ts[j].k == COMMA) && w != "UPDATE" {
                k += 1;
                continue;
            }
            break;
        }
    }
    // `UPDATE x SET … FROM t x`: the UPDATE item names an alias.
    for &u in updates.iter().rev() {
        let alias_of_other = entries.get(u).is_some_and(|e| {
            e.alias.is_none()
                && matches!(e.name.as_slice(), [n] if entries.iter().any(|o| o.alias.as_deref() == Some(n.as_str())))
        });
        if alias_of_other {
            entries.remove(u);
        }
    }
    entries.extend(nested);
    for e in &mut entries {
        if matches!(e.name.as_slice(), [n] if ctes.contains(n)) {
            e.named = false;
        }
    }
    Some(Scope { entries })
}

/// The type of a numeric literal as T-SQL reads it.
fn number_dt(s: &str) -> Dt {
    if s.len() >= 2 && s[..2].eq_ignore_ascii_case("0x") {
        return Dt::Other;
    }
    if s.contains(['.', 'e', 'E']) {
        return Dt::Fraction;
    }
    match s.parse::<i64>() {
        Ok(n) if i32::try_from(n).is_ok() => Dt::Int,
        _ => Dt::BigInt,
    }
}

/// Why DATEADD of `u` on a `dt` value has no exact rewrite, if it has none.
fn dateadd_refusal(dt: Dt, u: Unit, db2: bool) -> Option<String> {
    use Unit::*;
    let rejects = || {
        Some(format!(
            "T-SQL rejects this datepart on {} (the source fails as written)",
            dt.name()
        ))
    };
    let target = if db2 { "Db2 for i" } else { "PostgreSQL" };
    match (dt, u) {
        (Dt::Date, _) if !u.calendar() => rejects(),
        (Dt::Time(_), _) if u.calendar() => rejects(),
        (Dt::Date | Dt::DateTime | Dt::SmallDateTime, Micro | Nano) => rejects(),
        (_, Nano) => Some(format!("nanoseconds: T-SQL rounds the number to steps of 100 ns (49 adds nothing, 50 adds 100 ns), and {target} keeps microseconds")),
        (Dt::SmallDateTime, Second | Milli) => Some("seconds or milliseconds on smalldatetime: T-SQL adds nothing for small numbers (seconds from -30 to 29) and otherwise starts from a whole minute; no exact equivalent".into()),
        (Dt::DateTime, Milli) => Some("milliseconds on datetime: T-SQL rounds the result to 1/300 s (.000, .003, .007); no exact equivalent".into()),
        (Dt::Offset(_), _) if db2 => Some("datetimeoffset has no Db2 for i type".into()),
        (Dt::Offset(_), _) if u.calendar() => Some("days or longer on datetimeoffset: T-SQL keeps the value's own offset, while PostgreSQL timestamptz adds calendar days in the session time zone, so a daylight-saving change moves the hour".into()),
        (Dt::Time(_), Milli | Micro) if db2 => Some("fractions of a second on time: Db2 for i TIME has no fractional seconds".into()),
        (_, Milli) if dt.scale() < 3 => Some(format!("milliseconds on {}: T-SQL rounds the result to the type's fractional digits; not checked", dt.name())),
        (_, Micro) if dt.scale() < 6 => Some(format!("microseconds on {}: T-SQL rounds the result to the type's fractional digits; not checked", dt.name())),
        _ => None,
    }
}

/// A DATEADD number made an integer: its text, and whether it is one token
/// (or a negative literal) that needs no parentheses.
struct Num {
    text: String,
    simple: bool,
}

impl Num {
    fn paren(&self) -> String {
        if self.simple {
            self.text.clone()
        } else {
            format!("({})", self.text)
        }
    }

    /// `5` for the literal `-5`.
    fn negated_literal(&self) -> Option<&str> {
        let n = self.text.strip_prefix('-')?.trim_start();
        n.bytes().all(|b| b.is_ascii_digit()).then_some(n)
    }

    /// The number times `m`: folded for a literal.
    fn times(&self, m: i64) -> String {
        let lit = self.text.replace(' ', "").parse::<i64>().ok();
        match lit {
            Some(n) => (n * m).to_string(),
            None => format!("{m} * {}", self.paren()),
        }
    }
}

impl Cx<'_> {
    /// The catalog column types come from: the tree's, or else one read
    /// from this input's own CREATE TABLE statements.
    fn type_catalog(&self) -> Option<SourceReads<'_>> {
        if let Some(c) = self.catalog {
            return Some(c);
        }
        let own = self
            .local
            .get_or_init(|| sqldiff_equiv::catalog::ddl::load(self.src, Dialect::Tsql, "input"));
        Some(SourceReads::new(own, Dialect::Tsql))
    }

    /// Records a table variable or `#` table `name` with the column list
    /// `cols` (the tokens between its parentheses), replacing one of that name.
    fn own_table(&mut self, name: &str, cols: &[T]) {
        let text: String = cols.iter().map(|t| t.s.as_str()).collect();
        let cat = sqldiff_equiv::catalog::ddl::load(
            &format!("CREATE TABLE own_table ({text})"),
            Dialect::Tsql,
            "routine",
        );
        let name = name.to_ascii_lowercase();
        self.own_tables.retain(|t| t.name != name);
        if let [t] = cat.tables.as_slice() {
            let mut t = t.clone();
            t.name = name;
            self.own_tables.push(t);
        }
    }

    /// The catalog table of a scope entry whose columns are known.
    fn entry_table(&self, e: &ScopeEntry) -> Option<&sqldiff_equiv::catalog::Table> {
        use sqldiff_equiv::catalog::Ident;
        if !e.named {
            return None;
        }
        if let [n] = e.name.as_slice() {
            if let Some(t) = self.own_tables.iter().find(|t| &t.name == n) {
                return t.columns_known.then_some(t);
            }
            if n.starts_with('@') {
                return None;
            }
        }
        let cat = self.type_catalog()?;
        let parts: Vec<Ident> = match self.image_table(&e.name) {
            [.., s, t] if s != "dbo" => vec![Ident::plain(s.clone()), Ident::plain(t.clone())],
            [.., t] => vec![Ident::plain(t.clone())],
            [] => return None,
        };
        let t = cat.table(&parts)?;
        t.columns_known.then_some(t)
    }

    /// The type of a column reference, by the statement's tables. A bare
    /// name needs every table of the statement known, and every table that
    /// has the column to agree on its type.
    fn column_dt(&self, ts: &[T]) -> Option<Dt> {
        use sqldiff_equiv::catalog::Ident;
        let parts = name_parts(ts)?;
        let scope = self.scope.as_ref()?;
        let (q, col) = match parts.as_slice() {
            [c] => (None, c),
            [.., q, c] => (Some(q), c),
            [] => return None,
        };
        let mut found = None;
        for e in &scope.entries {
            let here = q.map_or(true, |q| match &e.alias {
                Some(a) => a == q,
                None => e.name.last() == Some(q),
            });
            if !here {
                continue;
            }
            let t = self.entry_table(e)?;
            if let Some(c) = t.column(Dialect::Tsql, &Ident::plain(col.clone())) {
                let dt = self.dt_cat(&c.data_type.base, &c.data_type.args);
                if found.is_some_and(|f| f != dt) {
                    return None;
                }
                found = Some(dt);
            }
        }
        found
    }

    /// The source catalog's type of a column reference, by the statement's
    /// tables, as `column_dt` finds it.
    fn column_type(&self, ts: &[T]) -> Option<sqldiff_equiv::catalog::DataType> {
        use sqldiff_equiv::catalog::Ident;
        let parts = name_parts(ts)?;
        let scope = self.scope.as_ref()?;
        let (q, col) = match parts.as_slice() {
            [c] => (None, c),
            [.., q, c] => (Some(q), c),
            [] => return None,
        };
        let mut found: Option<sqldiff_equiv::catalog::DataType> = None;
        for e in &scope.entries {
            let here = q.map_or(true, |q| match &e.alias {
                Some(a) => a == q,
                None => e.name.last() == Some(q),
            });
            if !here {
                continue;
            }
            let t = self.entry_table(e)?;
            if let Some(c) = t.column(Dialect::Tsql, &Ident::plain(col.clone())) {
                if found.as_ref().is_some_and(|f| f != &c.data_type) {
                    return None;
                }
                found = Some(c.data_type.clone());
            }
        }
        found
    }

    /// The T-SQL type of a plain expression: a variable, a column, a
    /// literal, a cast or a date function. `None` when it is not known.
    fn expr_dt(&self, ts: &[T]) -> Option<Dt> {
        let ts = trimmed(ts);
        let s = sig(ts);
        let &first = s.first()?;
        let t = &ts[first];
        let last = ts.len() - 1;
        if t.k == L_PAREN && matching(ts, first) == Some(last) {
            return self.expr_dt(&ts[first + 1..last]);
        }
        match s.as_slice() {
            [_] => match t.k {
                VARIABLE => self
                    .vars
                    .get(&t.s.trim_start_matches('@').to_ascii_lowercase())
                    .map(|v| v.dt),
                STRING => Some(Dt::Text),
                NUMBER => Some(number_dt(&t.s)),
                IDENT if t.is("CURRENT_TIMESTAMP") => Some(Dt::DateTime),
                IDENT | QUOTED_IDENT => self.column_dt(ts),
                _ => None,
            },
            [_, n, ..] if t.k == OP && t.s == "-" => {
                let d = self.expr_dt(&ts[*n..])?;
                matches!(d, Dt::Int | Dt::BigInt | Dt::Fraction | Dt::Money).then_some(d)
            }
            [_, p, ..] if t.k == IDENT && ts[*p].k == L_PAREN && matching(ts, *p) == Some(last) => {
                let a = split_commas(&ts[p + 1..last]);
                match (t.up().as_str(), a.len()) {
                    ("CAST", 1) => {
                        let at = crate::tok::find_word(a[0], 0, "AS")?;
                        Some(self.dt_tok(&a[0][at + 1..]))
                    }
                    ("CONVERT", 2 | 3) => Some(self.dt_tok(a[0])),
                    ("DATEADD", 3) => Some(match self.expr_dt(a[2])? {
                        Dt::Text => Dt::DateTime,
                        d => d,
                    }),
                    ("GETDATE" | "GETUTCDATE", 0) => Some(Dt::DateTime),
                    ("SYSDATETIME" | "SYSUTCDATETIME", 0) => Some(Dt::DateTime2(7)),
                    ("SYSDATETIMEOFFSET", 0) => Some(Dt::Offset(7)),
                    _ => None,
                }
            }
            _ => self.arith_dt(ts).or_else(|| self.column_dt(ts)),
        }
    }

    /// The type of `a op b op c …` with `op` one of `+ - * / %` at the top
    /// level, when every operand is a number: a fraction if any operand is
    /// one (decimal, float or a literal with a point), else bigint or int
    /// (int `/` int stays an int in T-SQL). Money mixed with anything but
    /// integers, strings, dates and unknown operands give `None`.
    fn arith_dt(&self, ts: &[T]) -> Option<Dt> {
        let ts = trimmed(ts);
        let ds = crate::tok::depths(ts);
        let mut parts: Vec<&[T]> = Vec::new();
        let (mut start, mut prev_op) = (0, true);
        for (i, t) in ts.iter().enumerate() {
            if !t.sig() {
                continue;
            }
            let op = ds[i] == 0 && t.k == OP && matches!(t.s.as_str(), "+" | "-" | "*" | "/" | "%");
            if op && !prev_op {
                parts.push(&ts[start..i]);
                start = i + 1;
                prev_op = true;
            } else {
                prev_op = op;
            }
        }
        if parts.is_empty() {
            return None;
        }
        parts.push(&ts[start..]);
        let (mut fraction, mut money, mut big) = (false, false, false);
        for p in parts {
            match self.expr_dt(p)? {
                Dt::Int => {}
                Dt::BigInt => big = true,
                Dt::Fraction => fraction = true,
                Dt::Money => money = true,
                _ => return None,
            }
        }
        match (fraction, money) {
            (true, false) => Some(Dt::Fraction),
            (false, true) => Some(Dt::Money),
            (false, false) => Some(if big { Dt::BigInt } else { Dt::Int }),
            (true, true) => None,
        }
    }

    /// `@s + ' '`: string variables and literals joined by `+`, one of them
    /// a non-empty literal, so the result is never empty (NULL stays NULL).
    fn nonempty_concat(&self, ts: &[T]) -> bool {
        let ts = trimmed(ts);
        let s = sig(ts);
        let mut literal = false;
        for (k, &i) in s.iter().enumerate() {
            let t = &ts[i];
            let ok = if k % 2 == 1 {
                t.k == OP && t.s == "+"
            } else {
                match t.k {
                    STRING => {
                        literal |= !string_value(&t.s).is_empty();
                        true
                    }
                    VARIABLE => self.expr_dt(&ts[i..=i]) == Some(Dt::Text),
                    _ => false,
                }
            };
            if !ok {
                return false;
            }
        }
        literal && s.len() % 2 == 1
    }

    /// PostgreSQL: CONVERT(varchar(n), x, style) of a date or date-time
    /// value → to_char(x, format), for the styles `style_format` knows.
    fn convert_style(&mut self, a: &[&[T]]) -> Option<String> {
        let refuse = |cx: &mut Self, why: String| {
            cx.note(
                Status::NotConverted,
                "tsql.convert-style",
                &format!("CONVERT with a style code: {why}"),
            );
            None
        };
        let ty = trimmed(a[0]);
        let words: Vec<String> = sig(ty).iter().map(|&i| ty[i].up()).collect();
        // A compact date literal read with style 112 is the CAST of the
        // same literal (the engine proves it the same way).
        if let (Some(name), [lit], [num]) = (
            words.first(),
            sig(trimmed(a[1])).as_slice(),
            sig(trimmed(a[2])).as_slice(),
        ) {
            let (lit, num) = (&trimmed(a[1])[*lit], &trimmed(a[2])[*num]);
            if lit.k == STRING
                && num.k == NUMBER
                && sqldiff_equiv::equiv::canon::compact_date_convert(
                    name,
                    &string_value(&lit.s),
                    &num.s,
                )
            {
                return self.cast_pg(a[1], a[0]);
            }
        }
        let len = match words
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["VARCHAR" | "NVARCHAR"] => Some(30),
            ["VARCHAR" | "NVARCHAR", "(", "MAX", ")"] => None,
            ["VARCHAR" | "NVARCHAR", "(", n, ")"] => match n.parse::<u32>() {
                Ok(n) if n > 0 => Some(n),
                _ => return refuse(self, "the target length is not a number.".into()),
            },
            _ => {
                return refuse(
                    self,
                    "only a VARCHAR or NVARCHAR target has a checked rule (to_char).".into(),
                )
            }
        };
        let style = trimmed(a[2]);
        let style = match sig(style).as_slice() {
            [i] if style[*i].k == NUMBER => style[*i].s.parse::<u32>().ok(),
            _ => None,
        };
        let Some(style) = style else {
            return refuse(self, "the style is not a literal number.".into());
        };
        let dt = self.expr_dt(a[1]);
        let Some((fmt, width)) = dt.and_then(|d| style_format(d, style)) else {
            let of = match dt {
                Some(d) if d.is_date() => d.name(),
                Some(_) => "a value that is not a date".into(),
                None => "a value of unknown type".into(),
            };
            return refuse(self, format!("style {style} of {of} has no checked to_char format (checked: 20, 120, 23, 102, 111, 112 of date, datetime and datetime2; 108 of datetime and datetime2; 21 and 121 of date, datetime, smalldatetime and datetime2(0) to datetime2(6))."));
        };
        let x = self.expr(a[1]).trim().to_string();
        let out = format!("to_char({x}, '{fmt}')");
        Some(match len {
            Some(n) if n < width => format!("CAST({out} AS varchar({n}))"),
            _ => out,
        })
    }

    /// PostgreSQL: DATEDIFF(hour | minute | second | millisecond, x, y), the
    /// unit boundaries crossed: the difference of the two values truncated to
    /// the unit, as an int, an error on both sides when it does not fit
    /// (SQL Server 2022 against PostgreSQL 18,
    /// eval/builtins/2026-12-21-datediff). The CAST to timestamp keeps
    /// `date_trunc` of a date away from its timestamptz overload, which
    /// depends on the session time zone.
    ///
    /// Both operands must be known to be date, datetime, smalldatetime or
    /// datetime2. Milliseconds also refuse every operand that may hold
    /// datetime's 1/300 s ticks (`free_of_datetime_ticks`).
    fn datediff_time(&mut self, a: &[&[T]]) -> Option<String> {
        let (unit, field, scale) = datediff_unit(&self.expr(a[0]))?;
        let why = if !a[1..].iter().all(|x| {
            matches!(
                self.expr_dt(x),
                Some(Dt::Date | Dt::DateTime | Dt::SmallDateTime | Dt::DateTime2(_))
            )
        }) {
            Some("converted only where both values are known to be date, datetime, smalldatetime or datetime2; a string, time, datetimeoffset or a value of unknown type is not.")
        } else if unit == "millisecond" && !a[1..].iter().all(|x| self.free_of_datetime_ticks(x)) {
            Some("not converted where a value is, or may be made from, a datetime: datetime counts 1/300 s (.997 is .99666…) and DATEDIFF reads those ticks, so the count can be off by one against the value PostgreSQL holds.")
        } else {
            None
        };
        if let Some(why) = why {
            self.note(
                Status::NotConverted,
                "tsql.datediff",
                &format!("DATEDIFF({unit}, …) is {why}"),
            );
            return None;
        }
        let x = self.expr(a[1]).trim().to_string();
        let y = self.expr(a[2]).trim().to_string();
        let at =
            |v: &str| format!("EXTRACT(EPOCH FROM date_trunc('{field}', CAST({v} AS timestamp)))");
        Some(format!("CAST(({} - {}){scale} AS integer)", at(&y), at(&x)))
    }

    /// PostgreSQL: DATEPART(millisecond | microsecond, x). EXTRACT's fields
    /// count the whole seconds too, so the remainder is taken; the
    /// parentheses keep `%` together inside a product (SQL Server 2022
    /// against PostgreSQL 18, eval/builtins/2026-12-22-datepart-fraction).
    ///
    /// x must be known to be smalldatetime or datetime2 and free of
    /// datetime's 1/300 s ticks (`free_of_datetime_ticks`): DATEPART reads
    /// them (.997 is 996 ms and 996666 µs, PostgreSQL's value 997 and
    /// 997000). A date is an error on SQL Server. datetime2(7) holds under
    /// ASM-FRACTIONAL-SECONDS: PostgreSQL rounds a 7th digit, DATEPART cuts
    /// it.
    fn datepart_fraction(&mut self, part: &str, x: &[T]) -> Option<String> {
        let dt = self.expr_dt(x);
        let why = match dt {
            Some(Dt::Date) => Some("an error on SQL Server for a date, so there is no value to convert."),
            Some(Dt::DateTime) => Some("not converted for datetime: datetime counts 1/300 s (.997 is .99666…) and DATEPART reads those ticks, which the value PostgreSQL holds does not have."),
            Some(Dt::SmallDateTime | Dt::DateTime2(_)) if !self.free_of_datetime_ticks(x) => Some("not converted where the value may be made from a datetime: datetime counts 1/300 s (.997 is .99666…), CAST and DATEADD keep that, and DATEPART reads it."),
            Some(Dt::SmallDateTime | Dt::DateTime2(_)) => None,
            _ => Some("converted only where the value is known to be smalldatetime or datetime2; a string, time, datetimeoffset or a value of unknown type is not."),
        };
        if let Some(why) = why {
            self.note(
                Status::NotConverted,
                "tsql.builtin",
                &format!("DATEPART({part}, …) is {why}"),
            );
            return None;
        }
        if dt == Some(Dt::DateTime2(7)) {
            self.note(Status::Assumptions, "ASM-FRACTIONAL-SECONDS", "T-SQL keeps 7 fractional digits (100 ns) by default and DATEPART cuts the 7th; PostgreSQL keeps at most 6 (microseconds) and rounds it.");
        }
        let v = self.expr(x).trim().to_string();
        Some(match part {
            "millisecond" => {
                format!("(CAST(floor(EXTRACT(MILLISECONDS FROM {v})) AS integer) % 1000)")
            }
            _ => format!("(CAST(EXTRACT(MICROSECONDS FROM {v}) AS integer) % 1000000)"),
        })
    }

    /// Whether the value of `ts` cannot carry datetime's 1/300 s ticks: a
    /// column, variable or literal of another type, SYSDATETIME(), or a CAST,
    /// CONVERT or DATEADD to and from such a value. `CAST(d AS datetime2)` of
    /// a datetime d keeps the ticks (.9966667). Anything else may.
    fn free_of_datetime_ticks(&self, ts: &[T]) -> bool {
        let ts = trimmed(ts);
        let s = sig(ts);
        let Some(&first) = s.first() else {
            return false;
        };
        let t = &ts[first];
        let last = ts.len() - 1;
        if t.k == L_PAREN && matching(ts, first) == Some(last) {
            return self.free_of_datetime_ticks(&ts[first + 1..last]);
        }
        let plain = matches!(
            self.expr_dt(ts),
            Some(Dt::Date | Dt::SmallDateTime | Dt::DateTime2(_) | Dt::Text)
        );
        match s.as_slice() {
            [_, p, ..] if t.k == IDENT && ts[*p].k == L_PAREN && matching(ts, *p) == Some(last) => {
                let a = split_commas(&ts[p + 1..last]);
                let source = match (t.up().as_str(), a.len()) {
                    ("CAST", 1) => match crate::tok::find_word(a[0], 0, "AS") {
                        Some(at) => &a[0][..at],
                        None => return false,
                    },
                    ("CONVERT", 2 | 3) => a[1],
                    ("DATEADD", 3) => a[2],
                    ("SYSDATETIME" | "SYSUTCDATETIME", 0) => return true,
                    _ => return false,
                };
                plain && self.free_of_datetime_ticks(source)
            }
            // A literal, a variable or a (qualified) column name.
            _ => plain && (s.len() == 1 || name_parts(ts).is_some()),
        }
    }

    /// The DATEADD number as an integer, made the way T-SQL makes it: a
    /// fraction is truncated toward zero, a value outside int is an error.
    fn dateadd_number(&mut self, ts: &[T]) -> Result<Num, String> {
        let x = self.expr(ts).trim().to_string();
        let one = sig(trimmed(ts)).len() == 1;
        let ty = self.expr_dt(ts);
        match ty {
            Some(Dt::Int) => Ok(Num {
                simple: one || number_dt(x.trim_start_matches('-').trim()) == Dt::Int,
                text: x,
            }),
            Some(Dt::Text) => Err("the number is a string; CAST it to int".into()),
            Some(Dt::Other | Dt::Bit) => Err("the number is not a number".into()),
            Some(d) if d.is_date() => Err("the number is a date or time value".into()),
            _ if self.db2() => {
                if ty != Some(Dt::BigInt) {
                    self.note(Status::Assumptions, "ASM-DB2-DATEADD-NUMBER", "T-SQL truncates a DATEADD number with a fraction toward zero (1.9 → 1, -1.9 → -1); CAST(… AS INTEGER) on Db2 for i is assumed to truncate the same way (fact V27, not checked on a real system).");
                }
                Ok(Num {
                    text: format!("CAST({x} AS INTEGER)"),
                    simple: false,
                })
            }
            Some(Dt::BigInt) => Ok(Num {
                text: format!("({x})::integer"),
                simple: true,
            }),
            _ => Ok(Num {
                text: format!("trunc({x})::integer"),
                simple: true,
            }),
        }
    }

    /// DATEADD: the result keeps the type of the date argument, as in
    /// T-SQL. `None` (with a note) where there is no exact rewrite.
    fn dateadd(&mut self, a: &[&[T]]) -> Option<String> {
        let refuse = |cx: &mut Self, why: &str| {
            cx.note(
                Status::NotConverted,
                "tsql.dateadd",
                &format!("DATEADD: {why}."),
            );
            None
        };
        let part = self.expr(a[0]).trim().to_string();
        let Some(u) = Unit::of(&part) else {
            return refuse(self, &format!("`{part}` is not a datepart"));
        };
        let dt = match self.expr_dt(a[2]) {
            Some(Dt::Text) => return refuse(self, "the date is a string, which T-SQL reads as datetime by the session's DATEFORMAT and language; write CAST('…' AS date) or CAST('…' AS datetime2) so its type is explicit"),
            Some(d) if d.is_date() => d,
            Some(_) => return refuse(self, "the date argument is not a date or time value"),
            None => return refuse(self, "the type of the date argument is not known, and the result takes that type (a date stays a date); use a declared variable, a column of a table defined in the converted files, or CAST(… AS date)"),
        };
        if let Some(why) = dateadd_refusal(dt, u, self.db2()) {
            return refuse(self, &why);
        }
        let k = match self.dateadd_number(a[1]) {
            Ok(k) => k,
            Err(why) => return refuse(self, &why),
        };
        let d = self.expr(a[2]).trim().to_string();
        if !matches!(dt, Dt::Time(_)) {
            let text = self.pick(
                "DATEADD raises an error when the result leaves the range of its type (date and datetime2 0001–9999, datetime 1753–9999, smalldatetime 1900 to 2079-06-06); PostgreSQL returns the value instead. Equal while results stay in range.",
                "DATEADD raises an error when the result leaves the range of its type (date and datetime2 0001–9999, datetime 1753–9999, smalldatetime 1900 to 2079-06-06). Db2 for i dates and timestamps also end at 0001 and 9999 and are assumed to raise an error there too (fact V27, not checked on a real system); inside 0001–9999 but outside the datetime or smalldatetime range Db2 returns the value instead. Equal while results stay in range.",
            ).to_string();
            self.note(Status::Assumptions, "ASM-DATEADD-RANGE", &text);
        }
        if matches!(u, Unit::Year | Unit::Quarter) {
            self.note(Status::Assumptions, "ASM-DATEADD-YEAR-END", "Microsoft documents the month-end rule for month only (Jan 31 + 1 month = the last day of February); years and quarters are assumed to clamp the same way (2024-02-29 + 1 year = 2025-02-28), as they do in the target. Not checked on SQL Server.");
        }
        if matches!(dt, Dt::Time(_)) {
            self.note(Status::Assumptions, "ASM-DATEADD-TIME-WRAP", "On time, T-SQL DATEADD is assumed to wrap around midnight (23:00 + 2 hours = 01:00); Microsoft's page does not say. Not checked on SQL Server.");
        }
        if self.db2() {
            if u.months() {
                self.note(Status::Assumptions, "ASM-DB2-MONTH-END", "Adding months, quarters or years: T-SQL moves a day that the result month lacks to that month's last day (Jan 31 + 1 month = Feb 29 in 2024). Db2 for i is assumed to do the same and to return warning 01506, which does not stop the routine (fact V27, not checked on a real system).");
            }
            if matches!(dt, Dt::Time(_)) {
                self.note(Status::Assumptions, "ASM-DB2-TIME-WRAP", "On time, Db2 for i TIME arithmetic is assumed to wrap around midnight as T-SQL does (23:00 + 2 hours = 01:00; fact V27, not checked on a real system).");
            }
            let (n, unit) = match u {
                Unit::Year => (k.paren(), "YEARS"),
                Unit::Quarter => (format!("({})", k.times(3)), "MONTHS"),
                Unit::Month => (k.paren(), "MONTHS"),
                Unit::Day => (k.paren(), "DAYS"),
                Unit::Week => (format!("({})", k.times(7)), "DAYS"),
                Unit::Hour => (k.paren(), "HOURS"),
                Unit::Minute => (k.paren(), "MINUTES"),
                Unit::Second => (k.paren(), "SECONDS"),
                // BIGINT: a million milliseconds overflows INTEGER as microseconds.
                Unit::Milli if k.negated_literal().is_some() || k.text.parse::<i64>().is_ok() => {
                    (format!("({})", k.times(1000)), "MICROSECONDS")
                }
                Unit::Milli => (
                    format!("(CAST({} AS BIGINT) * 1000)", k.text),
                    "MICROSECONDS",
                ),
                Unit::Micro | Unit::Nano => (k.paren(), "MICROSECONDS"),
            };
            // `d - 5 DAYS` for a negative literal (folded or not).
            let lit = n.trim_start_matches('(').trim_end_matches(')');
            return Some(match lit.parse::<i64>() {
                Ok(m) if m < 0 => format!("({d} - {} {unit})", -m),
                Ok(m) => format!("({d} + {m} {unit})"),
                Err(_) => format!("({d} + {n} {unit})"),
            });
        }
        Some(match (dt, u) {
            (Dt::Date, Unit::Day) => match k.negated_literal() {
                Some(m) => format!("({d} - {m})"),
                None => format!("({d} + {})", k.paren()),
            },
            (Dt::Date, Unit::Week) => match k.text.replace(' ', "").parse::<i64>() {
                Ok(n) if n < 0 => format!("({d} - {})", -7 * n),
                Ok(n) => format!("({d} + {})", 7 * n),
                Err(_) => format!("({d} + {})", k.times(7)),
            },
            (_, Unit::Milli) => format!("({d} + {} * interval '1 millisecond')", k.paren()),
            (_, Unit::Micro) => format!("({d} + {} * interval '1 microsecond')", k.paren()),
            _ => {
                let (field, n) = match u {
                    Unit::Year => ("years", k.text.clone()),
                    Unit::Quarter => ("months", k.times(3)),
                    Unit::Month => ("months", k.text.clone()),
                    Unit::Day => ("days", k.text.clone()),
                    Unit::Week => ("weeks", k.text.clone()),
                    Unit::Hour => ("hours", k.text.clone()),
                    Unit::Minute => ("mins", k.text.clone()),
                    _ => ("secs", k.text.clone()),
                };
                let sum = format!("({d} + make_interval({field} => {n}))");
                // date + interval is a timestamp in PostgreSQL.
                if dt == Dt::Date {
                    format!("{sum}::date")
                } else {
                    sum
                }
            }
        })
    }
}

/// Whether a select-list item holds an aggregate call of its own, possibly
/// inside other function calls (`NULLIF(COUNT(*), 0)`) but not inside a
/// subquery, and no window function: a query whose items are like that and has
/// no grouping returns exactly one row.
fn has_aggregate(item: &[T]) -> bool {
    // For every open parenthesis: whether it opens a subquery.
    let mut subquery: Vec<bool> = Vec::new();
    let mut found = false;
    for (j, t) in item.iter().enumerate() {
        if t.k == L_PAREN {
            subquery.push(next_sig(item, j).is_some_and(|n| item[n].is("SELECT")));
        } else if t.k == R_PAREN {
            subquery.pop();
        } else if t.is("OVER") {
            return false;
        } else if ["COUNT", "COUNT_BIG", "SUM", "MIN", "MAX", "AVG"]
            .iter()
            .any(|f| t.is(f))
            && next_sig(item, j).is_some_and(|n| item[n].k == L_PAREN)
            && !subquery.iter().any(|&q| q)
        {
            found = true;
        }
    }
    found
}

/// The dollar quote for a PostgreSQL body: `$$`, or `$sqldiff$` (then
/// `$sqldiff1$`, ...) when the body holds the shorter one (a string literal
/// with `$$` in it would end a `$$` body).
fn dollar_tag(texts: &[&str]) -> String {
    (0..)
        .map(|k| match k {
            0 => "$$".to_string(),
            1 => "$sqldiff$".to_string(),
            _ => format!("$sqldiff{}$", k - 1),
        })
        .find(|t| !texts.iter().any(|x| x.contains(t.as_str())))
        .unwrap_or_default()
}

/// Whether an expression has an operator outside every parenthesis and
/// CASE … END: it then needs parentheses to stay one operand (`@v -= a + b`
/// is `@v - (a + b)`). A lone value, call, CASE or parenthesized expression
/// does not.
fn has_top_level_operator(ts: &[T]) -> bool {
    let mut depth = 0usize;
    for &j in &sig(ts) {
        let t = &ts[j];
        match t.k {
            L_PAREN => depth += 1,
            R_PAREN => depth = depth.saturating_sub(1),
            IDENT if t.is("CASE") => depth += 1,
            IDENT if t.is("END") => depth = depth.saturating_sub(1),
            OP if depth == 0 => return true,
            IDENT
                if depth == 0
                    && matches!(
                        t.up().as_str(),
                        "AND" | "OR" | "NOT" | "IS" | "LIKE" | "IN" | "BETWEEN" | "COLLATE" | "AT"
                    ) =>
            {
                return true
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod goto_scan_tests {
    use super::*;

    /// Every statement list with a label asks for the routine's labels and
    /// jumps; they are scanned once per routine, not once per list (a
    /// procedure with thousands of such blocks was quadratic).
    #[test]
    fn the_labels_of_a_routine_are_scanned_once() {
        let n = 300;
        let mut body = String::new();
        for i in 0..n {
            body.push_str(&format!(
                "IF @x = {i}\nBEGIN\nSELECT 1;\nl{i}:\nSELECT 2;\nEND\n"
            ));
        }
        let src = format!("CREATE PROCEDURE dbo.p @x int\nAS\nBEGIN\n{body}END\n");
        GOTO_SCANS.with(|c| c.set(0));
        let d = crate::rewrite(&src, Dialect::Tsql, Dialect::Postgres);
        assert!(d.output().contains("CREATE"));
        assert_eq!(GOTO_SCANS.with(|c| c.get()), 1);
    }
}
