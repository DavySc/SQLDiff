//! T-SQL built-ins against the PostgreSQL forms the converter writes for
//! them. Equal only where SQL Server 2022 and PostgreSQL 18 give the same
//! value for every input of the types involved; the runs behind each case
//! are in eval/builtins/2026-10-29 (styles.py, dateparts.py, probe*.sql) and,
//! for CONVERT styles 21 and 121, eval/builtins/2026-12-21-styles121, and
//! for DATEDIFF of an hour or less, eval/builtins/2026-12-21-datediff, and for
//! DATEPART below a second, eval/builtins/2026-12-22-datepart-fraction.

use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const MS_DDL: &str = "CREATE TABLE dbo.M (Id int NOT NULL PRIMARY KEY, S varchar(20) NULL, C char(5) NULL, NC nchar(5) NULL,
  N nvarchar(max) NULL, T datetime2(3) NULL, Dt datetime NULL, Day date NULL, Tm time(3) NULL,
  Q int NULL, Dto datetimeoffset NULL, D decimal(10,2) NULL, F float NULL, S2 varchar(10) NULL,
  B bigint NULL, W nvarchar(4000) NULL, V varchar(8000) NULL,
  T0 datetime2(0) NULL, T6 datetime2(6) NULL, T7 datetime2(7) NULL, Sd smalldatetime NULL,
  Txt varchar(40) NULL, Mix datetime NULL, Z datetime2(3) NULL,
  Y datetimeoffset NULL, R real NULL);";
const PG_DDL: &str = "CREATE TABLE M (Id integer NOT NULL PRIMARY KEY, S varchar(20) NULL, C char(5) NULL, NC char(5) NULL,
  N text NULL, T timestamp(3) NULL, Dt timestamp(3) NULL, Day date NULL, Tm time(3) NULL,
  Q integer NULL, Dto timestamptz NULL, D decimal(10,2) NULL, F double precision NULL,
  S2 varchar(10) NULL, B bigint NULL, W varchar(4000) NULL, V varchar(8000) NULL,
  T0 timestamp(0) NULL, T6 timestamp(6) NULL, T7 timestamp(6) NULL, Sd timestamp(0) NULL,
  Txt varchar(40) NULL, Mix date NULL, Z timestamptz NULL,
  Y timestamp(3) NULL, R real NULL);";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Want {
    /// Equal, under these assumptions (at least).
    Eq(&'static [&'static str]),
    /// Not shown equal.
    NotEq,
}
use Want::*;

fn run(a: &str, b: &str, catalog: bool) -> Report {
    run_as(a, b, catalog, false)
}

/// `conversion`: as a conversion check runs it, where T-SQL's
/// case-insensitive string matching is flagged with ASM-CI-COLLATION.
fn run_as(a: &str, b: &str, catalog: bool, conversion: bool) -> Report {
    let _ci = sqldiff_core::equiv::compare::ci_collation_scope(conversion);
    let opts = if catalog {
        Options {
            catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, MS_DDL)],
            catalog_b: vec![Artifact::new("catalog.sql", Dialect::Postgres, PG_DDL)],
            ..Options::default()
        }
    } else {
        Options::default()
    };
    diff(
        &Artifact::new(
            "a.sql",
            Dialect::Tsql,
            format!("CREATE VIEW dbo.V AS SELECT Id, {a} AS x FROM dbo.M;"),
        ),
        &Artifact::new(
            "b.sql",
            Dialect::Postgres,
            format!("CREATE OR REPLACE VIEW V AS SELECT Id, {b} AS x FROM M;"),
        ),
        &opts,
    )
}

fn check(cases: &[(&str, &str, Want)]) {
    check_as(cases, false)
}

