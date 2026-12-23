//! A column the two catalogs type differently is not the same column value,
//! however alike the statements read it (issue #528): the statement is shown
//! equivalent only where the table comparison would show the two column
//! types to store the same values, under the assumption it names.

use sqldiff_core::equiv::compare::ci_collation_scope;
use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

/// Runs `a` (T-SQL) against `b` (PostgreSQL) with one column `Mix` of the
/// given types, next to a key, a datetime2(3) `T` and an int `N`.
fn run(ms: &str, pg: &str, a: &str, b: &str) -> Report {
    let ms = format!(
        "CREATE TABLE dbo.M (Id int NOT NULL PRIMARY KEY, Mix {ms} NULL, T datetime2(3) NULL, N int NULL);\n\
         CREATE TABLE dbo.L (Id int NOT NULL, W int NULL);"
    );
    let pg = format!(
        "CREATE TABLE M (Id integer NOT NULL PRIMARY KEY, Mix {pg} NULL, T timestamp(3) NULL, N integer NULL);\n\
         CREATE TABLE L (Id integer NOT NULL, W integer NULL);"
    );
    let opts = Options {
        catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, &ms)],
        catalog_b: vec![Artifact::new("catalog.sql", Dialect::Postgres, &pg)],
        ..Options::default()
    };
    diff(
        &Artifact::new("a.sql", Dialect::Tsql, a),
        &Artifact::new("b.sql", Dialect::Postgres, b),
        &opts,
    )
}

fn equal(r: &Report) -> bool {
    matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions)
}

/// The statement is not shown equivalent, and the reason names the column
/// and both types.
#[track_caller]
fn not_proven(ms: &str, pg: &str, a: &str, b: &str) {
    let r = run(ms, pg, a, b);
    assert!(!equal(&r), "{ms}/{pg}: equal\n  {a}\n  {b}");
    let said: Vec<String> = r
        .findings
        .iter()
        .map(|f| f.witness.clone())
        .chain(r.unknown_reasons.iter().cloned())
        .collect();
    let types = |s: &String| {
        s.to_lowercase().contains(&format!(
            "column m.mix is {} in sql server and {} in postgresql",
            ms.to_lowercase(),
            pg.to_lowercase()
        ))
    };
    assert!(said.iter().any(types), "{ms}/{pg}: {said:?}\n  {a}\n  {b}");
}

#[track_caller]
fn shown_equal(ms: &str, pg: &str, a: &str, b: &str) -> Report {
    let r = run(ms, pg, a, b);
    assert!(
        equal(&r),
        "{ms}/{pg}: {:?} {:?} {:?}\n  {a}\n  {b}",
        r.verdict(),
        r.findings.iter().map(|f| &f.witness).collect::<Vec<_>>(),
        r.unknown_reasons
    );
    r
}

const SELECT: (&str, &str) = ("SELECT Mix FROM dbo.M;", "SELECT Mix FROM M;");

const MISMATCHED: &[(&str, &str)] = &[
    ("datetime", "date"),
    ("date", "timestamp(3)"),
    // The other direction of int/bigint is below.
    ("bigint", "integer"),
    ("varchar(10)", "varchar(5)"),
    ("decimal(10, 2)", "numeric(10, 4)"),
    ("decimal(10, 4)", "numeric(10, 2)"),
    ("datetime2(7)", "timestamp(0)"),
    ("smalldatetime", "timestamp(0)"),
    ("bit", "integer"),
    ("float", "real"),
    ("char(5)", "varchar(5)"),
    // Types the table comparison does not compare.
    ("xml", "text"),
    // A user type against anything but the type of its name.
    ("Name", "varchar(50)"),
    ("Name", "Flag"),
    // T-SQL `timestamp` is rowversion.
    ("timestamp", "timestamp(6)"),
];

#[test]
fn mismatched_column_types_are_not_shown_equal() {
    let _ci = ci_collation_scope(true);
    for (ms, pg) in MISMATCHED {
        not_proven(ms, pg, SELECT.0, SELECT.1);
    }
}

#[test]
fn accepted_column_types_stay_equal() {
    let _ci = ci_collation_scope(true);
    for (ms, pg) in [
        ("int", "integer"),
        // The table comparison accepts a wider PostgreSQL column
        // (ASM-COLUMN-RANGE); a read is judged the same way.
        ("int", "bigint"),
        ("varchar(10)", "varchar(10)"),
        ("nvarchar(10)", "varchar(10)"),
        ("sysname", "varchar(128)"),
        ("bit", "boolean"),
        ("decimal(10, 2)", "numeric(10, 2)"),
        ("money", "numeric(19, 4)"),
        ("datetime", "timestamp(3)"),
        ("datetime2(3)", "timestamp(3)"),
        ("datetime2(7)", "timestamp(6)"),
        ("date", "date"),
        ("uniqueidentifier", "uuid"),
        ("tinyint", "smallint"),
        ("int", "serial"),
        // Types the table comparison does not read, as the converter maps
        // them.
        ("ntext", "text"),
        ("xml", "xml"),
        // An alias type and the domain the converter makes of it: the
        // table comparison reads neither.
        ("Name", "\"Name\""),
        ("dbo.Flag", "Flag"),
    ] {
        shown_equal(ms, pg, SELECT.0, SELECT.1);
    }
}

