//! Routine shape: kind, signature, local declarations and the ordered list of
//! data statements, plus everything the statement-level comparison does not
//! cover (control flow other than the recognised transaction protocols).

use sqldiff_syntax::{ast as cst, Dialect, SyntaxKind, SyntaxNode};

use super::ast::{
    parse_stmt_lowered, parse_stmt_output, tokens_shared as tokens, Expr, Output, Parser, Stmt,
    Tok, Type, K,
};
use super::cursor::{CursorLoop, CursorOp};
use super::schema::Ty;
use crate::artifact::Analyzed;
use crate::classify::{stmt_kind, StmtKind};
use crate::model::Assumption;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    View,
    ScalarFn,
    TableFn,
    Proc,
    Script,
    /// A T-SQL AFTER trigger's body for one event, or the PostgreSQL
    /// statement-trigger function that event runs (`trigger.rs`).
    Trigger,
}

impl UnitKind {
    pub fn label(self) -> &'static str {
        match self {
            UnitKind::View => "view",
            UnitKind::ScalarFn => "scalar function",
            UnitKind::TableFn => "table function",
            UnitKind::Proc => "procedure",
            UnitKind::Script => "script",
            UnitKind::Trigger => "trigger",
        }
    }
}

/// Whose privileges the routine's statements are checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// The caller's: T-SQL `EXECUTE AS CALLER` (the default), PostgreSQL
    /// `SECURITY INVOKER` (the default), Db2 for i `USRPRF = *USER`.
    Caller,
    /// The routine owner's: T-SQL `EXECUTE AS OWNER`, PostgreSQL
    /// `SECURITY DEFINER`, Db2 for i `USRPRF = *OWNER`.
    Owner,
    /// Db2 for i without `SET OPTION USRPRF`: `*NAMING`, decided by the naming
    /// convention the routine was created with.
    Naming,
}

impl Security {
    pub fn label(self) -> &'static str {
        match self {
            Security::Caller => "the caller's privileges",
            Security::Owner => "the owner's privileges",
            Security::Naming => "the privileges its naming convention picks",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Param {
    /// Lower case, without `@`.
    pub name: String,
    pub ty: Option<Ty>,
    /// The type as declared.
    pub decl: Option<Type>,
    pub out: bool,
    /// Default value tokens (keywords upper-cased), when declared.
    pub default: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Local {
    pub name: String,
    pub ty: Option<Ty>,
    /// The type as declared (`ty` folds precisions and lengths away).
    pub decl: Option<Type>,
    /// The declaring statement.
    pub node: SyntaxNode,
}

/// One data statement of the body.
///
/// It does not own its token list (that was a deep copy of what
/// [`tokens_shared`](super::ast::tokens_shared) computes for `node`, held for
/// the life of the unit). It keeps what identifies the tokens, `node` and
/// `tok_from`, and [`LStmt::toks`] re-tokenises on demand: the tokens of
/// `node` from index `tok_from`, which are exactly the tokens the statement
/// was lowered from (all of them, or for a `CREATE VIEW name AS query` unit
/// the query after `AS`).
#[derive(Debug, Clone)]
pub struct LStmt {
    pub node: SyntaxNode,
    /// Index into the tokens of `node` where the statement's own tokens start:
    /// 0, or the position after `AS` for the query of a `CREATE VIEW`.
    pub tok_from: usize,
    pub ast: Result<Stmt, String>,
    /// PostgreSQL declaration-section initializers are lowered as assignments.
    pub from_declare: bool,
    /// A message or error built from a format (`ast` then says why it is
    /// not a plain statement): compared as its text (`Canon::message`).
    pub msg: Option<Msg>,
    /// The rows the statement returns (T-SQL OUTPUT, PostgreSQL RETURNING
    /// that is not INTO variables), which `ast` leaves out.
    pub output: Option<Output>,
    /// A statement of a cursor loop (`cursor.rs`; `ast` then says why it is
    /// not a plain statement): compared as `Canon::cursor_op` says.
    pub cursor: Option<CursorOp>,
}

impl LStmt {
    /// The statement's tokens: `tokens_shared(&self.node)[self.tok_from..]`.
    /// A pure function of the node (the cache behind `tokens_shared` never
    /// changes what it returns), computed on each call, so a caller that needs
    /// them more than once keeps the result.
    pub fn toks(&self) -> StmtToks {
        StmtToks {
            all: tokens(&self.node),
            from: self.tok_from,
        }
    }
}

/// The tokens of one [`LStmt`] (see [`LStmt::toks`]): the shared token list
/// of its node and where the statement's own tokens start in it. It derefs to
/// that slice.
pub struct StmtToks {
    all: std::rc::Rc<[Tok]>,
    from: usize,
}

impl std::ops::Deref for StmtToks {
    type Target = [Tok];
    fn deref(&self) -> &[Tok] {
        &self.all[self.from..]
    }
}

/// Adds to `into` the names a data statement may write, for
/// `Unit::dml_words`: when the first token of `toks` (the tokens of a
/// statement just lowered) is `INSERT`, `UPDATE` or `MERGE`, the lower-case
/// unquoted text of each of its `Word` and `Quoted` tokens.
fn note_dml_words(into: &mut std::collections::BTreeSet<String>, toks: &[Tok]) {
    if toks
        .first()
        .is_some_and(|f| matches!(f.up.as_str(), "INSERT" | "UPDATE" | "MERGE"))
    {
        for x in toks {
            if matches!(x.kind, K::Word | K::Quoted) {
                into.insert(cst::unquote(&x.text).to_lowercase());
            }
        }
    }
}

/// A message or raised error whose text a format builds: T-SQL
/// `RAISERROR (format, severity, state [, args])`, PL/pgSQL
/// `RAISE NOTICE | EXCEPTION 'format' [, args]`.
#[derive(Debug, Clone)]
pub struct Msg {
    /// Raised as an error (T-SQL severity 11 to 18, `RAISE EXCEPTION`);
    /// otherwise an informational message (severity 0 to 10, `RAISE NOTICE`).
    pub error: bool,
    pub parts: Vec<MsgPart>,
    /// T-SQL `RAISERROR`: the text is cut to 2,047 characters, and an empty
    /// text reaches the client as one space.
    pub tsql: bool,
    /// The format is a variable (`RAISERROR (@v, …)`): a `%` in its value
    /// is a format specification.
    pub format_var: bool,
    /// T-SQL `RAISERROR (…, @severity, …)`: the variable decides at run time
    /// whether it is an error (above 10) or a message. Lowered as
    /// `if(@severity > 10) raise-error else message end`.
    pub severity: Option<super::ast::Expr>,
    /// T-SQL `RAISERROR (format, severity, state, …)`: the severity and the
    /// state as written. The client sees both (`Msg 50000, Level 16, State
    /// 1`) and PostgreSQL has neither, so they are compared only when both
    /// sides are T-SQL (`Canon::message`).
    pub level: Option<(super::ast::Expr, super::ast::Expr)>,
}

#[derive(Debug, Clone)]
pub enum MsgPart {
    Text(String),
    /// A value shown as text, and as `null` when it is NULL.
    Arg {
        value: super::ast::Expr,
        null: String,
        spec: Spec,
    },
}

/// What a format argument must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spec {
    /// T-SQL `%s`, PostgreSQL `%` of a string: a character string.
    Str,
    /// T-SQL `%d` / `%i`, PostgreSQL `%` of `CAST(x AS text)`: an integer.
    Int,
}

/// A control-flow step among the data statements: IF and WHILE are lowered
/// to a flat sequence of markers around the statements they control, the
/// same sequence in every dialect. `IF c THEN x ELSIF d THEN y ELSE z END
/// IF` and T-SQL's `IF c x ELSE IF d y ELSE z` both become `if(c) x else
/// if(d) y else z end end`; `WHILE c` becomes `while(c) … end`. Comparing
/// the sequences marker against marker, with every statement in the same
/// branch as its counterpart (`equiv::pair_items`), compares the control
/// flow.
#[derive(Debug, Clone)]
pub enum CtlKind {
    /// IF, ELSIF / ELSEIF, or the IF of T-SQL's ELSE IF: its condition. The
    /// branch is taken when the condition is true (not false, not NULL) in
    /// all three dialects.
    If(Result<Expr, String>),
    /// WHILE: the body runs while the condition is true.
    While(Result<Expr, String>),
    /// An IF that tests whether the statement right before it touched or
    /// returned a row: T-SQL `@@ROWCOUNT = 0` / `<> 0`, PostgreSQL `NOT
    /// FOUND` / `FOUND` (`rows_test`). Whether a row was found, and the
    /// kind of that statement.
    RowsIf(bool, &'static str),
    /// The WHILE of a cursor loop (`cursor.rs`): T-SQL `@@FETCH_STATUS = 0`,
    /// PostgreSQL `FOUND`, both right after a FETCH of the cursor (its key).
    FetchWhile(String),
    /// The start of the branch taken when the conditions before are not true.
    Else,
    /// The end of an IF (one per IF and per ELSIF) or of a loop.
    End,
    /// T-SQL BREAK, PostgreSQL EXIT, Db2 for i LEAVE of the innermost loop.
    Break,
    /// T-SQL and PostgreSQL CONTINUE, Db2 for i ITERATE of the innermost loop.
    Continue,
    /// A procedure call inside an IF or a loop. The call itself is compared
    /// call against call (`call.rs`); the marker keeps its place in the
    /// branch.
    Call,
    /// The start of a T-SQL TRY part, or of a PL/pgSQL block whose
    /// `EXCEPTION WHEN OTHERS` handler is read: `try … catch … end`.
    Try,
    /// The start of the CATCH block or handler: the branch taken when a
    /// statement of the TRY part (the block) fails.
    Catch,
    /// T-SQL `THROW;` in a CATCH block, PL/pgSQL `RAISE;` in a handler: the
    /// caught error is raised again.
    Rethrow,
    /// A labelled block that jumps leave: a T-SQL region from the first
    /// forward `GOTO` to its label (`goto.rs`), a PL/pgSQL `<<l>> BEGIN … END`
    /// without declarations or handlers. Its end is an `End`.
    Block,
    /// A jump out of the `n`-th enclosing block, innermost first: T-SQL
    /// `GOTO l`, PL/pgSQL `EXIT l`. Counted, not named, so a renamed label is
    /// the same jump.
    Exit(usize),
}

#[derive(Debug, Clone)]
pub struct Ctl {
    pub kind: CtlKind,
    /// The condition for IF and WHILE (the IF or loop for END and ELSE, the
    /// statement for the others), for locations.
    pub node: SyntaxNode,
    /// Where a conversion's trace finds it: the condition of the IF or loop
    /// it belongs to (an ELSE and END close the IF of the condition before
    /// them, so a T-SQL `ELSE IF` and the `ELSIF` it became sit in the same
    /// trace unit), the statement for the others.
    pub anchor: SyntaxNode,
    /// The number of data statements before it.
    pub after: usize,
}

/// Where a call sits: after this many data statements of the body, or
/// before (`Some(false)`) or after (`Some(true)`) the file's one routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallAt {
    pub outside: Option<bool>,
    pub after: usize,
}

/// A statement whose rows reach the caller (`Unit::results`).
#[derive(Debug, Clone, Copy)]
pub struct ResultStmt {
    /// Its index in `Unit::stmts`.
    pub at: usize,
    /// Runs exactly once whenever the routine gets that far: not inside an
    /// IF, a loop, a TRY or CATCH part or a block with an EXCEPTION section.
    pub top: bool,
    /// A RETURN comes before it, so some runs may end without it.
    pub after_return: bool,
    /// PostgreSQL `OPEN result_set_N FOR query` on an INOUT refcursor
    /// parameter of a procedure: N (`result_open`).
    pub cursor: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Unit {
    pub dialect: Dialect,
    pub kind: UnitKind,
    pub params: Vec<Param>,
    pub returns: Option<Ty>,
    /// The declared type of `returns` as written (`returns` folds precisions
    /// and offsets away).
    pub returns_decl: Option<Type>,
    /// Declared RETURNS TABLE columns and their types.
    pub ret_cols: Vec<(String, Option<Ty>)>,
    /// The declared types of `ret_cols` as written.
    pub ret_types: Vec<Option<Type>>,
    /// The statements whose rows reach the caller: a T-SQL procedure's
    /// SELECT or OUTPUT without INTO, a PL/pgSQL `RETURN QUERY`.
    pub results: Vec<ResultStmt>,
    /// PostgreSQL `LANGUAGE sql`: the last query is the result.
    pub sql_body: bool,
    pub locals: Vec<Local>,
    pub stmts: Vec<LStmt>,
    /// The lower-case unquoted text of every `Word` and `Quoted` token of the
    /// statements of `stmts` whose first token is `INSERT`, `UPDATE` or
    /// `MERGE`: what `Canon::drops_period` asks of the whole unit, summarised
    /// at lowering (as distinct names) so that it does not read every
    /// statement's tokens again for each INSERT into a table with a period.
    /// Kept equal to the union over `stmts` as they stand (`lower_trigger`,
    /// the one place that removes a statement, rebuilds it).
    pub dml_words: std::collections::BTreeSet<String>,
    /// Constructs outside the comparison: (node, description).
    pub uncovered: Vec<(SyntaxNode, String)>,
    /// A script's top-level `CREATE TABLE` statements, with the number of
    /// data statements before each.
    pub tables: Vec<(SyntaxNode, usize)>,
    /// `CREATE TABLE` statements of the script's earlier segments (a script
    /// split by `segments`): tables this segment's constraints and grants
    /// may name. Not compared here, only read.
    pub earlier_tables: Vec<SyntaxNode>,
    /// Procedure calls (`EXEC`, `CALL`) and object comments
    /// (`sp_addextendedproperty`, `COMMENT ON`), compared call against call
    /// (`call.rs`), with where each one sits.
    pub calls: Vec<(SyntaxNode, CallAt)>,
    /// Dynamic SQL: T-SQL `EXEC (…)` / `sp_executesql`, PL/pgSQL `EXECUTE`,
    /// compared by the statement each runs (`dynamic.rs`), placed like calls.
    pub dynamic: Vec<(SyntaxNode, CallAt)>,
    /// A script's top-level `CREATE INDEX`, `CREATE SEQUENCE` and `CREATE
    /// SCHEMA` statements (`ddl.rs`), placed like `tables`.
    pub ddl: Vec<(SyntaxNode, usize)>,
    /// Explicit transaction control or a recognised rollback-and-rethrow protocol.
    pub txn_control: bool,
    /// T-SQL: SET XACT_ABORT ON or a CATCH that rethrows, so a failing
    /// statement ends the routine instead of letting it continue.
    pub stops_on_error: bool,
    /// Top-level BEGIN TRAN / COMMIT statements, checked for position.
    pub txn_stmts: Vec<(SyntaxNode, StmtKind)>,
    /// The entries of `uncovered` that are transaction statements between
    /// data statements: the behaviour model may have compared those
    /// (`ir::behaviour::Behaviour::txn_compared`).
    pub txn_placed: Vec<SyntaxNode>,
    pub notes: Vec<String>,
    /// The statements a note stands for: passed over, not lowered
    /// (`note`). A comparison of one dialect with itself must not clear a
    /// finding about their position (`second::refusal`).
    pub noted: Vec<SyntaxNode>,
    /// Security context of a routine (scripts and views: the caller's).
    pub security: Security,
    /// The header text that sets it and its byte range; `None` for the default.
    pub security_cite: Option<(String, (usize, usize))>,
    /// Assumptions the routine options need whatever the other side is.
    pub assumptions: Vec<Assumption>,
    /// PostgreSQL routine-level `SET` clause, which (like SECURITY DEFINER)
    /// forbids transaction control in a procedure.
    pub sets_config: bool,
    /// PostgreSQL STABLE/IMMUTABLE, Db2 for i DETERMINISTIC.
    pub non_volatile: Option<String>,
    /// Byte range of the routine header up to its name, for findings.
    pub header_at: (usize, usize),
    /// The statements run as one unit that stops at the first unhandled
    /// error: a routine, a PostgreSQL DO block, a Db2 for i compound
    /// statement. Plain script statements run one by one, and the client
    /// decides whether a failed one stops the script.
    pub in_block: bool,
    /// Identities of `locals` across the two sides, when they are matched by
    /// name instead of declaration order (`script::name_locals`).
    pub local_ids: Option<Vec<String>>,
    /// A trigger body lowered for one event (`trigger.rs`).
    pub trigger: Option<TrigCtx>,
    /// Name of the artifact's one routine: names the temporary table each
    /// table variable became (`classify::table_variable_table`).
    pub routine: Option<String>,
    /// That routine's name parts as its header writes them, unquoted.
    pub routine_parts: Vec<String>,
    /// T-SQL compared against PostgreSQL or Db2 for i: the other side's
    /// temporary tables (`Analyzed::temp_table_names`). A table variable
    /// converted to one of them is named as it; otherwise `@t` keeps the key
    /// `temp:t`, which a `#t` replacing it shares.
    pub other_temps: std::collections::HashSet<String>,
    /// T-SQL `DECLARE @t TABLE`, PostgreSQL `CREATE TEMP TABLE`, Db2 for i
    /// `DECLARE GLOBAL TEMPORARY TABLE` statements, with the number of
    /// statements before each: a table variable compared against the
    /// temporary table it became (`mod.rs`).
    pub table_vars: Vec<(SyntaxNode, usize)>,
    /// PostgreSQL `DROP TABLE IF EXISTS pg_temp.t`, placed like `table_vars`:
    /// the drop before a converted table variable's `CREATE TEMP TABLE`.
    pub temp_drops: Vec<(SyntaxNode, usize)>,
    /// The tables the unit itself creates for its own use: T-SQL table
    /// variables and `#` tables, PostgreSQL `CREATE TEMP TABLE`, Db2 for i
    /// `DECLARE GLOBAL TEMPORARY TABLE`. Their columns are typed for the
    /// unit's statements as a catalog table's are (`mod.rs`, `local_schema`).
    pub local_tables: Vec<SyntaxNode>,
    /// PostgreSQL: the unqualified names of the temporary tables the unit
    /// creates (lower case). PostgreSQL looks in `pg_temp` first, so the bare
    /// name is the temporary table, as `#t` is in T-SQL.
    pub local_temps: std::collections::HashSet<String>,
    /// T-SQL `CREATE TABLE #t`, with the number of statements before it:
    /// compared against the PostgreSQL `CREATE TEMP TABLE t` it became
    /// (`mod.rs`, `temp_tables`).
    pub temp_tables: Vec<(SyntaxNode, usize)>,
    /// T-SQL `DROP TABLE [IF EXISTS] #t`; PostgreSQL `DROP TABLE [IF EXISTS]
    /// t` of a temporary table the unit created (`local_temps`). Placed like
    /// `temp_tables`.
    pub temp_table_drops: Vec<(SyntaxNode, usize)>,
    /// IF and WHILE markers, in order among `stmts` (`CtlKind`).
    pub ctl: Vec<Ctl>,
    /// Cursor loops of the shape `cursor.rs` compares.
    pub cursor_loops: Vec<CursorLoop>,
    /// PostgreSQL `name refcursor` declarations: (name, declaration).
    pub cursor_vars: Vec<(String, SyntaxNode)>,
    /// Statements compared as part of another (a T-SQL cursor's DECLARE
    /// with its OPEN, its DEALLOCATE with its CLOSE): (compared, part).
    /// What leaves the compared one undecided leaves the part so too.
    pub linked: Vec<(SyntaxNode, SyntaxNode)>,
    /// A CATCH or `EXCEPTION WHEN OTHERS` body was compared, or a CATCH
    /// that rolls back and rethrows was read inside an IF or a loop: what
    /// runs after an error is the behaviour model's to compare
    /// (`mod.rs::error_continues` leaves it, as it leaves an uncovered one).
    pub catches: bool,
    /// CATCH blocks and `EXCEPTION WHEN OTHERS` handlers are lowered as
    /// `try … catch … end` branches (`lower_against`); otherwise they stay
    /// uncovered, as against Db2 for i, whose EXIT handlers are not read.
    catch_branches: bool,
    /// The CATCH bodies around the statement being lowered, innermost last.
    guards: Vec<Guard>,
    /// A statement that starts a transaction was lowered.
    began: bool,
    /// What each IF, loop and CATCH around it is, innermost last.
    flow: Vec<&'static str>,
    /// How many IFs, loops and CATCH bodies the statement being lowered sits in.
    depth: usize,
    /// The labels of the loops around it, innermost last (upper case).
    loops: Vec<Option<String>>,
    /// The blocks a jump can leave, innermost last: the label (lower case)
    /// and how many TRY parts were open where it began.
    blocks: Vec<(String, usize)>,
    /// How many TRY parts the statement being lowered sits in: a jump out of
    /// one is not read.
    tries: usize,
    /// The labels and jumps of the routine, found when the first list with a
    /// label is lowered.
    goto_index: Option<std::rc::Rc<super::goto::Index>>,
}

/// The event a trigger body is lowered for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrigCtx {
    /// The trigger's table, as written (parts unquoted).
    pub table: Vec<String>,
    /// The image the statement's rows are in: `inserted` (INSERT, UPDATE) or
    /// `deleted` (DELETE).
    pub rows: &'static str,
    /// The image the event has no rows for: T-SQL gives it empty, the
    /// PostgreSQL conversion writes `(SELECT * FROM t WHERE false)`.
    pub missing: Option<&'static str>,
    /// The body starts with the empty-image guard: T-SQL `IF @@ROWCOUNT = 0
    /// RETURN`, PostgreSQL `IF NOT EXISTS (SELECT 1 FROM rows) THEN RETURN
    /// NULL; END IF;`, or either dialect's test for rows. Only the first
    /// statement can be the guard.
    pub guard: bool,
    /// The guard reads T-SQL `@@ROWCOUNT`, which counts a MERGE's rows of
    /// every action.
    pub rowcount: bool,
    started: bool,
}

impl TrigCtx {
    pub fn new(table: Vec<String>, rows: &'static str, missing: Option<&'static str>) -> Self {
        TrigCtx {
            table,
            rows,
            missing,
            guard: false,
            rowcount: false,
            started: false,
        }
    }
}

fn empty(d: Dialect) -> Unit {
    Unit {
        dialect: d,
        kind: UnitKind::Script,
        params: Vec::new(),
        returns: None,
        returns_decl: None,
        ret_cols: Vec::new(),
        ret_types: Vec::new(),
        results: Vec::new(),
        sql_body: false,
        locals: Vec::new(),
        stmts: Vec::new(),
        dml_words: Default::default(),
        uncovered: Vec::new(),
        tables: Vec::new(),
        earlier_tables: Vec::new(),
        calls: Vec::new(),
        dynamic: Vec::new(),
        ddl: Vec::new(),
        txn_control: false,
        stops_on_error: false,
        txn_stmts: Vec::new(),
        txn_placed: Vec::new(),
        notes: Vec::new(),
        noted: Vec::new(),
        security: Security::Caller,
        security_cite: None,
        assumptions: Vec::new(),
        sets_config: false,
        non_volatile: None,
        header_at: (0, 0),
        in_block: false,
        local_ids: None,
        trigger: None,
        routine: None,
        routine_parts: Vec::new(),
        other_temps: Default::default(),
        table_vars: Vec::new(),
        temp_drops: Vec::new(),
        local_tables: Vec::new(),
        local_temps: Default::default(),
        temp_tables: Vec::new(),
        temp_table_drops: Vec::new(),
        ctl: Vec::new(),
        cursor_loops: Vec::new(),
        cursor_vars: Vec::new(),
        linked: Vec::new(),
        catches: false,
        catch_branches: false,
        guards: Vec::new(),
        began: false,
        flow: Vec::new(),
        depth: 0,
        loops: Vec::new(),
        blocks: Vec::new(),
        tries: 0,
        goto_index: None,
    }
}

/// Lowers the artifact to compare it with one in dialect `other`.
pub fn lower_against(a: &Analyzed, other: Dialect) -> Unit {
    lower_with(a, catch_branches(a.dialect(), other))
}

/// Lowers the artifact on its own: CATCH blocks and handlers stay uncovered.
pub fn lower(a: &Analyzed) -> Unit {
    lower_with(a, false)
}

/// Whether a comparison of dialects `d` and `other` reads CATCH blocks and
/// `EXCEPTION WHEN OTHERS` handlers as branches: T-SQL and PostgreSQL.
fn catch_branches(d: Dialect, other: Dialect) -> bool {
    d != Dialect::Db2i && other != Dialect::Db2i
}

fn lower_with(a: &Analyzed, catch_branches: bool) -> Unit {
    let d = a.dialect();
    let mut u = empty(d);
    u.catch_branches = catch_branches;
    let routines: Vec<SyntaxNode> = a
        .root
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::ROUTINE)
        .collect();
    // PostgreSQL DO blocks beside one routine are statements outside it, as
    // a Db2 for i compound statement is (a converted script's setup batch).
    let named: Vec<SyntaxNode> = routines
        .iter()
        .filter(|r| !(d == Dialect::Postgres && is_do(r)))
        .cloned()
        .collect();
    let routines = if named.len() == 1 { named } else { routines };
    match routines.as_slice() {
        [] => walk(&a.root, &mut u),
        [r] => {
            u.in_block = true;
            u.routine = sqldiff_syntax::ast::routine_name(r);
            u.routine_parts = sqldiff_syntax::ast::routine_name_parts(r);
            header(r, &mut u);
            // Statements outside the routine (other than batch separators) are
            // not covered, except the tables it creates, compared table against
            // table before (0) or after (1) the routine.
            for n in a.root.descendants() {
                if n.kind() == SyntaxKind::STATEMENT
                    && !r.text_range().contains_range(n.text_range())
                {
                    let after =
                        n.text_range().start() >= r.text_range().end() && !index_beside(r, &n, d);
                    if is_create_table(&n, d) {
                        u.tables.push((n.clone(), usize::from(after)));
                    } else if is_call(&n, d) {
                        u.calls.push((
                            n.clone(),
                            CallAt {
                                outside: Some(after),
                                after: 0,
                            },
                        ));
                    } else if is_create_ddl(&n, d) {
                        u.ddl.push((n.clone(), usize::from(after)));
                    } else if ansi_on(&n, d) {
                        // What the routine is compared under anyway.
                    } else {
                        u.uncovered
                            .push((n.clone(), "a statement outside the routine".into()));
                    }
                }
            }
            for c in r.children() {
                if c.kind() == SyntaxKind::ROUTINE_BODY {
                    walk(&c, &mut u);
                }
            }
        }
        [..] => {
            // Each routine, so that the statements inside every one of them
            // (not only the first) are reported as not compared.
            for r in &routines {
                u.uncovered
                    .push((r.clone(), "several routines in one artifact".into()));
            }
            // Every statement outside the routines is reported on its own
            // line (or compared, for tables, indexes, sequences and schemas),
            // so none counts as compared because the routines were not.
            for n in a.root.descendants() {
                if n.kind() != SyntaxKind::STATEMENT
                    || routines
                        .iter()
                        .any(|r| r.text_range().contains_range(n.text_range()))
                {
                    continue;
                }
                let before = routines
                    .iter()
                    .filter(|r| {
                        r.text_range().end() <= n.text_range().start() && !index_beside(r, &n, d)
                    })
                    .count();
                if is_create_table(&n, d) {
                    u.tables.push((n.clone(), before));
                } else if is_create_ddl(&n, d) {
                    u.ddl.push((n.clone(), before));
                } else if ansi_on(&n, d) {
                    // What the routines are compared under anyway.
                } else if is_comment(&n, d) {
                    // Object comments around the routines are still compared.
                    let at = CallAt {
                        outside: Some(true),
                        after: 0,
                    };
                    u.calls.push((n.clone(), at));
                } else {
                    u.uncovered
                        .push((n.clone(), "a statement outside the routines".into()));
                }
            }
        }
    }
    if let [r] = routines.as_slice() {
        super::options::body_checks(r, &mut u);
    }
    cursors_done(&mut u);
    place_txn(&mut u);
    u
}

/// A PL/pgSQL block that assigns variables from each row of a query in
/// turn, as the conversion writes T-SQL `SELECT @v = e FROM …`:
///
/// ```text
/// DECLARE r record;
/// BEGIN
///   FOR r IN SELECT e1 AS c1, … FROM … LOOP
///     v1 := r.c1; …
///   END LOOP;
/// END;
/// ```
///
/// Lowered as that SELECT: after the loop each variable holds the last
/// row's value, and with no row it keeps its own; each value goes through
/// the variable's assignment conversion. Only that exact shape: one record,
/// every column assigned once to a different variable, and neither the
/// record nor a variable read by the query (the loop reads the query once,
/// where T-SQL would see the values of earlier rows). The record is the
/// loop's own, so declaring it again each time the block runs changes
/// nothing, inside an IF or loop too.
fn assign_loop(c: &SyntaxNode, u: &mut Unit) -> bool {
    use SyntaxKind::{BRANCH, CONDITION, DECLARE_SECTION, LOOP_STMT, STATEMENT};
    let d = u.dialect;
    // Its query reads a table: inside a CATCH body, as `guarded` decides.
    if d != Dialect::Postgres || guarded(c, u).is_some() {
        return false;
    }
    let kids: Vec<SyntaxNode> = c.children().collect();
    let [decl, lp] = kids.as_slice() else {
        return false;
    };
    if decl.kind() != DECLARE_SECTION || lp.kind() != LOOP_STMT {
        return false;
    }
    // `DECLARE r record;`
    let decls: Vec<SyntaxNode> = decl.children().collect();
    let [rec] = decls.as_slice() else {
        return false;
    };
    let rt = tokens(rec);
    let r = match &rt[..] {
        [n, ty] if n.kind == K::Word && ty.up == "RECORD" => n.up.clone(),
        _ => return false,
    };
    // `FOR r IN <query> LOOP <assignments> END LOOP`
    let parts: Vec<SyntaxNode> = lp.children().collect();
    let [cond, body] = parts.as_slice() else {
        return false;
    };
    let first = lp
        .children_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| t.kind() == SyntaxKind::IDENT)
        .map(|t| t.text().to_ascii_uppercase());
    if first.as_deref() != Some("FOR") || cond.kind() != CONDITION || body.kind() != BRANCH {
        return false;
    }
    let ct = tokens(cond);
    let query = match &ct[..] {
        [v, kw, rest @ ..] if v.kind == K::Word && v.up == r && kw.up == "IN" => rest,
        _ => return false,
    };
    let Ok(Stmt::Select(mut sel)) = parse_stmt_lowered(query, d) else {
        return false;
    };
    // `v := r.c`, each variable and each column once.
    let mut set: Vec<(String, String)> = Vec::new();
    for st in body.children() {
        if st.kind() != STATEMENT {
            return false;
        }
        match &tokens(&st)[..] {
            [v, op, rec, dot, col]
                if v.kind == K::Word
                    && op.text == ":="
                    && rec.kind == K::Word
                    && rec.up == r
                    && dot.kind == K::Dot
                    && col.kind == K::Word =>
            {
                if set.iter().any(|(x, y)| *x == v.up || *y == col.up) {
                    return false;
                }
                set.push((v.up.clone(), col.up.clone()));
            }
            _ => return false,
        }
    }
    if set.is_empty() || set.len() != sel.items.len() || !sel.into.is_empty() {
        return false;
    }
    // Neither the record nor an assigned variable in the query.
    if query
        .iter()
        .any(|t| t.kind == K::Word && (t.up == r || set.iter().any(|(v, _)| *v == t.up)))
    {
        return false;
    }
    for it in &mut sel.items {
        let Some(alias) = it.alias.as_ref().map(|x| x.to_ascii_uppercase()) else {
            return false;
        };
        let Some((v, _)) = set.iter().find(|(_, col)| *col == alias) else {
            return false;
        };
        if it.assign.is_some() {
            return false;
        }
        it.assign = Some(v.to_lowercase());
        it.alias = None;
    }
    note_dml_words(&mut u.dml_words, &tokens(c));
    u.stmts.push(LStmt {
        node: c.clone(),
        tok_from: 0,
        ast: Ok(Stmt::Select(sel)),
        from_declare: false,
        msg: None,
        output: None,
        cursor: None,
    });
    true
}

