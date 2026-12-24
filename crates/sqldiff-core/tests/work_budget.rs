//! The behaviour model spends a counted amount of work per routine pair and
//! per file. When it runs out, the pairs not compared are reported as
//! "not proven" (`equiv.budget`) on the routine's statements, never as
//! equal; a normal routine never meets the budget.

use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const ROUTINE: &str = "CREATE PROCEDURE dbo.adjust @Item int, @Delta int AS
BEGIN
  SET XACT_ABORT ON;
  BEGIN TRAN;
  UPDATE dbo.stock SET qty = qty + @Delta WHERE item_id = @Item;
  IF @@ROWCOUNT = 0
    INSERT INTO dbo.stock (item_id, qty) VALUES (@Item, @Delta);
  INSERT INTO dbo.stock_log (item_id, delta) VALUES (@Item, @Delta);
  COMMIT;
END
GO
";

fn run(budgets: Option<(u64, u64)>) -> Report {
    diff(
        &Artifact::new("a.sql", Dialect::Tsql, ROUTINE.to_string()),
        &Artifact::new("b.sql", Dialect::Tsql, ROUTINE.to_string()),
        &Options {
            work_budgets: budgets,
            ..Options::default()
        },
    )
}

fn budget_findings(r: &Report) -> usize {
    r.findings
        .iter()
        .filter(|f| f.rule == "equiv.budget" && f.verdict == Verdict::Unknown)
        .count()
}

#[test]
fn a_routine_within_budget_has_no_budget_finding() {
    assert_eq!(budget_findings(&run(None)), 0);
}

#[test]
fn a_routine_over_its_routine_budget_is_not_proven() {
    let r = run(Some((2, u64::MAX)));
    assert!(budget_findings(&r) > 0, "{:#?}", r.findings);
    assert!(witnesses(&r)
        .iter()
        .all(|w| w.contains("routine comparison budget")));
}

#[test]
fn a_routine_over_the_file_budget_is_not_proven() {
    let r = run(Some((u64::MAX, 2)));
    assert!(budget_findings(&r) > 0, "{:#?}", r.findings);
    assert!(witnesses(&r)
        .iter()
        .all(|w| w.contains("file comparison budget")));
}

/// The witnesses of the budget findings: they name the cap that was hit.
fn witnesses(r: &Report) -> Vec<&str> {
    r.findings
        .iter()
        .filter(|f| f.rule == "equiv.budget")
        .map(|f| f.witness.as_str())
        .collect()
}

#[test]
fn the_same_input_stops_at_the_same_place() {
    let a = run(Some((3, u64::MAX)));
    let b = run(Some((3, u64::MAX)));
    let key = |r: &Report| {
        r.findings
            .iter()
            .map(|f| format!("{}|{:?}|{}", f.rule, f.verdict, f.fingerprint))
            .collect::<Vec<_>>()
    };
    assert_eq!(key(&a), key(&b));
}

/// A work cap or comparison budget leaves pairs uncompared anywhere in the
/// routine, so every statement is flagged, also a plain one that a step or
/// path budget cut would not flag.
#[test]
fn a_routine_over_a_budget_flags_plain_statements_too() {
    let proc = "CREATE PROCEDURE dbo.plain AS
BEGIN
  DECLARE @i int = 0;
  SET @i = @i + 1;
  PRINT 'x';
  INSERT INTO dbo.t (x) VALUES (@i);
END
GO
";
    let comparisons = Options {
        work_budgets: Some((0, u64::MAX)),
        ..Options::default()
    };
    let work = Options {
        work_caps: Some((0, u64::MAX)),
        ..Options::default()
    };
    for opts in [comparisons, work] {
        let side = Artifact::new("a.sql", Dialect::Tsql, proc.to_string());
        let r = diff(&side, &side, &opts);
        let lines: Vec<usize> = r
            .findings
            .iter()
            .filter(|f| f.rule == "equiv.budget")
            .filter_map(|f| f.a.as_ref().map(|l| l.start_line))
            .collect();
        for plain in [4, 5] {
            assert!(lines.contains(&plain), "line {plain}: {lines:?}");
        }
    }
}