fn check_as(cases: &[(&str, &str, Want)], conversion: bool) {
    let mut bad = Vec::new();
    for (a, b, want) in cases {
        let r = run_as(a, b, true, conversion);
        let equal = matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions);
        let ids: Vec<_> = r.assumptions.iter().map(|x| x.id.as_str()).collect();
        let ok = match want {
            Eq(asm) => equal && asm.iter().all(|x| ids.contains(x)),
            NotEq => !equal,
        };
        if !ok {
            bad.push(format!(
                "{want:?}: got {:?} {ids:?}\n  A: {a}\n  B: {b}\n  {:?}",
                r.verdict(),
                r.findings.iter().map(|f| &f.witness).collect::<Vec<_>>()
            ));
        }
        // Without catalogs the types are unknown: what is not equal with
        // them is not equal without them either.
        if matches!(want, NotEq)
            && matches!(
                run(a, b, false).verdict(),
                Verdict::Equal | Verdict::EqualUnderAssumptions
            )
        {
            bad.push(format!("equal without catalogs\n  A: {a}\n  B: {b}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// For lists with cases over `Dt` (`datetime` against `timestamp(3)`,
/// ASM-DATETIME-TICK) or `T7` (`datetime2(7)` against `timestamp(6)`,
/// ASM-FRACTIONAL-SECONDS), one column only in a conversion check. Every case
/// is checked there, so that a near miss over such a column is refused by its
/// own guard and not by the column pair. In a plain diff the equal cases over
/// those two columns are unknown, and all the others are as in the conversion
/// check.
fn check_with_conversion(cases: &[(&str, &str, Want)]) {
    check_as(cases, true);
    for &(a, b, want) in cases {
        let over_them = a
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == "Dt" || w == "T7");
        if over_them && matches!(want, Eq(_)) {
            let r = run(a, b, true);
            assert_eq!(r.verdict(), Verdict::Unknown, "{a}: {:?}", r.findings);
        } else {
            check(&[(a, b, want)]);
        }
    }
}

#[test]
fn string_functions() {
    check(&[
        ("LEN(S)", "length(rtrim(S))", Eq(&["ASM-TSQL-LEN-BMP"])),
        ("LEN(N)", "length(rtrim(N))", Eq(&["ASM-TSQL-LEN-BMP"])),
        // LEN ignores trailing spaces.
        ("LEN(S)", "length(S)", NotEq),
        ("LEN(Q)", "length(rtrim(Q))", NotEq),
        ("REPLICATE(S, 3)", "repeat(S, 3)", Eq(&[])),
        ("REPLICATE(S, 0)", "repeat(S, 0)", Eq(&[])),
        // A negative count is NULL in T-SQL, '' in PostgreSQL.
        ("REPLICATE(S, -1)", "repeat(S, -1)", NotEq),
        ("REPLICATE(S, Q)", "repeat(S, Q)", NotEq),
        // T-SQL cuts a non-MAX result at 8,000 bytes.
        ("REPLICATE(S, 300)", "repeat(S, 300)", NotEq),
        // A MAX value is not told apart from one of unknown length, which
        // T-SQL may cut (DB_NAME() is nvarchar(128)): not shown equal.
        ("REPLICATE(N, 300)", "repeat(N, 300)", NotEq),
        (
            "REPLICATE(DB_NAME(), 3000)",
            "repeat(current_database(), 3000)",
            NotEq,
        ),
        // PostgreSQL strips char padding before repeat; T-SQL keeps it.
        ("REPLICATE(C, 3)", "repeat(C, 3)", NotEq),
        ("REPLICATE(NC, 3)", "repeat(NC, 3)", NotEq),
        ("REPLICATE(S, 3)", "repeat(S, 2)", NotEq),
    ]);
}

#[test]
fn character_codes() {
    check(&[
        ("CHAR(13)", "chr(13)", Eq(&[])),
        ("NCHAR(10)", "chr(10)", Eq(&[])),
        ("CHAR(13) + CHAR(10)", "chr(13) || chr(10)", Eq(&[])),
        ("CHAR(13)", "chr(10)", NotEq),
        // Above 127 the code page decides; 0 is an error in chr().
        ("CHAR(200)", "chr(200)", NotEq),
        ("NCHAR(0)", "chr(0)", NotEq),
        ("CHAR(Q)", "chr(Q)", NotEq),
    ]);
}

#[test]
fn date_parts() {
    check(&[
        ("YEAR(T)", "EXTRACT(YEAR FROM T)::int", Eq(&[])),
        ("MONTH(Day)", "EXTRACT(MONTH FROM Day)::int", Eq(&[])),
        ("DATEPART(year, T)", "EXTRACT(YEAR FROM T)::int", Eq(&[])),
        ("DATEPART(hh, T)", "EXTRACT(HOUR FROM T)::int", Eq(&[])),
        (
            "DATEPART(minute, Tm)",
            "EXTRACT(MINUTE FROM Tm)::int",
            Eq(&[]),
        ),
        // DATEPART truncates the seconds; ::int rounds 59.9 to 60.
        (
            "DATEPART(second, T)",
            "floor(EXTRACT(SECOND FROM T))::int",
            Eq(&[]),
        ),
        (
            "DATEPART(second, T)",
            "trunc(EXTRACT(SECOND FROM T))::int",
            Eq(&[]),
        ),
        ("DATEPART(second, T)", "EXTRACT(SECOND FROM T)::int", NotEq),
        (
            "DATEPART(weekday, Day)",
            "(EXTRACT(DOW FROM Day)::int + 1)",
            Eq(&["ASM-TSQL-DATEFIRST-7"]),
        ),
        (
            "DATEPART(weekday, Day)",
            "EXTRACT(DOW FROM Day)::int",
            NotEq,
        ),
        ("YEAR(T)", "EXTRACT(MONTH FROM T)::int", NotEq),
        // A string or a time zone: T-SQL converts or keeps the offset's
        // local time, PostgreSQL does neither the same way.
        ("YEAR(S)", "EXTRACT(YEAR FROM S::timestamp)::int", NotEq),
        ("YEAR(Dto)", "EXTRACT(YEAR FROM Dto)::int", NotEq),
        // YEAR of a time is 1900 in T-SQL.
        ("DATEPART(hour, Day)", "EXTRACT(HOUR FROM Day)::int", NotEq),
    ]);
}

/// DATEPART below a second (eval/builtins/2026-12-22-datepart-fraction).
#[test]
fn datepart_below_a_second() {
    let ms = |x: &str| format!("(CAST(floor(EXTRACT(MILLISECONDS FROM {x})) AS integer) % 1000)");
    let mcs = |x: &str| format!("(CAST(EXTRACT(MICROSECONDS FROM {x}) AS integer) % 1000000)");
    const F: &[&str] = &["ASM-FRACTIONAL-SECONDS"];
    check(&[
        ("DATEPART(millisecond, T)", &ms("T"), Eq(&[])),
        ("DATEPART(ms, T6)", &ms("T6"), Eq(&[])),
        ("DATEPART(microsecond, T0)", &mcs("T0"), Eq(&[])),
        // `Sd` is smalldatetime against timestamp(0): the two columns hold
        // different values (#528), so a read of it is not proven, whatever
        // part is taken.
        ("DATEPART(mcs, Sd)", &mcs("Sd"), NotEq),
        (
            "DATEPART(ms, CAST(Day AS datetime2(3)))",
            &ms("CAST(Day AS timestamp(3))"),
            Eq(&[]),
        ),
        (
            "DATEPART(mcs, DATEADD(day, 1, T6))",
            &mcs("T6 + make_interval(days => 1)"),
            Eq(&[]),
        ),
        // Another part, another field, another divisor.
        ("DATEPART(ms, T6)", &mcs("T6"), NotEq),
        ("DATEPART(mcs, T6)", &ms("T6"), NotEq),
        ("DATEPART(ms, T)", &ms("T6"), NotEq),
        (
            "DATEPART(ms, T)",
            &ms("T").replace("% 1000", "% 100"),
            NotEq,
        ),
        (
            "DATEPART(mcs, T)",
            &mcs("T").replace("% 1000000", "% 1000"),
            NotEq,
        ),
        (
            "DATEPART(mcs, T)",
            &mcs("T").replace("MICROSECONDS", "MILLISECONDS"),
            NotEq,
        ),
        (
            "DATEPART(ms, T)",
            &ms("T").replace("MILLISECONDS", "MICROSECONDS"),
            NotEq,
        ),
        // The whole seconds left in.
        (
            "DATEPART(ms, T)",
            "CAST(floor(EXTRACT(MILLISECONDS FROM T)) AS integer)",
            NotEq,
        ),
        (
            "DATEPART(mcs, T)",
            "CAST(EXTRACT(MICROSECONDS FROM T) AS integer)",
            NotEq,
        ),
        // Without floor the cast rounds (59.9999 to 60000).
        (
            "DATEPART(ms, T6)",
            "(CAST(EXTRACT(MILLISECONDS FROM T6) AS integer) % 1000)",
            NotEq,
        ),
        (
            "DATEPART(ms, T6)",
            &ms("T6").replace("floor", "round"),
            NotEq,
        ),
        (
            "DATEPART(ms, T6)",
            &ms("T6").replace("AS integer", "AS smallint"),
            NotEq,
        ),
        // timestamptz on the PostgreSQL side (Z is datetime2 in T-SQL).
        ("DATEPART(ms, Z)", &ms("Z"), NotEq),
        // A time zone on the T-SQL side (Y is datetimeoffset there).
        ("DATEPART(ms, Y)", &ms("Y"), NotEq),
        // datetime's ticks, directly or carried.
        ("DATEPART(ms, Dt)", &ms("Dt"), NotEq),
        ("DATEPART(mcs, Dt)", &mcs("Dt"), NotEq),
        (
            "DATEPART(ms, CAST(Dt AS datetime2))",
            &ms("CAST(Dt AS timestamp)"),
            NotEq,
        ),
        (
            "DATEPART(ms, DATEADD(day, 1, Dt))",
            &ms("Dt + make_interval(days => 1)"),
            NotEq,
        ),
        (
            "DATEPART(ms, GETDATE())",
            &ms("statement_timestamp()::timestamp"),
            NotEq,
        ),
        // A date is an error on SQL Server.
        ("DATEPART(ms, Day)", &ms("CAST(Day AS timestamp)"), NotEq),
        ("DATEPART(ms, Day)", &ms("Day"), NotEq),
        // COALESCE and CASE widen.
        (
            "DATEPART(ms, COALESCE(T, T6))",
            &ms("COALESCE(T, T6)"),
            NotEq,
        ),
        (
            "DATEPART(ms, CASE WHEN Q = 1 THEN T ELSE T6 END)",
            &ms("CASE WHEN Q = 1 THEN T ELSE T6 END"),
            NotEq,
        ),
        // A string.
        ("DATEPART(ms, S)", &ms("S::timestamp"), NotEq),
    ]);
    // datetime2(7): the 7th digit is assumed absent.
    check_as(
        &[
            ("DATEPART(ms, T7)", &ms("T7"), Eq(F)),
            ("DATEPART(mcs, T7)", &mcs("T7"), Eq(F)),
        ],
        true,
    );
}

/// A T-SQL date or string is not a value DATEPART(millisecond) is proven of,
/// even where PostgreSQL holds the column as a timestamp.
#[test]
fn datepart_below_a_second_needs_a_t_sql_timestamp() {
    let view = |d, q: &str| Artifact::new("q.sql", d, q);
    let options = Options {
        catalog_a: vec![Artifact::new(
            "catalog.sql",
            Dialect::Tsql,
            "CREATE TABLE dbo.N (Id int NOT NULL, A date NULL, S varchar(30) NULL, T datetime2(3) NULL);",
        )],
        catalog_b: vec![Artifact::new(
            "catalog.sql",
            Dialect::Postgres,
            "CREATE TABLE N (Id integer NOT NULL, A timestamp(3) NULL, S timestamp(3) NULL, T timestamp(3) NULL);",
        )],
        ..Options::default()
    };
    for (column, equal) in [("T", true), ("A", false), ("S", false)] {
        let r = diff(
            &view(
                Dialect::Tsql,
                &format!("CREATE VIEW dbo.V AS SELECT Id, DATEPART(ms, {column}) AS x FROM dbo.N;"),
            ),
            &view(
                Dialect::Postgres,
                &format!("CREATE OR REPLACE VIEW V AS SELECT Id, (CAST(floor(EXTRACT(MILLISECONDS FROM {column})) AS integer) % 1000) AS x FROM N;"),
            ),
            &options,
        );
        assert_eq!(
            matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions),
            equal,
            "{column}: {:?}",
            r.verdict()
        );
    }
}

/// PostgreSQL's form of DATEDIFF of an hour or less, as the converter writes
/// it.
fn boundaries(field: &str, scale: &str, x: &str, y: &str) -> String {
    let at = |v: &str| format!("EXTRACT(EPOCH FROM date_trunc('{field}', CAST({v} AS timestamp)))");
    format!("CAST(({} - {}){scale} AS integer)", at(y), at(x))
}

#[test]
fn datediff_of_an_hour_or_less() {
    let h = |x: &str, y: &str| boundaries("hour", " / 3600", x, y);
    let mi = |x: &str, y: &str| boundaries("minute", " / 60", x, y);
    let s = |x: &str, y: &str| boundaries("second", "", x, y);
    let ms = |x: &str, y: &str| boundaries("milliseconds", " * 1000", x, y);
    check_with_conversion(&[
        ("DATEDIFF(hour, T, T6)", &h("T", "T6"), Eq(&[])),
        ("DATEDIFF(hh, Day, T0)", &h("Day", "T0"), Eq(&[])),
        ("DATEDIFF(mi, T0, Day)", &mi("T0", "Day"), Eq(&[])),
        // `Sd` is smalldatetime against timestamp(0), which keeps seconds:
        // not one column even in a conversion check. The column pair refuses
        // these three, not DATEDIFF.
        ("DATEDIFF(mi, Sd, Day)", &mi("Sd", "Day"), NotEq),
        ("DATEDIFF(n, Dt, T)", &mi("Dt", "T"), Eq(&[])),
        ("DATEDIFF(second, Dt, T0)", &s("Dt", "T0"), Eq(&[])),
        ("DATEDIFF(second, Dt, Sd)", &s("Dt", "Sd"), NotEq),
        // The 7th digit of `T7` is assumed away (#529).
        (
            "DATEDIFF(ss, T7, T)",
            &s("T7", "T"),
            Eq(&["ASM-FRACTIONAL-SECONDS"]),
        ),
        (
            "DATEDIFF(ms, T7, T6)",
            &ms("T7", "T6"),
            Eq(&["ASM-FRACTIONAL-SECONDS"]),
        ),
        (
            "DATEDIFF(day, T7, T)",
            "(CAST(T AS date) - CAST(T7 AS date))",
            Eq(&["ASM-FRACTIONAL-SECONDS"]),
        ),
        ("DATEDIFF(millisecond, T, T6)", &ms("T", "T6"), Eq(&[])),
        ("DATEDIFF(ms, Day, T0)", &ms("Day", "T0"), Eq(&[])),
        ("DATEDIFF(ms, Day, Sd)", &ms("Day", "Sd"), NotEq),
        (
            "DATEDIFF(ms, CAST(Day AS datetime2(3)), T)",
            &ms("CAST(Day AS timestamp(3))", "T"),
            Eq(&[]),
        ),
        // y minus x: swapped operands, on either side.
        ("DATEDIFF(hour, T, T6)", &h("T6", "T"), NotEq),
        ("DATEDIFF(second, T6, T)", &s("T", "T6"), NotEq),
        // Another unit, another scale.
        ("DATEDIFF(minute, T, T6)", &h("T", "T6"), NotEq),
        (
            "DATEDIFF(minute, T, T6)",
            &boundaries("hour", " / 60", "T", "T6"),
            NotEq,
        ),
        (
            "DATEDIFF(minute, T, T6)",
            &boundaries("minute", " / 3600", "T", "T6"),
            NotEq,
        ),
        (
            "DATEDIFF(hour, T, T6)",
            &boundaries("minute", " / 3600", "T", "T6"),
            NotEq,
        ),
        (
            "DATEDIFF(second, T, T6)",
            &boundaries("second", " * 1000", "T", "T6"),
            NotEq,
        ),
        (
            "DATEDIFF(ms, T, T6)",
            &boundaries("milliseconds", "", "T", "T6"),
            NotEq,
        ),
        // Two units on the two sides of the minus.
        (
            "DATEDIFF(hour, T, T6)",
            "CAST((EXTRACT(EPOCH FROM date_trunc('hour', CAST(T6 AS timestamp))) - EXTRACT(EPOCH FROM date_trunc('minute', CAST(T AS timestamp)))) / 3600 AS integer)",
            NotEq,
        ),
        // Without the CAST, date_trunc of a date is a timestamptz.
        (
            "DATEDIFF(hour, Day, T)",
            "CAST((EXTRACT(EPOCH FROM date_trunc('hour', CAST(T AS timestamp))) - EXTRACT(EPOCH FROM date_trunc('hour', Day))) / 3600 AS integer)",
            NotEq,
        ),
        (
            "DATEDIFF(hour, T, T6)",
            &h("T", "T6").replace("AS integer)", "AS bigint)"),
            NotEq,
        ),
        (
            "DATEDIFF(hour, DATEADD(day, 1, T), T6)",
            &h("T + make_interval(days => 1)", "T6"),
            Eq(&[]),
        ),
        // Any other cast target: timestamp(0) rounds to the second.
        (
            "DATEDIFF(second, T, T6)",
            &s("T", "T6").replace("T AS timestamp", "T AS timestamp(0)"),
            NotEq,
        ),
        // A time zone on the PostgreSQL side only (Z is datetime2 in T-SQL).
        // The catalogs' types of `Z`, and of `Y` below, also differ as
        // columns, so the column pair refuses these as well.
        ("DATEDIFF(hour, Z, T)", &h("Z", "T"), NotEq),
        ("DATEDIFF(hour, T, Z)", &h("T", "Z"), NotEq),
        // A time zone on the T-SQL side only.
        ("DATEDIFF(hour, Y, T)", &h("Y", "T"), NotEq),
        ("DATEDIFF(hour, T, Y)", &h("T", "Y"), NotEq),
        // A time zone on the PostgreSQL side (Dto is timestamptz there).
        ("DATEDIFF(hour, T, T6)", &h("Dto", "T6"), NotEq),
        ("DATEDIFF(hour, Dto, T)", &h("Dto", "T"), NotEq),
        // Mix is datetime in T-SQL and date in PostgreSQL here; datetime's
        // ticks are not proven for milliseconds.
        ("DATEDIFF(ms, Dt, T)", &ms("Dt", "T"), NotEq),
        ("DATEDIFF(ms, T, Dt)", &ms("T", "Dt"), NotEq),
        (
            "DATEDIFF(ms, CAST(Dt AS datetime2), T)",
            &ms("CAST(Dt AS timestamp)", "T"),
            NotEq,
        ),
        (
            "DATEDIFF(ms, CONVERT(datetime2, Dt), T)",
            &ms("CAST(Dt AS timestamp)", "T"),
            NotEq,
        ),
        (
            "DATEDIFF(ms, DATEADD(day, 1, Dt), T)",
            &ms("Dt + make_interval(days => 1)", "T"),
            NotEq,
        ),
        // COALESCE and CASE widen; ISNULL rounds a clock read.
        (
            "DATEDIFF(hour, COALESCE(Day, Dt), T)",
            &h("COALESCE(Day, Dt)", "T"),
            NotEq,
        ),
        (
            "DATEDIFF(hour, CASE WHEN Q = 1 THEN Day ELSE Dt END, T)",
            &h("CASE WHEN Q = 1 THEN Day ELSE Dt END", "T"),
            NotEq,
        ),
        (
            "DATEDIFF(hour, T, ISNULL(Sd, SYSDATETIME()))",
            &h("T", "COALESCE(Sd, statement_timestamp()::timestamp)"),
            NotEq,
        ),
        (
            "DATEDIFF(hour, T, ISNULL(T0, SYSDATETIME()))",
            &h("T", "COALESCE(T0, statement_timestamp()::timestamp)"),
            NotEq,
        ),
        // GETDATE() is a datetime.
        (
            "DATEDIFF(ms, T, GETDATE())",
            &ms("T", "statement_timestamp()::timestamp"),
            NotEq,
        ),
        // A string operand.
        ("DATEDIFF(hour, S, T)", &h("S::timestamp", "T"), NotEq),
    ]);
}

/// `Dt` is `datetime` against `timestamp(3)`: one column only in a
/// conversion check (ASM-DATETIME-TICK), so a diff does not show its reads
/// equal.
#[test]
fn reads_of_a_datetime_column() {
    const TICK: Want = Eq(&["ASM-DATETIME-TICK"]);
    let cases = [
        ("DAY(Dt)", "EXTRACT(DAY FROM Dt)::int", TICK),
        (
            "CONVERT(nvarchar(max), Dt, 20)",
            "to_char(Dt, 'YYYY-MM-DD HH24:MI:SS')",
            TICK,
        ),
    ];
    check_with_conversion(&cases);
}

#[test]
fn convert_styles() {
    let ymdhms = "'YYYY-MM-DD HH24:MI:SS'";
    check(&[
        (
            "CONVERT(varchar(19), T, 120)",
            &format!("to_char(T, {ymdhms})"),
            Eq(&[]),
        ),
        (
            "CONVERT(varchar, T, 120)",
            &format!("to_char(T, {ymdhms})"),
            Eq(&[]),
        ),
        // A date prints only its date part in style 120.
        (
            "CONVERT(varchar(30), Day, 120)",
            "to_char(Day, 'YYYY-MM-DD')",
            Eq(&[]),
        ),
        (
            "CONVERT(varchar(30), Day, 120)",
            &format!("to_char(Day, {ymdhms})"),
            NotEq,
        ),
        (
            "CONVERT(varchar(8), Day, 112)",
            "to_char(Day, 'YYYYMMDD')",
            Eq(&[]),
        ),
        (
            "CONVERT(varchar(10), T, 23)",
            "to_char(T, 'YYYY-MM-DD')",
            Eq(&[]),
        ),
        (
            "CONVERT(varchar(10), T, 102)",
            "to_char(T, 'YYYY.MM.DD')",
            Eq(&[]),
        ),
        (
            "CONVERT(varchar(10), T, 111)",
            "to_char(T, 'YYYY/MM/DD')",
            Eq(&[]),
        ),
        (
            "CONVERT(varchar(8), T, 108)",
            "to_char(T, 'HH24:MI:SS')",
            Eq(&[]),
        ),
        // A shorter target cuts the text on both sides.
        (
            "CONVERT(varchar(10), T, 120)",
            &format!("CAST(to_char(T, {ymdhms}) AS varchar(10))"),
            Eq(&[]),
        ),
        (
            "CONVERT(varchar(10), T, 120)",
            &format!("to_char(T, {ymdhms})"),
            NotEq,
        ),
        (
            "CONVERT(varchar(30), T, 121)",
            "to_char(T, 'YYYY-MM-DD HH24:MI:SS.MS')",
            NotEq,
        ),
        (
            "CONVERT(varchar(30), T, 112)",
            &format!("to_char(T, {ymdhms})"),
            NotEq,
        ),
        (
            "CONVERT(varchar(8), Day, 108)",
            "to_char(Day, 'HH24:MI:SS')",
            NotEq,
        ),
        (
            "CONVERT(varchar(30), S, 120)",
            &format!("to_char(S::timestamp, {ymdhms})"),
            NotEq,
        ),
        (
            "CONVERT(varchar(30), Dto, 120)",
            &format!("to_char(Dto, {ymdhms})"),
            NotEq,
        ),
    ]);
}

/// COALESCE or CASE over a date and a date-time is a date-time in T-SQL
/// (SQL Server 2022 prints `2024-03-05 00:00:00` for the date in style 120,
/// PostgreSQL's to_char of the same COALESCE with 'YYYY-MM-DD' prints
/// `2024-03-05`): styles that print the two differently are not proven on
/// the type of one operand. A clock read is always a date-time.
#[test]
fn convert_styles_of_a_date_or_date_time_need_the_declared_type() {
    let ymdhms = "'YYYY-MM-DD HH24:MI:SS'";
    let mut cases: Vec<(String, String, Want)> = Vec::new();
    for x in [
        "COALESCE(Day, Dt)",
        "COALESCE(Day, T)",
        "CASE WHEN Q = 1 THEN Day ELSE T END",
        "ISNULL(COALESCE(Day, T), Day)",
    ] {
        for st in [20, 120] {
            cases.push((
                format!("CONVERT(varchar(30), {x}, {st})"),
                format!("to_char({x}, 'YYYY-MM-DD')"),
                NotEq,
            ));
        }
    }
    cases.extend([
        (
            "CONVERT(varchar(30), COALESCE(Dt, Day), 108)".to_string(),
            "to_char(COALESCE(Dt, Day), 'HH24:MI:SS')".to_string(),
            NotEq,
        ),
        // Date-only styles print the same of either.
        (
            "CONVERT(varchar(30), COALESCE(Day, Dt), 23)".to_string(),
            "to_char(COALESCE(Day, Dt), 'YYYY-MM-DD')".to_string(),
            Eq(&[]),
        ),
        (
            "CONVERT(varchar(30), ISNULL(Dt, Dt), 120)".to_string(),
            format!("to_char(COALESCE(Dt, Dt), {ymdhms})"),
            Eq(&[]),
        ),
    ]);
    let cases: Vec<(&str, &str, Want)> = cases
        .iter()
        .map(|(a, b, w)| (a.as_str(), b.as_str(), *w))
        .collect();
    check_with_conversion(&cases);
}

/// Styles 21 and 121 print the type's own fraction digits.
#[test]
fn convert_styles_with_a_fraction() {
    let base = "'YYYY-MM-DD HH24:MI:SS'";
    let ms = "'YYYY-MM-DD HH24:MI:SS.MS'";
    let ff = |p: u32| format!("'YYYY-MM-DD HH24:MI:SS.FF{p}'");
    let conv = |style: u32, x: &str| format!("CONVERT(varchar(30), {x}, {style})");
    let pg = |x: &str, f: &str| format!("to_char({x}, {f})");
    let mut cases: Vec<(String, String, Want)> = Vec::new();
    for st in [21, 121] {
        cases.extend([
            (conv(st, "Dt"), pg("Dt", ms), Eq(&[])),
            // smalldatetime against timestamp(0) is not one column, in a
            // conversion check either: the column pair, not the style.
            (conv(st, "Sd"), pg("Sd", ms), NotEq),
            (conv(st, "T"), pg("T", &ff(3)), Eq(&[])),
            (conv(st, "T6"), pg("T6", &ff(6)), Eq(&[])),
            (conv(st, "T0"), pg("T0", base), Eq(&[])),
            (
                conv(st, "Day"),
                "to_char(Day, 'YYYY-MM-DD')".into(),
                Eq(&[]),
            ),
            (conv(st, "Dt"), pg("Dt", &ff(6)), NotEq),
            (conv(st, "Dt"), pg("Dt", base), NotEq),
            // MS and FF3 print the same text, but are not the same term.
            (conv(st, "T"), pg("T", ms), NotEq),
            (conv(st, "T0"), pg("T0", ms), NotEq),
            // Seven digits, more than PostgreSQL keeps.
            (conv(st, "T7"), pg("T7", &ff(6)), NotEq),
            // The fraction formats are not taken of a date.
            (conv(st, "Day"), pg("Day", ms), NotEq),
            (conv(st, "Day"), pg("Day", &ff(3)), NotEq),
            // A shorter target cuts the text.
            (
                format!("CONVERT(varchar(20), Dt, {st})"),
                format!("CAST(to_char(Dt, {ms}) AS varchar(20))"),
                Eq(&[]),
            ),
            (
                format!("CONVERT(varchar(20), Dt, {st})"),
                pg("Dt", ms),
                NotEq,
            ),
        ]);
    }
    cases.extend([
        // A fraction format is not taken of a PostgreSQL date, also where
        // T-SQL's column is a datetime (which the column pair refuses too;
        // `Day` above pins the format).
        (conv(121, "Mix"), pg("Mix", ms), NotEq),
        (conv(121, "Mix"), pg("Mix", &ff(3)), NotEq),
        // T-SQL types these as the widest operand, datetime2(7) or a
        // date-time: seven digits, or a time of day.
        (
            conv(121, "COALESCE(T, T7)"),
            pg("COALESCE(T, T7)", &ff(3)),
            NotEq,
        ),
        (
            conv(121, "CASE WHEN Q = 1 THEN T ELSE T7 END"),
            pg("CASE WHEN Q = 1 THEN T ELSE T7 END", &ff(3)),
            NotEq,
        ),
        (
            conv(121, "COALESCE(Day, Dt)"),
            "to_char(COALESCE(Day, Dt), 'YYYY-MM-DD')".into(),
            NotEq,
        ),
        (
            conv(121, "ISNULL(COALESCE(T, T7), T)"),
            pg("COALESCE(COALESCE(T, T7), T)", &ff(3)),
            NotEq,
        ),
        (
            conv(121, "DATEADD(day, 1, COALESCE(T, T7))"),
            pg("COALESCE(T, T7) + make_interval(days => 1)", &ff(3)),
            NotEq,
        ),
        // ISNULL takes its first argument's type, DATEADD its date's.
        (
            conv(121, "ISNULL(T, T0)"),
            pg("COALESCE(T, T0)", &ff(3)),
            Eq(&[]),
        ),
        (
            conv(121, "DATEADD(day, 1, Dt)"),
            pg("Dt + make_interval(days => 1)", ms),
            Eq(&["ASM-DATEADD-RANGE"]),
        ),
        (
            conv(121, "CAST(T0 AS datetime2(3))"),
            pg("CAST(T0 AS timestamp(3))", &ff(3)),
            Eq(&[]),
        ),
    ]);
    let cases: Vec<(&str, &str, Want)> = cases
        .iter()
        .map(|(a, b, w)| (a.as_str(), b.as_str(), *w))
        .collect();
    check_with_conversion(&cases);
}

/// A derived table's column has the type of what it selects: declared for a
/// column, not for a COALESCE. A derived column is not followed back to its
/// source, so neither is proven.
#[test]
fn convert_styles_with_a_fraction_of_a_derived_column() {
    // As a conversion check, where `T7` is one column: the near miss over it
    // is refused for the derived column, not for the column pair.
    let _ci = sqldiff_core::equiv::compare::ci_collation_scope(true);
    let view = |inner: &str| {
        diff(
            &Artifact::new(
                "a.sql",
                Dialect::Tsql,
                format!("CREATE VIEW dbo.V AS SELECT d.Id, CONVERT(varchar(30), d.y, 121) AS x FROM (SELECT Id, {inner} AS y FROM dbo.M) AS d;"),
            ),
            &Artifact::new(
                "b.sql",
                Dialect::Postgres,
                format!("CREATE OR REPLACE VIEW V AS SELECT d.Id, to_char(d.y, 'YYYY-MM-DD HH24:MI:SS.FF3') AS x FROM (SELECT Id, {inner} AS y FROM M) AS d;"),
            ),
            &Options {
                catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, MS_DDL)],
                catalog_b: vec![Artifact::new("catalog.sql", Dialect::Postgres, PG_DDL)],
                ..Options::default()
            },
        )
        .verdict()
    };
    let equal = |v: Verdict| matches!(v, Verdict::Equal | Verdict::EqualUnderAssumptions);
    assert!(!equal(view("COALESCE(T, T7)")));
    assert!(!equal(view("T")));
}

