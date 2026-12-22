//! T-SQL built-ins to PostgreSQL: the forms checked on SQL Server 2022 and
//! PostgreSQL 18 (eval/builtins/2026-10-29) convert and are proven by the
//! engine; the rest are refused with a reason that says why.

use sqldiff_convert::{convert, convert_with, Conversion, Status};
use sqldiff_core::Dialect;

/// One assignment in a procedure whose parameters and variables give every
/// value a type.
fn run(stmt: &str) -> (Conversion, String) {
    let src = format!(
        "CREATE PROCEDURE dbo.p @s nvarchar(100), @d datetime2, @dt datetime, @day date, @sd smalldatetime, @d0 datetime2(0), @d3 datetime2(3), @d6 datetime2(6), @d7 datetime2(7), @tm time(3), @dto datetimeoffset
AS
BEGIN
    DECLARE @r nvarchar(max);
    DECLARE @i int;
    {stmt}
END
"
    );
    let c = convert(&src, Dialect::Tsql, Dialect::Postgres).unwrap();
    let line = c
        .output
        .lines()
        .find(|l| l.trim_start().starts_with("v_r :=") || l.trim_start().starts_with("v_i :="))
        .unwrap_or_default()
        .trim()
        .to_string();
    (c, line)
}

/// The unit of the statement on line 6.
fn unit(c: &Conversion) -> &sqldiff_convert::Unit {
    c.units.iter().find(|u| u.src.line == 6).unwrap()
}

/// Converted to exactly `want`, and the engine proved it (possibly under
/// assumptions).
#[track_caller]
fn proven(stmt: &str, want: &str) {
    let (c, line) = run(stmt);
    assert_eq!(line, want, "{}", c.output);
    let u = unit(&c);
    assert_eq!(
        u.checked,
        Status::Converted,
        "{stmt}\n{:?}\n{}",
        u.notes,
        c.output
    );
    assert!(
        matches!(u.status, Status::Converted | Status::Assumptions),
        "{stmt}: {:?} {:?}",
        u.status,
        u.notes
    );
}

/// Refused, with a reason containing `why`.
#[track_caller]
fn refused(stmt: &str, why: &str) {
    let (c, _) = run(stmt);
    let u = unit(&c);
    assert_eq!(u.status, Status::NotConverted, "{stmt}\n{}", c.output);
    assert!(
        u.notes.iter().any(|n| n.text.contains(why)),
        "{stmt}: {:?}",
        u.notes
    );
}

#[test]
fn date_parts() {
    proven("SET @i = YEAR(@d);", "v_i := EXTRACT(YEAR FROM p_d)::int;");
    proven(
        "SET @i = DATEPART(month, @day);",
        "v_i := EXTRACT(month FROM p_day)::int;",
    );
    // DATEPART truncates the seconds (59.9 is 59); ::int alone would round to 60.
    proven(
        "SET @i = DATEPART(second, @d);",
        "v_i := floor(EXTRACT(SECOND FROM p_d))::int;",
    );
    proven(
        "SET @i = DATEPART(weekday, @day);",
        "v_i := (EXTRACT(DOW FROM p_day)::int + 1);",
    );
    let (c, _) = run("SET @i = DATEPART(dw, @day);");
    assert!(unit(&c)
        .notes
        .iter()
        .any(|n| n.rule == "ASM-TSQL-DATEFIRST-7"));
}

/// What the converter writes for DATEDIFF of an hour or less
/// (eval/builtins/2026-12-21-datediff).
fn boundaries(unit: &str, x: &str, y: &str) -> String {
    let (field, scale) = match unit {
        "hour" => ("hour", " / 3600"),
        "minute" => ("minute", " / 60"),
        "second" => ("second", ""),
        _ => ("milliseconds", " * 1000"),
    };
    let at = |v: &str| format!("EXTRACT(EPOCH FROM date_trunc('{field}', CAST({v} AS timestamp)))");
    format!("CAST(({} - {}){scale} AS integer)", at(y), at(x))
}