/// `datetime` against `timestamp(3)` is equal only in a conversion check: in
/// a diff the table comparison calls it a difference, and so a read of the
/// column is not shown equal either.
#[test]
fn a_diff_judges_column_types_as_its_table_comparison_does() {
    not_proven("datetime", "timestamp(3)", SELECT.0, SELECT.1);
    shown_equal("datetime2(3)", "timestamp(3)", SELECT.0, SELECT.1);
}

#[test]
fn every_way_of_reading_or_writing_the_column() {
    let _ci = ci_collation_scope(true);
    let cases = [
        // The reported DATEDIFF, as the converter writes it.
        (
            "SELECT DATEDIFF(day, Mix, T) AS x FROM dbo.M;",
            "SELECT ((T)::date - (Mix)::date) AS x FROM M;",
        ),
        ("SELECT m.Mix FROM dbo.M AS m;", "SELECT m.Mix FROM M AS m;"),
        ("SELECT * FROM dbo.M;", "SELECT * FROM M;"),
        (
            "SELECT Id FROM dbo.M WHERE Mix IS NULL;",
            "SELECT Id FROM M WHERE Mix IS NULL;",
        ),
        (
            "SELECT a.Id FROM dbo.M AS a JOIN dbo.M AS b ON a.Mix = b.Mix;",
            "SELECT a.Id FROM M AS a JOIN M AS b ON a.Mix = b.Mix;",
        ),
        (
            "SELECT COUNT(*) AS n FROM dbo.M GROUP BY Mix;",
            "SELECT COUNT(*) AS n FROM M GROUP BY Mix;",
        ),
        (
            "SELECT Id FROM dbo.M ORDER BY Mix, Id;",
            "SELECT Id FROM M ORDER BY Mix NULLS FIRST, Id;",
        ),
        (
            "SELECT COUNT(Mix) AS n FROM dbo.M;",
            "SELECT COUNT(Mix) AS n FROM M;",
        ),
        (
            "SELECT COALESCE(Mix, Mix) AS x FROM dbo.M;",
            "SELECT COALESCE(Mix, Mix) AS x FROM M;",
        ),
        (
            "SELECT d.x FROM (SELECT Mix AS x FROM dbo.M) AS d;",
            "SELECT d.x FROM (SELECT Mix AS x FROM M) AS d;",
        ),
        (
            "WITH c AS (SELECT Mix FROM dbo.M) SELECT Mix FROM c;",
            "WITH c AS (SELECT Mix FROM M) SELECT Mix FROM c;",
        ),
        (
            "CREATE VIEW dbo.V AS SELECT Id, Mix FROM dbo.M;",
            "CREATE VIEW V AS SELECT Id, Mix FROM M;",
        ),
        (
            "INSERT INTO dbo.M (Id, Mix) VALUES (1, NULL);",
            "INSERT INTO M (Id, Mix) VALUES (1, NULL);",
        ),
        (
            "INSERT INTO dbo.M VALUES (1, NULL, NULL, NULL);",
            "INSERT INTO M VALUES (1, NULL, NULL, NULL);",
        ),
        (
            "UPDATE dbo.M SET Mix = NULL WHERE Id = 1;",
            "UPDATE M SET Mix = NULL WHERE Id = 1;",
        ),
        (
            "DELETE FROM dbo.M WHERE Mix IS NULL;",
            "DELETE FROM M WHERE Mix IS NULL;",
        ),
    ];
    for (a, b) in cases {
        // The same statements are equal when the types agree, so it is the
        // types that decide.
        shown_equal("date", "date", a, b);
        not_proven("datetime", "date", a, b);
    }
}

#[test]
fn a_column_one_catalog_types_is_left_as_before() {
    let _ci = ci_collation_scope(true);
    let ms = "CREATE TABLE dbo.M (Id int NOT NULL PRIMARY KEY, Mix datetime NULL);";
    let opts = Options {
        catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, ms)],
        ..Options::default()
    };
    let r = diff(
        &Artifact::new("a.sql", Dialect::Tsql, SELECT.0),
        &Artifact::new("b.sql", Dialect::Postgres, SELECT.1),
        &opts,
    );
    assert!(equal(&r), "{:?}", r.unknown_reasons);
}

/// A statement that does not touch the mismatched column is not affected.
#[test]
fn other_columns_of_the_table_stay_equal() {
    let _ci = ci_collation_scope(true);
    shown_equal(
        "datetime",
        "date",
        "SELECT Id, T, N FROM dbo.M WHERE N = 1;",
        "SELECT Id, T, N FROM M WHERE N = 1;",
    );
}