/// A datetime2 of unknown precision has no format in styles 21 and 121.
#[test]
fn unknown_precision_has_no_fraction_format() {
    use sqldiff_core::equiv::canon::{style_format, StyleTy};
    for style in [21, 121] {
        assert_eq!(style_format(StyleTy::DateTime2(None), style), None);
        assert_eq!(style_format(StyleTy::DateTime2(Some(7)), style), None);
    }
}

/// The same, where the text is written to a table.
#[test]
fn convert_styles_with_a_fraction_in_an_update() {
    let update = |col: &str, format: &str| {
        diff(
            &Artifact::new(
                "a.sql",
                Dialect::Tsql,
                format!("CREATE PROCEDURE dbo.p AS UPDATE dbo.M SET Txt = CONVERT(varchar(30), {col}, 121);"),
            ),
            &Artifact::new(
                "b.sql",
                Dialect::Postgres,
                format!("CREATE PROCEDURE p() LANGUAGE plpgsql AS $$ BEGIN UPDATE M SET Txt = to_char({col}, 'YYYY-MM-DD HH24:MI:SS{format}'); END $$;"),
            ),
            &Options {
                catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, MS_DDL)],
                catalog_b: vec![Artifact::new("catalog.sql", Dialect::Postgres, PG_DDL)],
                ..Options::default()
            },
        )
        .verdict()
    };
    let equal = |v: Verdict| matches!(v, Verdict::Equal | Verdict::EqualUnderAssumptions);
    assert!(equal(update("T", ".FF3")));
    // `Dt` is one column only in a conversion check (ASM-DATETIME-TICK).
    assert_eq!(update("Dt", ".MS"), Verdict::Unknown);
    let _ci = sqldiff_core::equiv::compare::ci_collation_scope(true);
    assert!(equal(update("Dt", ".MS")), "{:?}", update("Dt", ".MS"));
    assert!(!equal(update("Dt", ".FF6")));
    assert!(!equal(update("Dt", "")));
    assert!(equal(update("T", ".FF3")));
    assert!(!equal(update("T", ".MS")));
    assert!(!equal(update("T7", ".FF6")));
    assert!(!equal(update("Day", ".MS")));
}

