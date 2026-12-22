//! A column pair accepted only under an assumption about the values
//! (`datetime` against `timestamp(3)`, ASM-DATETIME-TICK) is not granted to
//! code that visibly breaks it (issue #530): a statement that compares the
//! column with a value of more digits than a tick, or gives it one, is not
//! proven, and its reason names the column.

use sqldiff_core::equiv::compare::ci_collation_scope;
use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const MS: &str =
    "CREATE TABLE dbo.M (Id int NOT NULL PRIMARY KEY, Dt datetime NULL, D2 datetime NULL, \
B datetime2(3) NULL, B0 datetime2(0) NULL, B7 datetime2(7) NULL, Day date NULL);";
const PG: &str =
    "CREATE TABLE M (Id integer NOT NULL PRIMARY KEY, Dt timestamp(3) NULL, D2 timestamp(3) NULL, \
B timestamp(3) NULL, B0 timestamp(0) NULL, B7 timestamp NULL, Day date NULL);";

fn run(a: &str, b: &str) -> Report {
    let _ci = ci_collation_scope(true);
    let opts = Options {
        catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, MS)],
        catalog_b: vec![Artifact::new("catalog.sql", Dialect::Postgres, PG)],
        ..Options::default()
    };
    diff(
        &Artifact::new("a.sql", Dialect::Tsql, a),
        &Artifact::new("b.sql", Dialect::Postgres, b),
        &opts,
    )
}