/// Conditions of control flow, assignments in routines
/// and a trigger's row images.
#[test]
fn routines_and_triggers() {
    let _ci = ci_collation_scope(true);
    let proc = |body: &str| {
        format!("CREATE PROCEDURE dbo.p @o int OUTPUT\nAS\nBEGIN\n  SET NOCOUNT ON;\n  SET XACT_ABORT ON;\n{body}\nEND\n")
    };
    let func = |body: &str| {
        format!("CREATE PROCEDURE p(INOUT p_o integer DEFAULT NULL) LANGUAGE plpgsql AS $$\nBEGIN\n{body}\nEND;\n$$;\n")
    };
    let cases = [
        (
            proc("  IF EXISTS (SELECT 1 FROM dbo.M WHERE Mix IS NULL) SET @o = 1;"),
            func("  IF EXISTS (SELECT 1 FROM M WHERE Mix IS NULL) THEN p_o := 1; END IF;"),
        ),
        (
            proc("  SET @o = (SELECT COUNT(Mix) FROM dbo.M);"),
            func("  p_o := (SELECT COUNT(Mix) FROM M);"),
        ),
    ];
    for (a, b) in &cases {
        shown_equal("date", "date", a, b);
        not_proven("datetime", "date", a, b);
    }
    let ms = "CREATE TRIGGER dbo.tr ON dbo.M AFTER INSERT AS\nBEGIN\n  SET NOCOUNT ON;\n  INSERT INTO dbo.L (Id, W) SELECT Id, CASE WHEN Mix IS NULL THEN 1 ELSE 0 END FROM inserted;\nEND;\n";
    let pg = "CREATE FUNCTION tr_fn() RETURNS trigger LANGUAGE plpgsql AS $$\nBEGIN\n  INSERT INTO L (Id, W) SELECT Id, CASE WHEN Mix IS NULL THEN 1 ELSE 0 END FROM inserted;\n  RETURN NULL;\nEND;\n$$;\nCREATE TRIGGER tr AFTER INSERT ON M REFERENCING NEW TABLE AS inserted FOR EACH STATEMENT EXECUTE FUNCTION tr_fn();\n";
    shown_equal("date", "date", ms, pg);
    let r = run("datetime", "date", ms, pg);
    assert!(!equal(&r));
    assert!(
        r.findings
            .iter()
            .map(|f| &f.witness)
            .chain(&r.unknown_reasons)
            .any(|s| s.contains("is datetime in SQL Server and date in PostgreSQL")),
        "{:?} {:?}",
        r.findings,
        r.unknown_reasons
    );
}

/// Issue #529: whatever reads a `datetime2(7)` or `time(7)` column that
/// PostgreSQL keeps with 6 digits rests on ASM-FRACTIONAL-SECONDS, and says
/// so.
#[test]
fn seven_digits_against_six_names_the_assumption() {
    let _ci = ci_collation_scope(true);
    let named = |r: &Report| {
        r.assumptions
            .iter()
            .any(|a| a.id == "ASM-FRACTIONAL-SECONDS")
    };
    let datediff = (
        "SELECT DATEDIFF(day, Mix, T) AS x FROM dbo.M;",
        "SELECT ((T)::date - (Mix)::date) AS x FROM M;",
    );
    for (a, b) in [
        datediff,
        SELECT,
        (
            "SELECT Id FROM dbo.M WHERE Mix IS NULL;",
            "SELECT Id FROM M WHERE Mix IS NULL;",
        ),
        (
            "UPDATE dbo.M SET Mix = NULL WHERE Id = 1;",
            "UPDATE M SET Mix = NULL WHERE Id = 1;",
        ),
    ] {
        let r = shown_equal("datetime2(7)", "timestamp(6)", a, b);
        assert!(named(&r), "{a}: {:?}", r.assumptions);
        // Without a 7th digit there is nothing to assume.
        let r = shown_equal("datetime2(6)", "timestamp(6)", a, b);
        assert!(!named(&r), "{a}: {:?}", r.assumptions);
    }
    let r = shown_equal("time(7)", "time(6)", SELECT.0, SELECT.1);
    assert!(named(&r), "{:?}", r.assumptions);
    // A statement that does not touch the column does not rest on it.
    let r = shown_equal(
        "datetime2(7)",
        "timestamp(6)",
        "SELECT Id, N FROM dbo.M;",
        "SELECT Id, N FROM M;",
    );
    assert!(!named(&r), "{:?}", r.assumptions);
}

/// A diff does not grant the assumption: the table comparison calls the pair
/// a difference there, and a read of the column is not shown equal.
#[test]
fn seven_digits_against_six_is_not_proven_in_a_diff() {
    not_proven("datetime2(7)", "timestamp(6)", SELECT.0, SELECT.1);
    not_proven("time(7)", "time(6)", SELECT.0, SELECT.1);
}