/// Whether a PostgreSQL routine node is a DO block.
pub fn is_do(r: &SyntaxNode) -> bool {
    cst::header_tokens(r)
        .first()
        .is_some_and(|t| t.text().eq_ignore_ascii_case("DO"))
}

/// Whether `n` creates an index whose place before or after routine `r`
/// does not matter: `r` is a trigger (T-SQL, Db2 for i) or a PostgreSQL
/// trigger function, and it never names the index. Creating
/// either one runs neither: a trigger body binds tables and columns (Db2 for
/// i when it is created, T-SQL and PL/pgSQL when it runs), never an index it
/// does not name, and an index changes no row a trigger sees. So a
/// conversion that adds trigger functions before a table's indexes (temporal
/// tables, Db2 for i sequence defaults) places them as the original did.
fn index_beside(r: &SyntaxNode, n: &SyntaxNode, d: Dialect) -> bool {
    let Ok(super::ddl::Ddl::Index(ix)) = super::ddl::parse(&tokens(n), d) else {
        return false;
    };
    let header: Vec<Tok> = cst::header_tokens(r).iter().map(Tok::from_syntax).collect();
    let trigger = header.iter().take(4).any(|t| t.up == "TRIGGER")
        || header
            .windows(2)
            .any(|w| w[0].up == "RETURNS" && w[1].up == "TRIGGER");
    // A name in a string counts too (dynamic SQL, an error message).
    let name = ix.name.text.to_lowercase();
    trigger
        && !tokens(r).iter().any(|t| match t.kind {
            K::Word | K::Quoted => cst::unquote(&t.text).to_lowercase() == name,
            K::Str => t.text.to_lowercase().contains(&name),
            _ => false,
        })
}

/// One part of a script that runs as a whole: a T-SQL batch that needs
/// variables or control flow, a PostgreSQL DO block, a Db2 for i compound
/// statement (`block`), a routine of a script that creates several
/// (`routine`, its one node), or the plain statements between them.
#[derive(Debug, Clone)]
pub struct Segment {
    pub nodes: Vec<SyntaxNode>,
    pub block: bool,
    pub routine: bool,
}

