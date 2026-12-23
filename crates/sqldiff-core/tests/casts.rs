//! Casts, implicit conversions and literal types across T-SQL and
//! PostgreSQL. A conversion is equal only where SQL Server 2022 and
//! PostgreSQL 18 give the same value or the same error; the runs behind each
//! case are in eval/casts/. Db2 for i conversions are compared only between
//! integers and to wider decimals.

use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const MS_DDL: &str = "CREATE TABLE dbo.M (Id int NOT NULL PRIMARY KEY, D decimal(10,2) NULL,
  D0 decimal(10,0) NULL, D1 decimal(1,1) NULL, F float NULL, R real NULL, S varchar(20) NULL,
  C char(5) NULL, T datetime2(3) NULL, Dt datetime NULL, Tm time(3) NULL, Q int NULL, B bigint NULL,
  Ti tinyint NULL, Big decimal(38,10) NULL, Day date NULL);
CREATE TABLE dbo.N (Id int NOT NULL PRIMARY KEY, D int NULL);";
const PG_DDL: &str = "CREATE TABLE M (Id integer NOT NULL PRIMARY KEY, D decimal(10,2) NULL,
  D0 decimal(10,0) NULL, D1 decimal(1,1) NULL, F double precision NULL, R real NULL,
  S varchar(20) NULL, C char(5) NULL, T timestamp(3) NULL, Dt timestamp(3) NULL, Tm time(3) NULL,
  Q integer NULL, B bigint NULL, Ti smallint NULL, Big decimal(38,10) NULL, Day date NULL);
CREATE TABLE N (Id integer NOT NULL PRIMARY KEY, D integer NULL);";
const DB2_DDL: &str = "CREATE TABLE M (Id INTEGER NOT NULL PRIMARY KEY, D DECIMAL(10,2),
  D0 DECIMAL(10,0), D1 DECIMAL(1,1), F DOUBLE, R REAL, S VARCHAR(20), C CHAR(5),
  T TIMESTAMP(3), Dt TIMESTAMP(3), Tm TIME, Q INTEGER, B BIGINT, Ti SMALLINT,
  Big DECIMAL(38,10), Day DATE);
CREATE TABLE N (Id INTEGER NOT NULL PRIMARY KEY, D INTEGER);";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Want {
    /// Equal, possibly under assumptions.
    Eq,
    /// Different, with the given rule.
    Diff(&'static str),
    /// Unknown: neither proven nor refuted.
    Unknown,
}
use Want::*;

/// A case is a select list over M (wrapped in a view) or, starting with `!`,
/// a whole statement.
fn wrap(d: Dialect, s: &str) -> String {
    match (s.strip_prefix('!'), d) {
        (Some(stmt), _) => stmt.to_string(),
        (None, Dialect::Tsql) => format!("CREATE VIEW dbo.V AS SELECT Id, {s} AS x FROM dbo.M;"),
        (None, _) => format!("CREATE OR REPLACE VIEW V AS SELECT Id, {s} AS x FROM M;"),
    }
}

fn run(a: &str, b: &str, db: Dialect, catalog: bool) -> Report {
    let ddl = if db == Dialect::Postgres {
        PG_DDL
    } else {
        DB2_DDL
    };
    let opts = if catalog {
        Options {
            catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, MS_DDL)],
            catalog_b: vec![Artifact::new("catalog.sql", db, ddl)],
            ..Options::default()
        }
    } else {
        Options::default()
    };
    diff(
        &Artifact::new("a.sql", Dialect::Tsql, wrap(Dialect::Tsql, a)),
        &Artifact::new("b.sql", db, wrap(db, b)),
        &opts,
    )
}