/// The same gap for `datetime` against `timestamp(3)`: whatever reads the
/// column in a conversion check rests on ASM-DATETIME-TICK, and says so.
#[test]
fn datetime_against_timestamp_3_names_the_assumption() {
    let _ci = ci_collation_scope(true);
    let named = |r: &Report| r.assumptions.iter().any(|a| a.id == "ASM-DATETIME-TICK");
    for (a, b) in [
        SELECT,
        (
            "SELECT DATEDIFF(day, Mix, T) AS x FROM dbo.M;",
            "SELECT ((T)::date - (Mix)::date) AS x FROM M;",
        ),
        (
            "SELECT Id FROM dbo.M WHERE Mix IS NULL;",
            "SELECT Id FROM M WHERE Mix IS NULL;",
        ),
        (
            "UPDATE dbo.M SET Mix = NULL WHERE Id = 1;",
            "UPDATE M SET Mix = NULL WHERE Id = 1;",
        ),
    ] {
        let r = shown_equal("datetime", "timestamp(3)", a, b);
        assert!(named(&r), "{a}: {:?}", r.assumptions);
        // datetime2(3) has no ticks: nothing to assume.
        let r = shown_equal("datetime2(3)", "timestamp(3)", a, b);
        assert!(!named(&r), "{a}: {:?}", r.assumptions);
    }
    // A statement that does not touch the column does not rest on it.
    let r = shown_equal(
        "datetime",
        "timestamp(3)",
        "SELECT Id, N FROM dbo.M;",
        "SELECT Id, N FROM M;",
    );
    assert!(!named(&r), "{:?}", r.assumptions);
}

/// Issue #536: a `datetime2(7)` or `time(7)` parameter or return value is a
/// 6-digit one in PostgreSQL, so it names ASM-FRACTIONAL-SECONDS in a
/// conversion check and is not shown equal in a diff. A column pair is not
/// what says so: the statements touch no such column.
#[test]
fn seven_digit_parameters_and_returns() {
    let proc = |t: &str, body: &str| {
        format!("CREATE PROCEDURE dbo.p @p {t}\nAS\nBEGIN\n  SET NOCOUNT ON;\n  SET XACT_ABORT ON;\n  {body}\nEND\n")
    };
    let pg = |t: &str, body: &str| {
        format!("CREATE PROCEDURE p(p_p {t}) LANGUAGE plpgsql AS $$\nBEGIN\n  {body}\nEND;\n$$;\n")
    };
    let at =
        |v: &str| format!("EXTRACT(EPOCH FROM date_trunc('milliseconds', CAST({v} AS timestamp)))");
    let datediff = format!(
        "UPDATE M SET N = CAST(({} - {}) * 1000 AS integer);",
        at("T"),
        at("p_p")
    );
    let cases = [
        (
            "datetime2(7)",
            "timestamp",
            "UPDATE dbo.M SET N = DATEDIFF(ms, @p, T);",
            datediff.as_str(),
        ),
        (
            "datetime2",
            "timestamp(6)",
            "DELETE FROM dbo.M WHERE T < @p;",
            "DELETE FROM M WHERE T < p_p;",
        ),
    ];
    for (ms_ty, pg_ty, a, b) in cases {
        let (a, b) = (proc(ms_ty, a), pg(pg_ty, b));
        {
            let _ci = ci_collation_scope(true);
            let r = shown_equal("int", "integer", &a, &b);
            assert!(
                r.assumptions
                    .iter()
                    .any(|a| a.id == "ASM-FRACTIONAL-SECONDS"),
                "{a}: {:?}",
                r.assumptions
            );
        }
        assert!(!equal(&run("int", "integer", &a, &b)), "{a}");
    }
    // 6 digits or fewer: nothing to assume.
    let _ci = ci_collation_scope(true);
    let r = shown_equal(
        "int",
        "integer",
        &proc("datetime2(6)", "DELETE FROM dbo.M WHERE T < @p;"),
        &pg("timestamp(6)", "DELETE FROM M WHERE T < p_p;"),
    );
    assert!(
        r.assumptions
            .iter()
            .all(|a| a.id != "ASM-FRACTIONAL-SECONDS"),
        "{:?}",
        r.assumptions
    );
    // The return type of a function.
    let a = "CREATE FUNCTION dbo.f (@d date) RETURNS datetime2(7) AS\nBEGIN\n  RETURN CAST(@d AS datetime2(7));\nEND\n";
    let b = "CREATE FUNCTION f(p_d date) RETURNS timestamp LANGUAGE plpgsql AS $$\nBEGIN\n  RETURN CAST(p_d AS timestamp);\nEND;\n$$;\n";
    let r = shown_equal("int", "integer", a, b);
    assert!(
        r.assumptions
            .iter()
            .any(|a| a.id == "ASM-FRACTIONAL-SECONDS"),
        "{:?}",
        r.assumptions
    );
}

/// The finding lines of `r` that name a column the catalogs type differently,
/// as (A line, witness).
fn column_findings(r: &Report) -> Vec<(usize, String)> {
    r.findings
        .iter()
        .filter(|f| f.witness.contains("in SQL Server and"))
        .map(|f| (f.a.as_ref().map_or(0, |a| a.start_line), f.witness.clone()))
        .collect()
}

