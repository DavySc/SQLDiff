//! Statement shapes the engine reads since burndown S: PostgreSQL
//! `make_interval` named arguments (DATEADD), a T-SQL SELECT assigning
//! several variables, a message that is an expression, and INSERT without a
//! column list. Each has an equal pair and near misses.

use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const CATALOG_T: &str =
    "CREATE TABLE dbo.t (id int NOT NULL PRIMARY KEY, v int NULL, w nvarchar(20) NULL);";
const CATALOG_P: &str =
    "CREATE TABLE t (id integer NOT NULL PRIMARY KEY, v integer NULL, w varchar(20) NULL);";

/// A T-SQL procedure with `body`, against a PostgreSQL one with `body_p`.
/// Both declare a timestamp `@d` (datetime2(6)), a date `@dt`,
/// an int `@n`, a bigint `@b` and string `@e` (nvarchar(100)).
fn run(body: &str, body_p: &str) -> Report {
    let a = format!(
        "CREATE PROCEDURE dbo.p @id int\nAS\nBEGIN\n  SET NOCOUNT ON;\n  DECLARE @d datetime2(6);\n  DECLARE @dt date;\n  DECLARE @n int = 3;\n  DECLARE @b bigint = 4;\n  DECLARE @e nvarchar(100) = N'e';\n{body}\nEND\n"
    );
    let b = format!(
        "CREATE OR REPLACE PROCEDURE p(p_id integer)\nLANGUAGE plpgsql\nAS $$\nDECLARE\n  v_d timestamp(6);\n  v_dt date;\n  v_n integer;\n  v_b bigint;\n  v_e varchar(100);\nBEGIN\n  v_n := 3;\n  v_b := 4;\n  v_e := 'e';\n{body_p}\nEND;\n$$;\n"
    );
    let opts = Options {
        catalog_a: vec![Artifact::new("ca.sql", Dialect::Tsql, CATALOG_T)],
        catalog_b: vec![Artifact::new("cb.sql", Dialect::Postgres, CATALOG_P)],
        ..Options::default()
    };
    diff(
        &Artifact::new("a.sql", Dialect::Tsql, &a),
        &Artifact::new("b.sql", Dialect::Postgres, &b),
        &opts,
    )
}

/// The verdict and reasons of the statement under test only: the
/// declarations around it are the same in every case.
fn ids(r: &Report) -> Vec<&str> {
    r.assumptions.iter().map(|x| x.id.as_str()).collect()
}

fn equal(body: &str, body_p: &str) -> Report {
    let r = run(body, body_p);
    assert!(
        matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions),
        "{body}\n{body_p}\n{:?}\n{:#?}\n{:#?}",
        r.verdict(),
        r.findings,
        r.unknown_reasons
    );
    assert!(r.unknown_reasons.is_empty(), "{:?}", r.unknown_reasons);
    r
}

fn not_equal(body: &str, body_p: &str) -> Report {
    let r = run(body, body_p);
    assert!(
        !matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions),
        "{body}\n{body_p}\n{:?}",
        ids(&r)
    );
    r
}

#[test]
fn baseline_is_equal() {
    equal("", "");
}