#[test]
fn datediff_of_an_hour_or_less() {
    // The exact text, once per unit.
    assert_eq!(
        boundaries("hour", "p_d", "p_day"),
        "CAST((EXTRACT(EPOCH FROM date_trunc('hour', CAST(p_day AS timestamp))) - EXTRACT(EPOCH FROM date_trunc('hour', CAST(p_d AS timestamp)))) / 3600 AS integer)"
    );
    for (words, unit) in [
        (&["hour", "hh", "HH"][..], "hour"),
        (&["minute", "mi", "n"][..], "minute"),
        (&["second", "ss", "s"][..], "second"),
    ] {
        for w in words {
            for (x, px) in [("@d", "p_d"), ("@dt", "p_dt"), ("@sd", "p_sd")] {
                proven(
                    &format!("SET @i = DATEDIFF({w}, {x}, @day);"),
                    &format!("v_i := {};", boundaries(unit, px, "p_day")),
                );
            }
        }
    }
    for w in ["millisecond", "ms"] {
        for (x, px) in [
            ("@d", "p_d"),
            ("@d0", "p_d0"),
            ("@sd", "p_sd"),
            ("@day", "p_day"),
        ] {
            proven(
                &format!("SET @i = DATEDIFF({w}, {x}, @d3);"),
                &format!("v_i := {};", boundaries("millisecond", px, "p_d3")),
            );
        }
    }
    // datetime's 1/300 s ticks, also carried by a value made from one.
    for x in [
        "@dt",
        "GETDATE()",
        "CURRENT_TIMESTAMP",
        "CAST(@dt AS datetime2)",
        "CONVERT(datetime2, @dt)",
        "CAST(CAST(@dt AS datetime2(7)) AS datetime2)",
        "DATEADD(day, 1, @dt)",
        "CAST(@s AS datetime)",
    ] {
        refused(
            &format!("SET @i = DATEDIFF(ms, {x}, @d);"),
            "made from, a datetime",
        );
        refused(
            &format!("SET @i = DATEDIFF(millisecond, @d, {x});"),
            "made from, a datetime",
        );
    }
    // Strings, time, datetimeoffset and values of unknown type.
    for x in [
        "@s",
        "'2024-01-01'",
        "@tm",
        "@dto",
        "COALESCE(@d, @dt)",
        "ISNULL(@d, @dt)",
        "CASE WHEN @i = 1 THEN @d ELSE @dt END",
    ] {
        for u in ["hour", "ms"] {
            refused(
                &format!("SET @i = DATEDIFF({u}, {x}, @d);"),
                "both values are known to be date",
            );
            refused(
                &format!("SET @i = DATEDIFF({u}, @d, {x});"),
                "both values are known to be date",
            );
        }
    }
    for u in ["week", "quarter", "microsecond", "nanosecond", "dayofyear"] {
        refused(
            &format!("SET @i = DATEDIFF({u}, @d, @d3);"),
            "DATEDIFF counts boundaries",
        );
    }
    // Day, month and year are as before.
    proven(
        "SET @i = DATEDIFF(day, @dt, @d);",
        "v_i := ((p_d)::date - (p_dt)::date);",
    );
    let (_, line) = run("SET @i = DATEDIFF(year, @day, @d);");
    assert_eq!(
        line,
        "v_i := (EXTRACT(YEAR FROM p_d) - EXTRACT(YEAR FROM p_day))::int;"
    );
}

/// What the converter writes for DATEPART of a part below a second
/// (eval/builtins/2026-12-22-datepart-fraction).
fn fraction(part: &str, x: &str) -> String {
    match part {
        "millisecond" => format!("(CAST(floor(EXTRACT(MILLISECONDS FROM {x})) AS integer) % 1000)"),
        _ => format!("(CAST(EXTRACT(MICROSECONDS FROM {x}) AS integer) % 1000000)"),
    }
}