/// Issue #535 item 7: a column one statement (or IF condition) of a unit
/// reads is not held against the next one, whether the first one was read or
/// not: `Canon::reset` starts each item with none.
#[test]
fn a_column_is_held_against_the_statement_that_touches_it_only() {
    let _ci = ci_collation_scope(true);
    let cases = [
        // A statement, then one on matched columns.
        (
            "SELECT Mix FROM dbo.M;\nSELECT Id, N FROM dbo.M;\n",
            "SELECT Mix FROM M;\nSELECT Id, N FROM M;\n",
            1,
            true,
        ),
        // A statement the engine does not read (it is compared as its
        // tokens), after it read the column.
        (
            "SELECT Id FROM dbo.M WHERE Mix IS NULL AND dbo.f(N) = 1;\nSELECT Id, N FROM dbo.M;\n",
            "SELECT Id FROM M WHERE Mix IS NULL AND f(N) = 1;\nSELECT Id, N FROM M;\n",
            1,
            // Not proven for the call: no column reason is written.
            false,
        ),
        // An IF condition (`ctl_item`).
        (
            "CREATE PROCEDURE dbo.p\nAS\nBEGIN\n  SET NOCOUNT ON;\n  IF EXISTS (SELECT 1 FROM dbo.M WHERE Mix IS NULL)\n    SELECT Id, N FROM dbo.M;\nEND\n",
            "CREATE PROCEDURE p() LANGUAGE plpgsql AS $$\nBEGIN\n  IF EXISTS (SELECT 1 FROM M WHERE Mix IS NULL) THEN\n    PERFORM Id, N FROM M;\n  END IF;\nEND;\n$$;\n",
            5,
            true,
        ),
    ];
    for (a, b, line, named) in cases {
        let r = run("datetime", "date", a, b);
        assert!(!equal(&r), "{a}");
        let found = column_findings(&r);
        for (at, w) in &found {
            assert_eq!(*at, line, "{a}: {w}");
        }
        assert_eq!(!found.is_empty(), named, "{a}: {:?}", r.findings);
    }
}

/// The predicate of a filtered unique index is compared by `same_stmt_in`,
/// which checks the columns too.
#[test]
fn an_index_predicate_reading_the_column_is_not_shown_equal() {
    let _ci = ci_collation_scope(true);
    let a = "CREATE UNIQUE INDEX ix ON dbo.M (N) WHERE Mix IS NOT NULL;";
    let b = "CREATE UNIQUE INDEX ix ON M (N) NULLS NOT DISTINCT WHERE Mix IS NOT NULL;";
    shown_equal("date", "date", a, b);
    not_proven("datetime", "date", a, b);
}

/// Issue #535 item 3: where one column accepts values the other rejects,
/// reading it rests on the stored values staying within both types
/// (ASM-COLUMN-RANGE), as the table comparison says of the pair.
#[test]
fn a_wider_column_names_the_range_assumption() {
    let _ci = ci_collation_scope(true);
    let named = |r: &Report| r.assumptions.iter().any(|a| a.id == "ASM-COLUMN-RANGE");
    for (ms, pg) in [
        ("int", "bigint"),
        ("tinyint", "smallint"),
        ("varchar(5)", "varchar(10)"),
        ("decimal(10, 2)", "numeric(12, 2)"),
        ("money", "numeric(19, 4)"),
        ("date", "date"),
    ] {
        for (a, b) in [
            SELECT,
            (
                "SELECT Id FROM dbo.M WHERE Mix IS NULL;",
                "SELECT Id FROM M WHERE Mix IS NULL;",
            ),
            (
                "UPDATE dbo.M SET Mix = NULL WHERE Id = 1;",
                "UPDATE M SET Mix = NULL WHERE Id = 1;",
            ),
        ] {
            let r = shown_equal(ms, pg, a, b);
            assert!(named(&r), "{ms}/{pg} {a}: {:?}", r.assumptions);
        }
        // A statement that does not touch the column does not rest on it.
        let r = shown_equal(ms, pg, "SELECT Id, N FROM dbo.M;", "SELECT Id, N FROM M;");
        assert!(!named(&r), "{ms}/{pg}: {:?}", r.assumptions);
    }
    // Columns that store the same values: nothing to assume.
    for (ms, pg) in [("int", "integer"), ("varchar(5)", "varchar(5)")] {
        let r = shown_equal(ms, pg, SELECT.0, SELECT.1);
        assert!(!named(&r), "{ms}/{pg}: {:?}", r.assumptions);
    }
}

/// `q` in both dialects, the same text but for the schema.
fn both(q: &str) -> (String, String) {
    (q.replace("{S}", "dbo."), q.replace("{S}", ""))
}

