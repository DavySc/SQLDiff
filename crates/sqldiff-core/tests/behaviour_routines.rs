//! The behaviour model analyses every routine of a file, not the first only
//! (design review of incremental large conversions, finding 0).

use std::collections::BTreeSet;

use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const FIRST: &str = "CREATE PROCEDURE dbo.first_one @Item int AS
BEGIN
  SET XACT_ABORT ON;
  BEGIN TRAN;
  UPDATE dbo.stock SET qty = qty + 1 WHERE item_id = @Item;
  INSERT INTO dbo.stock_log (item_id, delta) VALUES (@Item, 1);
  COMMIT;
END
GO
";

const SECOND: &str = "CREATE PROCEDURE dbo.adjust_stock @Item int, @Delta int AS
BEGIN
  SET XACT_ABORT ON;
  BEGIN TRAN;
  UPDATE dbo.stock SET qty = qty + @Delta WHERE item_id = @Item;
  INSERT INTO dbo.stock_log (item_id, delta) VALUES (@Item, @Delta);
  COMMIT;
END
GO
";

/// `SECOND` with the commit moved before the last write.
const SECOND_MUTATED: &str = "CREATE PROCEDURE dbo.adjust_stock @Item int, @Delta int AS
BEGIN
  SET XACT_ABORT ON;
  BEGIN TRAN;
  UPDATE dbo.stock SET qty = qty + @Delta WHERE item_id = @Item;
  COMMIT;
  INSERT INTO dbo.stock_log (item_id, delta) VALUES (@Item, @Delta);
END
GO
";

fn run(a: &str, b: &str) -> Report {
    diff(
        &Artifact::new("a.sql", Dialect::Tsql, a.to_string()),
        &Artifact::new("b.sql", Dialect::Tsql, b.to_string()),
        &Options::default(),
    )
}

fn behavioural(r: &Report) -> Vec<&sqldiff_core::Finding> {
    r.findings
        .iter()
        .filter(|f| f.rule.starts_with("txn.") || f.rule.starts_with("error."))
        .collect()
}

#[test]
fn a_difference_in_the_second_routine_is_found() {
    let alone = run(SECOND, SECOND_MUTATED);
    assert!(
        behavioural(&alone)
            .iter()
            .any(|f| f.rule == "txn.atomicity" && f.verdict == Verdict::Different),
        "{:#?}",
        alone.findings
    );
    let a = format!("{FIRST}{SECOND}");
    let b = format!("{FIRST}{SECOND_MUTATED}");
    let r = run(&a, &b);
    let f = r
        .findings
        .iter()
        .find(|f| f.rule == "txn.atomicity" && f.verdict == Verdict::Different)
        .unwrap_or_else(|| panic!("no txn.atomicity in the second routine: {:#?}", r.findings));
    // It points into the second routine, not the first.
    let line = f.a.as_ref().expect("located").start_line;
    assert!(line > FIRST.lines().count(), "line {line}");
}

#[test]
fn the_first_routine_keeps_its_findings() {
    let alone = run(FIRST, FIRST);
    let both = run(&format!("{FIRST}{SECOND}"), &format!("{FIRST}{SECOND}"));
    let key = |r: &Report| {
        let mut v: Vec<(String, Verdict)> = behavioural(r)
            .iter()
            .map(|f| (f.rule.clone(), f.verdict))
            .collect();
        v.sort_by(|x, y| x.0.cmp(&y.0));
        v
    };
    // Equal files: nothing different or unknown in either run.
    assert!(
        !key(&alone)
            .iter()
            .any(|(_, v)| matches!(v, Verdict::Different | Verdict::Unknown)),
        "{:#?}",
        alone.findings
    );
    assert!(
        !key(&both)
            .iter()
            .any(|(_, v)| matches!(v, Verdict::Different | Verdict::Unknown)),
        "{:#?}",
        both.findings
    );
}

#[test]
fn routines_meet_by_name_when_their_order_differs() {
    // The second routine of A is the first of B, and it differs.
    let a = format!("{FIRST}{SECOND}");
    let b = format!("{SECOND_MUTATED}{FIRST}");
    let r = run(&a, &b);
    let f = r
        .findings
        .iter()
        .find(|f| f.rule == "txn.atomicity" && f.verdict == Verdict::Different)
        .unwrap_or_else(|| panic!("difference not found: {:#?}", r.findings));
    // It is the mutated routine, not the first one of A.
    assert!(f.a.as_ref().unwrap().start_line > FIRST.lines().count());
    // Reordered and equal: no behavioural difference (the statement layer
    // reports the move).
    let same = run(&a, &format!("{SECOND}{FIRST}"));
    assert!(
        !behavioural(&same)
            .iter()
            .any(|f| matches!(f.verdict, Verdict::Different | Verdict::Unknown)),
        "{:#?}",
        same.findings
    );
}