#[test]
fn dateadd_against_make_interval() {
    let r = equal(
        "  SET @d = DATEADD(hour, 7, @d);",
        "  v_d := (v_d + make_interval(hours => 7));",
    );
    assert!(ids(&r).contains(&"ASM-DATEADD-RANGE"), "{:?}", ids(&r));
    equal(
        "  SET @d = DATEADD(second, @n, @d);",
        "  v_d := (v_d + make_interval(secs => v_n));",
    );
    equal(
        "  SET @d = DATEADD(mi, -5, @d);",
        "  v_d := (v_d + make_interval(mins => -5));",
    );
    // Positional and other zero amounts are the same call.
    equal(
        "  SET @d = DATEADD(day, @n, @d);",
        "  v_d := (v_d + make_interval(0, 0, 0, v_n));",
    );
    equal(
        "  SET @d = DATEADD(day, @n, @d);",
        "  v_d := (v_d + make_interval(days => v_n, secs => 0.0));",
    );
    let r = equal(
        "  SET @d = DATEADD(year, 1, @d);",
        "  v_d := (v_d + make_interval(years => 1));",
    );
    assert!(ids(&r).contains(&"ASM-DATEADD-YEAR-END"), "{:?}", ids(&r));
    // Another amount, field or operand.
    not_equal(
        "  SET @d = DATEADD(hour, 7, @d);",
        "  v_d := (v_d + make_interval(hours => 8));",
    );
    not_equal(
        "  SET @d = DATEADD(hour, 7, @d);",
        "  v_d := (v_d + make_interval(mins => 7));",
    );
    not_equal(
        "  SET @d = DATEADD(hour, 7, @d);",
        "  v_d := (v_d + make_interval(hours => 7, mins => 1));",
    );
    not_equal(
        "  SET @d = DATEADD(day, @n, @d);",
        "  v_d := (v_d + make_interval(0, 0, 0, 0, v_n));",
    );
    // A name make_interval does not have, a repeated one, and a positional
    // argument after a named one fail in PostgreSQL.
    for bad in [
        "make_interval(hour => 7)",
        "make_interval(hours => 7, hours => 7)",
        "make_interval(hours => 7, 0)",
    ] {
        not_equal(
            "  SET @d = DATEADD(hour, 7, @d);",
            &format!("  v_d := (v_d + {bad});"),
        );
    }
    // T-SQL truncates a bigint or decimal amount to int (or fails), PostgreSQL
    // keeps a fraction of seconds.
    not_equal(
        "  SET @d = DATEADD(second, @b, @d);",
        "  v_d := (v_d + make_interval(secs => v_b));",
    );
}

#[test]
fn dateadd_on_a_date() {
    equal("  SET @dt = DATEADD(day, 1, @dt);", "  v_dt := (v_dt + 1);");
    equal(
        "  SET @dt = DATEADD(dd, @n, @dt);",
        "  v_dt := (v_dt + v_n);",
    );
    equal(
        "  SET @dt = DATEADD(week, 2, @dt);",
        "  v_dt := (v_dt + 14);",
    );
    equal(
        "  SET @dt = DATEADD(month, @n, @dt);",
        "  v_dt := (v_dt + make_interval(months => v_n))::date;",
    );
    not_equal("  SET @dt = DATEADD(day, 1, @dt);", "  v_dt := (v_dt + 2);");
    not_equal(
        "  SET @dt = DATEADD(week, 2, @dt);",
        "  v_dt := (v_dt + 2);",
    );
    not_equal(
        "  SET @dt = DATEADD(dd, @b, @dt);",
        "  v_dt := (v_dt + v_b);",
    );
    not_equal(
        "  SET @dt = DATEADD(month, @n, @dt);",
        "  v_dt := (v_dt + make_interval(days => v_n))::date;",
    );
}

/// The PL/pgSQL block the conversion writes for a SELECT assigning `pairs`
/// (variable, column) from `query`'s columns `sqldiff_c1`, ….
fn loop_block(query: &str, pairs: &[(&str, &str)]) -> String {
    let body: String = pairs
        .iter()
        .map(|(v, c)| format!("    {v} := sqldiff_r.{c};\n"))
        .collect();
    format!("  DECLARE\n  sqldiff_r record;\n  BEGIN\n  FOR sqldiff_r IN {query} LOOP\n{body}  END LOOP;\n  END;")
}

