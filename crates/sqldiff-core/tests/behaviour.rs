//! Behavioural findings from the semantic IR on the corpus mutations that
//! need it (design §7, §12): each must be reported for the right reason.

use sqldiff_core::{diff, Artifact, ChangeClass, Dialect, Options, Report, Verdict};

fn mutation(case: &str, d: Dialect) -> Report {
    let dir = format!(
        "{}/../../corpus/mutations/{case}",
        env!("CARGO_MANIFEST_DIR")
    );
    let ext = d.id();
    let read = |side: &str| std::fs::read_to_string(format!("{dir}/{side}.{ext}.sql")).unwrap();
    diff(
        &Artifact::new("original.sql", d, read("original")),
        &Artifact::new("mutated.sql", d, read("mutated")),
        &Options::default(),
    )
}

fn finding<'r>(r: &'r Report, rule: &str) -> &'r sqldiff_core::Finding {
    r.findings
        .iter()
        .find(|f| f.rule == rule)
        .unwrap_or_else(|| panic!("no {rule}: {:#?}", r.findings))
}

#[test]
fn m02_commit_moved_before_last_dml() {
    let r = mutation("m02-commit-before-last-dml", Dialect::Tsql);
    let f = finding(&r, "txn.atomicity");
    assert_eq!(f.verdict, Verdict::Different);
    assert_eq!(f.class, ChangeClass::Transactional);
    assert!(
        f.witness.contains("INSERT into stock_log fails"),
        "{}",
        f.witness
    );
    assert!(
        f.witness
            .contains("side A (T-SQL) undoes the UPDATE of stock"),
        "{}",
        f.witness
    );
    assert!(
        f.witness
            .contains("side B (T-SQL) keeps the UPDATE of stock"),
        "{}",
        f.witness
    );
}

#[test]
fn m05_table_variable_replaced_by_temp_table() {
    let r = mutation("m05-table-variable-to-temp-table", Dialect::Tsql);
    let f = finding(&r, "txn.temp-state");
    assert_eq!(f.verdict, Verdict::Different);
    assert!(
        f.witness.contains("reads the temporary table attempted"),
        "{}",
        f.witness
    );
    assert!(f.witness.contains("still holds the rows"), "{}", f.witness);
}

#[test]
fn m06_continue_handler_removed() {
    let r = mutation("m06-continue-handler-removed", Dialect::Db2i);
    assert_eq!(r.verdict(), Verdict::Different);
    let f = finding(&r, "error.contract");
    assert_eq!(f.verdict, Verdict::Different);
    assert!(
        f.witness.contains("side A (Db2 for i) returns normally"),
        "{}",
        f.witness
    );
    assert!(f.witness.contains("propagates"), "{}", f.witness);
    let c = finding(&r, "error.control");
    assert!(
        c.witness
            .contains("does not run the INSERT into audit_event"),
        "{}",
        c.witness
    );
}

#[test]
fn m07_exit_handler_turned_into_continue() {
    let r = mutation("m07-exit-to-continue", Dialect::Db2i);
    let f = finding(&r, "error.control");
    assert_eq!(f.verdict, Verdict::Different);
    assert!(
        f.witness.contains("If the INSERT into order_line fails"),
        "{}",
        f.witness
    );
    assert!(
        f.witness
            .contains("side A (Db2 for i) does not run the UPDATE of stock"),
        "{}",
        f.witness
    );
    assert!(
        f.witness
            .contains("side B (Db2 for i) keeps the UPDATE of stock"),
        "{}",
        f.witness
    );
}