/// A script's segments in order; `None` when the artifact holds one routine
/// (other than a DO block), a routine that is not a statement of its own
/// (a T-SQL batch holds nothing else), or a PostgreSQL DO block in another
/// language. Consecutive plain T-SQL batches form one segment, as do
/// consecutive plain statements on the other side: a conversion turns a
/// T-SQL batch with variables or control flow into one block and leaves the
/// others' statements as they are. A script that creates several routines
/// gets one segment for each, so that each routine meets its own conversion
/// (`script::segment_pairs` pairs them by name). A T-SQL view is a routine
/// (a batch of its own); on the other side `CREATE [OR REPLACE] VIEW` is a
/// plain statement, so among several routines each view statement gets a
/// routine segment too.
pub fn segments(a: &Analyzed) -> Option<Vec<Segment>> {
    let d = a.dialect();
    let mut out: Vec<Segment> = Vec::new();
    let mut push = |nodes: Vec<SyntaxNode>, block: bool, routine: bool| {
        if nodes.is_empty() {
            return;
        }
        match out.last_mut() {
            Some(last) if !block && !routine && !last.block && !last.routine => {
                last.nodes.extend(nodes)
            }
            _ => out.push(Segment {
                nodes,
                block,
                routine,
            }),
        }
    };
    let routines: Vec<SyntaxNode> = a
        .root
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::ROUTINE && !(d == Dialect::Postgres && is_do(n)))
        .collect();
    let top: Vec<SyntaxNode> = cst::structural_children(&a.root);
    let views = if d == Dialect::Tsql {
        0
    } else {
        top.iter()
            .flat_map(|n| {
                if n.kind() == SyntaxKind::BATCH {
                    cst::structural_children(n)
                } else {
                    vec![n.clone()]
                }
            })
            .filter(view_stmt)
            .count()
    };
    let several = routines.len() + views >= 2;
    if d == Dialect::Tsql {
        if !routines.is_empty() && !several {
            return None;
        }
        let batches: Vec<SyntaxNode> = if top.iter().any(|n| n.kind() == SyntaxKind::BATCH) {
            top
        } else {
            vec![a.root.clone()]
        };
        let mut seen = 0;
        for b in batches {
            let nodes = cst::structural_children(&b);
            if nodes.iter().any(|n| n.kind() == SyntaxKind::ROUTINE) {
                if nodes.len() != 1 {
                    return None;
                }
                seen += 1;
                push(nodes, false, true);
                continue;
            }
            let block = nodes.iter().any(tsql_block);
            push(nodes, block, false);
        }
        // Every routine is a batch of its own (none sits inside another
        // statement).
        return (seen == routines.len()).then_some(out);
    }
    let mut seen = 0;
    for n in top.into_iter().flat_map(|n| {
        if n.kind() == SyntaxKind::BATCH {
            cst::structural_children(&n)
        } else {
            vec![n]
        }
    }) {
        match n.kind() {
            SyntaxKind::ROUTINE if d == Dialect::Postgres && is_do(&n) => {
                let words: Vec<String> = cst::header_tokens(&n)
                    .iter()
                    .map(|t| t.text().to_ascii_uppercase())
                    .filter(|w| w != ";")
                    .collect();
                let plpgsql = match words.as_slice() {
                    [w] => w == "DO",
                    [w, l, x] | [w, x, l] if l == "LANGUAGE" => w == "DO" && x == "PLPGSQL",
                    _ => false,
                };
                if !plpgsql {
                    return None;
                }
                let body: Vec<SyntaxNode> = n
                    .children()
                    .filter(|c| c.kind() == SyntaxKind::ROUTINE_BODY)
                    .collect();
                if body.len() != 1 {
                    return None;
                }
                push(body, true, false);
            }
            SyntaxKind::ROUTINE if several => {
                seen += 1;
                push(vec![n], false, true);
            }
            SyntaxKind::ROUTINE => return None,
            _ if several && view_stmt(&n) => push(vec![n], false, true),
            SyntaxKind::BLOCK if d == Dialect::Db2i => push(vec![n], true, false),
            _ => push(vec![n], false, false),
        }
    }
    (seen == routines.len()).then_some(out)
}

/// T-SQL `SET ANSI_NULLS ON` or `SET QUOTED_IDENTIFIER ON`: it changes no
/// data and cannot fail, and it sets what T-SQL is compared under (NULL
/// comparisons as in PostgreSQL, double quotes delimit names), which a
/// routine created after it keeps (ASM-TSQL-ANSI-NULLS,
/// ASM-TSQL-QUOTED-IDENTIFIER). OFF changes behaviour and stays not covered.
fn ansi_on(n: &SyntaxNode, d: Dialect) -> bool {
    if d != Dialect::Tsql {
        return false;
    }
    let w = cst::first_words(n, 4);
    let w: Vec<&str> = w.iter().map(|s| s.as_str()).filter(|s| *s != ";").collect();
    matches!(
        w.as_slice(),
        ["SET", "ANSI_NULLS" | "QUOTED_IDENTIFIER", "ON"]
    )
}

/// `CREATE … INDEX` or `ALTER TABLE … ADD CONSTRAINT n {PRIMARY KEY |
/// UNIQUE | FOREIGN KEY | CHECK}`.
fn routine_ddl(c: &SyntaxNode) -> bool {
    let words = cst::first_words(c, 6);
    let w = |i: usize| words.get(i).map(String::as_str).unwrap_or("");
    match w(0) {
        "CREATE" => (1..5).any(|i| w(i) == "INDEX"),
        "ALTER" => w(1) == "TABLE" && super::ddl::adds_constraint(&tokens(c)),
        _ => false,
    }
}

/// T-SQL `ALTER TABLE t CHECK CONSTRAINT n` or PostgreSQL `ALTER TABLE
/// [ONLY] t VALIDATE CONSTRAINT n` whose previous statement adds n to t,
/// checking the rows already there (`ddl::Ddl::Constraint`).
fn recheck_after_add(c: &SyntaxNode, d: Dialect) -> bool {
    use super::ddl::{self, Ddl};
    let toks: Vec<Tok> = tokens(c)
        .iter()
        .filter(|t| t.kind != K::Semi)
        .cloned()
        .collect();
    let word = |i: usize, w: &str| toks.get(i).is_some_and(|t| t.kind == K::Word && t.up == w);
    if !(word(0, "ALTER") && word(1, "TABLE")) {
        return false;
    }
    let mut i = 2;
    if d == Dialect::Postgres && word(i, "ONLY") {
        i += 1;
    }
    let Ok((table, j)) = super::table::dotted(&toks, i) else {
        return false;
    };
    let verb = match d {
        Dialect::Tsql => "CHECK",
        Dialect::Postgres => "VALIDATE",
        Dialect::Db2i => return false,
    };
    if !(word(j, verb) && word(j + 1, "CONSTRAINT") && toks.len() == j + 3) {
        return false;
    }
    let Some(name) = super::table::name_of(&toks[j + 2]) else {
        return false;
    };
    let Some(prev) = c.prev_sibling() else {
        return false;
    };
    if prev.kind() != SyntaxKind::STATEMENT {
        return false;
    }
    let Ok(Ddl::Constraint(added)) = ddl::parse(&tokens(&prev), d) else {
        return false;
    };
    ddl::stored_key(&added.table, d).ok() == ddl::stored_key(&table, d).ok()
        && super::table::stored(&added.name) == super::table::stored(&name)
}

/// A PostgreSQL or Db2 for i statement `CREATE [OR REPLACE] VIEW …`.
fn view_stmt(n: &SyntaxNode) -> bool {
    let w = cst::first_words(n, 4);
    let w: Vec<&str> = w.iter().map(|s| s.as_str()).collect();
    matches!(
        w.as_slice(),
        ["CREATE", "VIEW", ..] | ["CREATE", "OR", "REPLACE", "VIEW"]
    )
}

/// Whether a T-SQL statement needs a block to run elsewhere: control flow,
/// a declaration, a message or a variable (not `@@` functions, not
/// `EXEC p @name = …` parameter names).
fn tsql_block(n: &SyntaxNode) -> bool {
    if matches!(
        n.kind(),
        SyntaxKind::IF_STMT | SyntaxKind::LOOP_STMT | SyntaxKind::TRY_CATCH | SyntaxKind::BLOCK
    ) {
        return true;
    }
    let ts = tokens(n);
    let first = ts.first().map(|t| t.up.as_str()).unwrap_or("");
    if matches!(
        first,
        "DECLARE" | "PRINT" | "RETURN" | "THROW" | "BREAK" | "CONTINUE"
    ) {
        return true;
    }
    let exec = matches!(first, "EXEC" | "EXECUTE");
    ts.iter().enumerate().any(|(i, t)| {
        t.kind == K::Var
            && !t.text.starts_with("@@")
            && !(exec && ts.get(i + 1).is_some_and(|x| x.text == "="))
    })
}

/// Lowers one segment of a script.
/// Lowers one segment of a script, to compare it with one in dialect
/// `other`.
pub fn lower_segment(d: Dialect, seg: &Segment, other: Dialect) -> Unit {
    let mut u = empty(d);
    u.catch_branches = catch_branches(d, other);
    if let (true, [r]) = (seg.routine, seg.nodes.as_slice()) {
        if r.kind() != SyntaxKind::ROUTINE {
            // A view statement (`segments`): lowered as `lower` lowers an
            // artifact that holds only it.
            unit(r, &mut u);
            cursors_done(&mut u);
            place_txn(&mut u);
            return u;
        }
        // As `lower` lowers the one routine of an artifact.
        u.in_block = true;
        header(r, &mut u);
        for c in r.children() {
            if c.kind() == SyntaxKind::ROUTINE_BODY {
                walk(&c, &mut u);
            }
        }
        super::options::body_checks(r, &mut u);
        place_txn(&mut u);
        return u;
    }
    u.in_block = seg.block && d != Dialect::Tsql;
    let routines: Vec<SyntaxNode> = seg
        .nodes
        .iter()
        .flat_map(|n| n.descendants())
        .filter(|n| n.kind() == SyntaxKind::ROUTINE)
        .collect();
    if let [r] = routines.as_slice() {
        u.routine = cst::routine_name(r);
        u.routine_parts = cst::routine_name_parts(r);
    }
    for n in &seg.nodes {
        unit(n, &mut u);
    }
    cursors_done(&mut u);
    place_txn(&mut u);
    u
}

/// A trigger body lowered for one event: a T-SQL trigger's `ROUTINE_BODY`,
/// or the body of the PostgreSQL function its trigger for that event runs.
/// Both run inside the firing statement and stop at the first error (a T-SQL
/// trigger as with XACT_ABORT ON). `RETURN NULL` (PostgreSQL ignores an AFTER
/// statement trigger's result) is a plain `RETURN`, and the closing `RETURN`
/// is left out: T-SQL falls off the end, PostgreSQL must return (falling off
/// is an error, reported as not covered).
pub fn lower_trigger(d: Dialect, body: &SyntaxNode, ctx: TrigCtx) -> Unit {
    let mut u = empty(d);
    u.kind = UnitKind::Trigger;
    u.in_block = true;
    u.stops_on_error = true;
    u.trigger = Some(ctx);
    walk(body, &mut u);
    for s in &mut u.stmts {
        if matches!(s.ast, Ok(Stmt::Return(Some(super::ast::Expr::Null)))) {
            s.ast = Ok(Stmt::Return(None));
        }
    }
    let last = last_leaf(body);
    let returns_last = |u: &Unit| {
        u.stmts.last().is_some_and(|s| {
            matches!(s.ast, Ok(Stmt::Return(None))) && last.as_ref().is_some_and(|l| *l == s.node)
        })
    };
    if returns_last(&u) {
        u.stmts.pop();
        // The one place a statement is removed: the summary is the union over
        // the statements that remain.
        let mut words = std::collections::BTreeSet::new();
        for s in &u.stmts {
            note_dml_words(&mut words, &s.toks());
        }
        u.dml_words = words;
    } else if d == Dialect::Postgres {
        u.uncovered.push((
            body.clone(),
            "a trigger function that does not end with RETURN NULL (falling off its end is an error)".into(),
        ));
    }
    cursors_done(&mut u);
    place_txn(&mut u);
    u
}

/// The last statement-level node of a body, through its blocks.
fn last_leaf(n: &SyntaxNode) -> Option<SyntaxNode> {
    let kids = cst::structural_children(n);
    let last = kids.last()?.clone();
    match last.kind() {
        SyntaxKind::BLOCK | SyntaxKind::ROUTINE_BODY => last_leaf(&last),
        _ => Some(last),
    }
}

fn place_txn(u: &mut Unit) {
    // The transaction protocol is understood only as BEGIN before the first
    // data statement and COMMIT after the last one (RETURN aside).
    // An IF or loop condition reads data too; an END marks where its
    // construct ends.
    let data: Vec<(usize, bool)> = u
        .stmts
        .iter()
        .map(|s| {
            (
                usize::from(s.node.text_range().start()),
                matches!(s.ast, Ok(Stmt::Return(_))),
            )
        })
        .chain(u.ctl.iter().map(|m| {
            let r = m.node.text_range();
            let at = match m.kind {
                CtlKind::End => r.end(),
                _ => r.start(),
            };
            (usize::from(at), false)
        }))
        .collect();
    for (node, kind) in std::mem::take(&mut u.txn_stmts) {
        let at = usize::from(node.text_range().start());
        let misplaced = match kind {
            StmtKind::TxnBegin => data.iter().any(|(o, _)| *o < at),
            _ => data.iter().any(|(o, is_return)| *o > at && !is_return),
        };
        if misplaced {
            u.txn_placed.push(node.clone());
            u.uncovered
                .push((node, format!("{} between data statements", kind.label())));
        }
    }
    // The last step of every lowering: the vectors grew by doubling, and their
    // count is not known before the walk. Only capacity changes.
    u.stmts.shrink_to_fit();
    u.ctl.shrink_to_fit();
}

fn header(r: &SyntaxNode, u: &mut Unit) {
    let d = u.dialect;
    let toks: Vec<Tok> = cst::header_tokens(r)
        .iter()
        .map(Tok::from_syntax)
        .filter(|t| t.kind != K::Semi)
        .collect();
    let Some(kw) = toks.iter().position(|t| {
        matches!(
            t.up.as_str(),
            "VIEW" | "FUNCTION" | "PROCEDURE" | "PROC" | "TRIGGER"
        )
    }) else {
        u.uncovered
            .push((r.clone(), "an unrecognised routine header".into()));
        return;
    };
    let mut p = Parser::lowering(&toks[kw + 1..], d);
    if p.qname().is_err() {
        u.uncovered
            .push((r.clone(), "an unrecognised routine name".into()));
        return;
    }
    let mut i = kw + 1 + p.i;
    if let (Some(first), Some(last)) = (toks.first(), toks.get(i - 1)) {
        u.header_at = (first.off, last.off + last.text.len());
    }
    u.kind = match toks[kw].up.as_str() {
        "VIEW" => UnitKind::View,
        "FUNCTION" => UnitKind::ScalarFn,
        "PROCEDURE" | "PROC" => UnitKind::Proc,
        _ => {
            u.uncovered.push((r.clone(), "a trigger".into()));
            return;
        }
    };
    if u.kind == UnitKind::View {
        if toks.get(i).is_some_and(|t| t.kind == K::LParen) {
            u.uncovered.push((r.clone(), "a view column list".into()));
        }
        return;
    }
    // Parameter list.
    let param_toks: &[Tok] = if toks.get(i).is_some_and(|t| t.kind == K::LParen) {
        let close = matching(&toks, i);
        let s = &toks[i + 1..close];
        i = close + 1;
        s
    } else if d == Dialect::Tsql {
        let end = tsql_params_end(&toks, i);
        let s = &toks[i..end];
        i = end;
        s
    } else {
        &[]
    };
    if !param_toks.is_empty() {
        for pt in split_commas(param_toks) {
            match param(pt, d) {
                Some(p) => u.params.push(p),
                None => u
                    .uncovered
                    .push((r.clone(), "an unrecognised parameter".into())),
            }
        }
    }
    super::options::options(r, &toks, i, u);
}

/// End of a T-SQL parameter list written without parentheses, starting at
/// `start`: the `AS`, `WITH`, `RETURNS` or `FOR` that ends the header part.
/// The `AS` in `@x AS int` belongs to the parameter.
pub(crate) fn tsql_params_end(toks: &[Tok], start: usize) -> usize {
    let mut depth = 0;
    for (j, t) in toks.iter().enumerate().skip(start) {
        match t.kind {
            K::LParen => depth += 1,
            K::RParen => depth -= 1,
            K::Word
                if depth == 0
                    && matches!(t.up.as_str(), "AS" | "WITH" | "RETURNS" | "FOR")
                    && !(t.up == "AS" && j > 0 && toks[j - 1].kind == K::Var) =>
            {
                return j;
            }
            _ => {}
        }
    }
    toks.len()
}

pub(crate) fn matching(toks: &[Tok], open: usize) -> usize {
    let mut depth = 0;
    for (j, t) in toks.iter().enumerate().skip(open) {
        match t.kind {
            K::LParen => depth += 1,
            K::RParen => {
                depth -= 1;
                if depth == 0 {
                    return j;
                }
            }
            _ => {}
        }
    }
    toks.len()
}

