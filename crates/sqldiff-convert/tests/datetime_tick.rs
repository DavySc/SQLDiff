//! A T-SQL `datetime` column converted to PostgreSQL `timestamp(3)` is equal
//! in a conversion check under `ASM-DATETIME-TICK` (Davy, 2026-12-21; probes
//! in `eval/datetime-tick/`), and nothing near it is: other precisions,
//! smalldatetime, defaults and checks that convert a literal, Db2 for i, and
//! a plain diff.

use sqldiff_convert::{convert, Conversion, Status};
use sqldiff_core::{diff, Artifact, Dialect, Options, Verdict};

const TICK: &str = "ASM-DATETIME-TICK";

fn pg(text: &str) -> Conversion {
    convert(text, Dialect::Tsql, Dialect::Postgres).unwrap()
}

fn has(c: &Conversion, rule: &str) -> bool {
    c.units[0].notes.iter().any(|n| n.rule == rule)
}

#[test]
fn a_datetime_column_is_equal_under_the_tick_assumption() {
    let c = pg("CREATE TABLE dbo.Ev (Id int NOT NULL PRIMARY KEY, At datetime NOT NULL, Mod [datetime] NULL);\n");
    assert!(
        c.output.contains("At timestamp(3) NOT NULL"),
        "{}",
        c.output
    );
    assert_eq!(
        c.units[0].status,
        Status::Assumptions,
        "{:#?}",
        c.units[0].notes
    );
    // The engine compared the tables and found nothing.
    assert_eq!(
        c.units[0].checked,
        Status::Converted,
        "{:#?}",
        c.report.findings
    );
    assert!(has(&c, TICK), "{:#?}", c.units[0].notes);
    // PostgreSQL stores dates before 1753, which T-SQL datetime rejects.
    assert!(has(&c, "ASM-COLUMN-RANGE"), "{:#?}", c.units[0].notes);
    let note = c.units[0].notes.iter().find(|n| n.rule == TICK).unwrap();
    assert!(note.text.contains("1/300 s"), "{}", note.text);
}

#[test]
fn smalldatetime_still_differs() {
    let c = pg("CREATE TABLE dbo.Ev (Id int NOT NULL PRIMARY KEY, At smalldatetime NOT NULL);\n");
    assert_eq!(
        c.units[0].status,
        Status::Differs,
        "{:#?}",
        c.units[0].notes
    );
    assert!(!has(&c, TICK));
}

#[test]
fn a_literal_stored_in_the_column_is_not_covered() {
    // T-SQL rounds the default's .001 to .000, PostgreSQL keeps it; a check
    // that reads a literal as datetime is not modelled either.
    for col in [
        "At datetime NOT NULL DEFAULT ('2024-01-01 00:00:00.001')",
        "At datetime NOT NULL, CONSTRAINT ck CHECK (At >= '2020-01-01 00:00:00.001')",
    ] {
        let c = pg(&format!(
            "CREATE TABLE dbo.Ev (Id int NOT NULL PRIMARY KEY, {col});\n"
        ));
        assert!(
            c.units[0].status >= Status::Unproven,
            "{col}: {:#?}",
            c.units[0].notes
        );
    }
}

#[test]
fn db2_for_i_is_not_covered() {
    let c = convert(
        "CREATE TABLE dbo.Ev (Id int NOT NULL PRIMARY KEY, At datetime NOT NULL);\n",
        Dialect::Tsql,
        Dialect::Db2i,
    )
    .unwrap();
    assert!(!has(&c, TICK), "{:#?}", c.units[0].notes);
    assert!(
        c.units[0].status >= Status::Unproven,
        "{:#?}",
        c.units[0].notes
    );
}

/// Outside a conversion check the difference is reported, with its witness.
#[test]
fn a_diff_reports_the_rounding() {
    let r = diff(
        &Artifact::new(
            "a.sql",
            Dialect::Tsql,
            "CREATE TABLE dbo.Ev (Id int NOT NULL, At datetime NOT NULL);\n",
        ),
        &Artifact::new(
            "b.sql",
            Dialect::Postgres,
            "CREATE TABLE Ev (Id integer NOT NULL, At timestamp(3) NOT NULL);\n",
        ),
        &Options::default(),
    );
    assert_eq!(r.verdict(), Verdict::Different, "{:#?}", r.findings);
    assert!(r
        .findings
        .iter()
        .any(|f| f.rule == "equiv.column-type" && f.witness.contains("1/300")));
    assert!(r.assumptions.iter().all(|a| a.id != TICK));
}

/// Issue #530: the converted artifact itself compares the column with a
/// value of more digits than a tick, so the assumption is not granted.
#[test]
fn a_check_against_a_finer_column_is_not_proven() {
    let c = pg("CREATE TABLE dbo.Ev (Id int NOT NULL PRIMARY KEY, At datetime NOT NULL, B datetime2(3) NOT NULL, CONSTRAINT ck CHECK (At <= B));\n");
    assert!(
        c.units[0].status >= Status::Unproven,
        "{:#?}",
        c.units[0].notes
    );
    assert!(
        c.report
            .unknown_reasons
            .iter()
            .chain(c.report.findings.iter().map(|f| &f.witness))
            .any(|r| r.contains("column ev.at") && r.contains("ASM-DATETIME-TICK does not hold")),
        "{:#?}",
        c.report
    );
    // Against another datetime column it is.
    let c = pg("CREATE TABLE dbo.Ev (Id int NOT NULL PRIMARY KEY, At datetime NOT NULL, B datetime NOT NULL, CONSTRAINT ck CHECK (At <= B));\n");
    assert_eq!(
        c.units[0].status,
        Status::Assumptions,
        "{:#?}",
        c.units[0].notes
    );
}