fn said(r: &Report) -> String {
    r.findings
        .iter()
        .map(|f| f.witness.clone())
        .chain(r.unknown_reasons.iter().cloned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn equal(r: &Report) -> bool {
    matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions)
}

#[track_caller]
fn breaks(a: &str, b: &str, how: &str) {
    let r = run(a, b);
    assert!(!equal(&r), "equal\n  {a}\n  {b}");
    let s = said(&r);
    assert!(
        s.contains("column m.dt (datetime in SQL Server, timestamp(3) in PostgreSQL)")
            && s.contains(how)
            && s.contains("ASM-DATETIME-TICK does not hold here"),
        "{s}\n  {a}\n  {b}"
    );
}

#[track_caller]
fn clean(a: &str, b: &str) {
    let r = run(a, b);
    assert!(
        equal(&r) && r.assumptions.iter().any(|x| x.id == "ASM-DATETIME-TICK"),
        "{:?} {}\n  {a}\n  {b}",
        r.verdict(),
        said(&r)
    );
}

fn view(t: &str, p: &str) -> (String, String) {
    (
        format!("CREATE VIEW dbo.V AS {t};"),
        format!("CREATE OR REPLACE VIEW V AS {p};"),
    )
}

/// The same text on both sides, as the converter writes these.
fn same_view(q: &str) -> (String, String) {
    view(&q.replace(" M", " dbo.M"), q)
}

fn proc(decl: &str, t: &str, pdecl: &str, p: &str) -> (String, String) {
    (
        format!("CREATE PROCEDURE dbo.p {decl}\nAS\nBEGIN\n  SET NOCOUNT ON;\n  SET XACT_ABORT ON;\n  {t}\nEND\n"),
        format!("CREATE PROCEDURE p({pdecl}) LANGUAGE plpgsql AS $$\nBEGIN\n  {p}\nEND;\n$$;\n"),
    )
}

#[test]
fn comparisons_with_finer_values() {
    for q in [
        "SELECT Id FROM M WHERE Dt = B",
        "SELECT Id FROM M WHERE B >= Dt",
        "SELECT Id FROM M WHERE Dt BETWEEN D2 AND B",
        "SELECT Id FROM M WHERE Dt IN (D2, B7)",
        "SELECT Id FROM M WHERE Dt IN (SELECT B FROM M)",
        "SELECT Id, CASE Dt WHEN B THEN 1 ELSE 0 END AS x FROM M",
        "SELECT Id, CASE WHEN Id = 1 THEN Dt ELSE B END AS x FROM M",
        "SELECT Id, COALESCE(Dt, B) AS x FROM M",
        "SELECT Id FROM M WHERE COALESCE(Dt, D2) < B",
        "SELECT Id FROM M WHERE (SELECT MAX(Dt) FROM M) = B",
        "SELECT a.Id FROM M AS a JOIN M AS b ON a.Dt = b.B",
    ] {
        let (a, b) = same_view(q);
        breaks(&a, &b, "datetime2(");
    }
    // Read through a derived table, where only its type is left.
    let (a, b) = same_view("SELECT d.Id FROM (SELECT Id, Dt AS x, B FROM M) AS d WHERE d.x = d.B");
    let r = run(&a, &b);
    assert!(!equal(&r), "{a}");
    assert!(
        said(&r).contains("column x of a subquery or CTE (datetime in SQL Server"),
        "{}",
        said(&r)
    );
    let (a, b) = view(
        "SELECT Id, CAST(Dt AS datetime2) AS x FROM dbo.M",
        "SELECT Id, CAST(Dt AS timestamp) AS x FROM M",
    );
    breaks(&a, &b, "4 or more fraction digits");
    for (a, b) in [
        proc(
            "@p datetime2(3)",
            "DELETE FROM dbo.M WHERE Dt > @p;",
            "p_p timestamp(3)",
            "DELETE FROM M WHERE Dt > p_p;",
        ),
        proc(
            "",
            "DELETE FROM dbo.M WHERE Dt < SYSDATETIME();",
            "",
            "DELETE FROM M WHERE Dt < statement_timestamp()::timestamp;",
        ),
    ] {
        breaks(&a, &b, "compared with");
    }
}

#[test]
fn writes_of_finer_values() {
    let insert = |v: &str| format!("INSERT INTO dbo.M (Id, Dt) VALUES (1, {v});");
    let pinsert = |v: &str| format!("INSERT INTO M (Id, Dt) VALUES (1, {v});");
    for lit in [
        "'2020-01-01 00:00:00.001'",
        "'2020-01-01 00:00:00.0000'",
        "'2020-01-01T00:00:00.999'",
    ] {
        breaks(&insert(lit), &pinsert(lit), "not on a tick");
        let q = format!("SELECT Id FROM M WHERE Dt = {lit}");
        let (a, b) = same_view(&q);
        breaks(&a, &b, "not on a tick");
    }
    for (a, b) in [
        proc(
            "@p datetime2(3)",
            &insert("@p"),
            "p_p timestamp(3)",
            &pinsert("p_p"),
        ),
        proc("", "UPDATE dbo.M SET Dt = B;", "", "UPDATE M SET Dt = B;"),
        proc(
            "",
            "INSERT INTO dbo.M (Id, Dt) SELECT Id, B FROM dbo.M;",
            "",
            "INSERT INTO M (Id, Dt) SELECT Id, B FROM M;",
        ),
        proc(
            "",
            &insert("SYSDATETIME()"),
            "",
            &pinsert("statement_timestamp()::timestamp"),
        ),
    ] {
        breaks(&a, &b, "is given");
    }
    // The tick's third of a millisecond written where 7 digits are kept.
    for (a, b) in [
        proc("", "UPDATE dbo.M SET B7 = Dt;", "", "UPDATE M SET B7 = Dt;"),
        proc(
            "",
            "INSERT INTO dbo.M (Id, B7) SELECT Id, Dt FROM dbo.M;",
            "",
            "INSERT INTO M (Id, B7) SELECT Id, Dt FROM M;",
        ),
    ] {
        let r = run(&a, &b);
        assert!(!equal(&r), "{a}\n{b}");
        assert!(said(&r).contains("ASM-DATETIME-TICK"), "{}", said(&r));
    }
}

#[test]
fn values_on_ticks_stay_equal_under_the_assumption() {
    for q in [
        "SELECT Id FROM M WHERE Dt = D2",
        "SELECT Id FROM M WHERE Dt = B0",
        "SELECT Id FROM M WHERE Dt >= Day",
        "SELECT Id FROM M WHERE Dt IS NULL OR Dt = NULL",
        "SELECT Id FROM M WHERE Dt = '2020-01-01 00:00:00.010'",
        "SELECT Id FROM M WHERE Dt BETWEEN '2020-01-01' AND D2",
        "SELECT Id, COALESCE(Dt, D2) AS x, B FROM M",
        // The finer column beside the datetime one, not against it.
        "SELECT Id, Dt, B FROM M WHERE B = B7",
    ] {
        let (a, b) = same_view(q);
        clean(&a, &b);
    }
    let (a, b) = view(
        "SELECT Id, DATEDIFF(day, Dt, B) AS x FROM dbo.M",
        "SELECT Id, ((B)::date - (Dt)::date) AS x FROM M",
    );
    clean(&a, &b);
    let (a, b) = proc(
        "",
        "UPDATE dbo.M SET Dt = '2020-01-01 00:00:00.010', D2 = NULL WHERE Dt = Day;",
        "",
        "UPDATE M SET Dt = '2020-01-01 00:00:00.010', D2 = NULL WHERE Dt = Day;",
    );
    clean(&a, &b);
    // A datetime parameter is not under the assumption: a caller passing
    // .001 stores .000 in SQL Server and .001 in PostgreSQL (issue #535
    // item 9).
    let (a, b) = proc(
        "@d datetime",
        "UPDATE dbo.M SET Dt = @d, D2 = Dt WHERE Dt < @d;",
        "p_d timestamp(3)",
        "UPDATE M SET Dt = p_d, D2 = Dt WHERE Dt < p_d;",
    );
    let r = run(&a, &b);
    assert!(
        !matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions),
        "{a}"
    );
    // GETDATE() is a datetime: whatever else is unproven about the clock,
    // it is not said to break the tick.
    let (a, b) = proc(
        "",
        "UPDATE dbo.M SET Dt = GETDATE() WHERE Dt < GETDATE();",
        "",
        "UPDATE M SET Dt = statement_timestamp()::timestamp WHERE Dt < statement_timestamp()::timestamp;",
    );
    let r = run(&a, &b);
    assert!(!said(&r).contains("does not hold here"), "{}", said(&r));
}