/// Issue #541: what is computed from an integer column overflows, or has no
/// operator, at the width of its type, which is wider in PostgreSQL.
#[test]
fn computing_with_a_wider_integer_column_is_not_shown_equal() {
    let _ci = ci_collation_scope(true);
    for q in [
        "SELECT Mix + 1 AS x FROM {S}M;",
        "SELECT 1 + Mix AS x FROM {S}M;",
        "SELECT Mix - N AS x FROM {S}M;",
        "SELECT Mix * Mix AS x FROM {S}M;",
        "SELECT -Mix AS x FROM {S}M;",
        "SELECT Mix / -1 AS x FROM {S}M;",
        "SELECT Mix / N AS x FROM {S}M;",
        "SELECT Mix % N AS x FROM {S}M;",
        "SELECT Mix / 2 * 3 AS x FROM {S}M;",
        "SELECT Id FROM {S}M WHERE Mix + 1 > 0;",
        "SELECT CASE WHEN Id = 1 THEN Mix ELSE 0 END + 1 AS x FROM {S}M;",
        "SELECT COALESCE(Mix, 0) * 3 AS x FROM {S}M;",
        "SELECT MAX(Mix) + 1 AS x FROM {S}M;",
        "SELECT (SELECT Mix FROM {S}M WHERE Id = 1) + 1 AS x;",
        "SELECT d.x + 1 AS y FROM (SELECT Mix AS x FROM {S}M) AS d;",
        "WITH c AS (SELECT Mix FROM {S}M) SELECT Mix + 1 AS y FROM c;",
        "UPDATE {S}M SET Mix = Mix + 1;",
        "DELETE FROM {S}M WHERE Mix * 2 > 10;",
    ] {
        let (a, b) = both(q);
        // The catalog reads T-SQL `int` as `integer`, and says so.
        not_proven("integer", "bigint", &a, &b);
        // The same type on both sides computes alike, as before.
        shown_same_as_before("int", "integer", &a, &b);
        shown_same_as_before("bigint", "bigint", &a, &b);
    }
    for q in [
        "SELECT Mix + Mix AS x FROM {S}M;",
        "SELECT Mix * Mix AS x FROM {S}M;",
        "SELECT -Mix AS x FROM {S}M;",
    ] {
        let (a, b) = both(q);
        not_proven("smallint", "integer", &a, &b);
    }
}

/// Where the column's own type shows in no result, the statement is judged
/// as before: it is carried, compared, or computed in the same type on both
/// sides (a `smallint` or `tinyint` beside an int is computed in int).
#[test]
fn a_wider_integer_column_that_is_only_carried_or_compared_is_shown_equal() {
    let _ci = ci_collation_scope(true);
    for (ms, pg) in [("int", "bigint"), ("tinyint", "smallint")] {
        for q in [
            "SELECT Mix FROM {S}M;",
            "SELECT Id FROM {S}M WHERE Mix IS NOT NULL AND Mix = N;",
            "SELECT Id FROM {S}M WHERE Mix = 3000000000 OR Mix IN (1, N);",
            "SELECT Id FROM {S}M WHERE Mix BETWEEN 1 AND N + 1;",
            "SELECT COALESCE(Mix, 0) AS x, MAX(Mix) AS y FROM {S}M GROUP BY Mix;",
            "SELECT COUNT(Mix) AS n FROM {S}M;",
            "SELECT N + 1 AS x, Mix FROM {S}M;",
            "UPDATE {S}M SET Mix = NULL WHERE Mix = 1;",
        ] {
            let (a, b) = both(q);
            shown_equal(ms, pg, &a, &b);
        }
    }
    let (a, b) = both("SELECT Mix / 2 AS x, Mix % 10 AS y FROM {S}M;");
    shown_equal("int", "bigint", &a, &b);
    for q in [
        "SELECT Mix + 1 AS x FROM {S}M;",
        "SELECT Mix * N AS x FROM {S}M;",
    ] {
        let (a, b) = both(q);
        shown_equal("tinyint", "smallint", &a, &b);
        shown_equal("smallint", "integer", &a, &b);
    }
}

/// PostgreSQL computes with `numeric` and strings alike whatever precision
/// or length the column declares.
#[test]
fn a_longer_string_or_a_larger_numeric_computes_alike() {
    let _ci = ci_collation_scope(true);
    shown_equal(
        "decimal(10, 2)",
        "numeric(12, 2)",
        "SELECT Mix + 1 AS x FROM dbo.M;",
        "SELECT Mix + 1 AS x FROM M;",
    );
    shown_equal(
        "varchar(5)",
        "varchar(10)",
        "SELECT Mix + 'abcdefgh' AS x FROM dbo.M;",
        "SELECT Mix || 'abcdefgh' AS x FROM M;",
    );
}

/// Whether a statement over matching types is shown equal is not this
/// check's business; it only must not name the column types.
#[track_caller]
fn shown_same_as_before(ms: &str, pg: &str, a: &str, b: &str) {
    let r = run(ms, pg, a, b);
    let said: Vec<String> = r
        .findings
        .iter()
        .map(|f| f.witness.clone())
        .chain(r.unknown_reasons.iter().cloned())
        .collect();
    assert!(
        !said.iter().any(|s| s.contains("computes with it")),
        "{ms}/{pg}: {said:?}\n  {a}\n  {b}"
    );
}

/// Routines that differ only in the declared type of parameter 1 (an input,
/// an OUTPUT parameter) or of the return value of a scalar function.
fn signatures(ms: &str, pg: &str) -> [(String, String); 3] {
    let proc = |out: &str| {
        format!("CREATE PROCEDURE dbo.p @p {ms} {out}\nAS\nBEGIN\n  SET NOCOUNT ON;\n  SET XACT_ABORT ON;\n  DELETE FROM dbo.M WHERE Id = 1;\nEND\n")
    };
    let pg_proc = |out: &str| {
        format!("CREATE PROCEDURE p({out} p_p {pg}) LANGUAGE plpgsql AS $$\nBEGIN\n  DELETE FROM M WHERE Id = 1;\nEND;\n$$;\n")
    };
    [
        (proc(""), pg_proc("")),
        (proc("OUTPUT"), pg_proc("INOUT")),
        (
            format!("CREATE FUNCTION dbo.f (@d int) RETURNS {ms} AS\nBEGIN\n  RETURN NULL;\nEND\n"),
            format!("CREATE FUNCTION f(p_d int) RETURNS {pg} LANGUAGE plpgsql AS $$\nBEGIN\n  RETURN NULL;\nEND;\n$$;\n"),
        ),
    ]
}