fn check(cases: &[(&str, &str, Want)], db: Dialect) {
    let mut bad = Vec::new();
    for (a, b, want) in cases {
        let r = run(a, b, db, true);
        let equal = matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions);
        let rules: Vec<_> = r.findings.iter().map(|f| f.rule.as_str()).collect();
        let ok = match want {
            Eq => equal,
            Diff(rule) => r.verdict() == Verdict::Different && rules.contains(rule),
            Unknown => r.verdict() == Verdict::Unknown,
        };
        if !ok {
            bad.push(format!(
                "{want:?}: got {:?} {rules:?}\n  A: {a}\n  B: {b}\n  {:?}",
                r.verdict(),
                r.findings.iter().map(|f| &f.witness).collect::<Vec<_>>()
            ));
        }
        // Without catalogs a case is never equal where the catalog shows it
        // is not, unless an assumption about the unknown types says so.
        if !matches!(want, Eq) {
            let r = run(a, b, db, false);
            let untyped = r
                .assumptions
                .iter()
                .any(|x| x.id.starts_with("ASM-UNTYPED"));
            let equal = r.verdict() == Verdict::Equal
                || (r.verdict() == Verdict::EqualUnderAssumptions && !untyped);
            if equal {
                bad.push(format!("equal without catalogs\n  A: {a}\n  B: {b}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The two reported false equals, as whole statements.
#[test]
fn reported_false_equals() {
    let cases = [
        (
            "!SELECT CAST(1.5 AS int);",
            "!SELECT CAST(1.5 AS integer);",
            Diff("equiv.cast-rounding"),
        ),
        (
            "!SELECT CAST(1234567e0 AS varchar(30));",
            "!SELECT CAST(1234567e0 AS varchar(30));",
            Diff("equiv.float-text"),
        ),
    ];
    check(&cases, Dialect::Postgres);
}

/// Decimal and float to integer: T-SQL truncates, PostgreSQL rounds.
const TO_INT: &[(&str, &str, Want)] = &[
    (
        "CAST(D AS int)",
        "CAST(D AS integer)",
        Diff("equiv.cast-rounding"),
    ),
    ("CAST(D AS int)", "CAST(trunc(D) AS integer)", Eq),
    ("CONVERT(int, D)", "D::integer", Diff("equiv.cast-rounding")),
    ("CONVERT(varchar(30), D)", "CAST(D AS varchar(30))", Eq),
    (
        "CAST(F AS bigint)",
        "CAST(F AS bigint)",
        Diff("equiv.cast-rounding"),
    ),
    ("CAST(F AS bigint)", "CAST(trunc(F) AS bigint)", Eq),
    (
        "CAST(D1 AS int)",
        "CAST(D1 AS integer)",
        Diff("equiv.cast-rounding"),
    ),
    // No fraction: the same on both sides.
    ("CAST(D0 AS int)", "CAST(D0 AS integer)", Eq),
    ("CAST(Q AS bigint)", "CAST(Q AS bigint)", Eq),
    ("CAST(2.0 AS int)", "CAST(2.0 AS integer)", Eq),
    ("CAST(1.2 AS int)", "CAST(1.2 AS integer)", Unknown),
    (
        "CAST(-2.5 AS int)",
        "CAST(-2.5 AS integer)",
        Diff("equiv.cast-rounding"),
    ),
    // trunc of an integer is trunc(double precision) in PostgreSQL.
    ("CAST(B AS bigint)", "CAST(trunc(B) AS bigint)", Unknown),
];

#[test]
fn decimal_and_float_to_integer() {
    check(TO_INT, Dialect::Postgres);
}

/// A float without a fraction (CEILING, FLOOR, and sums, differences and
/// integer multiples of those) stored in an integer: nothing to drop or
/// round, so the same on both sides. Any operand that may have a fraction
/// brings the rounding difference back.
#[test]
fn whole_float_to_integer() {
    let upd = |a: &str, b: &str| {
        (
            format!("!UPDATE dbo.M SET Q = {a} WHERE Id = 1;"),
            format!("!UPDATE M SET Q = {b} WHERE Id = 1;"),
        )
    };
    let cases = [
        (upd("CEILING(F)", "CEILING(F)"), Eq),
        (upd("1 + FLOOR(F)", "1 + FLOOR(F)"), Eq),
        (upd("5 - CEILING(F * 10)", "5 - CEILING(F * 10)"), Eq),
        (
            upd("Q * (1 + FLOOR(F * 10))", "Q * (1 + FLOOR(F * 10))"),
            Eq,
        ),
        (upd("B - Q - FLOOR(F)", "B - Q - FLOOR(F)"), Eq),
        (upd("FLOOR(F) + CEILING(F)", "FLOOR(F) + CEILING(F)"), Eq),
        // trunc of a whole float is that float.
        (upd("Q * (1 + FLOOR(F))", "trunc(Q * (1 + FLOOR(F)))"), Eq),
        (upd("1 + FLOOR(F)", "2 + FLOOR(F)"), Unknown),
        (upd("1 + F", "1 + F"), Diff("equiv.cast-rounding")),
        (upd("F * Q", "F * Q"), Diff("equiv.cast-rounding")),
        (
            upd("FLOOR(F) + F", "FLOOR(F) + F"),
            Diff("equiv.cast-rounding"),
        ),
        (
            upd("FLOOR(F) - F", "FLOOR(F) - F"),
            Diff("equiv.cast-rounding"),
        ),
        // A decimal has a fraction, and a real is rounded apart.
        (
            upd("FLOOR(F) + D", "FLOOR(F) + D"),
            Diff("equiv.cast-rounding"),
        ),
        (upd("FLOOR(F) * 0.5", "FLOOR(F) * 0.5"), Unknown),
        (upd("FLOOR(F) / 2", "FLOOR(F) / 2"), Unknown),
        (upd("FLOOR(F) + R", "FLOOR(F) + R"), Unknown),
    ];
    let cases: Vec<(&str, &str, Want)> = cases
        .iter()
        .map(|((a, b), w)| (a.as_str(), b.as_str(), *w))
        .collect();
    check(&cases, Dialect::Postgres);
    // One of several values (CASE, IIF, COALESCE, ISNULL) is whole only if
    // every one is: with Q = 2 and F = 1.5 the first stores 1 in SQL Server
    // and 2 in PostgreSQL.
    let same = |x: &str| (upd(x, x), Diff("equiv.cast-rounding"));
    let cases = [
        same("CASE WHEN Q = 1 THEN FLOOR(F) ELSE F END"),
        same("CASE WHEN Q = 1 THEN FLOOR(F) ELSE F + 0.5 END"),
        same("CASE WHEN Q = 1 THEN FLOOR(F) ELSE 0.5 END"),
        same("CASE WHEN Q = 1 THEN FLOOR(F) ELSE D END"),
        same("CASE WHEN Q = 1 THEN F ELSE FLOOR(F) END"),
        // An integer first branch does not make the float one whole.
        same("CASE WHEN Q = 1 THEN Q ELSE F END"),
        // Decimals of several scales: not shown equal.
        (
            upd(
                "CASE WHEN Q = 1 THEN Q ELSE D END",
                "CASE WHEN Q = 1 THEN Q ELSE D END",
            ),
            Unknown,
        ),
        (
            upd(
                "CASE WHEN Q = 1 THEN D0 ELSE D END",
                "CASE WHEN Q = 1 THEN D0 ELSE D END",
            ),
            Unknown,
        ),
        same("COALESCE(FLOOR(F), F)"),
        same("COALESCE(FLOOR(F), 0.5)"),
        same("COALESCE(Q, F)"),
        // An operand of unknown type may have a fraction.
        same("FLOOR(F) + (SELECT x FROM Nope)"),
        same("CASE WHEN Q = 1 THEN FLOOR(F) ELSE (SELECT x FROM Nope) END"),
        (
            upd(
                "CASE WHEN Q = 1 THEN D0 ELSE (SELECT x FROM Nope) END",
                "CASE WHEN Q = 1 THEN D0 ELSE (SELECT x FROM Nope) END",
            ),
            Unknown,
        ),
        (
            upd(
                "IIF(Q = 1, FLOOR(F), F)",
                "CASE WHEN Q = 1 THEN FLOOR(F) ELSE F END",
            ),
            Diff("equiv.cast-rounding"),
        ),
        (
            upd("ISNULL(FLOOR(F), F + 0.5)", "COALESCE(FLOOR(F), F + 0.5)"),
            Diff("equiv.cast-rounding"),
        ),
        (
            upd(
                "CASE WHEN Q = 1 THEN FLOOR(F) * 2 ELSE F * 2 END",
                "CASE WHEN Q = 1 THEN FLOOR(F) * 2 ELSE F * 2 END",
            ),
            Diff("equiv.cast-rounding"),
        ),
        same("COALESCE(FLOOR(F), R)"),
        // Every value whole: still the same on both sides.
        (
            upd(
                "CASE WHEN Q = 1 THEN FLOOR(F) WHEN Q = 2 THEN Q ELSE CEILING(F) END",
                "CASE WHEN Q = 1 THEN FLOOR(F) WHEN Q = 2 THEN Q ELSE CEILING(F) END",
            ),
            Eq,
        ),
        (upd("COALESCE(FLOOR(F), Q)", "COALESCE(FLOOR(F), Q)"), Eq),
        (
            upd("COALESCE(FLOOR(F), NULL)", "COALESCE(FLOOR(F), NULL)"),
            Eq,
        ),
        (
            upd(
                "ISNULL(FLOOR(F), CEILING(F))",
                "COALESCE(FLOOR(F), CEILING(F))",
            ),
            Eq,
        ),
        (
            upd(
                "CASE WHEN Q = 1 THEN FLOOR(F) END",
                "CASE WHEN Q = 1 THEN FLOOR(F) END",
            ),
            Eq,
        ),
    ];
    let cases: Vec<(&str, &str, Want)> = cases
        .iter()
        .map(|((a, b), w)| (a.as_str(), b.as_str(), *w))
        .collect();
    check(&cases, Dialect::Postgres);
    // An integer beside a value of unknown type: equal only under the
    // assumption that names the unknown type.
    let (a, b) = upd(
        "CASE WHEN Q = 1 THEN Q ELSE (SELECT x FROM Nope) END",
        "CASE WHEN Q = 1 THEN Q ELSE (SELECT x FROM Nope) END",
    );
    let r = run(&a, &b, Dialect::Postgres, true);
    assert!(
        r.assumptions.iter().any(|x| x.id == "ASM-UNTYPED-STORE"),
        "{:?} {:?}",
        r.verdict(),
        r.assumptions
    );
    // Db2 for i products are not compared.
    check(&[("F * Q", "F * Q", Unknown)], Dialect::Db2i);
}

/// Stored in an integer column or variable: the same rounding.
#[test]
fn implicit_conversion_to_integer() {
    let cases = [
        (
            "!UPDATE dbo.M SET Q = D WHERE Id = 1;",
            "!UPDATE M SET Q = D WHERE Id = 1;",
            Diff("equiv.cast-rounding"),
        ),
        (
            "!UPDATE dbo.M SET Q = D WHERE Id = 1;",
            "!UPDATE M SET Q = trunc(D) WHERE Id = 1;",
            Eq,
        ),
        (
            "!INSERT INTO dbo.M (Id, Q) VALUES (1, 2.5);",
            "!INSERT INTO M (Id, Q) VALUES (1, 2.5);",
            Diff("equiv.cast-rounding"),
        ),
        (
            "!UPDATE dbo.M SET D = D0 WHERE Id = 1;",
            "!UPDATE M SET D = D0 WHERE Id = 1;",
            Eq,
        ),
        // The same value read through a derived table keeps its type: a
        // decimal stored in an integer column still loses its fraction in
        // T-SQL and is rounded in PostgreSQL (no ASM-UNTYPED-STORE).
        (
            "!UPDATE dbo.M SET Q = (SELECT MAX(x.D) FROM (SELECT D FROM dbo.M) x) WHERE Id = 1;",
            "!UPDATE M SET Q = (SELECT MAX(x.D) FROM (SELECT D FROM M) x) WHERE Id = 1;",
            Diff("equiv.cast-rounding"),
        ),
        (
            "!UPDATE dbo.M SET Q = (SELECT MAX(x.d2) FROM (SELECT D AS d2 FROM dbo.M) x) WHERE Id = 1;",
            "!UPDATE M SET Q = (SELECT MAX(x.d2) FROM (SELECT D AS d2 FROM M) x) WHERE Id = 1;",
            Diff("equiv.cast-rounding"),
        ),
        (
            "!UPDATE dbo.M SET Q = (SELECT MAX(x.D) FROM (SELECT D FROM dbo.M) x) WHERE Id = 1;",
            "!UPDATE M SET Q = (SELECT MAX(x.D) FROM (SELECT trunc(D) AS D FROM M) x) WHERE Id = 1;",
            Unknown,
        ),
        // A subquery's derived table `x` does not change the types of the
        // outer derived table `x` (decimal outside, integer inside: the sum
        // is a decimal stored in an integer).
        (
            "!UPDATE dbo.M SET Q = (SELECT COALESCE((SELECT MAX(x.D) FROM (SELECT D FROM dbo.N) x), 0) + MAX(x.D) FROM (SELECT D FROM dbo.M) x) WHERE Id = 1;",
            "!UPDATE M SET Q = (SELECT COALESCE((SELECT MAX(x.D) FROM (SELECT D FROM N) x), 0) + MAX(x.D) FROM (SELECT D FROM M) x) WHERE Id = 1;",
            Diff("equiv.cast-rounding"),
        ),
        // The reverse: integer outside, decimal inside, but the inner one is
        // only counted, so everything stored is an integer.
        (
            "!UPDATE dbo.M SET Q = (SELECT (SELECT COUNT(*) FROM (SELECT D FROM dbo.M) x) + MAX(x.D) FROM (SELECT D FROM dbo.N) x) WHERE Id = 1;",
            "!UPDATE M SET Q = (SELECT (SELECT COUNT(*) FROM (SELECT D FROM M) x) + MAX(x.D) FROM (SELECT D FROM N) x) WHERE Id = 1;",
            Eq,
        ),
        // An integer read through a derived table is still an integer.
        (
            "!UPDATE dbo.M SET Q = (SELECT MAX(x.Q) FROM (SELECT Q FROM dbo.M) x) WHERE Id = 1;",
            "!UPDATE M SET Q = (SELECT MAX(x.Q) FROM (SELECT Q FROM M) x) WHERE Id = 1;",
            Eq,
        ),
        // char(5) 'a' stored in varchar(20): SQL Server keeps 'a    ',
        // PostgreSQL drops the trailing blanks ('a').
        (
            "!UPDATE dbo.M SET S = C WHERE Id = 1;",
            "!UPDATE M SET S = C WHERE Id = 1;",
            Unknown,
        ),
    ];
    check(&cases, Dialect::Postgres);
}

/// Literal types: float exponents, large integers, hex, N-strings.
const LITERALS: &[(&str, &str, Want)] = &[
    (
        "CAST(1.5e0 AS varchar(30))",
        "CAST(1.50e0 AS varchar(30))",
        Unknown,
    ),
    (
        "CAST(1.50e0 AS varchar(30))",
        "CAST(1.50e0 AS varchar(30))",
        Diff("equiv.float-text"),
    ),
    (
        "CAST(1.5e0 AS varchar(30))",
        "CAST(1.5e0 AS varchar(30))",
        Unknown,
    ),
    ("Q + 1e0", "Q + 1e0", Unknown),
    // int * decimal(2,1): decimal(13,1) in T-SQL, exact numeric in
    // PostgreSQL; both give 4.5 for 3 * 1.5 (eval/casts).
    ("Q * 1.5", "Q * 1.5", Eq),
    // decimal(38,10) * int needs 49 digits: T-SQL cuts the scale.
    ("Big * Q", "Big * Q", Unknown),
    ("Q + 1.5", "Q + 1.5", Eq),
    ("Q + 1", "Q + 1", Eq),
    // int in T-SQL range only; bigint in PostgreSQL, numeric(10,0) in T-SQL.
    ("Q / 7", "Q / 7", Eq),
    ("2147483648 / 7", "2147483648 / 7", Unknown),
    ("Q / 2147483648", "Q / 2147483648", Unknown),
    ("0x1F", "0x1F", Unknown),
    ("0x1F", "31", Unknown),
    ("Q + 1000", "Q + 1_000", Eq),
];

#[test]
fn literal_types() {
    check(LITERALS, Dialect::Postgres);
    // PostgreSQL N'..' is character(n), blank-padded.
    check(
        &[(
            "CASE WHEN S = N'a ' THEN 1 ELSE 0 END",
            "CASE WHEN S = N'a ' THEN 1 ELSE 0 END",
            Unknown,
        )],
        Dialect::Postgres,
    );
}

/// Numbers and times as text, and text as numbers.
const TEXT: &[(&str, &str, Want)] = &[
    ("CAST(Q AS varchar(11))", "CAST(Q AS varchar(11))", Eq),
    ("CAST(Q AS varchar(5))", "CAST(Q AS varchar(5))", Unknown),
    ("CAST(D AS varchar(30))", "CAST(D AS varchar(30))", Eq),
    ("CAST(D AS varchar(12))", "CAST(D AS varchar(12))", Eq),
    ("CAST(D AS varchar(5))", "CAST(D AS varchar(5))", Unknown),
    ("CAST(1.50 AS varchar(30))", "CAST(1.50 AS varchar(30))", Eq),
    (
        "CAST(F AS varchar(30))",
        "CAST(F AS varchar(30))",
        Diff("equiv.float-text"),
    ),
    (
        "CAST(S AS int)",
        "CAST(S AS integer)",
        Diff("equiv.cast-string-number"),
    ),
    (
        "CAST(S AS decimal(10,2))",
        "CAST(S AS decimal(10,2))",
        Diff("equiv.cast-string-number"),
    ),
    (
        "CAST(S AS float)",
        "CAST(S AS double precision)",
        Diff("equiv.cast-string-number"),
    ),
    // A string literal converts by its value: equal where both engines read
    // the same number, not compared where one may round, fail or pad.
    ("CAST('12' AS int)", "CAST('12' AS integer)", Eq),
    ("CAST('-007' AS bigint)", "CAST('-007' AS bigint)", Eq),
    (
        "CAST('1.5' AS decimal(5,1))",
        "CAST('1.5' AS numeric(5,1))",
        Eq,
    ),
    (
        "CAST('12' AS int)",
        "CAST('13' AS integer)",
        Diff("equiv.witness"),
    ),
    ("CAST('' AS int)", "CAST('' AS integer)", Unknown),
    ("CAST(' 12 ' AS int)", "CAST(' 12 ' AS integer)", Unknown),
    (
        "CAST('1.55' AS decimal(5,1))",
        "CAST('1.55' AS numeric(5,1))",
        Unknown,
    ),
    ("CAST('1.5' AS int)", "CAST('1.5' AS integer)", Unknown),
    (
        "CAST('abc' AS float)",
        "CAST('abc' AS double precision)",
        Unknown,
    ),
    (
        "CAST(T AS varchar(40))",
        "CAST(T AS varchar(40))",
        Diff("equiv.time-text"),
    ),
    (
        "CAST(Dt AS varchar(40))",
        "CAST(Dt AS varchar(40))",
        Diff("equiv.time-text"),
    ),
    (
        "CAST(Tm AS varchar(40))",
        "CAST(Tm AS varchar(40))",
        Diff("equiv.time-text"),
    ),
    (
        "CAST(Day AS varchar(40))",
        "CAST(Day AS varchar(40))",
        Unknown,
    ),
    ("CAST(S AS varchar(5))", "CAST(S AS varchar(5))", Eq),
    ("CAST(S AS char(5))", "CAST(S AS char(5))", Eq),
];

#[test]
fn text_conversions() {
    check(TEXT, Dialect::Postgres);
}

/// Decimal precision and scale, float and real.
const NUMBERS: &[(&str, &str, Want)] = &[
    ("CAST(D AS decimal(10,1))", "CAST(D AS decimal(10,1))", Eq),
    ("CAST(Q AS decimal(12,2))", "CAST(Q AS decimal(12,2))", Eq),
    (
        "CAST(F AS decimal(10,2))",
        "CAST(F AS decimal(10,2))",
        Diff("equiv.cast-rounding"),
    ),
    ("CAST(D AS float)", "CAST(D AS double precision)", Unknown),
    ("CAST(Q AS float)", "CAST(Q AS double precision)", Eq),
    ("CAST(F AS real)", "CAST(F AS double precision)", Unknown),
    ("CAST(R AS float)", "CAST(R AS double precision)", Eq),
    // T-SQL DECIMAL without precision is (18,0); PostgreSQL's is unbounded.
    ("CAST(D AS decimal)", "CAST(D AS decimal)", Unknown),
    (
        "CASE WHEN R = 0.1 THEN 1 ELSE 0 END",
        "CASE WHEN R = 0.1 THEN 1 ELSE 0 END",
        Unknown,
    ),
    (
        "CASE WHEN R = 1 THEN 1 ELSE 0 END",
        "CASE WHEN R = 1 THEN 1 ELSE 0 END",
        Eq,
    ),
    ("R + D", "R + D", Unknown),
    ("F + D", "F + D", Eq),
    ("D + D0", "D + D0", Eq),
    // A T-SQL decimal sum past 38 digits overflows; numeric does not.
    ("Big + Big", "Big + Big", Unknown),
    // tinyint + tinyint overflows at 255 in T-SQL.
    ("Ti + Ti", "Ti + Ti", Unknown),
    ("Ti + 1", "Ti + 1", Eq),
];

#[test]
fn numeric_conversions() {
    check(NUMBERS, Dialect::Postgres);
}

/// Times: fewer fractional digits round differently.
const TIMES: &[(&str, &str, Want)] = &[
    ("CAST(T AS date)", "CAST(T AS date)", Eq),
    ("CAST(Day AS datetime2(3))", "CAST(Day AS timestamp(3))", Eq),
    (
        "CAST(T AS datetime2(0))",
        "CAST(T AS timestamp(0))",
        Diff("equiv.time-rounding"),
    ),
    (
        "CAST(T AS datetime2(1))",
        "CAST(T AS timestamp(1))",
        Diff("equiv.time-rounding"),
    ),
    (
        "CAST(Tm AS time(0))",
        "CAST(Tm AS time(0))",
        Diff("equiv.time-rounding"),
    ),
    ("CAST(T AS datetime2(3))", "CAST(T AS timestamp(3))", Eq),
    // datetime counts 1/300 s.
    ("CAST(T AS datetime)", "CAST(T AS timestamp(3))", Unknown),
    // T has 3 fraction digits: datetime2(7) and timestamp(6) hold it exactly.
    ("CAST(T AS datetime2)", "CAST(T AS timestamp)", Eq),
];

#[test]
fn time_conversions() {
    check(TIMES, Dialect::Postgres);
}

/// A string literal stored in a column stands for the value it converts to,
/// kept to the column's precision and scale; one that may round, fail or
/// depend on settings is not compared.
const STORES: &[(&str, &str, Want)] = &[
    (
        "!INSERT INTO dbo.M (Id, T) VALUES (1, '20200101');",
        "!INSERT INTO M (Id, T) VALUES (1, '20200101');",
        Eq,
    ),
    (
        "!INSERT INTO dbo.M (Id, T) VALUES (1, '2020-01-01 10:00:00.123');",
        "!INSERT INTO M (Id, T) VALUES (1, '2020-01-01 10:00:00.123');",
        Eq,
    ),
    // More digits than the column keeps: each engine rounds its own way.
    (
        "!INSERT INTO dbo.M (Id, T) VALUES (1, '2020-01-01 10:00:00.1235');",
        "!INSERT INTO M (Id, T) VALUES (1, '2020-01-01 10:00:00.1235');",
        Unknown,
    ),
    (
        "!INSERT INTO dbo.M (Id, Q) VALUES (1, '12');",
        "!INSERT INTO M (Id, Q) VALUES (1, '13');",
        Diff("equiv.witness"),
    ),
    // Different dates are not explained yet, never equal.
    (
        "!INSERT INTO dbo.M (Id, T) VALUES (1, '20200101');",
        "!INSERT INTO M (Id, T) VALUES (1, '20200102');",
        Unknown,
    ),
    (
        "!INSERT INTO dbo.M (Id, Day, Q, D) VALUES (1, '20200101', '12', '1.5');",
        "!INSERT INTO M (Id, Day, Q, D) VALUES (1, '20200101', '12', '1.5');",
        Eq,
    ),
    (
        "!UPDATE dbo.M SET Q = '12', D = '-0.50' WHERE Id = 1;",
        "!UPDATE M SET Q = '12', D = '-0.50' WHERE Id = 1;",
        Eq,
    ),
    // SQL Server rounds 1.555 into decimal(10,2); not modelled.
    (
        "!UPDATE dbo.M SET D = '1.555' WHERE Id = 1;",
        "!UPDATE M SET D = '1.555' WHERE Id = 1;",
        Unknown,
    ),
    (
        "!UPDATE dbo.M SET Q = ' 12 ' WHERE Id = 1;",
        "!UPDATE M SET Q = ' 12 ' WHERE Id = 1;",
        Unknown,
    ),
    // A string column keeps the string.
    (
        "!UPDATE dbo.M SET S = '12' WHERE Id = 1;",
        "!UPDATE M SET S = '12' WHERE Id = 1;",
        Eq,
    ),
];

#[test]
fn string_literal_stores() {
    check(STORES, Dialect::Postgres);
}

/// Db2 for i: only integer and widening decimal conversions are compared.
#[test]
fn db2_conversions() {
    let cases = [
        ("CAST(Q AS bigint)", "CAST(Q AS BIGINT)", Eq),
        ("CAST(Q AS decimal(12,2))", "CAST(Q AS DECIMAL(12,2))", Eq),
        ("CAST(D AS decimal(12,3))", "CAST(D AS DECIMAL(12,3))", Eq),
        ("CAST(D AS int)", "CAST(D AS INTEGER)", Unknown),
        (
            "CAST(D AS decimal(10,1))",
            "CAST(D AS DECIMAL(10,1))",
            Unknown,
        ),
        ("CAST(F AS varchar(30))", "CAST(F AS VARCHAR(30))", Unknown),
        ("CAST(S AS int)", "CAST(S AS INTEGER)", Unknown),
    ];
    check(&cases, Dialect::Db2i);
}

/// An UPDATE of M in T-SQL and PostgreSQL, the same text past the schema.
fn update(set: &str) -> (String, String) {
    (
        format!("!UPDATE dbo.M SET {set} WHERE Id = 1;"),
        format!("!UPDATE M SET {set} WHERE Id = 1;"),
    )
}

/// A double stored in, assigned to or cast to a single (real): a value too
/// small for a single (1e-50) becomes 0 in SQL Server and raises an
/// underflow error in PostgreSQL. A column or parameter shows it; an
/// expression that holds a double is not proven.
#[test]
fn double_to_single() {
    let witness = Diff("equiv.cast-rounding");
    let updates = [
        ("R = F", witness),
        ("R = CAST(F AS real)", witness),
        ("R = F * Q", Unknown),
        ("R = R * F", Unknown),
        ("R = R * Q", Unknown),
        ("R = -F", Unknown),
        ("R = COALESCE(R, F)", Unknown),
        ("R = COALESCE(Q, F)", Unknown),
        ("R = CASE WHEN Q = 1 THEN R ELSE F END", Unknown),
        ("R = (SELECT MAX(F) FROM M)", Unknown),
        // No narrowing.
        ("R = R", Eq),
        ("F = F", Eq),
        ("F = R", Eq),
        ("R = -R", Eq),
        ("R = COALESCE(R, 0)", Eq),
        ("R = CASE WHEN Q = 1 THEN R ELSE NULL END", Eq),
        // A literal is float or decimal in T-SQL and numeric in PostgreSQL:
        // not proven, before this rule too.
        ("R = 0.5", Unknown),
        ("R = 1.5E0", Unknown),
    ];
    let owned: Vec<_> = updates.iter().map(|(s, w)| (update(s), *w)).collect();
    let mut cases: Vec<_> = owned
        .iter()
        .map(|((a, b), w)| (a.as_str(), b.as_str(), *w))
        .collect();
    cases.extend([
        ("CAST(F AS real)", "CAST(F AS real)", witness),
        ("CONVERT(real, F)", "F::real", witness),
        ("CAST(F AS float(24))", "CAST(F AS float4)", witness),
        ("CAST(R AS real)", "CAST(R AS real)", Eq),
        ("CAST(R AS float)", "CAST(R AS double precision)", Eq),
        (
            "!INSERT INTO dbo.M (Id, R) SELECT Id, F FROM dbo.M;",
            "!INSERT INTO M (Id, R) SELECT Id, F FROM M;",
            witness,
        ),
        (
            "!CREATE PROCEDURE dbo.p @x float AS UPDATE dbo.M SET R = @x;",
            "!CREATE PROCEDURE p(x double precision) LANGUAGE plpgsql AS $$ BEGIN UPDATE M SET R = x; END $$;",
            witness,
        ),
        (
            "!CREATE PROCEDURE dbo.p @x float AS DECLARE @v real; SET @v = @x; UPDATE dbo.M SET R = @v;",
            "!CREATE PROCEDURE p(x double precision) LANGUAGE plpgsql AS $$ DECLARE v real; BEGIN v := x; UPDATE M SET R = v; END $$;",
            witness,
        ),
    ]);
    check(&cases, Dialect::Postgres);
}

/// Issue #526: a CASE takes its type from its ELSE too. With every THEN a
/// NULL, a float or decimal ELSE stored in an integer is truncated by SQL
/// Server and rounded by PostgreSQL (Q = 2, F = 1.5 stores 1 and 2), not a
/// value of unknown type under ASM-UNTYPED-STORE.
#[test]
fn a_case_has_the_type_of_its_else() {
    let witness = Diff("equiv.cast-rounding");
    let updates = [
        ("Q = CASE WHEN Q = 1 THEN NULL ELSE F END", witness),
        ("Q = CASE WHEN Q = 1 THEN NULL ELSE D END", witness),
        (
            "Q = CASE Q WHEN 1 THEN NULL WHEN 2 THEN NULL ELSE F END",
            witness,
        ),
        ("Q = CASE WHEN Q = 1 THEN NULL ELSE B END", Eq),
        ("Q = CASE WHEN Q = 1 THEN NULL ELSE FLOOR(F) END", Eq),
        ("Q = CASE WHEN Q = 1 THEN F ELSE NULL END", witness),
    ];
    let owned: Vec<_> = updates.iter().map(|(s, w)| (update(s), *w)).collect();
    let mut cases: Vec<_> = owned
        .iter()
        .map(|((a, b), w)| (a.as_str(), b.as_str(), *w))
        .collect();
    cases.push((
        "!UPDATE dbo.M SET Q = IIF(Q = 1, NULL, F) WHERE Id = 1;",
        "!UPDATE M SET Q = CASE WHEN Q = 1 THEN NULL ELSE F END WHERE Id = 1;",
        witness,
    ));
    check(&cases, Dialect::Postgres);
    // A THEN of unknown type that is not NULL may be of any type (a
    // datetime read as text is 'May  6 2022  7:08AM' in SQL Server): the
    // CASE does not take its ELSE's type, and the store names
    // ASM-UNTYPED-STORE, as before #526.
    for set in [
        "S = CASE WHEN Q = 1 THEN (SELECT x FROM Nope) ELSE '20220101' END",
        "S = CASE WHEN Q = 1 THEN NULL WHEN Q = 2 THEN (SELECT x FROM Nope) ELSE S END",
        "T = CASE WHEN Q = 1 THEN (SELECT x FROM Nope) ELSE T END",
    ] {
        let (a, b) = update(set);
        let r = run(&a, &b, Dialect::Postgres, true);
        assert!(
            r.assumptions.iter().any(|x| x.id == "ASM-UNTYPED-STORE"),
            "{set}: {:?} {:?}",
            r.verdict(),
            r.assumptions
        );
    }
    // A COALESCE or CASE with a typed result keeps that type beside a value
    // of unknown type, so what reads it still sees a datetime or a
    // uniqueidentifier: a datetime as text is 'May  6 2022  7:08AM' in SQL
    // Server and '2022-05-06 07:08:09' in PostgreSQL, and the two order a
    // uniqueidentifier differently. Neither pair may be equal.
    for (a, b) in [
        (
            "!CREATE PROCEDURE dbo.c @t datetime, @s varchar(30) OUTPUT AS BEGIN SET NOCOUNT ON; SET XACT_ABORT ON; SET @s = CAST(COALESCE((SELECT b FROM dbo.X WHERE id = 1), @t) AS varchar(30)); END;",
            "!CREATE PROCEDURE c(t timestamp(3), INOUT s varchar(30)) LANGUAGE plpgsql AS $$ BEGIN s := CAST(COALESCE((SELECT b FROM X WHERE id = 1), t) AS varchar(30)); END $$;",
        ),
        (
            "!CREATE PROCEDURE dbo.d @u uniqueidentifier AS BEGIN SET NOCOUNT ON; SET XACT_ABORT ON; UPDATE dbo.Y SET v = 1 WHERE COALESCE(b, @u) < c; END;",
            "!CREATE PROCEDURE d(u uuid) LANGUAGE plpgsql AS $$ BEGIN UPDATE Y SET v = 1 WHERE COALESCE(b, u) < c; END $$;",
        ),
        (
            "!CREATE PROCEDURE dbo.e @u uniqueidentifier, @n int AS BEGIN SET NOCOUNT ON; SET XACT_ABORT ON; UPDATE dbo.Y SET v = 1 WHERE CASE WHEN @n = 1 THEN @u ELSE b END < c; END;",
            "!CREATE PROCEDURE e(u uuid, n integer) LANGUAGE plpgsql AS $$ BEGIN UPDATE Y SET v = 1 WHERE CASE WHEN n = 1 THEN u ELSE b END < c; END $$;",
        ),
    ] {
        let r = run(a, b, Dialect::Postgres, false);
        assert!(
            !matches!(
                r.verdict(),
                Verdict::Equal | Verdict::EqualUnderAssumptions
            ),
            "{a}: {:?} {:?}",
            r.verdict(),
            r.assumptions
        );
    }
    // All results typed (a NULL aside): no such assumption.
    let (a, b) = update("S = CASE WHEN Q = 1 THEN NULL ELSE S END");
    let r = run(&a, &b, Dialect::Postgres, true);
    assert!(
        r.assumptions.iter().all(|x| x.id != "ASM-UNTYPED-STORE"),
        "{:?}",
        r.assumptions
    );
}

/// A value whose type is not known may be a double: going to a single it is
/// not equal under ASM-UNTYPED-CAST. Within T-SQL the same text stays equal.
#[test]
fn unknown_to_single() {
    let (a, b) = (
        "!SELECT CAST(x AS real) FROM t;",
        "!SELECT CAST(x AS real) FROM t;",
    );
    let r = run(a, b, Dialect::Postgres, false);
    assert_eq!(r.verdict(), Verdict::Unknown, "{:?}", r.findings);
    let same = |s: &str| {
        let side = || Artifact::new("a.sql", Dialect::Tsql, s);
        diff(&side(), &side(), &Options::default()).verdict()
    };
    assert_eq!(same("SELECT CAST(x AS real) FROM t;"), Verdict::Equal);
}

/// Issue #533 item 3: the underflow witness (1e-50) claims nothing where the
/// statement may filter the value out before the conversion. A filter that
/// is the conversion itself filters nothing: PostgreSQL fails on the value
/// there. A filter on another column leaves the row possible.
#[test]
fn double_to_single_behind_a_filter() {
    let witness = Diff("equiv.cast-rounding");
    let cases = [
        (
            "!SELECT CAST(F AS real) FROM M WHERE F > 1;",
            "!SELECT CAST(F AS real) FROM M WHERE F > 1;",
            Unknown,
        ),
        (
            "!SELECT CAST(F AS real) FROM M WHERE F BETWEEN 1 AND 2;",
            "!SELECT CAST(F AS real) FROM M WHERE F BETWEEN 1 AND 2;",
            Unknown,
        ),
        (
            "!SELECT CAST(F AS real) FROM M WHERE CAST(F AS real) = 0 AND F > 1;",
            "!SELECT CAST(F AS real) FROM M WHERE CAST(F AS real) = 0 AND F > 1;",
            Unknown,
        ),
        (
            "!SELECT CASE WHEN F > 1 THEN CAST(F AS real) ELSE 0 END FROM M;",
            "!SELECT CASE WHEN F > 1 THEN CAST(F AS real) ELSE 0 END FROM M;",
            Unknown,
        ),
        (
            "!SELECT CAST(x AS real) FROM (SELECT F AS x FROM M WHERE F > 1) AS d;",
            "!SELECT CAST(x AS real) FROM (SELECT F AS x FROM M WHERE F > 1) AS d;",
            Unknown,
        ),
        (
            "!UPDATE M SET R = F WHERE F > 1;",
            "!UPDATE M SET R = F WHERE F > 1;",
            Unknown,
        ),
        (
            "!SELECT CAST(F AS real) FROM M;",
            "!SELECT CAST(F AS real) FROM M;",
            witness,
        ),
        (
            "!SELECT CAST(F AS real) FROM M WHERE CAST(F AS real) = 0;",
            "!SELECT CAST(F AS real) FROM M WHERE CAST(F AS real) = 0;",
            witness,
        ),
        (
            "!SELECT CAST(F AS real) FROM M WHERE Q = 1;",
            "!SELECT CAST(F AS real) FROM M WHERE Q = 1;",
            witness,
        ),
    ];
    check(&cases, Dialect::Postgres);
}