#[test]
fn datepart_below_a_second() {
    for (words, part) in [
        (&["millisecond", "ms", "MS"][..], "millisecond"),
        (&["microsecond", "mcs", "MCS"][..], "microsecond"),
    ] {
        for w in words {
            for (x, px) in [
                ("@sd", "p_sd"),
                ("@d0", "p_d0"),
                ("@d3", "p_d3"),
                ("@d6", "p_d6"),
                ("@d7", "p_d7"),
                ("@d", "p_d"),
                ("CAST(@day AS datetime2)", "CAST(p_day AS timestamp)"),
            ] {
                proven(
                    &format!("SET @i = DATEPART({w}, {x});"),
                    &format!("v_i := {};", fraction(part, px)),
                );
            }
        }
        // A 7th digit is under ASM-FRACTIONAL-SECONDS.
        let (c, _) = run(&format!("SET @i = DATEPART({part}, @d7);"));
        assert!(
            unit(&c)
                .notes
                .iter()
                .any(|n| n.text.contains("DATEPART cuts the 7th")),
            "{:?}",
            unit(&c).notes
        );
        // The remainder stays inside a product.
        proven(
            &format!("SET @i = 2 * DATEPART({part}, @d3);"),
            &format!("v_i := 2 * {};", fraction(part, "p_d3")),
        );
        refused(
            &format!("SET @i = DATEPART({part}, @day);"),
            "an error on SQL Server for a date",
        );
        refused(
            &format!("SET @i = DATEPART({part}, @dt);"),
            "not converted for datetime",
        );
        // datetime's 1/300 s ticks carried by a value made from one.
        for x in [
            "CAST(@dt AS datetime2)",
            "CONVERT(datetime2, @dt)",
            "CAST(@dt AS smalldatetime)",
            "CAST(CAST(@dt AS datetime2(7)) AS datetime2)",
            "DATEADD(day, 1, CAST(@dt AS datetime2))",
        ] {
            refused(
                &format!("SET @i = DATEPART({part}, {x});"),
                "may be made from a datetime",
            );
        }
        for x in [
            "@s",
            "'2024-01-01'",
            "@tm",
            "@dto",
            "@nosuch",
            "COALESCE(@d, @d3)",
            "ISNULL(@d, @d3)",
            "CASE WHEN @i = 1 THEN @d ELSE @d3 END",
        ] {
            refused(
                &format!("SET @i = DATEPART({part}, {x});"),
                "known to be smalldatetime or datetime2",
            );
        }
    }
    // The other parts are as before.
    proven(
        "SET @i = DATEPART(ss, @dt);",
        "v_i := floor(EXTRACT(SECOND FROM p_dt))::int;",
    );
    for part in [
        "nanosecond",
        "week",
        "quarter",
        "dayofyear",
        "iso_week",
        "tzoffset",
    ] {
        refused(
            &format!("SET @i = DATEPART({part}, @d3);"),
            "DATEPART() is a T-SQL built-in",
        );
    }
}

/// Db2 for i output does not change.
#[test]
fn datepart_below_a_second_on_db2() {
    let src =
        "CREATE TABLE t (d datetime2(3));\nGO\nSELECT DATEPART(ms, d), DATEPART(mcs, d) FROM t;\n";
    let c = convert(src, Dialect::Tsql, Dialect::Db2i).unwrap();
    assert!(!c.output.contains("EXTRACT("), "{}", c.output);
    assert!(
        c.units.iter().flat_map(|u| &u.notes).any(|n| n.text
            == "DATEPART() is a T-SQL built-in that Db2 for i does not have; no rule yet."),
        "{:?}",
        c.units.iter().map(|u| &u.notes).collect::<Vec<_>>()
    );
}

#[test]
fn datediff_of_columns() {
    let src = "CREATE TABLE dbo.t (a datetime2(3) NULL, b datetime2(3) NULL, c datetime NULL);
GO
CREATE VIEW dbo.v AS SELECT DATEDIFF(ms, a, b) AS x FROM dbo.t;
GO
CREATE VIEW dbo.w AS SELECT DATEDIFF(ms, a, c) AS x FROM dbo.t;
GO
CREATE VIEW dbo.h AS SELECT DATEDIFF(hour, c, a) AS x FROM dbo.t;
";
    let catalog = |d, ddl: &str| vec![sqldiff_core::Artifact::new("catalog.sql", d, ddl)];
    let options = sqldiff_core::Options {
        catalog_a: catalog(
            Dialect::Tsql,
            "CREATE TABLE dbo.t (a datetime2(3) NULL, b datetime2(3) NULL, c datetime NULL);",
        ),
        catalog_b: catalog(
            Dialect::Postgres,
            "CREATE TABLE t (a timestamp(3) NULL, b timestamp(3) NULL, c timestamp(3) NULL);",
        ),
        ..sqldiff_core::Options::default()
    };
    let c = convert_with(src, Dialect::Tsql, Dialect::Postgres, &options).unwrap();
    assert!(
        c.output.contains(&boundaries("millisecond", "a", "b")),
        "{}",
        c.output
    );
    assert!(
        c.output.contains(&boundaries("hour", "c", "a")),
        "{}",
        c.output
    );
    let at = |line: usize| c.units.iter().find(|u| u.src.line == line).unwrap();
    assert_eq!(at(3).checked, Status::Converted, "{:?}", at(3).notes);
    assert_eq!(at(5).status, Status::NotConverted, "{:?}", at(5).notes);
    assert_eq!(at(7).checked, Status::Converted, "{:?}", at(7).notes);
}