/// Issue #535 item 9: parameters and return values were compared by type
/// family only. A date or time pair the table rule calls a difference is not
/// shown equivalent, in a conversion check too: ASM-DATETIME-TICK leaves
/// parameters out, and ASM-ARGUMENT-LENGTHS says nothing about ticks or
/// offsets.
#[test]
fn date_and_time_parameters_and_returns_are_judged_by_their_declared_types() {
    for ci in [true, false] {
        let _ci = ci_collation_scope(ci);
        for (ms, pg) in [
            ("datetime", "timestamp(3)"),
            ("datetime", "timestamp"),
            ("smalldatetime", "timestamp(0)"),
            ("datetimeoffset", "timestamptz"),
            // The same family and digits, and the offset is still lost.
            ("datetimeoffset(6)", "timestamptz(6)"),
            ("datetime2(7)", "timestamp(3)"),
            ("datetime2(3)", "timestamp(6)"),
            ("datetime2(6)", "timestamp(3)"),
            ("time(3)", "time(0)"),
        ] {
            for (a, b) in signatures(ms, pg) {
                let r = run("int", "integer", &a, &b);
                assert!(!equal(&r), "{ci} {ms}/{pg}: equal\n{a}");
                assert!(
                    r.unknown_reasons
                        .iter()
                        .any(|s| s.contains("types that keep values differently")),
                    "{ms}/{pg}: {:?}",
                    r.unknown_reasons
                );
            }
        }
        // What the table rule accepts, and the sizes ASM-ARGUMENT-LENGTHS
        // and ASM-RETURN-LENGTHS cover, are as before.
        for (ms, pg) in [
            ("datetime2(3)", "timestamp(3)"),
            ("datetime2(6)", "timestamp"),
            ("date", "date"),
            ("int", "integer"),
            ("int", "bigint"),
            ("bit", "boolean"),
            ("uniqueidentifier", "uuid"),
            ("nvarchar(10)", "varchar(20)"),
            ("varbinary(8)", "bytea"),
            ("decimal(10, 4)", "numeric(10, 2)"),
        ] {
            for (a, b) in signatures(ms, pg) {
                shown_equal("int", "integer", &a, &b);
            }
        }
    }
}

/// The same pairs for a local variable, which `script::local_pair` already
/// judged by the declared types (issue #535 item 9).
#[test]
fn date_and_time_variables_are_judged_by_their_declared_types() {
    let _ci = ci_collation_scope(true);
    for (ms, pg) in [
        ("datetime", "timestamp(3)"),
        ("smalldatetime", "timestamp(0)"),
        ("datetimeoffset", "timestamptz"),
    ] {
        let a = format!("CREATE PROCEDURE dbo.p\nAS\nBEGIN\n  SET NOCOUNT ON;\n  DECLARE @v {ms};\n  SET @v = GETDATE();\n  UPDATE dbo.M SET N = 1 WHERE @v IS NULL;\nEND\n");
        let b = format!("CREATE PROCEDURE p() LANGUAGE plpgsql AS $$\nDECLARE v {pg};\nBEGIN\n  v := statement_timestamp();\n  UPDATE M SET N = 1 WHERE v IS NULL;\nEND;\n$$;\n");
        let r = run("int", "integer", &a, &b);
        assert!(!equal(&r), "{ms}/{pg}");
        assert!(
            r.unknown_reasons
                .iter()
                .any(|s| s.contains("declared types store values differently")),
            "{ms}/{pg}: {:?}",
            r.unknown_reasons
        );
    }
}

/// As `run`, with a view `V` on each side defined by `view_ms` / `view_pg`
/// over `M` (columns as `run`'s) and a table `O` (Id, Z).
fn run_view(ms: &str, pg: &str, view_ms: &str, view_pg: &str, a: &str, b: &str) -> Report {
    let ms = format!(
        "CREATE TABLE dbo.M (Id int NOT NULL PRIMARY KEY, Mix {ms} NULL, N int NULL);\n\
         CREATE TABLE dbo.O (Id int NOT NULL, Z int NULL);\n\
         CREATE VIEW dbo.V AS {view_ms};"
    );
    let pg = format!(
        "CREATE TABLE M (Id integer NOT NULL PRIMARY KEY, Mix {pg} NULL, N integer NULL);\n\
         CREATE TABLE O (Id integer NOT NULL, Z integer NULL);\n\
         CREATE VIEW V AS {view_pg};"
    );
    let opts = Options {
        catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, &ms)],
        catalog_b: vec![Artifact::new("catalog.sql", Dialect::Postgres, &pg)],
        ..Options::default()
    };
    diff(
        &Artifact::new("a.sql", Dialect::Tsql, a),
        &Artifact::new("b.sql", Dialect::Postgres, b),
        &opts,
    )
}