#[test]
fn m08_atomic_compound_dropped() {
    let r = mutation("m08-atomic-dropped", Dialect::Db2i);
    let f = finding(&r, "txn.atomicity");
    assert_eq!(f.verdict, Verdict::Different);
    assert!(
        f.witness.contains("If the second UPDATE of stock fails"),
        "{}",
        f.witness
    );
    assert!(
        f.witness
            .contains("side A (Db2 for i) undoes the first UPDATE of stock"),
        "{}",
        f.witness
    );
    assert!(
        f.witness.contains("for the caller to commit or roll back"),
        "{}",
        f.witness
    );
    assert!(f
        .assumptions
        .contains(&"ASM-CALLER-MAY-COMMIT-AFTER-ERROR".to_string()));
}

#[test]
fn m09_commit_level_none() {
    let r = mutation("m09-commit-level-none", Dialect::Db2i);
    let f = finding(&r, "txn.atomicity");
    assert_eq!(f.verdict, Verdict::Different);
    assert!(
        f.witness.contains("If the UPDATE of stock fails"),
        "{}",
        f.witness
    );
    assert!(
        f.witness
            .contains("side A (Db2 for i) undoes the INSERT into order_line"),
        "{}",
        f.witness
    );
    assert!(
        f.witness
            .contains("side B (Db2 for i) keeps the INSERT into order_line"),
        "{}",
        f.witness
    );
    finding(&r, "txn.statement-atomicity");
}

#[test]
fn identical_routines_have_no_behavioural_findings() {
    for (case, d) in [
        ("m07-exit-to-continue", Dialect::Db2i),
        ("m05-table-variable-to-temp-table", Dialect::Tsql),
        ("m02-commit-before-last-dml", Dialect::Tsql),
    ] {
        let dir = format!(
            "{}/../../corpus/mutations/{case}",
            env!("CARGO_MANIFEST_DIR")
        );
        let t = std::fs::read_to_string(format!("{dir}/original.{}.sql", d.id())).unwrap();
        let r = diff(
            &Artifact::new("a.sql", d, t.clone()),
            &Artifact::new("b.sql", d, t),
            &Options::default(),
        );
        assert_eq!(r.verdict(), Verdict::Equal, "{case}: {:#?}", r.findings);
    }
}