#[test]
fn database_name() {
    check(&[(
        "DB_NAME()",
        "current_database()",
        Eq(&["ASM-SAME-DATABASE-NAME"]),
    )]);
}

/// REPLACE and CHARINDEX match under the collation: T-SQL finds 'b' in
/// 'ABC', PostgreSQL does not. Equal only in a conversion check, under
/// ASM-CI-COLLATION; a plain diff keeps them apart.
#[test]
fn substring_matches_follow_the_collation() {
    const CI: Want = Eq(&["ASM-CI-COLLATION"]);
    check_as(
        &[
            ("REPLACE(S, 'a', 'b')", "replace(S, 'a', 'b')", CI),
            ("REPLACE(S, 'a', 'b')", "replace(S, 'a', 'c')", NotEq),
            // Shrinks: never cut, whatever the length.
            ("REPLACE(N, 'ab', 'x')", "replace(N, 'ab', 'x')", CI),
            // Grows within 4,000 characters of a known length.
            ("REPLACE(S, 'a', 'bb')", "replace(S, 'a', 'bb')", CI),
            // Grows from an unknown length: T-SQL may cut at 8,000 bytes.
            ("REPLACE(N, , '')", "replace(N, , '')", NotEq),
            ("REPLACE(S, S2, N)", "replace(S, S2, N)", NotEq),
            // `to` is a part of `from`: never longer, so never cut.
            ("REPLACE(V, S2 + ' ', S2)", "replace(V, S2 || ' ', S2)", CI),
            ("REPLACE(N, ' ' + S2, S2)", "replace(N, ' ' || S2, S2)", CI),
            ("REPLACE(V, S2 + ' ', S)", "replace(V, S2 || ' ', S)", NotEq),
            (
                "REPLACE(V, S2, S2 + ' ')",
                "replace(V, S2, S2 || ' ')",
                NotEq,
            ),
            // One character for one, but 😀 is two UTF-16 units (four UTF-8
            // bytes): 4,000 'a's become 8,000 units, which T-SQL cuts.
            ("REPLACE(W, N'a', N'😀')", "replace(W, 'a', '😀')", NotEq),
            ("REPLACE(V, 'a', 'é')", "replace(V, 'a', 'é')", NotEq),
            ("REPLACE(W, N'é', N'a')", "replace(W, 'é', 'a')", CI),
            // PostgreSQL strips char padding before replacing.
            ("REPLACE(C, 'a', 'b')", "replace(C, 'a', 'b')", NotEq),
            // Positions count UTF-16 units in T-SQL: ASM-TSQL-LEN-BMP too.
            (
                "CHARINDEX('a', S)",
                "strpos(S, 'a')",
                Eq(&["ASM-CI-COLLATION", "ASM-TSQL-LEN-BMP"]),
            ),
            ("CHARINDEX(',' + S2, S)", "strpos(S, ',' || S2)", CI),
            // An empty needle: CHARINDEX 0, strpos 1. The converter's
            // correction keeps NULL for a NULL argument, as CHARINDEX does.
            ("CHARINDEX(S2, S)", "strpos(S, S2)", NotEq),
            ("CHARINDEX('', S)", "strpos(S, '')", NotEq),
            (
                "CHARINDEX(S2, S)",
                "strpos(S, S2) - (length(S2) = 0)::int",
                CI,
            ),
            // The haystack tested instead of the needle.
            (
                "CHARINDEX(S2, S)",
                "strpos(S, S2) - (length(S) = 0)::int",
                NotEq,
            ),
            // A CASE giving 0 for an empty needle gives 0 for S2 = '' and
            // S NULL too, where CHARINDEX('', NULL) is NULL.
            (
                "CHARINDEX(S2, S)",
                "CASE WHEN length(S2) = 0 THEN 0 ELSE strpos(S, S2) END",
                NotEq,
            ),
            (
                "CHARINDEX('', S)",
                "CASE WHEN length('') = 0 THEN 0 ELSE strpos(S, '') END",
                NotEq,
            ),
            ("CHARINDEX('a', C)", "strpos(C, 'a')", NotEq),
            ("CHARINDEX('a', S)", "strpos(S, 'b')", NotEq),
        ],
        true,
    );
    check(&[
        ("REPLACE(S, 'a', 'b')", "replace(S, 'a', 'b')", NotEq),
        ("CHARINDEX('a', S)", "strpos(S, 'a')", NotEq),
    ]);
}

