//! SQL Server converts a string literal beside another type in a CASE or
//! COALESCE to that type, precision and scale included; PostgreSQL reads it
//! without them (#546).

use sqldiff_core::equiv::compare::ci_collation_scope;
use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const MS: &str = "CREATE TABLE dbo.M (Id int NOT NULL, T0 datetime2(0) NULL, T3 datetime2(3) NULL, Dt datetime NULL, Sm smalldatetime NULL, D date NULL, Ti time(0) NULL, Dc decimal(10,2) NULL, F float NULL, S varchar(30) NULL, Tn tinyint NULL, Sn smallint NULL, R real NULL);";
const PG: &str = "CREATE TABLE M (Id integer NOT NULL, T0 timestamp(0) NULL, T3 timestamp(3) NULL, Dt timestamp(3) NULL, Sm timestamp(0) NULL, D date NULL, Ti time(0) NULL, Dc numeric(10,2) NULL, F double precision NULL, S varchar(30) NULL, Tn smallint NULL, Sn smallint NULL, R real NULL);";

fn run(a: &str, b: &str) -> Report {
    let opts = Options {
        catalog_a: vec![Artifact::new("c.sql", Dialect::Tsql, MS)],
        catalog_b: vec![Artifact::new("c.sql", Dialect::Postgres, PG)],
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

#[track_caller]
fn check(a: &str, b: &str, want: bool) {
    let r = run(a, b);
    assert_eq!(
        equal(&r),
        want,
        "{a}\n  {b}\n  {:?} {:?} {:?}",
        r.verdict(),
        r.findings.iter().map(|f| &f.witness).collect::<Vec<_>>(),
        r.unknown_reasons
    );
}

/// The same expression on both sides.
#[track_caller]
fn same(expr: &str, want: bool) {
    check(
        &format!("SELECT {expr} FROM dbo.M;"),
        &format!("SELECT {expr} FROM M;"),
        want,
    );
}

#[test]
fn the_statements_of_issue_546() {
    let _ci = ci_collation_scope(true);
    let l = "'2020-01-01T12:00:00.5'";
    same(&format!("COALESCE(T0, {l})"), false);
    same(&format!("CASE WHEN Id = 1 THEN T0 ELSE {l} END"), false);
    let inner = format!("CASE WHEN Id = 1 THEN T0 ELSE {l} END");
    check(
        &format!("SELECT ISNULL(T0, {inner}) FROM dbo.M;"),
        &format!("SELECT COALESCE(T0, {inner}) FROM M;"),
        false,
    );
    check(
        &format!("SELECT ISNULL(T0, {l}) FROM dbo.M;"),
        &format!("SELECT COALESCE(T0, {l}) FROM M;"),
        false,
    );
    // IIF is converted to CASE.
    check(
        &format!("SELECT IIF(Id = 1, T0, {l}) FROM dbo.M;"),
        &format!("SELECT CASE WHEN Id = 1 THEN T0 ELSE {l} END FROM M;"),
        false,
    );
}

#[test]
fn a_literal_both_engines_read_alike_stays_equal() {
    let _ci = ci_collation_scope(true);
    for expr in [
        "COALESCE(T0, '2020-01-01T12:00:00')",
        "COALESCE(T0, '2020-01-01 12:00:00.000')",
        "CASE WHEN Id = 1 THEN T0 ELSE '2020-01-01' END",
        "COALESCE(T3, '2020-01-01T12:00:00.125')",
        "COALESCE(Dt, '2020-01-01 12:00:00.500')",
        "COALESCE(D, '2020-01-01')",
        "COALESCE(Ti, '12:00:00')",
        "COALESCE(Dc, '1.50')",
        "COALESCE(Id, '7')",
        "COALESCE(F, '0.1')",
        "COALESCE(Sn, '-32768')",
        "COALESCE(Id, '2147483647')",
        "COALESCE(R, '0.5')",
        "COALESCE(Tn, '255')",
        "CASE WHEN Id = 1 THEN S ELSE '2020-01-01T12:00:00.5' END",
    ] {
        same(expr, true);
    }
}

#[test]
fn a_literal_that_changes_is_not_shown_equal() {
    let _ci = ci_collation_scope(true);
    for expr in [
        "COALESCE(T3, '2020-01-01T12:00:00.1234')",
        // Off datetime's tick, and a time of day for a date.
        "COALESCE(Dt, '2020-01-01 12:00:00.005')",
        "COALESCE(D, '2020-01-01 12:00')",
        "COALESCE(Ti, '12:00:00.5')",
        // T-SQL reads '' as 1900-01-01 or 0; PostgreSQL rejects it.
        "COALESCE(Dt, '')",
        "COALESCE(Id, '')",
        "COALESCE(Dc, '1.005')",
        // PostgreSQL types a literal-only CASE and a column as text.
        "COALESCE(T0, CASE WHEN Id = 1 THEN '2020-01-01T12:00:00.5' END)",
        "COALESCE(T0, S)",
        "CASE WHEN Id = 1 THEN Id ELSE S END",
        // One branch type the literal does not fit is enough.
        "CASE WHEN Id = 1 THEN T0 WHEN Id = 2 THEN T3 ELSE '2020-01-01T12:00:00.5' END",
    ] {
        same(expr, false);
    }
    // Outside the type's range: SQL Server fails on the rows that take the
    // literal, and PostgreSQL (smallint for tinyint) returns it or fails at
    // once.
    let zeros = "0".repeat(400);
    for expr in [
        "COALESCE(Tn, '300')".to_string(),
        "COALESCE(Sn, '70000')".to_string(),
        "COALESCE(Id, '99999999999')".to_string(),
        format!("COALESCE(F, '1{zeros}')"),
        format!("COALESCE(F, '0.{zeros}1')"),
        format!("COALESCE(R, '1{}')", "0".repeat(39)),
    ] {
        same(&expr, false);
    }
}