#[test]
fn select_assigning_several_variables() {
    let tsql = "  SELECT @n = v, @e = w FROM dbo.t WHERE id = @id;";
    let q = "SELECT v AS sqldiff_c1, w AS sqldiff_c2 FROM t WHERE id = p_id";
    equal(
        tsql,
        &loop_block(q, &[("v_n", "sqldiff_c1"), ("v_e", "sqldiff_c2")]),
    );
    // The order of the assignments in the loop does not matter.
    equal(
        tsql,
        &loop_block(q, &[("v_e", "sqldiff_c2"), ("v_n", "sqldiff_c1")]),
    );
    // Another query (TOP 1 without a unique order keeps "some" row on both).
    equal(
        "  SELECT TOP 1 @n = v, @e = w FROM dbo.t ORDER BY id DESC;",
        &loop_block(
            "SELECT v AS sqldiff_c1, w AS sqldiff_c2 FROM t ORDER BY id DESC LIMIT 1",
            &[("v_n", "sqldiff_c1"), ("v_e", "sqldiff_c2")],
        ),
    );
    // Values swapped between the variables, another filter.
    not_equal(
        tsql,
        &loop_block(q, &[("v_n", "sqldiff_c2"), ("v_e", "sqldiff_c1")]),
    );
    not_equal(
        tsql,
        &loop_block(
            "SELECT v AS sqldiff_c1, w AS sqldiff_c2 FROM t WHERE id = 1",
            &[("v_n", "sqldiff_c1"), ("v_e", "sqldiff_c2")],
        ),
    );
    // A T-SQL item that reads a variable the SELECT assigns depends on the
    // order T-SQL assigns in, and a variable assigned twice: not compared.
    not_equal(
        "  SELECT @n = v, @e = @e + w FROM dbo.t WHERE id = @id;",
        &loop_block(
            "SELECT v AS sqldiff_c1, v_e || w AS sqldiff_c2 FROM t WHERE id = p_id",
            &[("v_n", "sqldiff_c1"), ("v_e", "sqldiff_c2")],
        ),
    );
    not_equal(
        "  SELECT @n = v, @n = id FROM dbo.t WHERE id = @id;",
        &loop_block(
            "SELECT v AS sqldiff_c1, id AS sqldiff_c2 FROM t WHERE id = p_id",
            &[("v_n", "sqldiff_c2")],
        ),
    );
}

#[test]
fn a_message_that_is_an_expression() {
    equal(
        "  PRINT @e + N' done';",
        "  RAISE NOTICE '%', COALESCE(v_e || ' done', '');",
    );
    equal(
        "  PRINT @e;",
        "  RAISE NOTICE '%', COALESCE(CAST(v_e AS text), '');",
    );
    equal(
        "  PRINT @n;",
        "  RAISE NOTICE '%', COALESCE(CAST(v_n AS text), '');",
    );
    // PostgreSQL shows NULL as <NULL>, PRINT as an empty line.
    not_equal("  PRINT @e;", "  RAISE NOTICE '%', v_e;");
    not_equal(
        "  PRINT @e;",
        "  RAISE NOTICE '%', COALESCE(v_e, '(null)');",
    );
    // Another value, or a value with another text.
    not_equal(
        "  PRINT @e;",
        "  RAISE NOTICE '%', COALESCE(v_e || 'x', '');",
    );
    not_equal(
        "  PRINT @d;",
        "  RAISE NOTICE '%', COALESCE(CAST(v_d AS text), '');",
    );
    // PRINT cuts a message after 4,000 characters (nvarchar).
    not_equal(
        "  PRINT CAST(@e AS nvarchar(max));",
        "  RAISE NOTICE '%', COALESCE(CAST(v_e AS text), '');",
    );
    // A message an error does not match.
    not_equal(
        "  PRINT @e;",
        "  RAISE EXCEPTION '%', COALESCE(v_e, '') USING ERRCODE = 'P0001';",
    );
}

#[test]
fn insert_without_a_column_list() {
    equal(
        "  INSERT INTO dbo.t VALUES (@id, 2, N'x');",
        "  INSERT INTO t VALUES (p_id, 2, 'x');",
    );
    equal(
        "  INSERT INTO dbo.t VALUES (@id, 2, N'x');",
        "  INSERT INTO t (id, v, w) VALUES (p_id, 2, 'x');",
    );
    equal(
        "  INSERT INTO dbo.t SELECT id, v, w FROM dbo.t WHERE id = 1;",
        "  INSERT INTO t (id, v, w) SELECT id, v, w FROM t WHERE id = 1;",
    );
    // The values go to the columns in the table's order.
    not_equal(
        "  INSERT INTO dbo.t VALUES (@id, 2, N'x');",
        "  INSERT INTO t (id, w, v) VALUES (p_id, 2, 'x');",
    );
    // PostgreSQL fills the leading columns of a shorter row; T-SQL refuses it.
    not_equal(
        "  INSERT INTO dbo.t VALUES (@id, 2);",
        "  INSERT INTO t VALUES (p_id, 2);",
    );
    // T-SQL leaves an identity column out of the list, PostgreSQL does not.
    not_equal(
        "  INSERT INTO dbo.u VALUES (2);",
        "  INSERT INTO u (v) VALUES (2);",
    );
}