const PLAIN: (&str, &str) = ("SELECT Id, Mix FROM dbo.M", "SELECT Id, Mix FROM M");
const ALIASED: (&str, &str) = (
    "SELECT m.Id, m.Mix AS Mix FROM dbo.M AS m WHERE m.Id > 0",
    "SELECT m.Id, m.Mix AS Mix FROM M AS m WHERE m.Id > 0",
);

#[test]
fn a_view_column_is_judged_by_the_base_column_it_reads() {
    let reads = [
        ("SELECT Mix FROM dbo.V;", "SELECT Mix FROM V;"),
        ("SELECT v.Mix FROM dbo.V AS v;", "SELECT v.Mix FROM V AS v;"),
        ("SELECT * FROM dbo.V;", "SELECT * FROM V;"),
        (
            "SELECT Mix FROM dbo.V JOIN dbo.O ON O.Id = V.Id;",
            "SELECT Mix FROM V JOIN O ON O.Id = V.Id;",
        ),
        (
            "SELECT x.Mix FROM (SELECT Mix FROM dbo.V) AS x;",
            "SELECT x.Mix FROM (SELECT Mix FROM V) AS x;",
        ),
    ];
    for view in [PLAIN, ALIASED] {
        for (a, b) in reads {
            let r = run_view("int", "integer", view.0, view.1, a, b);
            assert!(equal(&r), "{a}: {:?} {:?}", r.verdict(), r.unknown_reasons);
            for (ms, pg) in [("datetime", "date"), ("varchar(10)", "varchar(5)")] {
                let r = run_view(ms, pg, view.0, view.1, a, b);
                assert!(!equal(&r), "{ms}/{pg}: equal\n  {a}");
                let said = format!("column v.mix is {ms} in SQL Server and {pg} in PostgreSQL");
                assert!(
                    format!("{:?} {:?}", r.unknown_reasons, r.findings)
                        .to_lowercase()
                        .contains(&said.to_lowercase()),
                    "{a}: {:?}",
                    r.unknown_reasons
                );
            }
        }
    }
}

#[test]
fn computing_on_a_view_column_over_a_wider_integer_is_not_proven() {
    let statements = [
        ("SELECT Mix + 1 FROM dbo.V;", "SELECT Mix + 1 FROM V;"),
        (
            "SELECT Mix + 1 FROM dbo.V JOIN dbo.O ON O.Id = V.Id;",
            "SELECT Mix + 1 FROM V JOIN O ON O.Id = V.Id;",
        ),
    ];
    for (a, b) in statements {
        let r = run_view("int", "integer", PLAIN.0, PLAIN.1, a, b);
        assert!(equal(&r), "{a}: {:?} {:?}", r.verdict(), r.unknown_reasons);
        let r = run_view("int", "bigint", PLAIN.0, PLAIN.1, a, b);
        assert!(!equal(&r), "equal\n  {a}");
    }
}

/// A view on one side only: its columns are judged against the other side's
/// table.
#[test]
fn a_view_against_a_table_is_judged() {
    let opts = |pg: &str| Options {
        catalog_a: vec![Artifact::new(
            "catalog.sql",
            Dialect::Tsql,
            "CREATE TABLE dbo.M (Mix date NULL);\nCREATE VIEW dbo.V AS SELECT Mix FROM dbo.M;",
        )],
        catalog_b: vec![Artifact::new(
            "catalog.sql",
            Dialect::Postgres,
            format!("CREATE TABLE V (Mix {pg} NULL);"),
        )],
        ..Options::default()
    };
    for (pg, expected) in [("date", true), ("timestamp(3)", false)] {
        let r = diff(
            &Artifact::new("a.sql", Dialect::Tsql, "SELECT Mix FROM dbo.V;"),
            &Artifact::new("b.sql", Dialect::Postgres, "SELECT Mix FROM V;"),
            &opts(pg),
        );
        assert_eq!(
            equal(&r),
            expected,
            "{pg}: {:?} {:?} {:?}",
            r.verdict(),
            r.findings,
            r.unknown_reasons
        );
    }
}

/// A conversion check names the assumption a view column's pair rests on,
/// and sees code on the column that visibly breaks it.
#[test]
fn datetime_through_a_view() {
    let _ci = ci_collation_scope(true);
    let view = ("SELECT Id, Mix FROM dbo.M", "SELECT Id, Mix FROM M");
    let r = run_view(
        "datetime",
        "timestamp(3)",
        view.0,
        view.1,
        "SELECT Mix FROM dbo.V;",
        "SELECT Mix FROM V;",
    );
    assert!(equal(&r), "{:?}", r.unknown_reasons);
    assert!(format!("{r:?}").contains("ASM-DATETIME-TICK"));
    let r = run_view(
        "datetime",
        "timestamp(3)",
        view.0,
        view.1,
        "SELECT Id FROM dbo.V WHERE Mix = '2020-01-01 00:00:00.001';",
        "SELECT Id FROM V WHERE Mix = '2020-01-01 00:00:00.001';",
    );
    assert!(!equal(&r), "{:?}", r.verdict());
}