#[test]
fn convert_styles() {
    proven(
        "SET @r = N'at ' + CONVERT(nvarchar(max), @d, 120);",
        "v_r := 'at ' || to_char(p_d, 'YYYY-MM-DD HH24:MI:SS');",
    );
    proven(
        "SET @r = CONVERT(varchar(20), @day, 112);",
        "v_r := to_char(p_day, 'YYYYMMDD');",
    );
    // A date prints only its date part, also in style 120.
    proven(
        "SET @r = CONVERT(varchar(30), @day, 120);",
        "v_r := to_char(p_day, 'YYYY-MM-DD');",
    );
    proven(
        "SET @r = CONVERT(nvarchar(10), @dt, 120);",
        "v_r := CAST(to_char(p_dt, 'YYYY-MM-DD HH24:MI:SS') AS varchar(10));",
    );
    // Styles 21 and 121 print the type's fraction digits.
    for st in [21, 121] {
        for (v, want) in [
            ("@dt", "to_char(p_dt, 'YYYY-MM-DD HH24:MI:SS.MS')"),
            ("@sd", "to_char(p_sd, 'YYYY-MM-DD HH24:MI:SS.MS')"),
            ("@d0", "to_char(p_d0, 'YYYY-MM-DD HH24:MI:SS')"),
            ("@d3", "to_char(p_d3, 'YYYY-MM-DD HH24:MI:SS.FF3')"),
            ("@d6", "to_char(p_d6, 'YYYY-MM-DD HH24:MI:SS.FF6')"),
            ("@day", "to_char(p_day, 'YYYY-MM-DD')"),
        ] {
            proven(
                &format!("SET @r = CONVERT(varchar(30), {v}, {st});"),
                &format!("v_r := {want};"),
            );
        }
        proven(
            &format!("SET @r = CONVERT(varchar(20), @dt, {st});"),
            "v_r := CAST(to_char(p_dt, 'YYYY-MM-DD HH24:MI:SS.MS') AS varchar(20));",
        );
        refused(
            &format!("SET @r = CONVERT(varchar(30), @d, {st});"),
            &format!("style {st} of datetime2(7)"),
        );
        refused(
            &format!("SET @r = CONVERT(varchar(30), @d7, {st});"),
            &format!("style {st} of datetime2(7)"),
        );
    }
    refused(
        "SET @r = CONVERT(varchar(30), @sd, 120);",
        "style 120 of smalldatetime",
    );
    refused("SET @r = CONVERT(varchar(30), @s, 120);", "not a date");
    refused(
        "SET @r = CONVERT(char(30), @d, 120);",
        "VARCHAR or NVARCHAR target",
    );
}

#[test]
fn character_functions() {
    proven(
        "SET @r = NCHAR(13) + NCHAR(10);",
        "v_r := chr(13) || chr(10);",
    );
    proven("SET @i = LEN(@s);", "v_i := length(rtrim(p_s));");
    proven("SET @r = REPLICATE(N'ab', 3);", "v_r := repeat('ab', 3);");
    refused("SET @r = NCHAR(200);", "UTF-16 code unit");
}