/// The same for ASM-FRACTIONAL-SECONDS: SYSDATETIME() has a 7th digit that a
/// 6-digit column does not keep. A `datetime2(7)` parameter is data the
/// assumption covers.
#[test]
fn a_clock_in_a_seven_digit_column() {
    let (a, b) = proc(
        "",
        "UPDATE dbo.M SET B7 = DATEADD(hour, -1, SYSDATETIME());",
        "",
        "UPDATE M SET B7 = statement_timestamp()::timestamp - make_interval(hours => 1);",
    );
    let r = run(&a, &b);
    assert!(!equal(&r), "{a}\n{b}");
    assert!(
        said(&r).contains("column m.b7 (datetime2(7) in SQL Server, timestamp(6) in PostgreSQL)")
            && said(&r).contains("ASM-FRACTIONAL-SECONDS does not hold here"),
        "{}",
        said(&r)
    );
    let (a, b) = proc(
        "@p datetime2(7)",
        "UPDATE dbo.M SET B7 = @p WHERE B7 < @p;",
        "p_p timestamp",
        "UPDATE M SET B7 = p_p WHERE B7 < p_p;",
    );
    let r = run(&a, &b);
    assert!(
        equal(&r)
            && r.assumptions
                .iter()
                .any(|x| x.id == "ASM-FRACTIONAL-SECONDS"),
        "{:?} {}",
        r.verdict(),
        said(&r)
    );
}