/// A routine of `filler` plain `SET` statements and then `tail`.
fn long_proc(filler: usize, tail: &[&str]) -> String {
    let body: String = (0..filler).map(|_| "  SET @i = @i + 1;\n").collect();
    let tail: String = tail.iter().map(|s| format!("  {s}\n")).collect();
    format!("CREATE PROCEDURE dbo.long_one AS\nBEGIN\n  DECLARE @i int = 0;\n{body}{tail}END\nGO\n")
}

/// The side A start lines of the `equiv.budget` findings, all unknown.
fn budget_lines(r: &Report) -> BTreeSet<usize> {
    r.findings
        .iter()
        .filter(|f| f.rule == "equiv.budget")
        .inspect(|f| assert_eq!(f.verdict, Verdict::Unknown, "{f:#?}"))
        .filter_map(|f| f.a.as_ref().map(|l| l.start_line))
        .collect()
}

/// A routine of more statements than the step budget: past it, the
/// statements the behaviour model compares are not proven, one by one; a
/// plain `SET` or `PRINT`, about which it says nothing either way, carries no
/// finding.
#[test]
fn statements_past_the_step_budget_are_not_proven() {
    // (statement, whether the model compares it)
    let tail = [
        ("SET @i = @i + 1;", false),
        ("PRINT 'x';", false),
        ("INSERT INTO dbo.t (x) VALUES (1);", true),
        ("UPDATE dbo.t SET x = 2;", true),
        ("UPDATE #tmp SET x = 2;", true),
        ("SELECT @i = x FROM #tmp;", true),
        ("EXEC dbo.other;", true),
        ("COMMIT;", true),
        ("ROLLBACK;", true),
        ("THROW 50000, 'no', 1;", true),
        ("RAISERROR('no', 16, 1);", true),
        ("RETURN 1;", true),
    ];
    let filler = 4300;
    let proc = long_proc(filler, &tail.map(|t| t.0));
    let r = run(&proc, &proc);
    let lines = budget_lines(&r);
    // `CREATE`, `AS BEGIN`, `DECLARE`, then the filler.
    let first_tail = filler + 4;
    for (i, (stmt, compared)) in tail.iter().enumerate() {
        assert_eq!(
            lines.contains(&(first_tail + i)),
            *compared,
            "{stmt}: {lines:?}"
        );
    }
    // Nothing of the filler, on either side of the cut.
    assert!(lines.iter().all(|&l| l >= first_tail), "{lines:?}");
    assert!(!matches!(
        r.verdict(),
        Verdict::Equal | Verdict::EqualUnderAssumptions
    ));
    // A short routine has none.
    let short = run(SECOND, SECOND);
    assert!(!short.findings.iter().any(|f| f.rule == "equiv.budget"));
}

/// The path budget cuts like the step budget: in a branch it dropped, and
/// after it, a write is not proven and a plain `SET` carries no finding. Both
/// sides have the conditions, so their paths are not joined.
#[test]
fn statements_the_path_budget_dropped_are_not_proven() {
    let ifs: String = (0..10)
        .map(|i| {
            format!(
                "  IF @i = {i}\n  BEGIN\n    SET @i = @i + 1;\n    INSERT INTO dbo.t (x) VALUES ({i});\n  END\n"
            )
        })
        .collect();
    let proc =
        format!("CREATE PROCEDURE dbo.wide AS\nBEGIN\n  DECLARE @i int = 0;\n{ifs}END\nGO\n");
    let r = run(&proc, &proc);
    let lines = budget_lines(&r);
    let at = |word: &str| -> Vec<usize> {
        proc.lines()
            .enumerate()
            .filter(|(_, l)| l.trim_start().starts_with(word))
            .map(|(i, _)| i + 1)
            .collect()
    };
    assert!(at("INSERT").iter().any(|l| lines.contains(l)), "{lines:?}");
    assert!(!at("SET").iter().any(|l| lines.contains(l)), "{lines:?}");
    assert!(!matches!(
        r.verdict(),
        Verdict::Equal | Verdict::EqualUnderAssumptions
    ));
}
