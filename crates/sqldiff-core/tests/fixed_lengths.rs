//! A fixed-length string comes back blank-padded to its declared length, so
//! `char(5)` against `char(10)` is another value, not a wider column (#544).

use sqldiff_core::equiv::compare::ci_collation_scope;
use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

fn run(ms: &str, pg: &str, a: &str, b: &str) -> Report {
    let opts = Options {
        catalog_a: vec![Artifact::new("c.sql", Dialect::Tsql, ms)],
        catalog_b: vec![Artifact::new("c.sql", Dialect::Postgres, pg)],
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

fn said(r: &Report) -> Vec<String> {
    r.findings
        .iter()
        .map(|f| f.witness.clone())
        .chain(r.unknown_reasons.iter().cloned())
        .collect()
}

#[track_caller]
fn check(r: &Report, want: bool, what: &str) {
    assert_eq!(equal(r), want, "{what}: {:?} {:?}", r.verdict(), said(r));
}

/// Column types, and whether the pair stores and returns the same values.
const PAIRS: &[(&str, &str, bool)] = &[
    ("char(5)", "char(5)", true),
    ("nchar(5)", "char(5)", true),
    ("char(5)", "char(10)", false),
    ("char(10)", "char(5)", false),
    ("nchar(5)", "char(10)", false),
    ("nchar(10)", "character(5)", false),
    ("char", "char(2)", false),
    ("char(5)", "bpchar", false),
    ("char(5)", "varchar(5)", false),
    ("varchar(5)", "char(5)", false),
    // A longer variable-length column stays wider (ASM-COLUMN-RANGE).
    ("varchar(5)", "varchar(10)", true),
    ("nvarchar(5)", "varchar(10)", true),
    // bytea has no length; a fixed binary is padded with zeros.
    ("varbinary(5)", "bytea", true),
    ("binary(5)", "bytea", false),
];

#[test]
fn tables_with_fixed_strings_of_other_lengths_differ() {
    let _ci = ci_collation_scope(true);
    for (ms, pg, want) in PAIRS {
        let r = run(
            "",
            "",
            &format!("CREATE TABLE dbo.C (a {ms} NULL);"),
            &format!("CREATE TABLE C (a {pg} NULL);"),
        );
        check(&r, *want, &format!("{ms}/{pg}"));
    }
}

#[test]
fn statements_on_fixed_string_columns_of_other_lengths_are_not_proven() {
    let _ci = ci_collation_scope(true);
    for (ms, pg, want) in PAIRS {
        let r = run(
            &format!("CREATE TABLE dbo.C (a {ms} NULL);"),
            &format!("CREATE TABLE C (a {pg} NULL);"),
            "SELECT a FROM dbo.C;",
            "SELECT a FROM C;",
        );
        check(&r, *want, &format!("{ms}/{pg}"));
    }
}

const R: (&str, &str) = (
    "CREATE TABLE dbo.R (Id int NOT NULL, W char(20) NULL);",
    "CREATE TABLE R (Id integer NOT NULL, W char(20) NULL);",
);

#[test]
fn parameters_of_other_fixed_lengths_are_not_proven() {
    let _ci = ci_collation_scope(true);
    for (x, y, want) in [
        ("char(5)", "char(5)", true),
        ("nchar(5)", "char(5)", true),
        ("char(5)", "char(10)", false),
        ("char(10)", "char(5)", false),
        ("nchar(5)", "char(10)", false),
        ("varchar(5)", "varchar(10)", true),
    ] {
        let r = run(
            R.0,
            R.1,
            &format!("CREATE FUNCTION dbo.F (@s {x}) RETURNS TABLE AS RETURN SELECT @s AS s;"),
            &format!(
                "CREATE FUNCTION F(s {y}) RETURNS TABLE (s {y}) LANGUAGE sql AS $$ SELECT s $$;"
            ),
        );
        check(&r, want, &format!("function {x}/{y}"));
        let r = run(
            R.0,
            R.1,
            &format!("CREATE PROCEDURE dbo.P @v {x} AS INSERT INTO dbo.R (Id, W) VALUES (1, @v);"),
            &format!("CREATE PROCEDURE P(IN v {y}) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO R (Id, W) VALUES (1, v); END $$;"),
        );
        check(&r, want, &format!("procedure {x}/{y}"));
    }
}

#[test]
fn variables_of_other_fixed_lengths_are_not_compared() {
    let _ci = ci_collation_scope(true);
    for (x, y, same) in [
        ("char(5)", "char(5)", true),
        ("char(5)", "char(10)", false),
        ("char(10)", "char(5)", false),
        ("nchar(5)", "char(10)", false),
    ] {
        let r = run(
            R.0,
            R.1,
            &format!("CREATE PROCEDURE dbo.P AS BEGIN SET NOCOUNT ON; DECLARE @v {x}; SET @v = 'ab'; INSERT INTO dbo.R (Id, W) VALUES (1, @v); END"),
            &format!("CREATE PROCEDURE P() LANGUAGE plpgsql AS $$ DECLARE v {y}; BEGIN v := 'ab'; INSERT INTO R (Id, W) VALUES (1, v); END $$;"),
        );
        check(&r, same, &format!("literal {x}/{y}"));
        // Filled from a column, the declared types are all there is to see.
        let r = run(
            R.0,
            R.1,
            &format!("CREATE PROCEDURE dbo.P AS BEGIN SET NOCOUNT ON; DECLARE @v {x}; SELECT @v = W FROM dbo.R WHERE Id = 1; INSERT INTO dbo.R (Id, W) VALUES (2, @v); END"),
            &format!("CREATE PROCEDURE P() LANGUAGE plpgsql AS $$ DECLARE v {y}; BEGIN SELECT W INTO v FROM R WHERE Id = 1; INSERT INTO R (Id, W) VALUES (2, v); END $$;"),
        );
        let refused = said(&r)
            .iter()
            .any(|s| s.contains("@v") && s.contains("is not compared"));
        assert_eq!(refused, !same, "column {x}/{y}: {:?}", said(&r));
    }
}