/// The converter's CHARINDEX(x, s, start). Equal under the collation for
/// every start (eval/builtins/2026-10-30-am: 576 combinations on SQL Server
/// 2022 and PostgreSQL 18); any other shape stays apart.
#[test]
fn charindex_with_a_start_position() {
    const CI: Want = Eq(&["ASM-CI-COLLATION", "ASM-TSQL-LEN-BMP"]);
    let pg = |s: &str, x: &str, st: &str| {
        format!("((strpos(substr({s}, {st}), {x}) - 1 + greatest({st}, 1)) * (strpos(substr({s}, {st}), {x}) > 0 AND length({x}) > 0)::int)")
    };
    let cases: Vec<(String, String, Want)> = vec![
        ("CHARINDEX(S2, S, Q)".into(), pg("S", "S2", "Q"), CI),
        ("CHARINDEX(S2, S, Q + 1)".into(), pg("S", "S2", "Q + 1"), CI),
        ("CHARINDEX(',', S, 1)".into(), pg("S", "','", "1"), CI),
        // Another start, string or needle.
        ("CHARINDEX(S2, S, Q)".into(), pg("S", "S2", "Q + 1"), NotEq),
        ("CHARINDEX(S2, S, Q)".into(), pg("S2", "S", "Q"), NotEq),
        // A bigint start: substr takes an integer.
        ("CHARINDEX(S2, S, B)".into(), pg("S", "S2", "B"), NotEq),
        // char pads: PostgreSQL strips the padding first.
        ("CHARINDEX('a', C, Q)".into(), pg("C", "'a'", "Q"), NotEq),
        // `strpos + start - 1` overflows for an empty needle at start
        // 2147483647; greatest(start, 0) is off by one for start 0.
        (
            "CHARINDEX(S2, S, Q)".into(),
            "((strpos(substr(S, Q), S2) + greatest(Q, 1) - 1) * (strpos(substr(S, Q), S2) > 0 AND length(S2) > 0)::int)".into(),
            NotEq,
        ),
        (
            "CHARINDEX(S2, S, Q)".into(),
            "((strpos(substr(S, Q), S2) - 1 + greatest(Q, 0)) * (strpos(substr(S, Q), S2) > 0 AND length(S2) > 0)::int)".into(),
            NotEq,
        ),
        // Without the empty-needle test: strpos finds '' at 1.
        (
            "CHARINDEX(S2, S, Q)".into(),
            "((strpos(substr(S, Q), S2) - 1 + greatest(Q, 1)) * (strpos(substr(S, Q), S2) > 0)::int)".into(),
            NotEq,
        ),
        // The two-argument form is not the three-argument one.
        ("CHARINDEX(S2, S, Q)".into(), "strpos(S, S2) - (length(S2) = 0)::int".into(), NotEq),
    ];
    let cases: Vec<(&str, &str, Want)> = cases
        .iter()
        .map(|(a, b, w)| (a.as_str(), b.as_str(), *w))
        .collect();
    check_as(&cases, true);
    check(&[(
        "CHARINDEX(S2, S, Q)",
        "((strpos(substr(S, Q), S2) - 1 + greatest(Q, 1)) * (strpos(substr(S, Q), S2) > 0 AND length(S2) > 0)::int)",
        NotEq,
    )]);
}