#[test]
fn insert_without_a_column_list_into_a_table_variable() {
    let tsql = "  DECLARE @s TABLE (street nvarchar(20), n int);\n  INSERT INTO @s VALUES (N'Elm', 1), (N'Oak', 2);";
    let pg = |cols: &str, insert: &str| {
        format!("  DROP TABLE IF EXISTS pg_temp.tv__dbo__p__s;\n  CREATE TEMP TABLE pg_temp.tv__dbo__p__s ({cols});\n  {insert}")
    };
    equal(
        tsql,
        &pg(
            "street varchar(20), n integer",
            "INSERT INTO pg_temp.tv__dbo__p__s VALUES ('Elm', 1), ('Oak', 2);",
        ),
    );
    // The columns in another order take other values.
    not_equal(
        tsql,
        &pg(
            "n integer, street varchar(20)",
            "INSERT INTO pg_temp.tv__dbo__p__s (street, n) VALUES (2, 'Elm'), (1, 'Oak');",
        ),
    );
    not_equal(
        tsql,
        &pg(
            "street varchar(20), n integer",
            "INSERT INTO pg_temp.tv__dbo__p__s VALUES ('Elm', 2), ('Oak', 1);",
        ),
    );
}

/// T-SQL DATEADD truncates a non-integer number toward zero (SQL Server 2022,
/// decimal and float, both signs: eval/builtins/2026-11-02-dateadd); the
/// converter writes `trunc(x)::integer`. Rounding it, or dropping the
/// truncation, is not the same call.
#[test]
fn dateadd_truncates_a_fractional_number() {
    equal(
        "  SET @d = DATEADD(minute, @n * 1.5, @d);",
        "  v_d := (v_d + make_interval(mins => trunc(v_n * 1.5)::integer));",
    );
    equal(
        "  SET @d = DATEADD(second, -2.7, @d);",
        "  v_d := (v_d + make_interval(secs => trunc(-2.7)::integer));",
    );
    equal(
        "  SET @d = DATEADD(hour, CEILING(@n * 0.4), @d);",
        "  v_d := (v_d + make_interval(hours => trunc(CEILING(v_n * 0.4))::integer));",
    );
    // PostgreSQL's integer cast rounds; make_interval keeps a fraction.
    not_equal(
        "  SET @d = DATEADD(minute, @n * 1.5, @d);",
        "  v_d := (v_d + make_interval(mins => (v_n * 1.5)::integer));",
    );
    not_equal(
        "  SET @d = DATEADD(minute, @n * 1.5, @d);",
        "  v_d := (v_d + make_interval(mins => round(v_n * 1.5)::integer));",
    );
    not_equal(
        "  SET @d = DATEADD(second, @n * 1.5, @d);",
        "  v_d := (v_d + make_interval(secs => v_n * 1.5));",
    );
}

/// `RAND() * n` and what the samples build on it: a random double times an
/// integer is the same product on both sides, and CEILING or FLOOR of it is
/// a whole number an integer variable takes unchanged. Without them the
/// integer variable gets the product truncated in T-SQL and rounded in
/// PostgreSQL.
#[test]
fn a_random_number_scaled_to_an_integer() {
    let seen = |a: &str, b: &str| {
        (
            format!(
                "  SET XACT_ABORT ON;\n  SET @n = {a};\n  UPDATE dbo.t SET v = @n WHERE id = @id;"
            ),
            format!("  v_n := {b};\n  UPDATE t SET v = v_n WHERE id = p_id;"),
        )
    };
    for (a, b) in [
        ("CEILING(RAND() * 30)", "CEILING(random() * 30)"),
        (
            "CEILING(RAND() * 30) * 100 + 1000",
            "CEILING(random() * 30) * 100 + 1000",
        ),
        (
            "@n * (1 + FLOOR(RAND() * 10))",
            "v_n * (1 + FLOOR(random() * 10))",
        ),
        ("5 - CEILING(RAND() * @b)", "5 - CEILING(random() * v_b)"),
    ] {
        let (a, b) = seen(a, b);
        let r = equal(&a, &b);
        assert!(ids(&r).contains(&"ASM-RANDOM-FRESH"), "{:?}", ids(&r));
    }
    for (a, b) in [
        ("RAND() * 30", "random() * 30"),
        ("CEILING(RAND() * 30)", "CEILING(random() * 31)"),
        ("CEILING(RAND() * 30)", "FLOOR(random() * 30)"),
        ("CEILING(RAND() * 0.5)", "CEILING(random() * 0.5)"),
        ("CEILING(RAND() / 3)", "CEILING(random() / 3)"),
    ] {
        let (a, b) = seen(a, b);
        not_equal(&a, &b);
    }
}