#[test]
fn charindex_of_an_empty_needle_is_zero() {
    // strpos finds '' at 1, CHARINDEX nowhere (0): only a needle that cannot
    // be empty is passed straight through. The correction keeps NULL for a
    // NULL argument, as CHARINDEX does (CHARINDEX('', NULL) is NULL).
    let (_, line) = run("SET @i = CHARINDEX(N'a', @s);");
    assert_eq!(line, "v_i := strpos(p_s, 'a');");
    let (_, line) = run("SET @i = CHARINDEX(@s + N',', N'a,b');");
    assert_eq!(line, "v_i := strpos('a,b', p_s || ',');");
    let (_, line) = run("SET @i = CHARINDEX(@s, N'abc');");
    assert_eq!(
        line,
        "v_i := (strpos('abc', p_s) - (length(p_s) = 0)::int);"
    );
    refused("SET @i = CHARINDEX(LTRIM(@s), N'abc');", "computed needle");
}

#[test]
fn database_name_is_an_assumption() {
    proven("SET @r = DB_NAME();", "v_r := current_database();");
    let (c, _) = run("SET @r = DB_NAME();");
    assert!(unit(&c)
        .notes
        .iter()
        .any(|n| n.rule == "ASM-SAME-DATABASE-NAME"));
}

#[test]
fn instance_metadata_is_refused_with_its_reason() {
    refused(
        "SET @r = CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(max));",
        "the SQL Server version",
    );
    refused("SET @r = OBJECT_DEFINITION(@@PROCID);", "@@PROCID");
    refused("SET @i = OBJECT_ID(N'dbo.t');", "SQL Server object id");
    refused(
        "SET @r = JSON_MODIFY(@s, '$.a', 1);",
        "JSON_MODIFY deletes a key",
    );
    refused(
        "SET @i = ABS(CHECKSUM(NEWID())) % 10;",
        "SQL Server's own hash",
    );
}

/// Proven under the case-insensitive collation assumption, which the unit
/// carries for the reviewer.
#[track_caller]
fn proven_ci(stmt: &str, want: &str) {
    proven(stmt, want);
    let (c, _) = run(stmt);
    let u = unit(&c);
    assert!(
        u.notes.iter().any(|n| n.rule == "ASM-CI-COLLATION"),
        "{stmt}: {:?}",
        u.notes
    );
}

#[test]
fn substring_matches_are_proven_under_the_collation_assumption() {
    proven_ci(
        "SET @r = REPLACE(@s, N'a', N'b');",
        "v_r := REPLACE(p_s, 'a', 'b');",
    );
    proven_ci("SET @i = CHARINDEX(N',', @s);", "v_i := strpos(p_s, ',');");
    proven_ci(
        "SET @i = CHARINDEX(@s, N'abc');",
        "v_i := (strpos('abc', p_s) - (length(p_s) = 0)::int);",
    );
}

/// CHARINDEX with a start position (eval/builtins/2026-10-30-am): strpos
/// of the rest of the string, moved back by start - 1, 0 when not found or
/// for an empty needle; every argument is read more than once.
#[test]
fn charindex_with_a_start_position() {
    proven_ci(
        "SET @i = CHARINDEX(N',', @s, @i + 1);",
        "v_i := ((strpos(substr(p_s, v_i + 1), ',') - 1 + greatest(v_i + 1, 1)) * (strpos(substr(p_s, v_i + 1), ',') > 0 AND length(',') > 0)::int);",
    );
    proven_ci(
        "SET @i = CHARINDEX(@s, N'a,b', 1);",
        "v_i := ((strpos(substr('a,b', 1), p_s) - 1 + greatest(1, 1)) * (strpos(substr('a,b', 1), p_s) > 0 AND length(p_s) > 0)::int);",
    );
    refused("SET @i = CHARINDEX(N',', LTRIM(@s), 2);", "start position");
    refused(
        "SET @i = CHARINDEX(N',', @s, LEN(@s) - 2);",
        "start position",
    );
}

#[test]
fn trims_and_quotes_are_proven() {
    proven("SET @r = LTRIM(RTRIM(@s));", "v_r := LTRIM(RTRIM(p_s));");
    proven("SET @r = QUOTENAME(@s);", "v_r := quote_ident(p_s);");
    let (c, _) = run("SET @r = QUOTENAME(@s);");
    assert!(unit(&c)
        .notes
        .iter()
        .any(|n| n.rule == "ASM-QUOTENAME-IDENT"));
}