#[test]
fn trims_quotes_and_numbers() {
    check(&[
        // Spaces only on both sides (not tabs or NBSP).
        ("LTRIM(S)", "ltrim(S)", Eq(&[])),
        ("RTRIM(LTRIM(S))", "rtrim(ltrim(S))", Eq(&[])),
        ("LTRIM(S)", "rtrim(S)", NotEq),
        ("LTRIM(S)", "btrim(S)", NotEq),
        // PostgreSQL strips char padding first: LTRIM(' ab') of a char(6)
        // keeps 'ab   ' in T-SQL.
        ("LTRIM(C)", "ltrim(C)", NotEq),
        (
            "QUOTENAME(S)",
            "quote_ident(S)",
            Eq(&["ASM-QUOTENAME-IDENT"]),
        ),
        ("QUOTENAME(S)", "S", NotEq),
        ("CEILING(D)", "ceil(D)", Eq(&[])),
        ("CEILING(D)", "ceiling(D)", Eq(&[])),
        ("FLOOR(F)", "floor(F)", Eq(&[])),
        ("CEILING(D)", "floor(D)", NotEq),
        ("CEILING(Q)", "ceil(Q)", Eq(&[])),
        // ceil(bigint) is ceil(double precision): 9007199254740993 becomes
        // 9007199254740992.
        ("CEILING(B)", "ceil(B)", NotEq),
        ("FLOOR(B)", "floor(B)", NotEq),
        ("CEILING(B) + 1", "ceil(B) + 1", NotEq),
        ("SQRT(B)", "sqrt(B)", Eq(&[])),
        // CEILING of an int stays int in T-SQL, is double precision in
        // PostgreSQL: the division that follows differs.
        ("CEILING(Q) / 2", "ceil(Q) / 2", NotEq),
        ("SQRT(F)", "sqrt(F)", Eq(&[])),
        ("SQRT(Q)", "sqrt(Q)", Eq(&[])),
        // sqrt(numeric) is a numeric with other digits than T-SQL's float.
        ("SQRT(D)", "sqrt(D)", NotEq),
    ]);
}