/// ORDER BY NEWID() against ORDER BY gen_random_uuid(): a fresh value per
/// row on both sides, so the same random order under `ASM-RANDOM-FRESH`,
/// although a uniqueidentifier and a uuid order differently
/// (eval/builtins/2026-12-22-order-by-newid). Only the call itself as the
/// key: in the other direction, behind a cast, or against another random
/// function the two sorts stay apart.
#[test]
fn a_sort_by_a_fresh_uuid_is_the_same_random_order() {
    let seen = |a: &str, b: &str| {
        (
            format!("  SET XACT_ABORT ON;\n  {a};\n  UPDATE dbo.t SET v = @n WHERE id = @id;"),
            format!("  {b};\n  UPDATE t SET v = v_n WHERE id = p_id;"),
        )
    };
    for (a, b) in [
        (
            "SET @n = (SELECT TOP 1 v FROM dbo.t ORDER BY NEWID())",
            "v_n := (SELECT v FROM t ORDER BY gen_random_uuid() LIMIT 1)",
        ),
        (
            "SET @n = (SELECT TOP 1 v FROM dbo.t WHERE id > @id ORDER BY NEWID() DESC)",
            "v_n := (SELECT v FROM t WHERE id > p_id ORDER BY gen_random_uuid() DESC LIMIT 1)",
        ),
    ] {
        let (a, b) = seen(a, b);
        let r = equal(&a, &b);
        assert!(ids(&r).contains(&"ASM-RANDOM-FRESH"), "{:?}", ids(&r));
    }
    for (a, b) in [
        (
            "SET @n = (SELECT TOP 1 v FROM dbo.t ORDER BY NEWID())",
            "v_n := (SELECT v FROM t ORDER BY gen_random_uuid() DESC LIMIT 1)",
        ),
        (
            "SET @n = (SELECT TOP 1 v FROM dbo.t ORDER BY NEWID())",
            "v_n := (SELECT v FROM t ORDER BY random() LIMIT 1)",
        ),
        (
            "SET @n = (SELECT TOP 1 v FROM dbo.t ORDER BY NEWID())",
            "v_n := (SELECT v FROM t ORDER BY gen_random_uuid(), v LIMIT 1)",
        ),
        (
            "SET @n = (SELECT TOP 1 v FROM dbo.t ORDER BY CAST(NEWID() AS uniqueidentifier))",
            "v_n := (SELECT v FROM t ORDER BY CAST(gen_random_uuid() AS uuid) LIMIT 1)",
        ),
        (
            "SET @n = (SELECT TOP 1 v FROM dbo.t ORDER BY NEWID())",
            "v_n := (SELECT v FROM t ORDER BY id LIMIT 1)",
        ),
    ] {
        let (a, b) = seen(a, b);
        not_equal(&a, &b);
    }
    // Another call without arguments is not a fresh value: a user function
    // that returns a string sorts by each side's collation.
    let fa = "CREATE FUNCTION dbo.f() RETURNS nvarchar(20) AS BEGIN RETURN N'a'; END;";
    let fb =
        "CREATE FUNCTION f() RETURNS varchar(20) LANGUAGE sql AS $$ SELECT 'a'::varchar(20) $$;";
    let opts = Options {
        catalog_a: vec![Artifact::new(
            "ca.sql",
            Dialect::Tsql,
            format!("{CATALOG_T}\nGO\n{fa}"),
        )],
        catalog_b: vec![Artifact::new(
            "cb.sql",
            Dialect::Postgres,
            format!("{CATALOG_P}\n{fb}"),
        )],
        ..Options::default()
    };
    let r = diff(
        &Artifact::new("a.sql", Dialect::Tsql, "CREATE PROCEDURE dbo.p @id int\nAS\nBEGIN\n  SET NOCOUNT ON;\n  SET XACT_ABORT ON;\n  DECLARE @n int;\n  SET @n = (SELECT TOP 1 v FROM dbo.t ORDER BY dbo.f(), id);\n  UPDATE dbo.t SET v = @n WHERE id = @id;\nEND\n"),
        &Artifact::new("b.sql", Dialect::Postgres, "CREATE OR REPLACE PROCEDURE p(p_id integer)\nLANGUAGE plpgsql\nAS $$\nDECLARE\n  v_n integer;\nBEGIN\n  v_n := (SELECT v FROM t ORDER BY f(), id LIMIT 1);\n  UPDATE t SET v = v_n WHERE id = p_id;\nEND;\n$$;\n"),
        &opts,
    );
    assert!(
        !matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions),
        "{:?}",
        ids(&r)
    );
}

