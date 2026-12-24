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

/// A T-SQL and a PostgreSQL routine whose `INSERT` fails: T-SQL carries on
/// with the statements after it, PostgreSQL raises. `before` and `after` are
/// the plain assignments around the write on each side (A, B).
fn carries_on(before: (usize, usize), after: usize) -> Report {
    let a = format!(
        "CREATE PROCEDURE p @a int AS\nBEGIN\n  DECLARE @i int = 0;\n{}  INSERT INTO t1 (x) VALUES (2);\n{}END\nGO\n",
        "  SET @i = 7;\n".repeat(before.0),
        "  SET @i = 7;\n".repeat(after),
    );
    let b = format!(
        "CREATE PROCEDURE p(p_a int) LANGUAGE plpgsql AS $$\nDECLARE v_i int := 0;\nBEGIN\n{}  INSERT INTO t1 (x) VALUES (2);\n{}END;\n$$;\n",
        "  v_i := 7;\n".repeat(before.1),
        "  v_i := 7;\n".repeat(after),
    );
    run_postgres(&a, &b)
}

fn run_postgres(a: &str, b: &str) -> Report {
    diff(
        &Artifact::new("a.sql", Dialect::Tsql, a),
        &Artifact::new("b.sql", Dialect::Postgres, b),
        &Options::default(),
    )
}

/// The pair is not equal, and the failing write or a budget says why.
fn assert_not_equal_on_the_write(r: &Report, what: &str) {
    assert!(
        r.findings
            .iter()
            .any(|f| f.rule == "txn.caller-continuation" || f.rule == "equiv.budget"),
        "{what}: {:?} {:#?}",
        r.verdict(),
        r.findings
    );
    assert!(
        !matches!(r.verdict(), Verdict::Equal | Verdict::EqualUnderAssumptions),
        "{what}"
    );
}

/// The step budget (4000 CFG nodes a path) may cut a run between the failing
/// write and the next statement, which is plain and carries no finding of its
/// own. The cut run still carries on: every filler count around the cut
/// leaves a finding, never "nothing ran after the failure".
#[test]
fn a_step_cut_after_a_failing_write_is_not_the_end_of_the_routine() {
    for n in 3992..=4000 {
        let r = carries_on((n, n), 3);
        assert_not_equal_on_the_write(&r, &format!("n = {n}"));
    }
    // Cut after the write, before the next statement: unknown, never
    // different, and the text does not claim what runs next.
    let r = carries_on((3997, 3997), 3);
    let f = r
        .findings
        .iter()
        .find(|f| f.rule == "txn.caller-continuation")
        .unwrap_or_else(|| panic!("{:#?}", r.findings));
    assert_eq!(f.verdict, Verdict::Unknown, "{f:#?}");
    assert!(
        f.witness.contains("cut before it reached a next statement"),
        "{}",
        f.witness
    );
}

/// A side whose failing write raises on its last step within the budget still
/// raises: the exit node it goes to is not cut into a normal end.
#[test]
fn a_raise_on_the_last_step_of_the_budget_is_not_a_normal_end() {
    for m in 3995..=4000 {
        let r = carries_on((5, m), 3);
        assert_not_equal_on_the_write(&r, &format!("m = {m}"));
    }
}

/// The path budget likewise: the `ELSE` side holds the failing write and,
/// after it, a condition whose kept branch is empty and whose dropped branch
/// holds the only next statement. The `THEN` side's conditions use up the
/// paths first and do not lead to the write, so nothing marks the write
/// itself as cut.
#[test]
fn a_path_cut_after_a_failing_write_is_not_the_end_of_the_routine() {
    for n in [2, 8, 10] {
        let ta: String = (0..n)
            .map(|i| format!("    IF @a = {i} SET @i = 1;\n"))
            .collect();
        let tb: String = (0..n)
            .map(|i| format!("    IF p_a = {i} THEN v_i := 1; END IF;\n"))
            .collect();
        let a = format!(
            "CREATE PROCEDURE p @a int AS\nBEGIN\n  DECLARE @i int = 0;\n  IF @a > 0\n  BEGIN\n{ta}  END\n  ELSE\n  BEGIN\n    INSERT INTO t1 (x) VALUES (2);\n    IF @a = 99 BEGIN END ELSE SET @i = 7;\n  END\nEND\nGO\n"
        );
        let b = format!(
            "CREATE PROCEDURE p(p_a int) LANGUAGE plpgsql AS $$\nDECLARE v_i int := 0;\nBEGIN\n  IF p_a > 0 THEN\n{tb}  ELSE\n    INSERT INTO t1 (x) VALUES (2);\n    IF p_a = 99 THEN ELSE v_i := 7; END IF;\n  END IF;\nEND;\n$$;\n"
        );
        let r = run_postgres(&a, &b);
        assert_not_equal_on_the_write(&r, &format!("{n} conditions"));
    }
}