/// A double times an integer is the same IEEE product on both sides
/// (eval/builtins/2026-12-21-float). Every other product or quotient of a
/// double may underflow, which is 0 in SQL Server and an error in
/// PostgreSQL.
#[test]
fn double_times_integer() {
    check(&[
        ("F * Q", "F * Q", Eq(&[])),
        ("Q * F", "F * Q", Eq(&[])),
        ("F * B", "F * B", Eq(&[])),
        ("F * 8", "F * 8", Eq(&[])),
        ("CEILING(F * 8) * 100", "ceil(F * 8) * 100", Eq(&[])),
        ("F * 8", "F * 9", NotEq),
        ("F * Q", "F * B", NotEq),
        // 1e-200 * 1e-200 is 0 in SQL Server, an underflow error in
        // PostgreSQL.
        ("F * F", "F * F", NotEq),
        ("F * D", "F * D", NotEq),
        ("F * 0.5", "F * 0.5", NotEq),
        // 5e-324 / 3 likewise.
        ("F / Q", "F / Q", NotEq),
        ("F / 3", "F / 3", NotEq),
        // real * int is a real in T-SQL, double precision in PostgreSQL.
        ("R * Q", "R * Q", NotEq),
    ]);
}

/// A construct lowered per dialect is named in the unproven message.
#[test]
fn unproven_built_ins_are_named() {
    let r = run("NEWID()", "gen_random_uuid()", true);
    assert_eq!(r.verdict(), Verdict::Unknown);
    let text = format!("{:?}", r.findings);
    assert!(
        text.contains("A has `newid()` (T-SQL) where B has `gen_random_uuid()` (PostgreSQL)"),
        "{text}"
    );
}

/// A procedure's `OBJECT_NAME(@@PROCID)` / `OBJECT_SCHEMA_NAME(@@PROCID)`
/// against the literal the converter writes: its own name and schema, letter
/// for letter, under ASM-PROCID-NAME.
#[test]
fn own_name_from_procid() {
    let run = |header: &str, a: &str, b: &str| {
        diff(
            &Artifact::new(
                "a.sql",
                Dialect::Tsql,
                format!("CREATE PROCEDURE {header}\nAS\nBEGIN\n    DECLARE @r nvarchar(max);\n    SET @r = {a};\n    INSERT INTO dbo.L (s) VALUES (@r);\nEND\n"),
            ),
            &Artifact::new(
                "b.sql",
                Dialect::Postgres,
                format!("CREATE OR REPLACE PROCEDURE p()\nLANGUAGE plpgsql\nAS $$\nDECLARE\n    v_r text;\nBEGIN\n    v_r := {b};\n    INSERT INTO L (s) VALUES (v_r);\nEND;\n$$;\n"),
            ),
            &Options {
                catalog_a: vec![Artifact::new("c.sql", Dialect::Tsql, "CREATE TABLE dbo.L (s nvarchar(max) NULL);")],
                catalog_b: vec![Artifact::new("c.sql", Dialect::Postgres, "CREATE TABLE L (s text NULL);")],
                ..Options::default()
            },
        )
    };
    let equal = |r: &Report| matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions);
    let r = run("[dbo].[Proc_A]", "OBJECT_NAME(@@PROCID)", "'Proc_A'");
    assert!(equal(&r), "{:?} {:?}", r.verdict(), r.findings);
    assert!(r.assumptions.iter().any(|x| x.id == "ASM-PROCID-NAME"));
    let r = run("[dbo].[Proc_A]", "OBJECT_SCHEMA_NAME(@@PROCID)", "'dbo'");
    assert!(equal(&r), "{:?} {:?}", r.verdict(), r.findings);
    // Another name, another letter case, another schema.
    for (header, a, b) in [
        ("[dbo].[Proc_A]", "OBJECT_NAME(@@PROCID)", "'Proc_B'"),
        ("[dbo].[Proc_A]", "OBJECT_NAME(@@PROCID)", "'proc_a'"),
        ("[dbo].[Proc_A]", "OBJECT_SCHEMA_NAME(@@PROCID)", "'Proc_A'"),
        ("Sales.Proc_A", "OBJECT_SCHEMA_NAME(@@PROCID)", "'dbo'"),
        // No schema in the header: the creator's default schema, unknown.
        ("Proc_A", "OBJECT_SCHEMA_NAME(@@PROCID)", "'dbo'"),
        // Another object's id.
        ("[dbo].[Proc_A]", "OBJECT_NAME(@@SPID)", "'Proc_A'"),
    ] {
        let r = run(header, a, b);
        assert!(!equal(&r), "{header} {a} = {b}: {:?}", r.verdict());
    }
}

/// A function's `@@PROCID` may be its caller's: SQL Server runs an inline
/// table-valued function, and a scalar function it inlines, inside the
/// calling query. Never folded there.
#[test]
fn own_name_from_procid_not_in_functions() {
    let r = diff(
        &Artifact::new(
            "a.sql",
            Dialect::Tsql,
            "CREATE FUNCTION dbo.F()\nRETURNS nvarchar(128)\nAS\nBEGIN\n    RETURN OBJECT_NAME(@@PROCID);\nEND\n",
        ),
        &Artifact::new(
            "b.sql",
            Dialect::Postgres,
            "CREATE OR REPLACE FUNCTION F() RETURNS text\nLANGUAGE plpgsql\nAS $$\nBEGIN\n    RETURN 'F';\nEND;\n$$;\n",
        ),
        &Options::default(),
    );
    assert!(
        !matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions),
        "{:?}",
        r.verdict()
    );
}

/// SUBSTRING and NULLIF, as in Ola Hallengren's list splits. SUBSTRING gave
/// the same result on SQL Server 2022 and PostgreSQL 18 for all 480 string,
/// start and length combinations of eval/cte/2026-10-30 (NULL, negative,
/// zero, past either end, the 32-bit bounds, errors for a negative
/// length).
#[test]
fn substring_and_nullif() {
    check(&[
        (
            "SUBSTRING(S, Q, 2)",
            "SUBSTRING(S, Q, 2)",
            Eq(&["ASM-TSQL-LEN-BMP"]),
        ),
        (
            "SUBSTRING(N, Q, Q)",
            "substr(N, Q, Q)",
            Eq(&["ASM-TSQL-LEN-BMP"]),
        ),
        ("SUBSTRING(S, Q, 2)", "SUBSTRING(S, Q, 3)", NotEq),
        ("SUBSTRING(S, Q, 2)", "SUBSTRING(S, 2, Q)", NotEq),
        // char padding: PostgreSQL strips it first.
        ("SUBSTRING(C, Q, 2)", "SUBSTRING(C, Q, 2)", NotEq),
        // substring takes an integer.
        ("SUBSTRING(S, B, 2)", "SUBSTRING(S, B, 2)", NotEq),
        ("NULLIF(Q, 0)", "NULLIF(Q, 0)", Eq(&[])),
        ("NULLIF(B, Q)", "NULLIF(B, Q)", Eq(&[])),
        ("NULLIF(Q, 0)", "NULLIF(Q, 1)", NotEq),
        ("NULLIF(Q, 0)", "NULLIF(0, Q)", NotEq),
        // Strings compare under the collation.
        ("NULLIF(S, 'a')", "NULLIF(S, 'a')", NotEq),
    ]);
    // CHARINDEX in a MAX string is a bigint (SQL Server 2022), as LEN is:
    // ISNULL then keeps the replacement whole, as COALESCE does. With a
    // start position too.
    check_as(
        &[
            (
                "ISNULL(NULLIF(CHARINDEX(',', N), 0), LEN(N) + 1)",
                "COALESCE(NULLIF(strpos(N, ','), 0), length(rtrim(N)) + 1)",
                Eq(&["ASM-CI-COLLATION", "ASM-TSQL-LEN-BMP"]),
            ),
            (
                "ISNULL(NULLIF(CHARINDEX(',', N, Q), 0), LEN(N) + 1)",
                "COALESCE(NULLIF(((strpos(substr(N, Q), ',') - 1 + greatest(Q, 1)) * (strpos(substr(N, Q), ',') > 0 AND length(',') > 0)::int), 0), length(rtrim(N)) + 1)",
                Eq(&["ASM-CI-COLLATION", "ASM-TSQL-LEN-BMP"]),
            ),
        ],
        true,
    );
}