#[test]
fn caller_transaction_and_error_contract_on_the_worked_example() {
    let fx = |n: &str| {
        std::fs::read_to_string(format!(
            "{}/../../tests/fixtures/{n}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    };
    let r = diff(
        &Artifact::new("a.sql", Dialect::Tsql, fx("movestock.tsql.sql")),
        &Artifact::new("b.sql", Dialect::Db2i, fx("movestock.db2i.sql")),
        &Options::default(),
    );
    let c = finding(&r, "txn.caller-transaction");
    // Equal under the default assumption that there is no caller transaction.
    assert_eq!(c.verdict, Verdict::EqualUnderAssumptions);
    assert!(c.assumptions.contains(&"ASM-NO-CALLER-TXN".to_string()));
    assert!(
        c.witness
            .contains("caller already holds an open transaction"),
        "{}",
        c.witness
    );
    assert!(
        c.witness.contains("for the caller to commit or roll back"),
        "{}",
        c.witness
    );
    let e = finding(&r, "error.contract");
    assert!(e.witness.contains("returns code 1"), "{}", e.witness);
    assert!(e.assumptions.contains(&"ASM-CALLER-CHECKS-RC".to_string()));
}

fn pair(a: (&str, Dialect), b: (&str, Dialect)) -> Report {
    diff(
        &Artifact::new("a.sql", a.1, a.0.to_string()),
        &Artifact::new("b.sql", b.1, b.0.to_string()),
        &Options::default(),
    )
}

#[test]
fn caller_work_committed_by_one_side_only() {
    // T-SQL COMMIT inside the caller's transaction only decrements
    // @@TRANCOUNT; Db2 for i COMMIT commits the caller's work too.
    let r = pair(
        (
            "CREATE PROCEDURE p AS\nBEGIN\n  BEGIN TRAN;\n  INSERT INTO t (c) VALUES (1);\n  COMMIT;\nEND",
            Dialect::Tsql,
        ),
        (
            "CREATE PROCEDURE p ()\nLANGUAGE SQL\nSET OPTION COMMIT = *CHG\nBEGIN\n  INSERT INTO t (c) VALUES (1);\n  COMMIT;\nEND",
            Dialect::Db2i,
        ),
    );
    let f = r
        .findings
        .iter()
        .find(|f| f.rule == "txn.caller-transaction" && f.witness.contains("caller's earlier work"))
        .unwrap_or_else(|| panic!("{:#?}", r.findings));
    assert!(
        f.witness
            .contains("side A (T-SQL) leaves the caller's earlier work to the caller"),
        "{}",
        f.witness
    );
    assert!(
        f.witness
            .contains("side B (Db2 for i) commits the caller's earlier work"),
        "{}",
        f.witness
    );
}

#[test]
fn error_contract_keeps_the_proven_difference() {
    // Failing t1 is unknown (side B's handler branches on @x); failing t2
    // is a proven difference (code 1 against an error). The pair keeps one
    // error.contract finding, the proven one.
    let r = pair(
        (
            "CREATE PROCEDURE p @x int AS\nBEGIN\n  BEGIN TRY\n    INSERT INTO t1 (c) VALUES (1);\n    INSERT INTO t2 (c) VALUES (1);\n  END TRY\n  BEGIN CATCH\n    RETURN 1;\n  END CATCH\nEND",
            Dialect::Tsql,
        ),
        (
            "CREATE PROCEDURE p @x int AS\nBEGIN\n  BEGIN TRY\n    INSERT INTO t1 (c) VALUES (1);\n  END TRY\n  BEGIN CATCH\n    IF @x = 1 RETURN 1;\n    THROW;\n  END CATCH\n  INSERT INTO t2 (c) VALUES (1);\nEND",
            Dialect::Tsql,
        ),
    );
    let contracts: Vec<_> = r
        .findings
        .iter()
        .filter(|f| f.rule == "error.contract")
        .collect();
    assert_eq!(contracts.len(), 1, "{:#?}", r.findings);
    assert_eq!(
        contracts[0].verdict,
        Verdict::Different,
        "{:#?}",
        contracts[0]
    );
    assert!(
        contracts[0].witness.contains("t2"),
        "{}",
        contracts[0].witness
    );
}

#[test]
fn temp_state_read_without_a_durable_write() {
    // The CATCH block counts the rows of the temporary table after ROLLBACK:
    // a table variable keeps them, a #temp table loses them.
    let body = |decl: &str, t: &str| {
        format!(
            "CREATE PROCEDURE p AS\nBEGIN\n  {decl};\n  DECLARE @n int;\n  BEGIN TRY\n    BEGIN TRAN;\n    INSERT INTO {t} (id) VALUES (1);\n    INSERT INTO t (c) VALUES (1);\n    COMMIT;\n  END TRY\n  BEGIN CATCH\n    ROLLBACK;\n    SELECT @n = COUNT(*) FROM {t};\n  END CATCH\nEND"
        )
    };
    let a = body("DECLARE @log TABLE (id int)", "@log");
    let b = body("CREATE TABLE #log (id int)", "#log");
    let r = pair((&a, Dialect::Tsql), (&b, Dialect::Tsql));
    let f = finding(&r, "txn.temp-state");
    assert_eq!(f.verdict, Verdict::Different);
    assert!(f.witness.contains("the read of log"), "{}", f.witness);
    assert!(f.a.is_some() && f.b.is_some(), "{f:#?}");
}

#[test]
fn temp_state_on_two_tables_counts_once_per_path() {
    // The CATCH INSERT reads two temporary tables. Side B refills both on
    // one of its two CATCH paths only, so the read differs on some paths:
    // one finding, Unknown, not Different.
    let a = "CREATE PROCEDURE p @x int AS\nBEGIN\n  DECLARE @a TABLE (id int);\n  DECLARE @b TABLE (id int);\n  DECLARE @n int;\n  BEGIN TRY\n    BEGIN TRAN;\n    INSERT INTO @a (id) VALUES (1);\n    INSERT INTO @b (id) VALUES (1);\n    INSERT INTO t (c) VALUES (1);\n    COMMIT;\n  END TRY\n  BEGIN CATCH\n    ROLLBACK;\n    INSERT INTO audit (c) SELECT x.id FROM @a x JOIN @b y ON x.id = y.id;\n  END CATCH\nEND";
    let b = "CREATE PROCEDURE p @x int AS\nBEGIN\n  CREATE TABLE #a (id int);\n  CREATE TABLE #b (id int);\n  DECLARE @n int;\n  BEGIN TRY\n    BEGIN TRAN;\n    INSERT INTO #a (id) VALUES (1);\n    INSERT INTO #b (id) VALUES (1);\n    INSERT INTO t (c) VALUES (1);\n    COMMIT;\n  END TRY\n  BEGIN CATCH\n    ROLLBACK;\n    IF @x = 1\n    BEGIN\n      INSERT INTO #a (id) VALUES (1);\n      INSERT INTO #b (id) VALUES (1);\n    END\n    INSERT INTO audit (c) SELECT x.id FROM #a x JOIN #b y ON x.id = y.id;\n  END CATCH\nEND";
    let r = pair((a, Dialect::Tsql), (b, Dialect::Tsql));
    let ts: Vec<_> = r
        .findings
        .iter()
        .filter(|f| f.rule == "txn.temp-state")
        .collect();
    assert_eq!(ts.len(), 1, "{:#?}", r.findings);
    assert_eq!(ts[0].verdict, Verdict::Unknown, "{:#?}", ts[0]);
}

const TSQL_AUTOCOMMIT: &str = "CREATE PROCEDURE dbo.Move @Id int AS
BEGIN
    SET XACT_ABORT ON;
    UPDATE dbo.A SET Qty = 0 WHERE Id = @Id;
    BEGIN TRAN;
    UPDATE dbo.B SET Qty = Qty + 1 WHERE Id = @Id;
    UPDATE dbo.A SET Qty = Qty + 1 WHERE Id = @Id;
    COMMIT;
END;
";

fn pg_move(first_commit: bool) -> String {
    format!(
        "CREATE OR REPLACE PROCEDURE Move(p_id integer)
LANGUAGE plpgsql
AS $$
BEGIN
  UPDATE A SET Qty = 0 WHERE Id = p_id;
{}  UPDATE B SET Qty = Qty + 1 WHERE Id = p_id;
  UPDATE A SET Qty = Qty + 1 WHERE Id = p_id;
  COMMIT;
END;
$$;
",
        if first_commit { "  COMMIT;\n" } else { "" }
    )
}

fn txn_placement_reasons(r: &Report) -> Vec<&String> {
    r.unknown_reasons
        .iter()
        .filter(|w| w.contains("between data statements"))
        .collect()
}

/// Transaction statements between data statements are compared by the
/// behaviour model when it modelled the whole routine on both sides exactly
/// and found nothing its assumptions do not cover.
#[test]
fn commits_between_data_statements_are_compared_by_the_behaviour_model() {
    let r = diff(
        &Artifact::new("a.sql", Dialect::Tsql, TSQL_AUTOCOMMIT),
        &Artifact::new("b.sql", Dialect::Postgres, pg_move(true)),
        &Options::default(),
    );
    assert!(
        txn_placement_reasons(&r).is_empty(),
        "{:#?}",
        r.unknown_reasons
    );
    assert!(
        !r.findings
            .iter()
            .any(|f| f.rule.starts_with("txn.") && f.verdict == Verdict::Different),
        "{:#?}",
        r.findings
    );
}

/// Without the COMMIT after the first UPDATE, a failure in the transaction
/// undoes it in PostgreSQL only: the routine differs, and the transaction
/// statements stay not compared.
#[test]
fn a_missing_autocommit_differs_and_keeps_the_statements_unproven() {
    let r = diff(
        &Artifact::new("a.sql", Dialect::Tsql, TSQL_AUTOCOMMIT),
        &Artifact::new("b.sql", Dialect::Postgres, pg_move(false)),
        &Options::default(),
    );
    assert_eq!(r.verdict(), Verdict::Different);
    finding(&r, "txn.atomicity");
    assert!(
        !txn_placement_reasons(&r).is_empty(),
        "{:#?}",
        r.unknown_reasons
    );
}

/// The behaviour model summarizes a loop after two iterations, so a COMMIT
/// missing from (or present in) a loop is never taken as compared: in T-SQL
/// each iteration's UPDATE commits on its own, in PostgreSQL without the
/// COMMIT a failure in a later iteration undoes the earlier ones.
#[test]
fn transaction_placement_around_a_loop_stays_unproven() {
    let a = "CREATE PROCEDURE dbo.Load @N int AS
BEGIN
    SET XACT_ABORT ON;
    DECLARE @i int = 0;
    INSERT dbo.A (Id, Qty) VALUES (@N, 0);
    WHILE @i < @N
    BEGIN
        SET @i = @i + 1;
        UPDATE dbo.A SET Qty = Qty + 1 WHERE Id = @N;
    END;
END;
";
    for commit in ["", "    COMMIT;\n"] {
        let b = format!(
            "CREATE OR REPLACE PROCEDURE Load(p_n integer)
LANGUAGE plpgsql
AS $$
DECLARE
  v_i integer;
BEGIN
  v_i := 0;
  INSERT INTO A (Id, Qty) VALUES (p_n, 0);
  COMMIT;
  WHILE v_i < p_n LOOP
    v_i := v_i + 1;
    UPDATE A SET Qty = Qty + 1 WHERE Id = p_n;
{commit}  END LOOP;
END;
$$;
"
        );
        let r = pair((a, Dialect::Tsql), (&b, Dialect::Postgres));
        assert!(
            !matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions),
            "{r:?}"
        );
        assert!(
            !txn_placement_reasons(&r).is_empty(),
            "{:?}",
            r.unknown_reasons
        );
    }
}

/// The T-SQL of issue #514 and the PostgreSQL the converter writes for it:
/// an early exit ahead of three branches that each name a table variable
/// twice. The early exit is `RETURN`, or `GOTO` to a label at the end.
fn early_exit_before_temp_reads(goto: bool) -> Report {
    let update = "UPDATE t SET [Order] = t.Pos FROM @t t WHERE t.Selected = 1 AND EXISTS (SELECT 1 FROM @t x WHERE x.Pos < t.Pos)";
    let (leave, label) = if goto {
        ("GOTO Logging", "  Logging:\n  RETURN @rc\n")
    } else {
        ("RETURN @rc", "")
    };
    let tsql = format!(
        "CREATE PROCEDURE dbo.p @o nvarchar(10) = NULL
AS
BEGIN
  DECLARE @rc int = 0;
  DECLARE @e TABLE (Sev int);
  DECLARE @t TABLE (ID int PRIMARY KEY, Name nvarchar(100), [Order] int, Pos int, Selected bit);
  INSERT INTO @t (ID, Name, Pos, Selected) VALUES (1, N'a', 2, 1);
  IF @o NOT IN (N'A', N'B') INSERT INTO @e (Sev) VALUES (16);
  IF EXISTS (SELECT * FROM @e WHERE Sev >= 16)
  BEGIN
    SET @rc = 50000;
    {leave}
  END
  IF @o IS NULL
  BEGIN
    {update}
  END
  ELSE
  IF @o = N'A'
  BEGIN
    {update}
  END
  ELSE
  IF @o = N'B'
  BEGIN
    {update}
  END
{label}END
"
    );
    let update = "UPDATE pg_temp.tv__dbo__p__t t SET \"Order\" = t.Pos WHERE t.Selected = TRUE AND EXISTS (SELECT 1 FROM pg_temp.tv__dbo__p__t x WHERE x.Pos < t.Pos);";
    let (open, leave, close, end) = if goto {
        (
            "<<goto_logging>>\n  BEGIN",
            "EXIT goto_logging;",
            "END;",
            "return_code := COALESCE(v_rc, 0);\n  RETURN;",
        )
    } else {
        (
            "",
            "return_code := COALESCE(v_rc, 0);\n      RETURN;",
            "",
            "",
        )
    };
    let pg = format!(
        "CREATE OR REPLACE PROCEDURE p(p_o varchar(10) DEFAULT NULL, INOUT return_code integer DEFAULT NULL)
LANGUAGE plpgsql
AS $$
DECLARE
  v_rc integer;
BEGIN
  return_code := 0;
  v_rc := 0;
  DROP TABLE IF EXISTS pg_temp.tv__dbo__p__e;
  CREATE TEMP TABLE pg_temp.tv__dbo__p__e (Sev integer);
  DROP TABLE IF EXISTS pg_temp.tv__dbo__p__t;
  CREATE TEMP TABLE pg_temp.tv__dbo__p__t (ID integer PRIMARY KEY, Name varchar(100), \"Order\" integer, Pos integer, Selected boolean);
  INSERT INTO pg_temp.tv__dbo__p__t (ID, Name, Pos, Selected) VALUES (1, 'a', 2, TRUE);
  IF p_o NOT IN ('A', 'B') THEN
    INSERT INTO pg_temp.tv__dbo__p__e (Sev) VALUES (16);
  END IF;
  {open}
    IF EXISTS (SELECT * FROM pg_temp.tv__dbo__p__e WHERE Sev >= 16) THEN
      v_rc := 50000;
      {leave}
    END IF;
    IF p_o IS NULL THEN
      {update}
    ELSIF p_o = 'A' THEN
      {update}
    ELSIF p_o = 'B' THEN
      {update}
    END IF;
  {close}
  {end}
END;
$$;
"
    );
    tsql_against_pg(&tsql, &pg)
}

fn tsql_against_pg(tsql: &str, pg: &str) -> Report {
    diff(
        &Artifact::new("p.sql", Dialect::Tsql, tsql),
        &Artifact::new("p.pg.sql", Dialect::Postgres, pg),
        &Options::default(),
    )
}

fn temp_state(r: &Report) -> Vec<&sqldiff_core::Finding> {
    r.findings
        .iter()
        .filter(|f| f.rule == "txn.temp-state")
        .collect()
}

/// Issue #514: the path that returns early reads the table on neither side,
/// and the paths that read it do so on both. One spelling of a condition does
/// not prove that the two dialects decide it alike, so the finding stays, at
/// unknown, and says why.
fn assert_capped_temp_state(r: &Report) {
    let found = temp_state(r);
    assert!(!found.is_empty(), "{:#?}", r.findings);
    for f in found {
        assert_eq!(f.verdict, Verdict::Unknown, "{f:#?}");
        assert!(
            f.witness
                .contains("so there may be no input that takes both; whether the read differs"),
            "{}",
            f.witness
        );
    }
}

#[test]
fn an_early_return_beside_a_reading_path_is_an_unproven_temp_state_difference() {
    assert_capped_temp_state(&early_exit_before_temp_reads(false));
}

#[test]
fn an_early_goto_beside_a_reading_path_is_an_unproven_temp_state_difference() {
    assert_capped_temp_state(&early_exit_before_temp_reads(true));
}

/// A procedure that reads a doubly-named table variable in one branch.
fn branch_read(a_branches: &str, b_branches: &str) -> Report {
    let tsql = format!(
        "CREATE PROCEDURE dbo.p @o int
AS
BEGIN
  DECLARE @t TABLE (Pos int);
  INSERT INTO @t (Pos) VALUES (1);
{a_branches}
END
"
    );
    let pg = format!(
        "CREATE PROCEDURE p(p_o integer)
LANGUAGE plpgsql
AS $$
BEGIN
  DROP TABLE IF EXISTS pg_temp.tv__dbo__p__t;
  CREATE TEMP TABLE pg_temp.tv__dbo__p__t (Pos integer);
  INSERT INTO pg_temp.tv__dbo__p__t (Pos) VALUES (1);
{b_branches}
END;
$$;
"
    );
    tsql_against_pg(&tsql, &pg)
}

const A_READ: &str =
    "UPDATE t SET Pos = t.Pos + 1 FROM @t t WHERE EXISTS (SELECT 1 FROM @t x WHERE x.Pos < t.Pos)";
const B_READ: &str = "UPDATE pg_temp.tv__dbo__p__t t SET Pos = t.Pos + 1 WHERE EXISTS (SELECT 1 FROM pg_temp.tv__dbo__p__t x WHERE x.Pos < t.Pos);";

/// The read is made on the other branch: under the same decision one side
/// reads the table and the other does not.
#[test]
fn a_temp_read_moved_to_the_other_branch_is_reported() {
    let r = branch_read(
        &format!("  IF @o = 1\n  BEGIN\n    {A_READ}\n  END"),
        &format!("  IF p_o = 1 THEN\n  ELSE\n    {B_READ}\n  END IF;"),
    );
    assert!(!temp_state(&r).is_empty(), "{:#?}", r.findings);
}

/// A read one side makes on every path and the other only on some is
/// reported.
#[test]
fn a_temp_read_moved_out_of_its_branch_is_reported() {
    let r = branch_read(
        &format!("  IF @o = 1\n  BEGIN\n    {A_READ}\n  END"),
        &format!("  {B_READ}"),
    );
    assert!(!temp_state(&r).is_empty(), "{:#?}", r.findings);
}

/// A state difference at a doubly-named table stays a difference: a table
/// variable keeps its rows through ROLLBACK, the temporary table does not.
#[test]
fn a_rolled_back_temp_table_read_twice_is_different() {
    let tsql = format!(
        "CREATE PROCEDURE dbo.p
AS
BEGIN
  DECLARE @t TABLE (Pos int);
  BEGIN TRANSACTION;
  INSERT INTO @t (Pos) VALUES (1);
  ROLLBACK TRANSACTION;
  {A_READ};
END
"
    );
    let pg = format!(
        "CREATE PROCEDURE p()
LANGUAGE plpgsql
AS $$
BEGIN
  CREATE TEMP TABLE tv__dbo__p__t (Pos integer);
  INSERT INTO pg_temp.tv__dbo__p__t (Pos) VALUES (1);
  ROLLBACK;
  {B_READ}
END;
$$;
"
    );
    let r = tsql_against_pg(&tsql, &pg);
    assert!(
        temp_state(&r)
            .iter()
            .any(|f| f.verdict == Verdict::Different),
        "{:#?}",
        r.findings
    );
}

/// A routine whose PostgreSQL side raises `raise` in place of its sixth
/// line, ahead of a read and a write every path of the source makes.
fn after_a_raise(raise: &str) -> Report {
    let tsql = "CREATE PROCEDURE dbo.p @x int
AS
BEGIN
  SET XACT_ABORT ON;
  DECLARE @T TABLE (a int, b int);
  DECLARE @v nvarchar(20) = CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(20));
  INSERT INTO @T VALUES (1, 2);
  INSERT INTO dbo.u (a) SELECT a FROM @T;
  IF @x = 1
  BEGIN
    DELETE FROM dbo.w;
  END
END
";
    let pg = format!(
        "CREATE OR REPLACE PROCEDURE p(p_x integer)
LANGUAGE plpgsql
AS $$
DECLARE
  v_v varchar(20);
BEGIN
  DROP TABLE IF EXISTS pg_temp.tv__dbo__p__t;
  CREATE TEMP TABLE pg_temp.tv__dbo__p__t (a integer, b integer);
  {raise}
  INSERT INTO pg_temp.tv__dbo__p__t VALUES (1, 2);
  COMMIT;
  INSERT INTO u (a) SELECT a FROM pg_temp.tv__dbo__p__t;
  COMMIT;
  IF p_x = 1 THEN
    DELETE FROM w;
    COMMIT;
  END IF;
END;
$$;
"
    );
    tsql_against_pg(tsql, &pg)
}

/// The findings a behaviour scenario makes, but for those the caller's own
/// transaction alone decides.
fn behaviour(r: &Report) -> Vec<&sqldiff_core::Finding> {
    r.findings
        .iter()
        .filter(|f| {
            (f.rule.starts_with("txn.") || f.rule.starts_with("error."))
                && f.verdict != Verdict::EqualUnderAssumptions
        })
        .collect()
}

/// Issue #492: every path of the source differs from side B's one path only
/// because B stopped at the converter's placeholder.
#[test]
fn a_divergence_after_an_unconverted_statement_is_not_proven() {
    let r =
        after_a_raise("RAISE EXCEPTION 'sqldiff: statement at source line 6 was not converted';");
    let found = behaviour(&r);
    assert!(!found.is_empty(), "{:#?}", r.findings);
    for f in &found {
        assert_eq!(f.verdict, Verdict::Unknown, "{}: {}", f.rule, f.witness);
        assert!(
            f.witness
                .contains("placeholder for the statement at source line 6"),
            "{}",
            f.witness
        );
    }
    assert!(found.iter().any(|f| f.rule == "txn.temp-state"));
}

/// The same routine with an error of its own is a real difference.
#[test]
fn a_divergence_after_the_routines_own_error_stays_different() {
    let r = after_a_raise("RAISE EXCEPTION 'no product version';");
    assert!(
        behaviour(&r)
            .iter()
            .any(|f| f.rule == "txn.temp-state" && f.verdict == Verdict::Different),
        "{:#?}",
        r.findings
    );
}

/// A placeholder on one path does not cap what another path shows: the
/// temporary table is emptied by the rollback on both.
#[test]
fn a_placeholder_elsewhere_or_later_leaves_a_divergence_different() {
    let tsql = |branch: &str| {
        format!(
            "CREATE PROCEDURE dbo.p @x int
AS
BEGIN
  DECLARE @t TABLE (Pos int);
  BEGIN TRANSACTION;
  INSERT INTO @t (Pos) VALUES (1);
  ROLLBACK TRANSACTION;
{branch}
END
"
        )
    };
    let pg = |branch: &str| {
        format!(
            "CREATE PROCEDURE p(p_x integer)
LANGUAGE plpgsql
AS $$
BEGIN
  CREATE TEMP TABLE tv__dbo__p__t (Pos integer);
  INSERT INTO pg_temp.tv__dbo__p__t (Pos) VALUES (1);
  ROLLBACK;
{branch}
END;
$$;
"
        )
    };
    let refused = "RAISE EXCEPTION 'sqldiff: statement at source line 9 was not converted';";
    let different = |a: &str, b: &str| {
        let r = tsql_against_pg(&tsql(a), &pg(b));
        assert!(
            temp_state(&r)
                .iter()
                .any(|f| f.verdict == Verdict::Different),
            "{:#?}",
            r.findings
        );
    };
    // On another path.
    different(
        &format!("  IF @x = 1\n  BEGIN\n    EXEC sys.sp_x;\n  END\n  ELSE\n  BEGIN\n    {A_READ};\n  END"),
        &format!("  IF p_x = 1 THEN\n    {refused}\n  ELSE\n    {B_READ}\n  END IF;"),
    );
    // After the read that shows it.
    different(
        &format!("  {A_READ};\n  EXEC sys.sp_x;"),
        &format!("  {B_READ}\n  {refused}"),
    );
}
