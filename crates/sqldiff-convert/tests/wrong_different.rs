//! Differences the engine reported for conversions that behave the same
//! (plan W3, 2026-12-21), each with the near miss that stays a difference.

use sqldiff_convert::{convert, Conversion, Status};
use sqldiff_core::Dialect;

fn pg(text: &str) -> Conversion {
    convert(text, Dialect::Tsql, Dialect::Postgres).unwrap()
}

fn finds(c: &Conversion, rule: &str) -> bool {
    c.report.findings.iter().any(|f| f.rule == rule)
}

/// `PRINT` of a string constant cannot fail (SQL Server 2022,
/// `eval/datetime-tick/print-tsql.out`), so T-SQL never "goes on after its
/// error" where PostgreSQL stops.
#[test]
fn a_print_of_a_string_constant_cannot_fail() {
    let c = pg("PRINT '';\nPRINT N'*** Dropping Database';\nPRINT 'done';\nGO\n");
    assert!(
        !finds(&c, "equiv.error-continues"),
        "{:#?}",
        c.report.findings
    );
    for u in &c.units {
        assert!(u.status <= Status::Assumptions, "{:#?}", u.notes);
    }
    assert!(c.output.contains("RAISE NOTICE '%', '';"), "{}", c.output);
}

/// A statement that can fail before the PRINT still goes on in T-SQL only.
#[test]
fn a_statement_that_can_fail_before_a_print_still_differs() {
    let c = pg("DELETE FROM dbo.t WHERE id = 1;\nPRINT 'done';\nGO\n");
    assert!(
        finds(&c, "equiv.error-continues"),
        "{:#?}",
        c.report.findings
    );
    // A PRINT that converts its operand can fail (Msg 245): not a constant.
    let c = pg("DECLARE @n int = 1;\nPRINT 'a' + @n;\nPRINT 'done';\nGO\n");
    assert!(
        c.units.iter().any(|u| u.status > Status::Assumptions),
        "{:#?}",
        c.report.findings
    );
}

/// Only a string constant is one that cannot fail (#531): a PRINT of any
/// other operand may, and the batch then goes on, even where the engine
/// otherwise compares the PRINT.
#[test]
fn a_print_of_more_than_a_string_constant_can_fail() {
    for operand in ["'a' + 'b'", "1"] {
        let c = pg(&format!("PRINT {operand};\nPRINT 'done';\nGO\n"));
        assert!(
            finds(&c, "equiv.error-continues"),
            "{operand}: {:#?}",
            c.report.findings
        );
    }
}

/// A type the file creates itself is its own, even when PostgreSQL has a
/// built-in of that name (`name`): no "is a PostgreSQL type" finding on the
/// T-SQL side.
#[test]
fn an_alias_type_named_like_a_postgres_type_is_the_files_own() {
    let table = "CREATE TABLE dbo.T ([Id] int NOT NULL, [Name] [Name] NOT NULL, Other dbo.Name NULL);\nGO\n";
    let c = pg(&format!(
        "CREATE TYPE [dbo].[Name] FROM nvarchar(50) NULL;\nGO\n{table}"
    ));
    assert!(!finds(&c, "bind.unknown-type"), "{:#?}", c.report.findings);
    assert!(c.units.iter().all(|u| u.status != Status::Differs));
    // The user type itself is not compared yet: not proven, not equal.
    assert!(c.units.iter().all(|u| u.status >= Status::Unproven));
    // Without the CREATE TYPE the name is PostgreSQL's built-in, as before.
    let c = pg(table);
    assert!(finds(&c, "bind.unknown-type"), "{:#?}", c.report.findings);
}