/// The table comparison reads a T-SQL `COLLATE DATABASE_DEFAULT` column as
/// the plain column, and only that collation name.
#[test]
fn collate_database_default_compares_as_the_plain_column() {
    let _ci = sqldiff_core::equiv::compare::ci_collation_scope(true);
    let run = |a: &str| {
        diff(
            &Artifact::new(
                "a.sql",
                Dialect::Tsql,
                format!("CREATE TABLE dbo.u (a varchar(10) {a} NOT NULL, b int NULL);"),
            ),
            &Artifact::new(
                "b.sql",
                Dialect::Postgres,
                "CREATE TABLE u (a varchar(10) NOT NULL, b integer NULL);",
            ),
            &Options::default(),
        )
    };
    let plain = run("");
    let default = run("COLLATE DATABASE_DEFAULT");
    let ids = |r: &Report| {
        r.assumptions
            .iter()
            .map(|x| x.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(default.verdict(), plain.verdict());
    assert_eq!(ids(&default), ids(&plain));
    assert!(
        matches!(
            default.verdict(),
            Verdict::Equal | Verdict::EqualUnderAssumptions
        ),
        "{:?}",
        default.findings
    );
    for other in [
        "COLLATE Latin1_General_CI_AS",
        "COLLATE Latin1_General_BIN2",
        "COLLATE [DATABASE_DEFAULT]",
    ] {
        assert!(
            !matches!(
                run(other).verdict(),
                Verdict::Equal | Verdict::EqualUnderAssumptions
            ),
            "{other}"
        );
    }
}

/// ISNULL converts its replacement to the first argument's type. A clock
/// read has a type without precision, which is not "fits any precision"
/// (#525): SYSDATETIME() is datetime2(7), GETDATE() datetime.
#[test]
fn isnull_does_not_keep_a_clock_read_in_a_coarser_type() {
    let ms = "CREATE TABLE dbo.M (Sd smalldatetime NULL, Dt datetime NULL, \
              T0 datetime2(0) NULL, T6 datetime2(6) NULL, T7 datetime2(7) NULL);";
    let pg = "CREATE TABLE M (Sd timestamp(0) NULL, Dt timestamp(3) NULL, \
              T0 timestamp(0) NULL, T6 timestamp(6) NULL, T7 timestamp(6) NULL);";
    let report = |a: &str, b: &str, db: Dialect, ddl_a: &str, ddl_b: &str| {
        let opts = Options {
            catalog_a: vec![Artifact::new("catalog.sql", Dialect::Tsql, ddl_a)],
            catalog_b: vec![Artifact::new("catalog.sql", db, ddl_b)],
            ..Options::default()
        };
        diff(
            &Artifact::new("a.sql", Dialect::Tsql, a),
            &Artifact::new("b.sql", db, b),
            &opts,
        )
    };
    let equal = |r: &Report| matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions);
    let tsql = |x: &str, y: &str| {
        let a = format!("SELECT {x} AS v FROM dbo.M;");
        let b = format!("SELECT {y} AS v FROM dbo.M;");
        report(&a, &b, Dialect::Tsql, ms, ms)
    };

    // The issue's pair, and the same against PostgreSQL's other clocks. `Sd`
    // and timestamp(0) are not one column (#528), so `T0`, which is, keeps
    // the ISNULL rounding the reason for its cases.
    for col in ["Sd", "T0"] {
        for clock in ["statement_timestamp()::timestamp", "now()::timestamp"] {
            let r = report(
                &format!("SELECT ISNULL({col}, SYSDATETIME()) AS v FROM dbo.M;"),
                &format!("SELECT COALESCE({col}, {clock}) AS v FROM M;"),
                Dialect::Postgres,
                ms,
                pg,
            );
            assert!(!equal(&r), "{col} {clock}: {:?}", r.verdict());
        }
    }

    // COALESCE returns the clock as it is, ISNULL rounds it.
    for (col, clock) in [
        ("Sd", "SYSDATETIME()"),
        ("Dt", "SYSDATETIME()"),
        ("T0", "SYSDATETIME()"),
        ("T6", "SYSDATETIME()"),
        ("Sd", "GETDATE()"),
        ("Sd", "CURRENT_TIMESTAMP"),
    ] {
        let r = tsql(
            &format!("ISNULL({col}, {clock})"),
            &format!("COALESCE({col}, {clock})"),
        );
        assert_eq!(r.verdict(), Verdict::Different, "{col} {clock}");
        assert!(r.findings.iter().any(|f| f.rule == "equiv.isnull-type"));
    }

    // Not known to be cut off or kept: not proven.
    for (col, value) in [
        ("T0", "GETDATE()"),
        ("T6", "CURRENT_TIMESTAMP"),
        ("T0", "DATEADD(day, 1, SYSDATETIME())"),
    ] {
        let r = tsql(
            &format!("ISNULL({col}, {value})"),
            &format!("COALESCE({col}, {value})"),
        );
        assert_eq!(r.verdict(), Verdict::Unknown, "{col} {value}");
    }
    let r = tsql("ISNULL(GETDATE(), SYSDATETIME())", "GETDATE()");
    assert!(!equal(&r), "{:?}", r.verdict());

    // The type holds the value: ISNULL stays COALESCE.
    for (col, value) in [
        ("T7", "SYSDATETIME()"),
        ("T7", "GETDATE()"),
        ("T7", "DATEADD(day, 1, SYSDATETIME())"),
        ("Dt", "GETDATE()"),
        ("Dt", "CURRENT_TIMESTAMP"),
        ("Sd", "Sd"),
        ("T6", "T0"),
    ] {
        let r = tsql(
            &format!("ISNULL({col}, {value})"),
            &format!("COALESCE({col}, {value})"),
        );
        assert!(equal(&r), "{col} {value}: {:?}", r.verdict());
    }
    // Typed operands as before.
    for (col, value) in [("T0", "T6"), ("Sd", "T6"), ("T7", "Dt")] {
        let r = tsql(
            &format!("ISNULL({col}, {value})"),
            &format!("COALESCE({col}, {value})"),
        );
        assert_eq!(r.verdict(), Verdict::Different, "{col} {value}");
    }

    // A store: the two catalogs' columns round the clock differently.
    let other = ms.replace("Sd smalldatetime", "Sd datetime2(7)");
    for clock in ["SYSDATETIME()", "GETDATE()"] {
        let r = report(
            &format!("UPDATE dbo.M SET Sd = {clock};"),
            &format!("UPDATE dbo.M SET Sd = ({clock});"),
            Dialect::Tsql,
            ms,
            &other,
        );
        assert!(!equal(&r), "store {clock}: {:?}", r.verdict());
    }
}