/// OBJECT_NAME(@@PROCID) and OBJECT_SCHEMA_NAME(@@PROCID) in a procedure
/// are its own name and schema as the header writes them.
#[test]
fn own_name_from_procid() {
    proven("SET @r = OBJECT_NAME(@@PROCID);", "v_r := 'p';");
    proven("SET @r = OBJECT_SCHEMA_NAME(@@PROCID);", "v_r := 'dbo';");
    let (c, _) = run("SET @r = OBJECT_NAME(@@PROCID);");
    assert!(unit(&c).notes.iter().any(|n| n.rule == "ASM-PROCID-NAME"));
}

/// Where the procedure's own name or schema is not known, they stay refused.
#[test]
fn own_name_from_procid_needs_a_named_module() {
    let unit_at = |src: &str, line: usize| {
        let c = convert(src, Dialect::Tsql, Dialect::Postgres).unwrap();
        let u = c.units.iter().find(|u| u.src.line == line).unwrap().clone();
        (u, c.output)
    };
    // No schema in the header: the creator's default schema.
    let (u, out) = unit_at(
        "CREATE PROCEDURE [Get Name]\nAS\nBEGIN\n    DECLARE @r nvarchar(max);\n    SET @r = OBJECT_SCHEMA_NAME(@@PROCID);\n    SET @r = OBJECT_NAME(@@PROCID);\nEND\n",
        5,
    );
    assert_eq!(u.status, Status::NotConverted, "{out}");
    assert!(
        u.notes.iter().any(|n| n.text.contains("names no schema")),
        "{:?}",
        u.notes
    );
    assert!(out.contains("v_r := 'Get Name';"), "{out}");
    // A function may run inlined in its caller's query.
    let (u, out) = unit_at(
        "CREATE FUNCTION dbo.F()\nRETURNS nvarchar(128)\nAS\nBEGIN\n    RETURN OBJECT_NAME(@@PROCID);\nEND\n",
        5,
    );
    assert_eq!(u.status, Status::NotConverted, "{out}");
    // A script outside any module: @@PROCID is 0.
    let (u, out) = unit_at(
        "DECLARE @r nvarchar(max);\nSET @r = OBJECT_NAME(@@PROCID);\nPRINT @r;\n",
        2,
    );
    assert_eq!(u.status, Status::NotConverted, "{out}");
}

/// `CONVERT(type, 'YYYYMMDD', 112)` of a literal is the CAST of the same
/// literal for every date type (eval/builtins/2026-11-02-o/convert112-tsql.out);
/// any other literal shape or style keeps the refusal.
#[test]
fn compact_date_literal_with_style_112() {
    for (ty, pg) in [
        ("date", "date"),
        ("datetime", "timestamp(3)"),
        ("datetime2(3)", "timestamp(3)"),
        ("smalldatetime", "timestamp(0)"),
    ] {
        let src = format!(
            "CREATE FUNCTION dbo.f() RETURNS {ty}\nAS\nBEGIN\n    RETURN CONVERT({ty}, '20030701', 112);\nEND\n"
        );
        let c = convert(&src, Dialect::Tsql, Dialect::Postgres).unwrap();
        assert!(
            c.output
                .contains(&format!("RETURN CAST('20030701' AS {pg});")),
            "{ty}: {}",
            c.output
        );
        let u = c.units.iter().find(|u| u.src.line == 4).unwrap();
        assert_eq!(u.checked, Status::Converted, "{ty}: {:?}", u.notes);
    }
    for stmt in [
        "RETURN CONVERT(datetime, '2003-07-01', 112);",
        "RETURN CONVERT(datetime, '20030701', 101);",
        "RETURN CONVERT(datetime, '2003070', 112);",
    ] {
        let src = format!("CREATE FUNCTION dbo.f() RETURNS datetime\nAS\nBEGIN\n    {stmt}\nEND\n");
        let c = convert(&src, Dialect::Tsql, Dialect::Postgres).unwrap();
        let u = c.units.iter().find(|u| u.src.line == 4).unwrap();
        assert_eq!(u.status, Status::NotConverted, "{stmt}\n{}", c.output);
    }
}