pub(crate) fn split_commas(toks: &[Tok]) -> Vec<&[Tok]> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, t) in toks.iter().enumerate() {
        match t.kind {
            K::LParen => depth += 1,
            K::RParen => depth -= 1,
            K::Comma if depth == 0 => {
                out.push(&toks[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < toks.len() {
        out.push(&toks[start..]);
    }
    out
}

pub(crate) fn param(toks: &[Tok], d: Dialect) -> Option<Param> {
    let mut i = 0;
    let mut out = false;
    while let Some(t) = toks.get(i) {
        match t.up.as_str() {
            "IN" => i += 1,
            "OUT" | "INOUT" => {
                out = true;
                i += 1;
            }
            "VARIADIC" => return None,
            _ => break,
        }
    }
    let name_tok = toks.get(i)?;
    let name = match name_tok.kind {
        K::Var => name_tok.text.trim_start_matches('@').to_lowercase(),
        K::Word | K::Quoted if toks.len() > i + 1 => cst::unquote(&name_tok.text).to_lowercase(),
        _ => return None,
    };
    i += 1;
    if toks.get(i).is_some_and(|t| t.up == "AS") {
        i += 1;
    }
    let mut p = Parser::lowering(&toks[i..], d);
    let ty: Type = p.ty().ok()?;
    let mut default: Option<Vec<String>> = None;
    for t in &toks[i + p.i..] {
        match t.up.as_str() {
            "OUTPUT" | "OUT" => out = true,
            "READONLY" => return None,
            "=" | "DEFAULT" if default.is_none() => default = Some(Vec::new()),
            _ => {
                // Anything else after the type (VARYING, NOT NULL, a type
                // modifier the type parser left over) is not understood.
                let v = default.as_mut()?;
                v.push(if t.kind == K::Word {
                    t.up.clone()
                } else {
                    t.text.clone()
                });
            }
        }
    }
    Some(Param {
        name,
        ty: Some(Ty::from_type(&ty, d, false)),
        decl: Some(ty),
        out,
        default: default.map(|v| v.join(" ")),
    })
}

fn walk(node: &SyntaxNode, u: &mut Unit) {
    let kids = cst::structural_children(node);
    let regions = goto_regions(node, &kids, u);
    if regions.is_empty() {
        for c in kids {
            unit(&c, u);
        }
        return;
    }
    // T-SQL forward jumps are blocks (`goto::Index::regions`): a `Block`
    // marker before the first unit holding a jump, an `End` where the label
    // stands, which is not a statement of its own.
    let mut open: Vec<usize> = Vec::new();
    for (i, c) in kids.iter().enumerate() {
        if regions.iter().any(|r| r.label == i) {
            open.pop();
            u.blocks.pop();
            u.flow.pop();
            u.depth -= 1;
            mark(u, CtlKind::End, c);
            continue;
        }
        let mut starting: Vec<&super::goto::Region> =
            regions.iter().filter(|r| r.start == i).collect();
        starting.sort_by_key(|r| std::cmp::Reverse(r.label));
        for r in starting {
            // The conversion's block opener stands for the label (its
            // source), so the marker is anchored there; the first unit of the
            // region is where the block begins.
            mark_at(u, CtlKind::Block, c, &kids[r.label]);
            u.blocks.push((r.name.clone(), u.tries));
            u.flow.push("a block a GOTO leaves");
            u.depth += 1;
            open.push(r.label);
        }
        unit(c, u);
    }
}

/// The T-SQL forward-jump regions of the list `kids` of `node`.
fn goto_regions(node: &SyntaxNode, kids: &[SyntaxNode], u: &mut Unit) -> Vec<super::goto::Region> {
    if u.dialect != Dialect::Tsql
        || u.trigger.is_some()
        || !kids.iter().any(|k| k.kind() == SyntaxKind::LABEL)
    {
        return Vec::new();
    }
    if u.goto_index.is_none() {
        let root = node
            .ancestors()
            .find(|a| a.kind() == SyntaxKind::ROUTINE)
            .or_else(|| node.ancestors().last())
            .unwrap_or_else(|| node.clone());
        u.goto_index = Some(std::rc::Rc::new(super::goto::Index::of(&root)));
    }
    u.goto_index
        .as_ref()
        .map(|ix| ix.regions(kids))
        .unwrap_or_default()
}

fn unit(c: &SyntaxNode, u: &mut Unit) {
    let d = u.dialect;
    let container = matches!(
        c.kind(),
        SyntaxKind::SOURCE_FILE
            | SyntaxKind::BATCH
            | SyntaxKind::ROUTINE_BODY
            | SyntaxKind::BLOCK
            | SyntaxKind::DECLARE_SECTION
    );
    if let Some(t) = u.trigger.as_mut().filter(|t| !container && !t.started) {
        t.started = true;
        if let Some(rowcount) = (c.kind() == SyntaxKind::IF_STMT)
            .then(|| guard(c, d, t.rows))
            .flatten()
        {
            t.guard = true;
            t.rowcount = rowcount;
            return;
        }
    }
    match c.kind() {
        SyntaxKind::SOURCE_FILE | SyntaxKind::BATCH | SyntaxKind::ROUTINE_BODY => walk(c, u),
        SyntaxKind::TRY_BLOCK => walk_try(c, u),
        SyntaxKind::BLOCK if assign_loop(c, u) => {}
        SyntaxKind::BLOCK if u.catch_branches && warning_wrapper(c) => {
            // The statement stands where it stands in the T-SQL routine,
            // which goes on after its error: the behaviour model compares
            // the error path (`catches`), exactly, per failing statement.
            u.catches = true;
            for n in cst::structural_children(c) {
                if n.kind() != SyntaxKind::EXCEPTION_SECTION {
                    unit(&n, u);
                }
            }
        }
        SyntaxKind::BLOCK if u.catch_branches && others_handler(c).is_some() => try_block(c, u),
        SyntaxKind::BLOCK if goto_block(c, u).is_some() => {
            let name = goto_block(c, u).unwrap_or_default();
            mark(u, CtlKind::Block, c);
            u.blocks.push((name, u.tries));
            u.flow.push("a block a GOTO leaves");
            u.depth += 1;
            // The block's own label is not a statement.
            for k in cst::structural_children(c) {
                if k.kind() != SyntaxKind::LABEL {
                    unit(&k, u);
                }
            }
            u.depth -= 1;
            u.flow.pop();
            u.blocks.pop();
            mark(u, CtlKind::End, c);
        }
        SyntaxKind::BLOCK => {
            let w = cst::first_words(c, 2);
            if w.get(1).is_some_and(|x| x == "ATOMIC") {
                if u.depth > 0 {
                    return inside_flow(c, u, "an atomic block");
                }
                u.txn_control = true;
            }
            walk(c, u)
        }
        // A nested block's declarations are set again each time the block
        // runs (PostgreSQL), where a T-SQL DECLARE inside a loop keeps the
        // value: not compared inside IFs and loops.
        SyntaxKind::DECLARE_SECTION if u.depth > 0 => inside_flow(c, u, "a declaration"),
        SyntaxKind::DECLARE_SECTION => {
            for s in cst::structural_children(c) {
                pg_declaration(&s, u);
            }
        }
        SyntaxKind::STATEMENT => statement(c, u),
        SyntaxKind::IF_STMT if u.trigger.is_none() => if_stmt(c, u),
        SyntaxKind::LOOP_STMT if u.trigger.is_none() => loop_stmt(c, u),
        // A handler decides how the whole routine goes on after an error,
        // which one inside an IF or loop does not.
        SyntaxKind::HANDLER if u.depth > 0 => inside_flow(c, u, "error handling"),
        SyntaxKind::TRY_CATCH if u.catch_branches => try_catch(c, u),
        SyntaxKind::EXCEPTION_SECTION if u.catch_branches => exception_section(c, u),
        // A CATCH or handler decides how the whole routine goes on after an
        // error (`stops_on_error`), which one inside an IF or loop does not.
        SyntaxKind::TRY_CATCH if u.depth > 0 => inside_flow(c, u, "error handling"),
        SyntaxKind::TRY_CATCH => {
            for part in c.children() {
                match part.kind() {
                    SyntaxKind::TRY_BLOCK => walk_try(&part, u),
                    SyntaxKind::CATCH_BLOCK => {
                        if is_rollback_rethrow(&part, d) {
                            u.txn_control = true;
                            u.stops_on_error = true;
                        } else {
                            u.uncovered.push((part.clone(), "a CATCH block".into()));
                        }
                    }
                    _ => {}
                }
            }
        }
        SyntaxKind::HANDLER => {
            let words = cst::first_words(c, 5).join(" ");
            if words.starts_with("DECLARE EXIT HANDLER FOR SQLEXCEPTION")
                && is_rollback_rethrow(c, d)
            {
                u.txn_control = true;
            } else {
                u.uncovered.push((c.clone(), "an error handler".into()));
            }
        }
        k => {
            let what = match k {
                SyntaxKind::IF_STMT => "an IF statement",
                SyntaxKind::LOOP_STMT => "a loop",
                SyntaxKind::CASE_STMT => "a CASE statement",
                SyntaxKind::EXCEPTION_SECTION => "an EXCEPTION section",
                SyntaxKind::LABEL => "a label",
                SyntaxKind::ROUTINE => "a nested routine",
                SyntaxKind::ERROR => "unparsed text",
                _ => "an unsupported construct",
            };
            u.uncovered.push((c.clone(), what.into()));
        }
    }
}

/// Whether `c` sits in a TRY or CATCH part, or in a block with an EXCEPTION
/// section: an error there may be caught after rows were already returned.
fn in_handled_block(c: &SyntaxNode) -> bool {
    c.ancestors().any(|p| match p.kind() {
        SyntaxKind::TRY_BLOCK | SyntaxKind::CATCH_BLOCK | SyntaxKind::TRY_CATCH => true,
        SyntaxKind::BLOCK => p
            .children()
            .any(|k| k.kind() == SyntaxKind::EXCEPTION_SECTION),
        _ => false,
    })
}

/// A construct that is compared at the top level but not inside an IF, a
/// loop or a CATCH block.
fn inside_flow(c: &SyntaxNode, u: &mut Unit, what: &str) {
    let around = u.flow.last().copied().unwrap_or("an IF or a loop");
    u.uncovered
        .push((c.clone(), format!("{what} inside {around}")));
}

/// T-SQL `BEGIN TRY … END TRY BEGIN CATCH … END CATCH`. The TRY part is
/// lowered in place. A CATCH that only rolls back and rethrows lets the
/// error end the routine (the converter drops it); at the top level that
/// decides how the whole routine goes on after an error (`stops_on_error`).
/// Any other CATCH is a branch taken on an error (`catch_body`).
fn try_catch(c: &SyntaxNode, u: &mut Unit) {
    let d = u.dialect;
    let kids: Vec<SyntaxNode> = c.children().collect();
    let [t, k] = kids.as_slice() else {
        u.uncovered.push((c.clone(), "error handling".into()));
        return;
    };
    if t.kind() != SyntaxKind::TRY_BLOCK || k.kind() != SyntaxKind::CATCH_BLOCK {
        u.uncovered.push((c.clone(), "error handling".into()));
        return;
    }
    if is_rollback_rethrow(k, d) {
        walk_try(t, u);
        u.txn_control = true;
        if u.depth == 0 {
            u.stops_on_error = true;
        } else {
            u.catches = true;
        }
        return;
    }
    // The TRY part stays at its own depth: what is compared only outside
    // IFs and loops is compared in it as it was before CATCH bodies were
    // read; the markers keep its statements paired with the TRY part's.
    mark_at(u, CtlKind::Try, t, c);
    walk_try(t, u);
    catch_body(c, k, k, &cst::structural_children(t), u);
}

/// A PL/pgSQL block that is one statement with an EXCEPTION section of two
/// handlers: `WHEN <errors> THEN RAISE;` and `WHEN OTHERS THEN RAISE WARNING
/// …`, which reports every other error as a warning and goes on: the conversion of a T-SQL statement after whose error T-SQL goes on
/// (`ASM-ERROR-CONTINUES-WARNING`). Which errors it catches is the
/// behaviour model's to compare with T-SQL's.
fn warning_wrapper(block: &SyntaxNode) -> bool {
    let kids = cst::structural_children(block);
    let [stmt, sec] = kids.as_slice() else {
        return false;
    };
    if !matches!(stmt.kind(), SyntaxKind::STATEMENT | SyntaxKind::BLOCK)
        || sec.kind() != SyntaxKind::EXCEPTION_SECTION
    {
        return false;
    }
    let hs: Vec<SyntaxNode> = sec.children().collect();
    let [reraise, report] = hs.as_slice() else {
        return false;
    };
    // The handler's condition and its one statement.
    let part = |h: &SyntaxNode| -> Option<(SyntaxNode, SyntaxNode)> {
        let parts: Vec<SyntaxNode> = h.children().collect();
        let [cond, body] = parts.as_slice() else {
            return None;
        };
        if h.kind() != SyntaxKind::EXCEPTION_HANDLER
            || cond.kind() != SyntaxKind::CONDITION
            || body.kind() != SyntaxKind::BRANCH
        {
            return None;
        }
        let units = cst::structural_children(body);
        let [r] = units.as_slice() else {
            return None;
        };
        (r.kind() == SyntaxKind::STATEMENT).then(|| (cond.clone(), r.clone()))
    };
    let (Some((c1, r1)), Some((c2, r2))) = (part(reraise), part(report)) else {
        return false;
    };
    // `WHEN <errors that end the T-SQL batch> THEN RAISE;` then
    // `WHEN OTHERS THEN RAISE WARNING …`: which errors the first names is
    // the behaviour model's to compare with T-SQL's.
    let is_others = |c: &SyntaxNode| tokens(c).iter().any(|t| t.up == "OTHERS");
    let w1 = cst::first_words(&r1, 3);
    w1.first().is_some_and(|w| w == "RAISE")
        && w1.get(1).map_or(true, |w| w == ";")
        && w1.len() <= 2
        && !is_others(&c1)
        && cst::first_words(&r2, 2) == ["RAISE", "WARNING"]
        && is_others(&c2)
}

/// The `WHEN OTHERS THEN` body of a PL/pgSQL block's EXCEPTION section when
/// it is its only handler.
fn others_handler(block: &SyntaxNode) -> Option<SyntaxNode> {
    let sec = block
        .children()
        .find(|n| n.kind() == SyntaxKind::EXCEPTION_SECTION)?;
    let [h] = sec.children().collect::<Vec<_>>().try_into().ok()?;
    if h.kind() != SyntaxKind::EXCEPTION_HANDLER {
        return None;
    }
    let [cond, body] = h.children().collect::<Vec<_>>().try_into().ok()?;
    let ts = tokens(&cond);
    (cond.kind() == SyntaxKind::CONDITION
        && body.kind() == SyntaxKind::BRANCH
        && matches!(&ts[..], [t] if t.kind == K::Word && t.up == "OTHERS"))
    .then_some(body)
}

/// A PL/pgSQL block with an `EXCEPTION WHEN OTHERS` handler: `try`, its
/// statements, then the handler (`exception_section`).
fn try_block(c: &SyntaxNode, u: &mut Unit) {
    mark(u, CtlKind::Try, c);
    walk_try(c, u);
}

/// `walk` of a TRY part: a jump out of it is not read (`goto_exit`).
fn walk_try(c: &SyntaxNode, u: &mut Unit) {
    u.tries += 1;
    walk(c, u);
    u.tries -= 1;
}

/// A PL/pgSQL block's `EXCEPTION` section: one `WHEN OTHERS THEN` handler is
/// a branch taken on an error (`catch_body`), as a T-SQL CATCH is. The block
/// is a subtransaction, so the handler runs after what the block changed in
/// the database was undone; the behaviour model compares that
/// (`ASM-TRY-SUBTRANSACTION`), and `catch_body` keeps the handler's
/// statements from depending on it.
fn exception_section(c: &SyntaxNode, u: &mut Unit) {
    let Some((block, body)) = c.parent().and_then(|b| others_handler(&b).map(|h| (b, h))) else {
        u.uncovered.push((c.clone(), "an EXCEPTION section".into()));
        return;
    };
    let try_part: Vec<SyntaxNode> = cst::structural_children(&block)
        .into_iter()
        .filter(|n| {
            !matches!(
                n.kind(),
                SyntaxKind::EXCEPTION_SECTION | SyntaxKind::DECLARE_SECTION
            )
        })
        .collect();
    catch_body(&block, c, &body, &try_part, u);
}

/// The statements of a CATCH block or `WHEN OTHERS` handler (`body`), as the
/// branch `catch … end` of the `try` that `opener` (the TRY/CATCH, the
/// block) opened, run when a statement of `try_part` fails.
///
/// A CATCH starts from the state the failure left, which the two dialects
/// leave differently, so a statement in it is compared only where that
/// state cannot show (`Guard`); the others are not covered, with the reason.
/// The error itself, and whether the routine goes on after it, are the
/// behaviour model's (`catches`).
fn catch_body(
    opener: &SyntaxNode,
    node: &SyntaxNode,
    body: &SyntaxNode,
    try_part: &[SyntaxNode],
    u: &mut Unit,
) {
    let guard = Guard::new(try_part, u.dialect);
    u.catches = true;
    mark_at(u, CtlKind::Catch, node, opener);
    u.depth += 1;
    u.flow.push("a CATCH block");
    u.guards.push(guard);
    walk(body, u);
    u.guards.pop();
    u.flow.pop();
    u.depth -= 1;
    mark_at(u, CtlKind::End, opener, opener);
}

/// What a CATCH body may read, given the TRY part before it. When a
/// statement of the TRY part fails:
///
/// - T-SQL keeps what the TRY part completed before it (unless XACT_ABORT is
///   ON or a transaction is rolled back), and PostgreSQL has undone it: a
///   CATCH statement that reads or changes tables, calls a routine or runs a
///   cursor could see different data. Such statements are compared only when
///   the TRY part changes nothing in the database, or only with the
///   INSERT, UPDATE, DELETE or MERGE it ends with.
/// - A T-SQL statement that fails may already have assigned some of its
///   variables: a `SELECT @v = …` keeps the value of the rows before the
///   failing one, `SELECT @a = 1, @b = 1/0` sets `@a`, and `UPDATE … SET
///   @v = …` keeps its last value although the update is rolled back (SQL
///   Server 2022, checked). A SET assigns nothing when it fails, and a
///   PL/pgSQL statement never assigns part of its targets. A CATCH statement
///   that reads a variable the TRY part assigns other than with SET or a
///   DECLARE's initial value is not compared.
/// - When a transaction is open, SQL Server makes it uncommittable on some
///   errors even with XACT_ABORT OFF (a conversion error, Msg 245), and a
///   CATCH statement that writes then fails (Msg 3930); PostgreSQL has
///   rolled back to the block's savepoint and the write succeeds (both
///   checked). With no transaction open the CATCH writes on both sides
///   (XACT_ABORT ON too). A CATCH statement that changes the database is
///   compared under ASM-NO-CALLER-TXN, and not at all after the routine
///   started a transaction or when the TRY part calls a routine or runs
///   dynamic SQL (`catch_writes`).
#[derive(Debug, Clone, Default)]
struct Guard {
    /// The TRY part may change the database (or does something not read).
    try_changes: bool,
    /// T-SQL variables (lower case, with `@`) a failing TRY statement may
    /// leave partly assigned.
    partial: std::collections::HashSet<String>,
    /// The TRY part calls a routine or runs dynamic SQL, which may start a
    /// transaction.
    try_calls: bool,
}

impl Guard {
    fn new(try_part: &[SyntaxNode], d: Dialect) -> Self {
        let mut g = Guard::default();
        // A failing statement leaves nothing of what it did on either side,
        // so a write that ends the TRY part (and a call's or dynamic SQL's
        // statements are not one statement) has changed nothing when the
        // CATCH starts: either it failed, or it never ran.
        let last_write = try_part.last().filter(|n| {
            n.kind() == SyntaxKind::STATEMENT
                && stmt_kind(n, d).is_write()
                && !is_call(n, d)
                && !super::dynamic::is_tsql(n)
                && super::dynamic::pg_text(n).is_none()
        });
        for n in try_part {
            for s in n
                .descendants()
                .filter(|x| x.kind() == SyntaxKind::STATEMENT)
            {
                let ts = tokens(&s);
                let kind = stmt_kind(&s, d);
                if !reads_only(&ts, kind, d) && last_write != Some(&s) {
                    g.try_changes = true;
                }
                if is_call(&s, d)
                    || super::dynamic::is_tsql(&s)
                    || super::dynamic::pg_text(&s).is_some()
                {
                    g.try_calls = true;
                }
                if d == Dialect::Tsql && !matches!(kind, StmtKind::Assign | StmtKind::Declare) {
                    g.partial.extend(assigned_vars(&ts));
                }
            }
            // Constructs the statements above do not show.
            if n.descendants_with_tokens().any(|e| {
                matches!(
                    e.kind(),
                    SyntaxKind::ERROR | SyntaxKind::ROUTINE | SyntaxKind::HANDLER
                )
            }) {
                g.try_changes = true;
            }
        }
        g
    }
}

/// Whether a statement only computes values: an assignment, a declaration
/// (not of a table or cursor), RETURN, a message, a raised error, a loop
/// exit, or a SELECT that does not create a table.
fn reads_only(ts: &[Tok], kind: StmtKind, d: Dialect) -> bool {
    let first = ts.first().map(|t| t.up.as_str()).unwrap_or("");
    let has = |w: &str| ts.iter().any(|t| t.kind == K::Word && t.up == w);
    match kind {
        StmtKind::Assign | StmtKind::Return | StmtKind::Raise => !has("EXEC") && !has("EXECUTE"),
        StmtKind::Declare => !has("TABLE") && !has("CURSOR"),
        // T-SQL `SELECT … INTO #t` creates a table; PL/pgSQL `SELECT … INTO
        // v` assigns variables.
        StmtKind::Select => {
            d != Dialect::Tsql
                || !ts
                    .windows(2)
                    .any(|w| w[0].kind == K::Word && w[0].up == "INTO" && w[1].kind != K::Var)
        }
        StmtKind::Other => matches!(first, "PRINT" | "RAISE" | "BREAK" | "CONTINUE" | "EXIT"),
        _ => false,
    }
}

/// T-SQL variables a statement assigns other than as SET does: `@v =` (and
/// `@v +=` …) in a SELECT list, an UPDATE's SET or `EXEC @rc =`, `@v
/// OUTPUT`, and FETCH … INTO targets. Over-approximates: a comparison
/// `@v = x` in a WHERE counts too, and so does `@v OUTPUT`, which SQL
/// Server was seen not to copy back when the call fails.
fn assigned_vars(ts: &[Tok]) -> Vec<String> {
    let fetch = ts.first().is_some_and(|t| t.up == "FETCH");
    let mut into = false;
    let mut out = Vec::new();
    for (i, t) in ts.iter().enumerate() {
        if t.kind == K::Word && t.up == "INTO" {
            into = true;
        }
        if t.kind != K::Var || t.text.starts_with("@@") {
            continue;
        }
        let next = ts.get(i + 1);
        let assigns = next.is_some_and(|n| {
            matches!(
                n.text.as_str(),
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^="
            ) || (n.kind == K::Word && matches!(n.up.as_str(), "OUTPUT" | "OUT"))
        });
        if assigns || (fetch && into) {
            out.push(t.text.to_lowercase());
        }
    }
    out
}

/// A statement inside a CATCH body that changes the database: compared
/// only with no transaction open when the CATCH runs (`Guard`). `None` when
/// it is compared; ASM-NO-CALLER-TXN is then recorded.
fn catch_writes(c: &SyntaxNode, u: &mut Unit) -> Option<String> {
    if u.guards.is_empty() || reads_only(&tokens(c), stmt_kind(c, u.dialect), u.dialect) {
        return None;
    }
    if u.began || u.guards.iter().any(|g| g.try_calls) {
        return Some(
            "a statement inside a CATCH block that changes the database while a transaction may be open (SQL Server makes it uncommittable on some errors and the change then fails; PostgreSQL rolls back to the block's savepoint and makes it)"
                .into(),
        );
    }
    let x = super::canon::asm::make(super::canon::asm::NO_CALLER_TXN);
    if !u.assumptions.iter().any(|a| a.id == x.id) {
        u.assumptions.push(x);
    }
    None
}

/// T-SQL `THROW;`, PL/pgSQL `RAISE;`: the caught error raised again.
fn rethrow(c: &SyntaxNode, d: Dialect) -> bool {
    let ts: Vec<Tok> = tokens(c)
        .iter()
        .filter(|t| t.kind != K::Semi)
        .cloned()
        .collect();
    match (d, ts.as_slice()) {
        (Dialect::Tsql, [t]) => t.kind == K::Word && t.up == "THROW",
        (Dialect::Postgres, [t]) => t.kind == K::Word && t.up == "RAISE",
        _ => false,
    }
}

/// Why a statement, or an IF or loop condition, inside a CATCH body is not
/// compared (`Guard`); `None` when it is.
fn guarded(c: &SyntaxNode, u: &Unit) -> Option<String> {
    if u.guards.is_empty() {
        return None;
    }
    let ts = tokens(c);
    let kind = if c.kind() == SyntaxKind::STATEMENT {
        stmt_kind(c, u.dialect)
    } else {
        StmtKind::Assign
    };
    if u.guards.iter().any(|g| g.try_changes) && uses_tables(&ts, kind) {
        return Some(
            "a statement inside a CATCH block that reads or changes tables, after a TRY part that may change the database (T-SQL keeps what the TRY part did before the error, PostgreSQL undoes it)"
                .into(),
        );
    }
    // What the last statement or the error left: T-SQL `@@ROWCOUNT`,
    // `@@ERROR`, `@@TRANCOUNT`, `@@FETCH_STATUS`; PL/pgSQL `FOUND` and
    // `GET DIAGNOSTICS`.
    let state = ts.iter().find(|t| {
        (t.kind == K::Var && t.text.starts_with("@@"))
            || (t.kind == K::Word && matches!(t.up.as_str(), "FOUND" | "DIAGNOSTICS"))
    });
    if let Some(t) = state {
        return Some(format!(
            "a statement inside a CATCH block that reads `{}`, which the error leaves differently on the two sides",
            t.text
        ));
    }
    let read = ts.iter().find(|t| {
        t.kind == K::Var
            && u.guards
                .iter()
                .any(|g| g.partial.contains(&t.text.to_lowercase()))
    });
    read.map(|v| {
        format!(
            "a statement inside a CATCH block that reads `{}`, which a failing statement of the TRY part may have assigned in part (T-SQL keeps such partial assignments, PostgreSQL makes none)",
            v.text
        )
    })
}

/// Whether a statement (or condition) may read or change a table, a cursor
/// or the session, or call a routine: anything but values computed from
/// variables, parameters and built-in functions. A schema-qualified call
/// `s.f(` may be a user function that reads tables.
fn uses_tables(ts: &[Tok], kind: StmtKind) -> bool {
    if !matches!(
        kind,
        StmtKind::Assign
            | StmtKind::Select
            | StmtKind::Return
            | StmtKind::Raise
            | StmtKind::Declare
            | StmtKind::Other
    ) {
        return true;
    }
    let words = [
        "FROM",
        "JOIN",
        "INTO",
        "UPDATE",
        "DELETE",
        "INSERT",
        "MERGE",
        "TRUNCATE",
        "TABLE",
        "EXEC",
        "EXECUTE",
        "CALL",
        "PERFORM",
        "FETCH",
        "OPEN",
        "CLOSE",
        "CURSOR",
        "DEALLOCATE",
        "NEXTVAL",
        "CURRVAL",
        "SETVAL",
        "LASTVAL",
    ];
    ts.iter()
        .any(|t| t.kind == K::Word && words.contains(&t.up.as_str()))
        || ts.windows(4).any(|w| {
            matches!(w[0].kind, K::Word | K::Quoted)
                && w[1].kind == K::Dot
                && matches!(w[2].kind, K::Word | K::Quoted)
                && w[3].kind == K::LParen
        })
}

fn mark(u: &mut Unit, kind: CtlKind, node: &SyntaxNode) {
    mark_at(u, kind, node, node);
}

fn mark_at(u: &mut Unit, kind: CtlKind, node: &SyntaxNode, anchor: &SyntaxNode) {
    u.ctl.push(Ctl {
        kind,
        node: node.clone(),
        anchor: anchor.clone(),
        after: u.stmts.len(),
    });
}

/// The expression of a CONDITION node: the whole of its tokens.
fn condition(c: &SyntaxNode, d: Dialect) -> Result<Expr, String> {
    expression(&tokens(c), d)
}

fn expression(toks: &[Tok], d: Dialect) -> Result<Expr, String> {
    let mut p = Parser::lowering(toks, d);
    let e = p.expr()?;
    if !p.at_end() {
        return Err("unexpected tokens after the condition".into());
    }
    Ok(e)
}

/// IF … [ELSIF …] [ELSE …]: `if(c) …` per condition, `else` before every
/// branch but the first, and one `end` per condition (`CtlKind`). An IF of
/// another shape stays uncovered.
fn if_stmt(c: &SyntaxNode, u: &mut Unit) {
    use SyntaxKind::{BRANCH, CONDITION};
    let kids: Vec<SyntaxNode> = c.children().collect();
    // CONDITION BRANCH (CONDITION BRANCH)* [BRANCH], nothing else.
    let shape = {
        let mut i = 0;
        let mut conds = 0;
        while i + 1 < kids.len() && kids[i].kind() == CONDITION && kids[i + 1].kind() == BRANCH {
            i += 2;
            conds += 1;
        }
        if i < kids.len() && kids[i].kind() == BRANCH {
            i += 1;
        }
        conds > 0 && i == kids.len()
    };
    if !shape {
        u.uncovered.push((c.clone(), "an IF statement".into()));
        return;
    }
    if let Some(why) = kids
        .iter()
        .filter(|k| k.kind() == CONDITION)
        .find_map(|k| guarded(k, u))
    {
        u.uncovered
            .push((c.clone(), format!("an IF whose condition is {why}")));
        return;
    }
    // The conditions opened so far: an ELSE closes the branch of the last.
    let mut opened: Vec<&SyntaxNode> = Vec::new();
    let mut cond: Option<&SyntaxNode> = None;
    for k in &kids {
        if k.kind() == CONDITION {
            cond = Some(k);
            continue;
        }
        if let Some(&last) = opened.last() {
            mark_at(u, CtlKind::Else, k, last);
        }
        if let Some(cn) = cond.take() {
            let kind = match opened
                .is_empty()
                .then(|| rows_test(cn, c, u.dialect))
                .flatten()
            {
                Some((found, stmt)) => CtlKind::RowsIf(found, stmt),
                None => CtlKind::If(condition(cn, u.dialect)),
            };
            mark(u, kind, cn);
            opened.push(cn);
        }
        u.depth += 1;
        u.flow.push("an IF or a loop");
        walk(k, u);
        u.flow.pop();
        u.depth -= 1;
    }
    for cn in opened.into_iter().rev() {
        mark_at(u, CtlKind::End, c, cn);
    }
}

/// `IF @@ROWCOUNT = 0` (`<> 0`, `!= 0`, `> 0`, `>= 1`; `= 1` after a
/// `SELECT TOP 1`) in T-SQL, `IF NOT FOUND` (`FOUND`) in PostgreSQL, whose
/// IF statement `stmt` comes right after the statement it reads, in the
/// same block: whether the test asks for a row, and that statement's kind
/// (`insert`, `update`, `delete`, `select`). Both tell whether the
/// statement touched or returned at least one row (checked on SQL Server
/// 2022 and PostgreSQL 18, also with an AFTER trigger writing other rows);
/// any statement in between resets them, so none may be there (but a
/// PostgreSQL COMMIT, which keeps FOUND).
fn rows_test(cond: &SyntaxNode, stmt: &SyntaxNode, d: Dialect) -> Option<(bool, &'static str)> {
    let toks = tokens(cond);
    let mut w: Vec<&str> = toks.iter().map(|t| t.up.as_str()).collect();
    if w.first() == Some(&"(") && w.last() == Some(&")") {
        w = w[1..w.len() - 1].to_vec();
    }
    // PL/pgSQL's COMMIT leaves FOUND as it was (checked on PostgreSQL 18):
    // the converter writes one after each statement of a T-SQL autocommit
    // routine. T-SQL's COMMIT resets @@ROWCOUNT, so only PostgreSQL skips it.
    let commit = |p: &SyntaxNode| {
        d == Dialect::Postgres
            && p.kind() == SyntaxKind::STATEMENT
            && tokens(p)
                .iter()
                .filter(|t| t.kind != K::Semi)
                .map(|t| t.up.as_str())
                .eq(["COMMIT"])
    };
    let mut prev = stmt.prev_sibling();
    while prev
        .as_ref()
        .is_some_and(|p| !p.kind().is_unit() || commit(p))
    {
        prev = prev.and_then(|p| p.prev_sibling());
    }
    let prev = prev?;
    let kind = rows_stmt(&prev, d)?;
    let found = match (d, w.as_slice()) {
        (Dialect::Tsql, ["@@ROWCOUNT", "=", "0"]) => false,
        (Dialect::Tsql, ["@@ROWCOUNT", "<>" | "!=" | ">", "0"] | ["@@ROWCOUNT", ">=", "1"]) => true,
        // At most one row: a count of 1 is a row found.
        (Dialect::Tsql, ["@@ROWCOUNT", "=", "1"]) => {
            // Not WITH TIES or PERCENT, which may return more rows.
            let p: Vec<String> = tokens(&prev).iter().take(6).map(|t| t.up.clone()).collect();
            let p: Vec<&str> = p.iter().map(String::as_str).collect();
            let rest = match p.as_slice() {
                ["SELECT", "TOP", "(", "1", ")", rest @ ..] => rest,
                ["SELECT", "TOP", "1", rest @ ..] => rest,
                _ => return None,
            };
            if matches!(rest.first(), Some(&"WITH" | &"PERCENT")) {
                return None;
            }
            true
        }
        (Dialect::Postgres, ["FOUND"]) => true,
        (Dialect::Postgres, ["NOT", "FOUND"]) => false,
        _ => return None,
    };
    Some((found, kind))
}

/// The kind of a statement that sets T-SQL's @@ROWCOUNT or PostgreSQL's
/// FOUND to whether it touched or returned a row: INSERT, UPDATE or DELETE
/// (T-SQL without OUTPUT or EXEC, PostgreSQL without RETURNING); a T-SQL
/// SELECT that assigns variables from a table; PostgreSQL's SELECT … INTO …
/// FROM, or the converter's block `DECLARE r record; BEGIN FOR r IN SELECT
/// … LOOP … END LOOP; END` (a FOR loop sets FOUND to whether it ran once).
fn rows_stmt(n: &SyntaxNode, d: Dialect) -> Option<&'static str> {
    if d == Dialect::Postgres && n.kind() == SyntaxKind::BLOCK {
        let units: Vec<SyntaxNode> = cst::structural_children(n)
            .into_iter()
            .filter(|c| c.kind().is_unit())
            .collect();
        let [lp] = units.as_slice() else {
            return None;
        };
        let t = tokens(lp);
        let words: Vec<&str> = t.iter().take(4).map(|t| t.up.as_str()).collect();
        return (lp.kind() == SyntaxKind::LOOP_STMT
            && matches!(words.as_slice(), ["FOR", _, "IN", "SELECT"]))
        .then_some("select");
    }
    if n.kind() != SyntaxKind::STATEMENT {
        return None;
    }
    let t = tokens(n);
    let mut depth = 0i32;
    let mut top: Vec<&Tok> = Vec::new();
    for x in t.iter() {
        match x.kind {
            K::LParen => depth += 1,
            K::RParen => depth -= 1,
            _ if depth == 0 => top.push(x),
            _ => {}
        }
    }
    let has = |w: &str| top.iter().any(|x| x.kind == K::Word && x.up == w);
    let kind = match top.first().map(|x| x.up.as_str()) {
        Some("INSERT") => "insert",
        Some("UPDATE") => "update",
        Some("DELETE") => "delete",
        Some("SELECT") => "select",
        _ => return None,
    };
    let ok = match (d, kind) {
        // An assignment in the select list, before FROM (`WHERE @id = id`
        // is a comparison).
        (Dialect::Tsql, "select") => {
            let from = top.iter().position(|x| x.kind == K::Word && x.up == "FROM");
            from.is_some_and(|f| {
                top[..f]
                    .windows(2)
                    .any(|w| w[0].kind == K::Var && w[1].kind == K::Op && w[1].text == "=")
            })
        }
        (Dialect::Tsql, _) => !has("OUTPUT") && !has("EXEC") && !has("EXECUTE"),
        (Dialect::Postgres, "select") => has("INTO") && has("FROM"),
        (Dialect::Postgres, _) => !has("RETURNING"),
        _ => false,
    };
    ok.then_some(kind)
}

/// WHILE c (T-SQL `WHILE c stmt`, PostgreSQL `WHILE c LOOP … END LOOP`,
/// Db2 for i `[label:] WHILE c DO … END WHILE [label]`): `while(c) … end`.
/// Other loops (PostgreSQL LOOP, FOR, Db2 for i REPEAT, FOR) stay uncovered.
fn loop_stmt(c: &SyntaxNode, u: &mut Unit) {
    use SyntaxKind::{BRANCH, CONDITION, LABEL};
    let kids: Vec<SyntaxNode> = c.children().collect();
    let (label, rest) = match kids.split_first() {
        Some((l, rest)) if l.kind() == LABEL => {
            let name = tokens(l)
                .first()
                .filter(|t| t.kind == K::Word)
                .map(|t| t.up.clone());
            if name.is_none() {
                u.uncovered.push((c.clone(), "a loop".into()));
                return;
            }
            (name, rest)
        }
        _ => (None, &kids[..]),
    };
    let first_word = c
        .children_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| t.kind() == SyntaxKind::IDENT)
        .map(|t| t.text().to_ascii_uppercase());
    let [cond, body] = rest else {
        u.uncovered.push((c.clone(), "a loop".into()));
        return;
    };
    if first_word.as_deref() != Some("WHILE") || cond.kind() != CONDITION || body.kind() != BRANCH {
        u.uncovered.push((c.clone(), "a loop".into()));
        return;
    }
    if let Some(why) = guarded(cond, u) {
        u.uncovered
            .push((c.clone(), format!("a loop whose condition is {why}")));
        return;
    }
    let kind = match u.cursor_loops.iter().find(|l| l.lp == *c) {
        Some(l) => CtlKind::FetchWhile(l.key.clone()),
        None => CtlKind::While(condition(cond, u.dialect)),
    };
    mark(u, kind, cond);
    u.depth += 1;
    u.flow.push("an IF or a loop");
    u.loops.push(label);
    walk(body, u);
    u.loops.pop();
    u.flow.pop();
    u.depth -= 1;
    mark_at(u, CtlKind::End, c, cond);
}

/// The label of a PL/pgSQL block that is only a scope a jump leaves:
/// `<<l>> BEGIN … END`, no declarations, no handlers, not ATOMIC (what the
/// converter writes for a forward GOTO). Lower-cased.
fn goto_block(c: &SyntaxNode, u: &Unit) -> Option<String> {
    if u.dialect != Dialect::Postgres || u.trigger.is_some() {
        return None;
    }
    let label = c.children().find(|k| k.kind() == SyntaxKind::LABEL)?;
    let name: String = tokens(&label)
        .iter()
        .filter(|t| t.kind == K::Word)
        .map(|t| t.text.clone())
        .collect::<String>();
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    let plain_block = !c.children().any(|k| {
        matches!(
            k.kind(),
            SyntaxKind::EXCEPTION_SECTION | SyntaxKind::DECLARE_SECTION | SyntaxKind::HANDLER
        )
    }) && !cst::first_words(c, 3).iter().any(|w| w == "ATOMIC");
    (plain && plain_block).then(|| name.to_lowercase())
}

/// T-SQL `GOTO l` / PL/pgSQL `EXIT l` out of one of the blocks `u.blocks`
/// holds: `Exit(n)`, the `n`-th block outwards. Returns whether the statement
/// was one. A jump to a label that is no open block, one that leaves a TRY
/// part, or a PL/pgSQL `EXIT l WHEN c` stays uncovered, with the reason.
fn goto_exit(c: &SyntaxNode, u: &mut Unit) -> bool {
    let toks: Vec<Tok> = tokens(c)
        .iter()
        .filter(|t| t.kind != K::Semi)
        .cloned()
        .collect();
    let (word, target) = match (u.dialect, toks.as_slice()) {
        (Dialect::Tsql, [g, l]) if g.up == "GOTO" && l.kind == K::Word => {
            ("GOTO", l.text.to_lowercase())
        }
        (Dialect::Tsql, [g, ..]) if g.up == "GOTO" => {
            u.uncovered.push((c.clone(), "`GOTO`".into()));
            return true;
        }
        // `EXIT label` names a block; `EXIT` and `EXIT WHEN` leave a loop.
        (Dialect::Postgres, [e, l])
            if e.up == "EXIT"
                && l.kind == K::Word
                && l.up != "WHEN"
                && u.blocks.iter().any(|(b, _)| *b == l.text.to_lowercase()) =>
        {
            ("EXIT", l.text.to_lowercase())
        }
        _ => return false,
    };
    let Some(at) = u.blocks.iter().rposition(|(b, _)| *b == target) else {
        u.uncovered.push((
            c.clone(),
            format!("`{word} {target}` that leaves no block it reads"),
        ));
        return true;
    };
    // A jump out of a TRY part or handler is not a plain block exit (the
    // handler and the subtransaction rules differ). This check is the only
    // guard for such pairs: tests pin it.
    if u.blocks[at].1 != u.tries {
        u.uncovered
            .push((c.clone(), format!("`{word} {target}` out of a TRY part")));
        return true;
    }
    mark(u, CtlKind::Exit(u.blocks.len() - 1 - at), c);
    true
}

/// BREAK / CONTINUE of the innermost loop: T-SQL `BREAK`, `CONTINUE`;
/// PostgreSQL `EXIT`, `CONTINUE` without a label, optionally `WHEN c`
/// (`if(c) break end`); Db2 for i `LEAVE l`, `ITERATE l` where `l` labels the
/// innermost loop. Returns whether the statement was one (lowered, or
/// uncovered when it leaves anything but the innermost loop).
fn jump(c: &SyntaxNode, u: &mut Unit) -> bool {
    let d = u.dialect;
    let toks: Vec<Tok> = tokens(c)
        .iter()
        .filter(|t| t.kind != K::Semi)
        .cloned()
        .collect();
    let Some(first) = toks.first().filter(|t| t.kind == K::Word) else {
        return false;
    };
    let kind = match (d, first.up.as_str()) {
        (Dialect::Tsql, "BREAK") | (Dialect::Postgres, "EXIT") | (Dialect::Db2i, "LEAVE") => {
            CtlKind::Break
        }
        (Dialect::Tsql | Dialect::Postgres, "CONTINUE") | (Dialect::Db2i, "ITERATE") => {
            CtlKind::Continue
        }
        _ => return false,
    };
    let rest = &toks[1..];
    let Some(innermost) = u.loops.last().cloned() else {
        u.uncovered
            .push((c.clone(), format!("`{}` outside a loop", first.up)));
        return true;
    };
    let when = match d {
        Dialect::Tsql if rest.is_empty() => None,
        Dialect::Db2i => match rest {
            [l] if l.kind == K::Word && innermost.as_deref() == Some(l.up.as_str()) => None,
            _ => {
                u.uncovered.push((
                    c.clone(),
                    format!("`{}` of another loop or block", first.up),
                ));
                return true;
            }
        },
        Dialect::Postgres => match rest {
            [] => None,
            [w, cond @ ..] if w.kind == K::Word && w.up == "WHEN" && !cond.is_empty() => {
                Some(expression(cond, d))
            }
            _ => {
                u.uncovered.push((
                    c.clone(),
                    format!("`{}` of another loop or block", first.up),
                ));
                return true;
            }
        },
        _ => {
            u.uncovered.push((c.clone(), format!("`{}`", first.up)));
            return true;
        }
    };
    match when {
        None => mark(u, kind, c),
        Some(cond) => {
            mark(u, CtlKind::If(cond), c);
            mark(u, kind, c);
            mark(u, CtlKind::End, c);
        }
    }
    true
}

fn statement(c: &SyntaxNode, u: &mut Unit) {
    let d = u.dialect;
    let kind = stmt_kind(c, d);
    let words = cst::first_words(c, 3);
    let w = |i: usize| words.get(i).map(String::as_str).unwrap_or("");
    if kind == StmtKind::TxnBegin
        || (kind == StmtKind::TxnSetting && w(1) == "IMPLICIT_TRANSACTIONS")
    {
        u.began = true;
    }
    if let Some(why) = guarded(c, u).or_else(|| catch_writes(c, u)) {
        u.uncovered.push((c.clone(), why));
        return;
    }
    if !u.guards.is_empty() && rethrow(c, d) {
        mark(u, CtlKind::Rethrow, c);
        return;
    }
    if goto_exit(c, u) || jump(c, u) || result_open(c, u) || cursor_stmt(c, u) {
        return;
    }
    let dynamic = match d {
        Dialect::Tsql => super::dynamic::is_tsql(c),
        _ => u.in_block && super::dynamic::pg_text(c).is_some(),
    };
    // Dynamic SQL is paired by its place among the data statements only,
    // which says nothing of the IF or loop around it.
    if dynamic && u.depth > 0 {
        return inside_flow(c, u, "dynamic SQL");
    }
    if u.depth > 0 {
        let what = match kind {
            // A T-SQL variable lives from its DECLARE to the end of the
            // batch whatever branch it sits in, and a DECLARE in a loop does
            // not reset it: only the initial value is a statement, an
            // assignment in its place. PostgreSQL and Db2 for i declare at
            // the top of a block, which a block inside a loop runs again.
            StmtKind::Declare if d != Dialect::Tsql => Some("a declaration"),
            StmtKind::Ddl => Some("a DDL statement"),
            StmtKind::TxnBegin | StmtKind::TxnCommit | StmtKind::TxnSetting => {
                Some("transaction control")
            }
            StmtKind::SessionSetting => Some("a session setting"),
            _ => None,
        };
        if let Some(what) = what.filter(|_| !is_call(c, d)) {
            // Where a COMMIT sits is the behaviour model's to compare.
            if kind == StmtKind::TxnCommit {
                u.txn_placed.push(c.clone());
            }
            return inside_flow(c, u, what);
        }
    }
    if d == Dialect::Tsql && add_filegroup(c) {
        note(
            u,
            c,
            "ALTER DATABASE … ADD FILEGROUP compared as storage: where data is stored is not seen in results",
        );
        return;
    }
    if let Some((ast, msg)) = message(c, d) {
        if let Some(sev) = msg.as_ref().and_then(|m| m.severity.clone()) {
            return by_severity(c, u, ast, msg.unwrap(), sev);
        }
        note_dml_words(&mut u.dml_words, &tokens(c));
        u.stmts.push(LStmt {
            node: c.clone(),
            tok_from: 0,
            ast,
            from_declare: false,
            msg,
            output: None,
            cursor: None,
        });
        return;
    }
    if table_var_decl(c, d) || temp_create(c, d) {
        u.local_tables.push(c.clone());
        if d == Dialect::Postgres {
            let ts = tokens(c);
            // `CREATE TEMP TABLE [IF NOT EXISTS] name (` with a one-part name.
            let at = if ts.get(3).is_some_and(|t| t.up == "IF") {
                6
            } else {
                3
            };
            if let [n, next, ..] = ts.get(at..).unwrap_or_default() {
                if n.kind == K::Word && next.kind != K::Dot {
                    u.local_temps.insert(n.text.to_lowercase());
                }
            }
        }
    }
    if table_var_decl(c, d) {
        u.table_vars.push((c.clone(), u.stmts.len()));
        return;
    }
    if temp_create(c, d) {
        u.temp_tables.push((c.clone(), u.stmts.len()));
        return;
    }
    if temp_table_drop(c, d, &u.local_temps).is_some() {
        u.temp_table_drops.push((c.clone(), u.stmts.len()));
        return;
    }
    if temp_drop(c, d) {
        u.temp_drops.push((c.clone(), u.stmts.len()));
        return;
    }
    match kind {
        // Dynamic SQL: compared by the statement it runs (`dynamic.rs`).
        _ if dynamic => {
            let at = CallAt {
                outside: None,
                after: u.stmts.len(),
            };
            u.dynamic.push((c.clone(), at));
        }
        // Calls and comments: compared call against call (`call.rs`).
        _ if is_call(c, d) => {
            let at = CallAt {
                outside: None,
                after: u.stmts.len(),
            };
            u.calls.push((c.clone(), at));
            if u.depth > 0 {
                mark(u, CtlKind::Call, c);
            }
        }
        StmtKind::Select
        | StmtKind::Insert
        | StmtKind::Update
        | StmtKind::Delete
        | StmtKind::Merge
        | StmtKind::Assign
        | StmtKind::Return
        | StmtKind::Declare => {
            let toks = tokens(c);
            // PL/pgSQL `RETURN QUERY q`: the statement is `q`, its rows the
            // function's result.
            let query = d == Dialect::Postgres
                && toks.len() > 2
                && toks[0].up == "RETURN"
                && toks[1].up == "QUERY";
            let (mut ast, output) = match parse_stmt_output(&toks[if query { 2 } else { 0 }..], d) {
                Ok((s, o)) => (Ok(s), o),
                Err(e) => (Err(e), None),
            };
            let rows = match &ast {
                _ if query => true,
                Ok(Stmt::Select(q)) => {
                    d == Dialect::Tsql
                        && u.kind == UnitKind::Proc
                        && q.into.is_empty()
                        && q.items.iter().all(|i| i.assign.is_none())
                }
                Ok(_) => {
                    d == Dialect::Tsql
                        && u.kind == UnitKind::Proc
                        && output.as_ref().is_some_and(|o| o.into.is_none())
                }
                Err(_) => false,
            };
            if rows {
                let after_return = u.stmts.iter().any(|s| matches!(s.ast, Ok(Stmt::Return(_))));
                u.results.push(ResultStmt {
                    at: u.stmts.len(),
                    top: u.depth == 0 && !in_handled_block(c),
                    after_return,
                    cursor: None,
                });
            }
            let mut from_declare = false;
            if let Ok(Stmt::Declare { name, ty, default }) = &ast {
                u.locals.push(Local {
                    name: name.trim_start_matches('@').to_lowercase(),
                    ty: ty.as_ref().map(|t| Ty::from_type(t, d, false)),
                    decl: ty.clone(),
                    node: c.clone(),
                });
                let Some(init) = default else { return };
                // `DECLARE @x T = v` is an assignment of the initial value.
                let target = if name.starts_with('@') {
                    super::ast::Expr::Var(name.clone())
                } else {
                    super::ast::Expr::Name(vec![name.clone()])
                };
                ast = Ok(Stmt::Assign(target, init.clone()));
                from_declare = true;
            }
            note_dml_words(&mut u.dml_words, &toks);
            u.stmts.push(LStmt {
                node: c.clone(),
                tok_from: 0,
                ast,
                from_declare,
                msg: None,
                output,
                cursor: None,
            });
        }
        // `ALTER TABLE t CHECK CONSTRAINT n` (T-SQL) or `VALIDATE CONSTRAINT
        // n` (PostgreSQL) right after the statement that added n with its
        // rows checked: the constraint is enabled and holds, so neither does
        // anything.
        StmtKind::Ddl if recheck_after_add(c, d) => note(
            u,
            c,
            "CHECK CONSTRAINT / VALIDATE CONSTRAINT right after adding the constraint with its rows checked: nothing left to do on either side",
        ),
        // A script's own `CREATE TABLE`: compared table against table
        // (`table.rs`), in its place among the data statements.
        StmtKind::Ddl if u.kind == UnitKind::Script && is_create_table(c, d) => {
            u.tables.push((c.clone(), u.stmts.len()));
        }
        // Indexes, sequences and schemas: compared statement against
        // statement (`ddl.rs`).
        StmtKind::Ddl if u.kind == UnitKind::Script && is_create_ddl(c, d) => {
            u.ddl.push((c.clone(), u.stmts.len()));
        }
        // An index on a temporary table the unit created (T-SQL `#t`,
        // PostgreSQL a `local_temps` name): compared statement against
        // statement, as a script's.
        StmtKind::Ddl if temp_index(c, d, &u.local_temps) => {
            u.ddl.push((c.clone(), u.stmts.len()));
        }
        // A procedure's CREATE INDEX or ALTER TABLE … ADD CONSTRAINT:
        // compared statement against statement, in its place among the data
        // statements (`mod.rs::ddl_stmts` checks that it runs once).
        StmtKind::Ddl if u.kind == UnitKind::Proc && routine_ddl(c) => {
            u.ddl.push((c.clone(), u.stmts.len()));
        }
        // A routine's TRUNCATE: compared statement against statement too,
        // in its place among the data statements (`mod.rs::ddl_stmts` checks
        // that it runs once).
        StmtKind::Ddl if cst::first_words(c, 1) == ["TRUNCATE"] => {
            u.ddl.push((c.clone(), u.stmts.len()));
        }
        // A routine's DROP TRIGGER, and on PostgreSQL the DROP FUNCTION
        // right after it that drops the trigger's function: compared
        // statement against statement (`mod.rs::trigger_drop`).
        StmtKind::Ddl
            if cst::first_words(c, 2) == ["DROP", "TRIGGER"]
                || (d == Dialect::Postgres
                    && super::ddl::trigger_function_drop(&tokens(c)).is_some()
                    && c.prev_sibling()
                        .is_some_and(|p| cst::first_words(&p, 2) == ["DROP", "TRIGGER"])) =>
        {
            u.ddl.push((c.clone(), u.stmts.len()));
        }
        StmtKind::Ddl if u.kind == UnitKind::Script && u.stmts.is_empty() => {
            // `CREATE [OR REPLACE] VIEW name AS query` parsed as one statement.
            let toks = tokens(c);
            let mut i = 1;
            if toks.get(i).is_some_and(|t| t.up == "OR")
                && toks.get(i + 1).is_some_and(|t| t.up == "REPLACE")
            {
                i += 2;
            }
            let as_at = toks.iter().position(|t| t.kind == K::Word && t.up == "AS");
            match (toks.get(i).map(|t| t.up.as_str()), as_at) {
                (Some("VIEW"), Some(at))
                    if at == i + 2
                        || (at > i + 2
                            && toks[i + 2..at].iter().all(|t| {
                                matches!(t.kind, K::Dot | K::Word | K::Quoted) || t.text == "/"
                            })) =>
                {
                    let body = &toks[at + 1..];
                    let ast = parse_stmt_lowered(body, d);
                    u.kind = UnitKind::View;
                    note_dml_words(&mut u.dml_words, body);
                    u.stmts.push(LStmt {
                        node: c.clone(),
                        tok_from: at + 1,
                        ast,
                        from_declare: false,
                        msg: None,
                        output: None,
                        cursor: None,
                    });
                }
                _ => u
                    .uncovered
                    .push((c.clone(), format!("a DDL statement `{}`", words.join(" ")))),
            }
        }
        _ if ansi_on(c, d) => note(
            u,
            c,
            "SET ANSI_NULLS ON / SET QUOTED_IDENTIFIER ON: the behaviour T-SQL is compared under (ASM-TSQL-ANSI-NULLS, ASM-TSQL-QUOTED-IDENTIFIER) and PostgreSQL's own",
        ),
        StmtKind::SessionSetting if d == Dialect::Tsql && w(1) == "NOCOUNT" => {
            note(
                u,
                c,
                "SET NOCOUNT compared as rows-affected counts by the observer profile, not as a statement",
            );
        }
        StmtKind::TxnBegin | StmtKind::TxnCommit => {
            if kind == StmtKind::TxnCommit && w(0) == "END" {
                u.uncovered.push((c.clone(), "END".into()));
            } else {
                u.txn_control = true;
                u.txn_stmts.push((c.clone(), kind));
            }
        }
        StmtKind::TxnSetting if w(1) == "XACT_ABORT" && w(2) == "ON" => {
            u.txn_control = true;
            u.stops_on_error = true;
        }
        _ if d == Dialect::Tsql && w(0) == ":" => {
            let what = format!(
                "a SQLCMD directive `:{}` (not SQL; a file it includes is compared on its own)",
                w(1).to_lowercase()
            );
            u.uncovered.push((c.clone(), what));
        }
        _ => {
            let what = format!(
                "{} `{}`",
                crate::treediff::article(kind.label()),
                words.join(" ")
            );
            u.uncovered.push((c.clone(), what));
        }
    }
}

/// T-SQL `ALTER DATABASE name ADD FILEGROUP fg [CONTAINS
/// MEMORY_OPTIMIZED_DATA | FILESTREAM]`: a place to store data, nothing a
/// statement's result shows.
fn add_filegroup(c: &SyntaxNode) -> bool {
    let w: Vec<String> = tokens(c).iter().map(|t| t.up.clone()).collect();
    let w: Vec<&str> = w.iter().map(String::as_str).collect();
    matches!(
        w.as_slice(),
        ["ALTER", "DATABASE", _, "ADD", "FILEGROUP", _]
            | [
                "ALTER",
                "DATABASE",
                _,
                "ADD",
                "FILEGROUP",
                _,
                "CONTAINS",
                "MEMORY_OPTIMIZED_DATA" | "FILESTREAM"
            ]
    )
}

/// The N of a PostgreSQL procedure's INOUT refcursor parameter
/// `result_set_N` that `ts` (an `OPEN name FOR …` statement) opens.
pub fn result_cursor(u: &Unit, ts: &[Tok]) -> Option<usize> {
    if u.dialect != Dialect::Postgres || u.kind != UnitKind::Proc {
        return None;
    }
    let [open, name, for_, ..] = ts else {
        return None;
    };
    if open.up != "OPEN" || for_.up != "FOR" || name.kind != K::Word {
        return None;
    }
    let lower = name.text.to_lowercase();
    let n: usize = lower
        .strip_prefix("result_set_")?
        .parse()
        .ok()
        .filter(|n| *n >= 1)?;
    u.params
        .iter()
        .any(|p| {
            p.out
                && p.name == lower
                && p.decl
                    .as_ref()
                    .is_some_and(|t| t.name.eq_ignore_ascii_case("refcursor"))
        })
        .then_some(n)
}

/// PostgreSQL `OPEN result_set_N FOR query` on a procedure's own INOUT
/// refcursor parameter: a statement whose rows reach the caller (a result
/// set, `Unit::results`), compared as the query it opens. Returns whether
/// `c` was one.
fn result_open(c: &SyntaxNode, u: &mut Unit) -> bool {
    let toks = tokens(c);
    let Some(n) = result_cursor(u, &toks) else {
        return false;
    };
    let ast = parse_stmt_lowered(&toks[3..], u.dialect);
    let after_return = u.stmts.iter().any(|s| matches!(s.ast, Ok(Stmt::Return(_))));
    u.results.push(ResultStmt {
        at: u.stmts.len(),
        top: u.depth == 0 && !in_handled_block(c),
        after_return,
        cursor: Some(n),
    });
    note_dml_words(&mut u.dml_words, &toks);
    u.stmts.push(LStmt {
        node: c.clone(),
        tok_from: 0,
        ast,
        from_declare: false,
        msg: None,
        output: None,
        cursor: None,
    });
    true
}

/// A statement of a cursor loop (`cursor.rs`): the T-SQL DECLARE or
/// PostgreSQL OPEN that starts one (checked there; refused with the reason
/// when the loop is not of the shape), and the OPEN, FETCH, CLOSE and
/// DEALLOCATE of a loop found so. Returns whether `c` was one.
fn cursor_stmt(c: &SyntaxNode, u: &mut Unit) -> bool {
    let d = u.dialect;
    if d == Dialect::Db2i {
        return false;
    }
    if let Some(found) = super::cursor::start(c, u) {
        match found {
            Ok(l) => {
                if let Some(decl) = &l.decl {
                    u.linked.push((l.open.clone(), decl.clone()));
                }
                if let Some(x) = &l.dealloc {
                    u.linked.push((l.close.clone(), x.clone()));
                }
                let opens = l.open == *c;
                u.cursor_loops.push(l);
                // A T-SQL DECLARE is compared with its OPEN.
                if !opens {
                    return true;
                }
            }
            Err(why) => {
                u.uncovered.push((c.clone(), format!("a cursor ({why})")));
                return true;
            }
        }
    }
    let Some(l) = u.cursor_loops.iter().find(|l| {
        l.open == *c || l.fetches.contains(c) || l.close == *c || l.dealloc.as_ref() == Some(c)
    }) else {
        return false;
    };
    let key = l.key.clone();
    let op = if l.open == *c {
        CursorOp::Open {
            key,
            query: l.query.clone(),
            tsql: (d == Dialect::Tsql).then_some((l.stat, l.local)),
            keyed: l.keyed.clone(),
        }
    } else if l.fetches.contains(c) {
        let targets = l
            .targets
            .iter()
            .map(|t| match d {
                Dialect::Tsql => Expr::Var(t.clone()),
                _ => Expr::Name(vec![t.clone()]),
            })
            .collect();
        CursorOp::Fetch { key, targets }
    } else if l.close == *c {
        CursorOp::Close { key }
    } else {
        // DEALLOCATE: compared with the CLOSE (`linked`).
        return true;
    };
    note_dml_words(&mut u.dml_words, &tokens(c));
    u.stmts.push(LStmt {
        node: c.clone(),
        tok_from: 0,
        ast: Err("a cursor statement".into()),
        from_declare: false,
        msg: None,
        output: None,
        cursor: Some(op),
    });
    true
}

/// PostgreSQL: each `refcursor` variable is the cursor of one loop found,
/// and each loop's cursor is such a variable; anything else is not compared.
fn cursors_done(u: &mut Unit) {
    if u.dialect != Dialect::Postgres {
        return;
    }
    let names: Vec<String> = u
        .cursor_loops
        .iter()
        .map(|l| super::cursor::key(Dialect::Tsql, &l.name))
        .collect();
    for (name, node) in u.cursor_vars.clone() {
        let k = super::cursor::key(Dialect::Tsql, &name);
        if names.iter().filter(|x| **x == k).count() != 1 {
            u.uncovered.push((
                node,
                "a cursor variable not used by one standard cursor loop".into(),
            ));
        }
    }
    for l in u.cursor_loops.clone() {
        let k = super::cursor::key(Dialect::Tsql, &l.name);
        if !u
            .cursor_vars
            .iter()
            .any(|(n, _)| super::cursor::key(Dialect::Tsql, n) == k)
        {
            u.uncovered.push((
                l.open.clone(),
                "a cursor that is not a refcursor variable of the routine".into(),
            ));
        }
    }
}

/// The empty-image guard of a trigger body: T-SQL `IF @@ROWCOUNT = 0
/// RETURN` (or `< 1`, or `BEGIN RETURN END`), PostgreSQL `IF NOT EXISTS
/// (SELECT 1 FROM rows) THEN RETURN [NULL]; END IF;`.
/// Some(true) when it reads `@@ROWCOUNT`.
fn guard(c: &SyntaxNode, d: Dialect, rows: &str) -> Option<bool> {
    let words: Vec<String> = tokens(c)
        .iter()
        .filter(|t| !matches!(t.kind, K::LParen | K::RParen | K::Semi))
        .map(|t| match t.kind {
            K::Word | K::Quoted => cst::unquote(&t.text).to_uppercase(),
            _ => t.text.to_uppercase(),
        })
        .collect();
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    let rows = rows.to_uppercase();
    let ret = |rest: &[&str]| matches!(rest, ["RETURN"] | ["BEGIN", "RETURN", "END"]);
    let ok = match (d, w.as_slice()) {
        (Dialect::Tsql, ["IF", "@@ROWCOUNT", op, n, rest @ ..]) => {
            return (matches!((*op, *n), ("=", "0") | ("<", "1")) && ret(rest)).then_some(true);
        }
        (Dialect::Tsql, ["IF", "NOT", "EXISTS", "SELECT", "1" | "*", "FROM", t, rest @ ..]) => {
            *t == rows && ret(rest)
        }
        (
            Dialect::Postgres,
            ["IF", "NOT", "EXISTS", "SELECT", "1" | "*", "FROM", t, "THEN", "RETURN", rest @ ..],
        ) => *t == rows && matches!(rest, ["END", "IF"] | ["NULL", "END", "IF"]),
        _ => false,
    };
    ok.then_some(false)
}

/// A T-SQL table variable's `DECLARE @t [AS] TABLE`, or a temporary table
/// a converted one may have become: PostgreSQL `CREATE TEMP[ORARY] TABLE`,
/// Db2 for i `DECLARE GLOBAL TEMPORARY TABLE`.
fn table_var_decl(c: &SyntaxNode, d: Dialect) -> bool {
    let words = cst::first_words(c, 4);
    let w = |i: usize| words.get(i).map(String::as_str).unwrap_or("");
    match d {
        Dialect::Tsql => {
            w(0) == "DECLARE"
                && w(1).starts_with('@')
                && (w(2) == "TABLE" || (w(2) == "AS" && w(3) == "TABLE"))
        }
        Dialect::Postgres => {
            w(0) == "CREATE" && matches!(w(1), "TEMP" | "TEMPORARY") && w(2) == "TABLE"
        }
        Dialect::Db2i => {
            w(0) == "DECLARE" && w(1) == "GLOBAL" && w(2) == "TEMPORARY" && w(3) == "TABLE"
        }
    }
}

/// T-SQL `CREATE TABLE #t`.
fn temp_create(c: &SyntaxNode, d: Dialect) -> bool {
    d == Dialect::Tsql
        && cst::first_words(c, 2) == ["CREATE", "TABLE"]
        && tokens(c).get(2).is_some_and(|t| t.text.starts_with('#'))
}

/// `CREATE [UNIQUE] [NONCLUSTERED] INDEX name ON t` where `t` is a T-SQL
/// `#t` or a PostgreSQL temporary table of `temps`.
fn temp_index(c: &SyntaxNode, d: Dialect, temps: &std::collections::HashSet<String>) -> bool {
    let ts = tokens(c);
    if !ts.first().is_some_and(|t| t.up == "CREATE") {
        return false;
    }
    let Some(i) = ts.iter().position(|t| t.up == "INDEX") else {
        return false;
    };
    if !(ts.get(i + 2).is_some_and(|t| t.up == "ON")) {
        return false;
    }
    match (d, ts.get(i + 3), ts.get(i + 4)) {
        (_, _, Some(n)) if n.kind == K::Dot => false,
        (Dialect::Tsql, Some(t), _) => t.text.starts_with('#') && !t.text.starts_with("##"),
        (Dialect::Postgres, Some(t), _) => {
            t.kind == K::Word && temps.contains(&t.text.to_lowercase())
        }
        _ => false,
    }
}

/// T-SQL `DROP TABLE [IF EXISTS] #t`, PostgreSQL `DROP TABLE [IF EXISTS] t`
/// of one of `temps`: the table's name (lower case, without `#`) and
/// whether IF EXISTS is said.
pub fn temp_table_drop(
    c: &SyntaxNode,
    d: Dialect,
    temps: &std::collections::HashSet<String>,
) -> Option<(String, bool)> {
    let ts = tokens(c);
    let ts = match ts.last() {
        Some(t) if t.kind == K::Semi => &ts[..ts.len() - 1],
        _ => &ts[..],
    };
    if !(ts.len() >= 3 && ts[0].up == "DROP" && ts[1].up == "TABLE") {
        return None;
    }
    let if_exists =
        ts.get(2).is_some_and(|t| t.up == "IF") && ts.get(3).is_some_and(|t| t.up == "EXISTS");
    let [n] = &ts[if if_exists { 4 } else { 2 }..] else {
        return None;
    };
    match d {
        Dialect::Tsql => {
            let rest = n.text.strip_prefix('#')?;
            (!rest.starts_with('#')).then(|| (rest.to_lowercase(), if_exists))
        }
        Dialect::Postgres => (n.kind == K::Word && temps.contains(&n.text.to_lowercase()))
            .then(|| (n.text.to_lowercase(), if_exists)),
        Dialect::Db2i => None,
    }
}

/// PostgreSQL `DROP TABLE IF EXISTS pg_temp.…`. Other drops are compared
/// statement against statement (`ddl.rs`).
fn temp_drop(c: &SyntaxNode, d: Dialect) -> bool {
    d == Dialect::Postgres && cst::first_words(c, 5) == ["DROP", "TABLE", "IF", "EXISTS", "PG_TEMP"]
}

/// A top-level `CREATE [prefix] TABLE` statement.
fn is_create_table(c: &SyntaxNode, d: Dialect) -> bool {
    let words = cst::first_words(c, 3);
    stmt_kind(c, d) == StmtKind::Ddl
        && words.first().is_some_and(|w| w == "CREATE")
        && (words.get(1).is_some_and(|w| w == "TABLE")
            || words.get(2).is_some_and(|w| w == "TABLE"))
        && c.parent()
            .is_some_and(|p| matches!(p.kind(), SyntaxKind::SOURCE_FILE | SyntaxKind::BATCH))
}

/// A procedure call or an object comment: T-SQL `EXEC name …` (dynamic
/// SQL aside), PostgreSQL and Db2 for i `CALL` and `COMMENT ON`.
fn is_call(c: &SyntaxNode, d: Dialect) -> bool {
    let words = cst::first_words(c, 2);
    let w = |i: usize| words.get(i).map(String::as_str).unwrap_or("");
    match stmt_kind(c, d) {
        StmtKind::Call => match d {
            Dialect::Tsql => {
                matches!(w(0), "EXEC" | "EXECUTE")
                    && tokens(c)
                        .get(1)
                        .is_some_and(|t| matches!(t.kind, K::Word | K::Quoted))
            }
            _ => w(0) == "CALL",
        },
        StmtKind::Ddl => {
            (d != Dialect::Tsql && w(0) == "COMMENT" && w(1) == "ON")
                || super::call::is_switch(&tokens(c), d)
        }
        _ => false,
    }
}

/// An object comment: T-SQL `EXEC sp_addextendedproperty`, `COMMENT ON`.
pub fn is_comment(c: &SyntaxNode, d: Dialect) -> bool {
    if !is_call(c, d) {
        return false;
    }
    match d {
        Dialect::Tsql => tokens(c).iter().take(6).any(|t| {
            matches!(t.kind, K::Word | K::Quoted)
                && cst::unquote(&t.text).eq_ignore_ascii_case("sp_addextendedproperty")
        }),
        _ => cst::first_words(c, 1)
            .first()
            .is_some_and(|w| w == "COMMENT"),
    }
}

/// A top-level `CREATE … INDEX`, `CREATE SEQUENCE` or `CREATE SCHEMA`.
fn is_create_ddl(c: &SyntaxNode, d: Dialect) -> bool {
    stmt_kind(c, d) == StmtKind::Ddl
        && super::ddl::is_ddl(&cst::first_words(c, 7))
        && c.parent()
            .is_some_and(|p| matches!(p.kind(), SyntaxKind::SOURCE_FILE | SyntaxKind::BATCH))
}

/// A T-SQL `RAISERROR` whose severity is a variable, as the IF its
/// conversion writes: `if(@severity > 10)` the error, `else` the message.
fn by_severity(c: &SyntaxNode, u: &mut Unit, ast: Result<Stmt, String>, m: Msg, sev: Expr) {
    let cond = Expr::Bin(">".into(), Box::new(sev), Box::new(Expr::Num("10".into())));
    note_dml_words(&mut u.dml_words, &tokens(c));
    let stmt = |error: bool| LStmt {
        node: c.clone(),
        tok_from: 0,
        ast: ast.clone(),
        from_declare: false,
        msg: Some(Msg { error, ..m.clone() }),
        output: None,
        cursor: None,
    };
    mark(u, CtlKind::If(Ok(cond)), c);
    u.stmts.push(stmt(true));
    mark(u, CtlKind::Else, c);
    u.stmts.push(stmt(false));
    mark(u, CtlKind::End, c);
}

/// Whether an IF marker's node is a RAISERROR (`by_severity`), not a
/// condition.
pub(super) fn severity_if(node: &SyntaxNode) -> bool {
    node.kind() != SyntaxKind::CONDITION
        && cst::first_words(node, 1).first().map(String::as_str) == Some("RAISERROR")
}

/// What a message statement lowers to: a plain statement, or a message
/// built from a format.
type Lowered = (Result<Stmt, String>, Option<Msg>);

/// T-SQL `PRINT e` and `RAISERROR (format, severity, state [, args])`;
/// PostgreSQL `RAISE NOTICE '%', e`, `RAISE NOTICE 'text'` and
/// `RAISE NOTICE | EXCEPTION 'format', args`. `None` for any other
/// statement; an error for a message whose form is not read.
fn message(c: &SyntaxNode, d: Dialect) -> Option<Lowered> {
    use super::ast::Expr;
    let toks: Vec<Tok> = tokens(c)
        .iter()
        .filter(|t| t.kind != K::Semi)
        .cloned()
        .collect();
    let level = toks.get(1).map(|t| t.up.as_str());
    let rest = match (d, toks.first().map(|t| t.up.as_str())) {
        (Dialect::Tsql, Some("PRINT")) => &toks[1..],
        (Dialect::Tsql, Some("RAISERROR")) => {
            let r = raiserror(&toks[1..]);
            let why = "a RAISERROR compared as its message".to_string();
            return Some(match r {
                Ok(m) => (Err(why), Some(m)),
                Err(e) => (Err(e), None),
            });
        }
        (Dialect::Postgres, Some("RAISE")) if matches!(level, Some("NOTICE" | "EXCEPTION")) => {
            &toks[2..]
        }
        _ => return None,
    };
    let expr = |ts: &[Tok]| -> Result<Expr, String> {
        let mut p = Parser::lowering(ts, d);
        let e = p.expr()?;
        if p.at_end() {
            Ok(e)
        } else {
            Err("trailing tokens after the message".into())
        }
    };
    if d == Dialect::Tsql {
        return Some((expr(rest).map(Stmt::Message), None));
    }
    let error = level == Some("EXCEPTION");
    // `RAISE EXCEPTION USING MESSAGE = …` (THROW's conversion) and other
    // forms without a format string stay uncovered, as before.
    if !rest.first().is_some_and(|t| t.kind == K::Str) {
        return if error {
            None
        } else {
            Some((Err("RAISE NOTICE without a format string".into()), None))
        };
    }
    // `USING ERRCODE = 'P0001'` (RAISE EXCEPTION's own default) is the one
    // option read: the rest change what the caller sees.
    let using = rest
        .iter()
        .position(|t| t.kind == K::Word && t.up == "USING")
        .unwrap_or(rest.len());
    let opts: Vec<&str> = rest[using..]
        .iter()
        .map(|t| {
            if t.kind == K::Word {
                t.up.as_str()
            } else {
                t.text.as_str()
            }
        })
        .collect();
    let errcode = matches!(opts.as_slice(), ["USING", "ERRCODE", "=", "'P0001'"]);
    // A RAISE EXCEPTION without it is no RAISERROR's conversion (the
    // converter's stand-in for a statement it did not convert is one): it
    // stays uncovered, as before.
    if error && !errcode {
        return None;
    }
    let opts_ok = opts.is_empty() || errcode;
    let parts = split_commas(&rest[..using]);
    let fmt = match parts.first().map(|p| expr(p)) {
        Some(Ok(Expr::Str(f))) => f,
        _ => return Some((Err("RAISE without a format string".into()), None)),
    };
    let lowered =
        (|| -> Result<Lowered, String> {
            if !opts_ok {
                return Err("RAISE with USING options other than ERRCODE = 'P0001'".into());
            }
            let args = parts[1..]
                .iter()
                .map(|p| expr(p))
                .collect::<Result<Vec<_>, _>>()?;
            if !error {
                match (args.as_slice(), fmt.as_str()) {
                    ([], f) if !f.contains('%') => {
                        return Ok((Ok(Stmt::Message(Expr::Str(fmt.clone()))), None))
                    }
                    ([arg], "%") if pg_shown(arg).is_none() => {
                        return Ok((Ok(Stmt::Message(arg.clone())), None))
                    }
                    _ => {}
                }
            }
            let mut args = args.into_iter();
            let mut parts = Vec::new();
            let mut text = String::new();
            let mut cs = fmt.chars().peekable();
            while let Some(ch) = cs.next() {
                if ch != '%' {
                    text.push(ch);
                    continue;
                }
                if cs.peek() == Some(&'%') {
                    cs.next();
                    text.push('%');
                    continue;
                }
                let arg = args.next().ok_or("too few parameters for RAISE")?;
                match pg_shown(&arg) {
                    Some(MsgPart::Text(s)) => text.push_str(&s),
                    Some(p) => {
                        parts.push(MsgPart::Text(std::mem::take(&mut text)));
                        parts.push(p);
                    }
                    None => return Err(
                        "a RAISE value that may be NULL (PostgreSQL shows <NULL>, T-SQL (null))"
                            .into(),
                    ),
                }
            }
            if args.next().is_some() {
                return Err("too many parameters for RAISE".into());
            }
            parts.push(MsgPart::Text(text));
            let msg = Msg {
                error,
                parts,
                tsql: false,
                format_var: false,
                severity: None,
                level: None,
            };
            Ok((Err("a RAISE compared as its message".into()), Some(msg)))
        })();
    Some(lowered.unwrap_or_else(|e| (Err(e), None)))
}

/// A PL/pgSQL `RAISE` argument that is never NULL, as a message part: a
/// string literal, `COALESCE(x, 'text')` (a string `x`) or
/// `COALESCE(CAST(x AS text), 'text')` (an integer `x`).
fn pg_shown(e: &super::ast::Expr) -> Option<MsgPart> {
    use super::ast::Expr;
    match e {
        Expr::Str(s) => Some(MsgPart::Text(s.clone())),
        Expr::Call(c)
            if c.name.len() == 1
                && c.name[0].eq_ignore_ascii_case("COALESCE")
                && !c.distinct
                && !c.over
                && !c.star
                && c.order.is_empty() =>
        {
            let [x, Expr::Str(null)] = c.args.as_slice() else {
                return None;
            };
            let (value, spec) = match x {
                Expr::Cast(v, t) if t.name.eq_ignore_ascii_case("TEXT") && t.args.is_empty() => {
                    ((**v).clone(), Spec::Int)
                }
                v => (v.clone(), Spec::Str),
            };
            Some(MsgPart::Arg {
                value,
                null: null.clone(),
                spec,
            })
        }
        _ => None,
    }
}

/// `RAISERROR (format, severity, state [, args]) [WITH NOWAIT]`, from the
/// token after the keyword. Read only with a literal severity of 0 to 18 and
/// a format that is a string literal (`%s`, `%d`, `%i`, `%%` and as many
/// arguments as it takes) or a variable without arguments. Verified on SQL
/// Server 2022: a NULL argument shows as `(null)`, a NULL format as an
/// empty message; severity 0 to 10 is an informational message that
/// TRY/CATCH does not catch.
fn raiserror(toks: &[Tok]) -> Result<Msg, String> {
    use super::ast::Expr;
    let close = match toks.first() {
        Some(t) if t.kind == K::LParen => {
            let mut depth = 0;
            toks.iter()
                .position(|t| {
                    match t.kind {
                        K::LParen => depth += 1,
                        K::RParen => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .ok_or("RAISERROR without its closing parenthesis")?
        }
        _ => return Err("RAISERROR without parentheses".into()),
    };
    // WITH NOWAIT only sends the message at once; LOG and SETERROR change
    // what is recorded.
    match toks[close + 1..]
        .iter()
        .map(|t| t.up.as_str())
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["WITH", "NOWAIT"] => {}
        _ => return Err("RAISERROR WITH LOG or SETERROR".into()),
    }
    let expr = |ts: &[Tok]| -> Result<Expr, String> {
        let mut p = Parser::lowering(ts, Dialect::Tsql);
        let e = p.expr()?;
        if p.at_end() {
            Ok(e)
        } else {
            Err("trailing tokens in a RAISERROR argument".into())
        }
    };
    let args = split_commas(&toks[1..close])
        .into_iter()
        .map(expr)
        .collect::<Result<Vec<_>, _>>()?;
    let [fmt, sev, state, args @ ..] = args.as_slice() else {
        return Err("RAISERROR with fewer than three arguments".into());
    };
    // A severity variable: SQL Server 2022 raises an error above 10 and
    // sends a message otherwise (negative severities too); 19 and more
    // without WITH LOG raise error 2754 instead, and a NULL severity takes
    // the value the variable held before (`Canon::message` assumes neither
    // happens).
    let (error, severity) = match sev {
        Expr::Num(s) => match s.parse::<u32>() {
            Ok(0..=10) => (false, None),
            Ok(11..=18) => (true, None),
            _ => return Err("a RAISERROR severity outside 0 to 18".into()),
        },
        Expr::Var(v) if !v.starts_with("@@") => (true, Some(sev.clone())),
        _ => return Err("a RAISERROR severity that is not a literal or a variable".into()),
    };
    let null = "(null)".to_string();
    let mut parts = Vec::new();
    let format_var = match fmt {
        Expr::Var(v) if !v.starts_with("@@") => {
            if !args.is_empty() {
                return Err("a RAISERROR format variable with arguments".into());
            }
            parts.push(MsgPart::Arg {
                value: fmt.clone(),
                null: String::new(),
                spec: Spec::Str,
            });
            true
        }
        Expr::Str(f) => {
            let mut args = args.iter();
            let mut text = String::new();
            let mut cs = f.chars();
            while let Some(ch) = cs.next() {
                if ch != '%' {
                    text.push(ch);
                    continue;
                }
                let spec = match cs.next() {
                    Some('%') => {
                        text.push('%');
                        continue;
                    }
                    Some('s') => Spec::Str,
                    Some('d' | 'i') => Spec::Int,
                    _ => {
                        return Err(
                            "a RAISERROR format specification other than %s, %d, %i or %%".into(),
                        )
                    }
                };
                let value = args
                    .next()
                    .ok_or("a RAISERROR format with more specifications than arguments")?;
                // A constant shows as its text (the substitution is not read
                // as a format again).
                match (value, spec) {
                    (Expr::Str(x), Spec::Str) => {
                        text.push_str(x);
                        continue;
                    }
                    (Expr::Num(x), Spec::Int)
                        if x.parse::<i32>().is_ok_and(|v| v.to_string() == *x) =>
                    {
                        text.push_str(x);
                        continue;
                    }
                    _ => {}
                }
                parts.push(MsgPart::Text(std::mem::take(&mut text)));
                parts.push(MsgPart::Arg {
                    value: value.clone(),
                    null: null.clone(),
                    spec,
                });
            }
            if args.next().is_some() {
                return Err("a RAISERROR with more arguments than its format uses".into());
            }
            parts.push(MsgPart::Text(text));
            false
        }
        _ => return Err("a RAISERROR message number".into()),
    };
    Ok(Msg {
        error,
        parts,
        tsql: true,
        format_var,
        severity,
        level: Some((sev.clone(), state.clone())),
    })
}

fn note(u: &mut Unit, c: &SyntaxNode, s: &str) {
    u.noted.push(c.clone());
    if !u.notes.iter().any(|x| x == s) {
        u.notes.push(s.to_string());
    }
}

/// PL/pgSQL declaration: `name type [:= | = | DEFAULT expr]`.
fn pg_declaration(s: &SyntaxNode, u: &mut Unit) {
    let toks = tokens(s);
    let d = u.dialect;
    let mut p = Parser::lowering(&toks, d);
    let ok = (|| -> Result<(String, Type, usize), String> {
        let n = p.qname()?;
        if n.len() != 1 {
            return Err("qualified".into());
        }
        let ty = p.ty()?;
        Ok((n[0].to_lowercase(), ty, p.i))
    })();
    let Ok((name, ty, at)) = ok else {
        u.uncovered.push((s.clone(), "a declaration".into()));
        return;
    };
    if ty.name.eq_ignore_ascii_case("REFCURSOR") && at == toks.len() {
        u.cursor_vars.push((name, s.clone()));
        return;
    }
    if matches!(ty.name.as_str(), "CONSTANT" | "CURSOR" | "RECORD" | "ALIAS") {
        u.uncovered.push((s.clone(), "a declaration".into()));
        return;
    }
    u.locals.push(Local {
        name: name.clone(),
        ty: Some(Ty::from_type(&ty, d, false)),
        decl: Some(ty.clone()),
        node: s.clone(),
    });
    let rest = &toks[at..];
    if rest.is_empty() {
        return;
    }
    let is_init = rest[0].text == ":=" || rest[0].text == "=" || rest[0].up == "DEFAULT";
    if !is_init {
        u.uncovered.push((s.clone(), "a declaration".into()));
        return;
    }
    let mut p = Parser::lowering(&rest[1..], d);
    let ast = p.expr().and_then(|e| {
        if p.at_end() {
            Ok(Stmt::Assign(super::ast::Expr::Name(vec![name.clone()]), e))
        } else {
            Err("trailing tokens".into())
        }
    });
    note_dml_words(&mut u.dml_words, &toks);
    u.stmts.push(LStmt {
        node: s.clone(),
        tok_from: 0,
        ast,
        from_declare: true,
        msg: None,
        output: None,
        cursor: None,
    });
}

/// `[IF @@TRANCOUNT > 0] ROLLBACK; THROW;` (T-SQL CATCH) or
/// `BEGIN ROLLBACK; RESIGNAL; END` (Db2 EXIT handler).
fn is_rollback_rethrow(node: &SyntaxNode, d: Dialect) -> bool {
    let stmts: Vec<SyntaxNode> = node
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::STATEMENT)
        .collect();
    let texts: Vec<String> = stmts
        .iter()
        .map(|s| {
            tokens(s)
                .iter()
                .map(|t| t.up.clone())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let ifs: Vec<SyntaxNode> = node
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::IF_STMT)
        .collect();
    let others = node.descendants().any(|n| {
        matches!(
            n.kind(),
            SyntaxKind::LOOP_STMT
                | SyntaxKind::CASE_STMT
                | SyntaxKind::TRY_CATCH
                | SyntaxKind::HANDLER
        ) && &n != node
    });
    if others {
        return false;
    }
    let rollback = |t: &str| {
        matches!(
            t,
            "ROLLBACK" | "ROLLBACK TRAN" | "ROLLBACK TRANSACTION" | "ROLLBACK WORK"
        )
    };
    match d {
        Dialect::Tsql => {
            let if_ok = match ifs.as_slice() {
                [] => true,
                [i] => {
                    let cond = i
                        .children()
                        .find(|c| c.kind() == SyntaxKind::CONDITION)
                        .map(|c| {
                            tokens(&c)
                                .iter()
                                .map(|t| t.up.clone())
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    cond == "@@TRANCOUNT > 0" || cond == "XACT_STATE ( ) <> 0"
                }
                _ => false,
            };
            if_ok && texts.len() == 2 && rollback(&texts[0]) && texts[1] == "THROW"
        }
        Dialect::Db2i => {
            ifs.is_empty() && texts.len() == 2 && rollback(&texts[0]) && texts[1] == "RESIGNAL"
        }
        Dialect::Postgres => false,
    }
}