/// A string literal compared with a date/time variable converts to the
/// variable's declared type, as it does against a column of that type
/// (SQL Server 2022 and PostgreSQL 18 both read '20220101' as that day).
/// Against an expression the type may be another (DATEADD of a string is a
/// datetime), so only a variable or parameter takes this rule.
#[test]
fn a_date_literal_against_a_timestamp_variable() {
    let test = |a: &str, b: &str| {
        (
            format!("  SET XACT_ABORT ON;\n  IF {a}\n    UPDATE dbo.t SET v = 1 WHERE id = @id;"),
            format!("  IF {b} THEN\n    UPDATE t SET v = 1 WHERE id = p_id;\n  END IF;"),
        )
    };
    for (a, b) in [
        ("@d >= '20220101'", "v_d >= '20220101'"),
        ("'20220101' <= @d", "'20220101' <= v_d"),
        ("@d = '2022-01-01 10:00:00'", "v_d = '2022-01-01 10:00:00'"),
    ] {
        let (a, b) = test(a, b);
        equal(&a, &b);
    }
    for (a, b) in [
        ("@d >= '20220101'", "v_d >= '20220102'"),
        ("@d >= '20220101'", "v_d > '20220101'"),
        // Not a date in either: left as each dialect's own conversion.
        ("@d >= 'soon'", "v_d >= 'soon'"),
        (
            "DATEADD(day, 1, @d) >= '20220101'",
            "(v_d + make_interval(days => 1)) >= '20220101'",
        ),
    ] {
        let (a, b) = test(a, b);
        not_equal(&a, &b);
    }
}

/// The same against a parameter of T-SQL datetime or smalldatetime, which
/// read a literal their own way: milliseconds round to 1/300 s and seconds
/// to minutes, where PostgreSQL's timestamp(3) and timestamp(0) parameters
/// compare the literal as written. Only a literal both read alike is equal.
#[test]
fn a_date_literal_against_a_datetime_parameter() {
    let run = |ms: &str, pg: &str, lit: &str| {
        let a = format!(
            "CREATE PROCEDURE dbo.p @id int, @o {ms}\nAS\nBEGIN\n  SET XACT_ABORT ON;\n  IF @o >= {lit}\n    UPDATE dbo.t SET v = 1 WHERE id = @id;\nEND\n"
        );
        let b = format!(
            "CREATE OR REPLACE PROCEDURE p(p_id integer, p_o {pg})\nLANGUAGE plpgsql\nAS $$\nBEGIN\n  IF p_o >= {lit} THEN\n    UPDATE t SET v = 1 WHERE id = p_id;\n  END IF;\nEND;\n$$;\n"
        );
        let opts = Options {
            catalog_a: vec![Artifact::new("ca.sql", Dialect::Tsql, CATALOG_T)],
            catalog_b: vec![Artifact::new("cb.sql", Dialect::Postgres, CATALOG_P)],
            ..Options::default()
        };
        let r = diff(
            &Artifact::new("a.sql", Dialect::Tsql, &a),
            &Artifact::new("b.sql", Dialect::Postgres, &b),
            &opts,
        );
        matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions)
    };
    assert!(run("datetime", "timestamp(3)", "'20220101'"));
    assert!(run("smalldatetime", "timestamp(0)", "'20220101'"));
    assert!(run(
        "datetime2(3)",
        "timestamp(3)",
        "'2022-01-01 10:00:00.123'"
    ));
    // .123 is .123333… in datetime.
    assert!(!run(
        "datetime",
        "timestamp(3)",
        "'2022-01-01 10:00:00.123'"
    ));
    // 10:00:31 is 10:01 in smalldatetime.
    assert!(!run(
        "smalldatetime",
        "timestamp(0)",
        "'2022-01-01 10:00:31'"
    ));
    // SQL Server reads seven digits, PostgreSQL rounds to six.
    assert!(!run(
        "datetime2(7)",
        "timestamp",
        "'2022-01-01 10:00:00.1234567'"
    ));
}