/// Styles 21 and 121 of table columns: the column's type picks the format,
/// and, with the catalogs of both sides, the engine proves the written value.
#[test]
fn convert_styles_with_a_fraction_of_columns() {
    use sqldiff_core::{Artifact, Options};
    let opts = Options {
        catalog_a: vec![Artifact::new(
            "a.sql",
            Dialect::Tsql,
            "CREATE TABLE dbo.t (s varchar(40) NULL, dt datetime NULL, d3 datetime2(3) NULL, d7 datetime2(7) NULL);",
        )],
        catalog_b: vec![Artifact::new(
            "b.sql",
            Dialect::Postgres,
            "CREATE TABLE t (s varchar(40) NULL, dt timestamp(3) NULL, d3 timestamp(3) NULL, d7 timestamp(6) NULL);",
        )],
        ..Options::default()
    };
    let convert_col = |col: &str| {
        let src = format!(
            "CREATE TABLE dbo.t (s varchar(40) NULL, dt datetime NULL, d3 datetime2(3) NULL, d7 datetime2(7) NULL);
GO
CREATE PROCEDURE dbo.p AS
BEGIN
    UPDATE dbo.t SET s = CONVERT(varchar(30), {col}, 121);
END
"
        );
        convert_with(&src, Dialect::Tsql, Dialect::Postgres, &opts).unwrap()
    };
    for (col, format) in [("dt", "MS"), ("d3", "FF3")] {
        let c = convert_col(col);
        let want = format!("to_char({col}, 'YYYY-MM-DD HH24:MI:SS.{format}')");
        assert!(c.output.contains(&want), "{}", c.output);
        let u = c.units.iter().find(|u| u.src.line >= 3).unwrap();
        assert_eq!(u.checked, Status::Converted, "{:?}", u.notes);
    }
    let c = convert_col("d7");
    assert_eq!(c.counts.not_converted, 1, "{}", c.output);
    assert!(!c.output.contains("to_char("), "{}", c.output);
}

/// `COLLATE DATABASE_DEFAULT` names no collation of its own: it is dropped,
/// and the table is compared with its conversion.
#[test]
fn collate_database_default_is_dropped() {
    let src = "CREATE PROCEDURE dbo.p AS
BEGIN
    SET XACT_ABORT ON;
    CREATE TABLE #t (a nvarchar(max) COLLATE DATABASE_DEFAULT, b int);
    DROP TABLE #t;
END
GO
CREATE TABLE dbo.u (a varchar(10) COLLATE database_default NOT NULL, b int NULL);
";
    let c = convert(src, Dialect::Tsql, Dialect::Postgres).unwrap();
    assert!(!c.output.contains("COLLATE"), "{}", c.output);
    assert!(
        !c.output.to_ascii_uppercase().contains("DATABASE_DEFAULT"),
        "{}",
        c.output
    );
    for line in [4, 8] {
        let u = c.units.iter().find(|u| u.src.line == line).unwrap();
        assert_eq!(u.checked, Status::Converted, "{:?}\n{}", u.notes, c.output);
        assert!(
            u.trace
                .iter()
                .any(|s| s.rule == "tsql.table.collate-database-default"),
            "{:?}",
            u.trace
        );
    }
    // Any other name is a collation to choose, also a bracketed one.
    for name in [
        "Latin1_General_CI_AS",
        "[DATABASE_DEFAULT]",
        "DATABASE_DEFAULT_X",
    ] {
        let c = convert(
            &format!("CREATE TABLE dbo.u (a varchar(10) COLLATE {name} NULL);\n"),
            Dialect::Tsql,
            Dialect::Postgres,
        )
        .unwrap();
        assert!(
            c.output.contains("-- [not converted] column COLLATE"),
            "{name}: {}",
            c.output
        );
    }
    // Db2 for i compares by the program's sort sequence: still refused.
    let c = convert(src, Dialect::Tsql, Dialect::Db2i).unwrap();
    assert!(
        c.output.contains("column COLLATE: Db2 for i"),
        "{}",
        c.output
    );
}
