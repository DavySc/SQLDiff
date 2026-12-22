//! `SELECT @a = e FROM …` assigns row by row: with no row the variables keep their
//! values, with several the last row's values win. PostgreSQL's `SELECT … INTO`
//! sets NULL on no row and keeps the first row, so a query that can return any
//! other number of rows than one converts to a loop over it; a query that
//! always returns one row stays a plain `SELECT … INTO`.

use sqldiff_convert::{check, rewrite, Conversion, Status, Unit};
use sqldiff_core::{Dialect, Options};

fn convert(src: &str, to: Dialect) -> Conversion {
    check(src, rewrite(src, Dialect::Tsql, to), &Options::default())
}

fn select_unit<'a>(c: &'a Conversion, src: &str) -> &'a Unit {
    let at = src.find("SELECT").unwrap();
    c.units
        .iter()
        .find(|u| u.src.start <= at && at < u.src.end)
        .unwrap()
}

fn has_rule(u: &Unit, rule: &str) -> bool {
    u.notes.iter().any(|n| n.rule == rule)
}

const CARDINALITY: &str = "ASM-SELECT-ASSIGN-CARDINALITY";

#[test]
fn a_query_that_can_return_no_row_becomes_a_loop_that_keeps_the_old_value() {
    let src = "DECLARE @n int = 5;\nSELECT @n = c FROM t WHERE id = 1;\n";
    let c = convert(src, Dialect::Postgres);
    assert!(
        c.output
            .contains("DECLARE\n    sqldiff_r record;\n  BEGIN\n    FOR sqldiff_r IN SELECT c AS sqldiff_c1 FROM t WHERE id = 1 LOOP\n      v_n := sqldiff_r.sqldiff_c1;\n    END LOOP;\n  END;"),
        "{}",
        c.output
    );
    assert!(!c.output.contains("INTO"), "{}", c.output);
    assert!(!has_rule(select_unit(&c, src), CARDINALITY));
    assert!(sqldiff_syntax::parse(&c.output, Dialect::Postgres)
        .diagnostics
        .is_empty());
}

#[test]
fn several_targets_and_expressions_and_top_with_order() {
    let src =
        "DECLARE @a int, @b varchar(5);\nSELECT TOP 1 @a = x + 1, @b = y FROM t ORDER BY z;\n";
    let c = convert(src, Dialect::Postgres);
    assert!(
        c.output.contains(
            "FOR sqldiff_r IN SELECT x + 1 AS sqldiff_c1, y AS sqldiff_c2 FROM t ORDER BY z NULLS FIRST LIMIT 1 LOOP\n      v_a := sqldiff_r.sqldiff_c1;\n      v_b := sqldiff_r.sqldiff_c2;\n    END LOOP;"
        ),
        "{}",
        c.output
    );
}

#[test]
fn an_aggregate_without_grouping_always_returns_one_row_so_into_is_exact() {
    for q in [
        "SELECT @n = COUNT(*) FROM t;",
        "SELECT @n = MAX(c) FROM t WHERE a = 1;",
        "SELECT @n = NULLIF(COUNT(*), 0) FROM t;",
        "SELECT @n = SUM(a) + 1 FROM t;",
    ] {
        let src = format!("DECLARE @n int;\n{q}\n");
        let c = convert(&src, Dialect::Postgres);
        assert!(c.output.contains("INTO v_n"), "{q}: {}", c.output);
        assert!(!c.output.contains("FOR sqldiff_r"), "{q}: {}", c.output);
        assert!(
            !has_rule(select_unit(&c, &src), CARDINALITY),
            "{q}: nothing to assume"
        );
    }
}

#[test]
fn grouping_having_windows_and_subqueries_can_return_other_row_counts() {
    for q in [
        "SELECT @n = COUNT(*) FROM t GROUP BY a;",
        "SELECT @n = COUNT(*) FROM t HAVING COUNT(*) > 1;",
        "SELECT @n = COUNT(*) OVER () FROM t;",
        "SELECT @n = (SELECT COUNT(*) FROM u) FROM t;",
        "SELECT @n = a FROM t UNION SELECT b FROM u;",
    ] {
        let src = format!("DECLARE @n int;\n{q}\n");
        let c = convert(&src, Dialect::Postgres);
        let u = select_unit(&c, &src);
        // Either exact (a loop), or refused: never a plain INTO on a query that
        // can return no row or several.
        assert!(
            c.output.contains("FOR sqldiff_r") || c.output.contains("not converted"),
            "{q}: {}",
            c.output
        );
        assert!(!has_rule(u, CARDINALITY), "{q}");
    }
}

#[test]
fn an_expression_that_uses_its_own_target_keeps_into_and_says_why() {
    let src = "DECLARE @s varchar(100) = '';\nSELECT @s = @s + name FROM t;\n";
    let c = convert(src, Dialect::Postgres);
    assert!(c.output.contains("INTO v_s"), "{}", c.output);
    assert!(!c.output.contains("FOR sqldiff_r"), "{}", c.output);
    let u = select_unit(&c, src);
    let n = u.notes.iter().find(|n| n.rule == CARDINALITY).unwrap();
    assert!(n.text.contains("accumulates"), "{}", n.text);
}

#[test]
fn db2_for_i_is_unchanged() {
    let src = "DECLARE @n int;\nSELECT @n = c FROM t WHERE id = 1;\n";
    let c = convert(src, Dialect::Db2i);
    assert!(c.output.contains("INTO"), "{}", c.output);
    assert!(!c.output.contains("FOR sqldiff_r"), "{}", c.output);
    assert!(has_rule(select_unit(&c, src), CARDINALITY));
}

#[test]
fn the_engine_no_longer_finds_a_no_row_difference() {
    let src = "DECLARE @n int = 5;\nSELECT @n = c FROM t WHERE id = 1;\n";
    let c = convert(src, Dialect::Postgres);
    let rules: Vec<&str> = c.report.findings.iter().map(|f| f.rule.as_str()).collect();
    assert!(!rules.contains(&"equiv.no-rows"), "{rules:?}");
}

#[test]
fn reading_an_assigned_variable_outside_the_select_list_keeps_into() {
    for src in [
        "DECLARE @n int = 5;\nSELECT @n = c FROM t WHERE c > @n;\n",
        "DECLARE @n int = 5, @m int;\nSELECT @m = c FROM t ORDER BY ABS(c - @m);\n",
    ] {
        let c = convert(src, Dialect::Postgres);
        assert!(!c.output.contains("FOR sqldiff_r"), "{}", c.output);
        let n = select_unit(&c, src)
            .notes
            .iter()
            .find(|n| n.rule == CARDINALITY)
            .unwrap_or_else(|| panic!("{src}"));
        assert!(n.text.contains("row by row"), "{}", n.text);
    }
}

#[test]
fn top_zero_or_offset_can_drop_the_aggregate_row() {
    for src in [
        "DECLARE @n int = 5;\nSELECT TOP 0 @n = COUNT(*) FROM t;\n",
        "DECLARE @n int = 5;\nSELECT @n = COUNT(*) FROM t ORDER BY 1 OFFSET 1 ROWS;\n",
    ] {
        let c = convert(src, Dialect::Postgres);
        assert!(c.output.contains("FOR sqldiff_r"), "{}", c.output);
        assert!(!c.output.contains("INTO"), "{}", c.output);
    }
}

#[test]
fn names_of_the_loop_in_the_statement_keep_into() {
    for src in [
        "DECLARE @n int;\nSELECT @n = sqldiff_r FROM t;\n",
        "DECLARE @n int;\nSELECT @n = c FROM t ORDER BY [SQLDIFF_C1];\n",
        "DECLARE @n int;\nSELECT @n = c FROM sqldiff_c2;\n",
    ] {
        let c = convert(src, Dialect::Postgres);
        assert!(!c.output.contains("FOR sqldiff_r"), "{}", c.output);
        assert!(has_rule(select_unit(&c, src), CARDINALITY), "{src}");
    }
}

#[test]
fn the_engine_finds_no_no_row_difference_for_an_ungrouped_aggregate() {
    // The aggregate always returns one row, so INTO is exact (SQL Server 2022
    // and PostgreSQL 18 both assign 0 on an empty table).
    let src = "DECLARE @n int = 5;\nSELECT @n = COUNT(*) FROM t;\n";
    let c = convert(src, Dialect::Postgres);
    assert!(c.output.contains("INTO v_n"), "{}", c.output);
    let rules: Vec<&str> = c.report.findings.iter().map(|f| f.rule.as_str()).collect();
    assert!(!rules.contains(&"equiv.no-rows"), "{rules:?}");
}

#[test]
fn a_where_without_from_is_refused() {
    // SQL Server 2022 keeps @n when the condition is false; PL/pgSQL
    // `v_n := 1 WHERE …` would set NULL.
    for to in [Dialect::Postgres, Dialect::Db2i] {
        let src = "DECLARE @n int = 5, @id int = 1;\nSELECT @n = 1 WHERE @id = 0;\n";
        let c = convert(src, to);
        let u = select_unit(&c, src);
        assert_eq!(u.status, Status::NotConverted, "{to:?}: {}", c.output);
        assert!(!c.output.contains(":= 1 WHERE"), "{}", c.output);
    }
}

#[test]
fn the_engine_compares_the_loop_with_the_select() {
    // The loop block is read as the SELECT it came from: the unit is
    // compared (not "a declaration is not covered"), at top level and inside
    // an IF, and stays proven.
    for src in [
        "CREATE PROCEDURE p @k int AS\nBEGIN\n  SET XACT_ABORT ON;\n  DECLARE @n int = 5;\n  SELECT @n = c FROM t WHERE id = @k;\n  UPDATE u SET x = @n;\nEND\n",
        "CREATE PROCEDURE p @k int AS\nBEGIN\n  SET XACT_ABORT ON;\n  DECLARE @n int = 5;\n  IF @k > 0\n    SELECT @n = c FROM t WHERE id = @k;\n  UPDATE u SET x = @n;\nEND\n",
    ] {
        let c = convert(src, Dialect::Postgres);
        assert!(c.output.contains("FOR sqldiff_r IN"), "{}", c.output);
        let u = select_unit(&c, src);
        assert!(u.status <= Status::Assumptions, "{:?}\n{:#?}", u.status, c.report.unknown_reasons);
        assert!(
            c.report.unknown_reasons.iter().all(|r| !r.contains("not covered")),
            "{:#?}",
            c.report.unknown_reasons
        );
    }
}

// `SELECT @v op= e` is `SELECT @v = @v op (e)`
// (eval/builtins/2026-12-21-select-compound-assign/).

const DECLS: &str =
    "DECLARE @s varchar(100) = '';\nDECLARE @i int = 0;\nDECLARE @j int = 0;\nDECLARE @b bit = 0;\n";

/// The statement's converted text and its notes, engine checked.
fn converted(stmt: &str, to: Dialect) -> (String, Vec<(Status, String, String)>) {
    let src = format!("{DECLS}{stmt}\n");
    let c = convert(&src, to);
    let u = select_unit(&c, &src);
    (
        c.output[u.out.start..u.out.end].to_string(),
        u.notes
            .iter()
            .map(|n| (n.status, n.rule.to_string(), n.text.to_string()))
            .collect(),
    )
}

#[test]
fn a_compound_assignment_converts_as_the_written_out_form() {
    for (compound, written) in [
        (
            "SELECT @s += name FROM t;",
            "SELECT @s = @s + (name) FROM t;",
        ),
        (
            "SELECT @i += COUNT(*) FROM t;",
            "SELECT @i = @i + (COUNT(*)) FROM t;",
        ),
        (
            "SELECT @i -= a + b FROM t;",
            "SELECT @i = @i - (a + b) FROM t;",
        ),
        (
            "SELECT @i *= a + b FROM t;",
            "SELECT @i = @i * (a + b) FROM t;",
        ),
        (
            "SELECT @i /= SUM(a) FROM t;",
            "SELECT @i = @i / (SUM(a)) FROM t;",
        ),
        ("SELECT @i %= 7;", "SELECT @i = @i % (7);"),
        ("SELECT @i &= a FROM t;", "SELECT @i = @i & (a) FROM t;"),
        ("SELECT @i |= a FROM t;", "SELECT @i = @i | (a) FROM t;"),
        ("SELECT @i += 1.5 FROM t;", "SELECT @i = @i + (1.5) FROM t;"),
        ("SELECT @b += 1;", "SELECT @b = @b + (1);"),
        (
            "SELECT TOP 1 @i += a FROM t ORDER BY a;",
            "SELECT TOP 1 @i = @i + (a) FROM t ORDER BY a;",
        ),
        (
            "SELECT @i += a, @j = b FROM t;",
            "SELECT @i = @i + (a), @j = b FROM t;",
        ),
        (
            "SELECT @i += 1, @s += 'x';",
            "SELECT @i = @i + (1), @s = @s + ('x');",
        ),
    ] {
        let (out, notes) = converted(compound, Dialect::Postgres);
        let (want, want_notes) = converted(written, Dialect::Postgres);
        // A refusal quotes the source statement; the reason must still agree.
        if !want.contains("[not converted]") {
            assert_eq!(out, want, "{compound}");
        }
        // The engine's refusal quotes the operator it could not read.
        let kinds = |n: &[(Status, String, String)]| -> Vec<(Status, String)> {
            n.iter().map(|x| (x.0, x.1.clone())).collect()
        };
        assert_eq!(kinds(&notes), kinds(&want_notes), "{compound}");
    }
    // The cases above are not all refusals.
    let (out, _) = converted("SELECT @i += COUNT(*) FROM t;", Dialect::Postgres);
    assert!(
        out.contains("SELECT v_i + (COUNT(*)) INTO v_i FROM t;"),
        "{out}"
    );
}

#[test]
fn a_compound_string_agg_concatenates_into_the_old_value() {
    let src = "DECLARE @args TABLE (ID int, Argument nvarchar(100));\nDECLARE @cmd nvarchar(max) = N'A';\nSELECT @cmd += ' WITH ' + STRING_AGG(Argument, ', ') WITHIN GROUP (ORDER BY ID ASC)\nFROM @args;\n";
    let c = convert(src, Dialect::Postgres);
    assert!(
        c.output.contains(
            "SELECT v_cmd || (' WITH ' || string_agg(Argument, ', ' ORDER BY ID ASC NULLS FIRST)) INTO v_cmd FROM pg_temp.tv__args;"
        ),
        "{}",
        c.output
    );
}

#[test]
fn a_compound_assignment_over_rows_is_not_a_loop_of_its_own() {
    // The hand-written accumulation takes the INTO path with the assumption.
    let src = "DECLARE @s varchar(100) = '';\nSELECT @s += name FROM t;\n";
    let c = convert(src, Dialect::Postgres);
    assert!(c.output.contains("INTO v_s"), "{}", c.output);
    assert!(!c.output.contains("FOR sqldiff_r"), "{}", c.output);
    assert!(has_rule(select_unit(&c, src), CARDINALITY));
}

#[test]
fn a_compound_xor_is_refused() {
    // PostgreSQL's `^` is a power, not T-SQL's exclusive or.
    for stmt in ["SELECT @i ^= a FROM t;", "SELECT @b ^= 1;"] {
        let (out, _) = converted(stmt, Dialect::Postgres);
        assert!(out.contains("[not converted]"), "{stmt}: {out}");
        assert!(out.contains("exclusive or"), "{stmt}: {out}");
    }
}

#[test]
fn a_later_item_reading_an_earlier_target_is_refused() {
    // T-SQL assigns left to right: @j reads the new @i.
    for stmt in [
        "SELECT @i += 1, @j += @i FROM t;",
        "SELECT @i = COUNT(*), @j = @i + 1 FROM t;",
        "SELECT @i += 1, @i += 2 FROM t;",
        "SELECT TOP 1 @i = 1, @j = @i;",
    ] {
        let (out, _) = converted(stmt, Dialect::Postgres);
        assert!(out.contains("[not converted]"), "{stmt}: {out}");
        assert!(out.contains("from left to right"), "{stmt}: {out}");
    }
    // Reading a later item's variable sees the old value on both sides, and
    // without FROM the assignments run one by one.
    for stmt in ["SELECT @i = @j, @j = a FROM t;", "SELECT @i = 1, @j = @i;"] {
        let (out, _) = converted(stmt, Dialect::Postgres);
        assert!(!out.contains("[not converted]"), "{stmt}: {out}");
    }
}

#[test]
fn a_compound_assignment_before_rowcount_is_an_assigning_select() {
    let src = "DECLARE @i int = 0;\nSELECT @i += a FROM t;\nIF @@ROWCOUNT = 0 PRINT 'none';\n";
    let c = convert(src, Dialect::Postgres);
    assert!(c.output.contains("IF NOT FOUND THEN"), "{}", c.output);
}

#[test]
fn compound_refusals_match_the_written_out_form() {
    for stmt in [
        "SELECT @i += 1 WHERE @j = 1;",
        "SELECT @i += 1 ORDER BY 1;",
        "SELECT @s += STRING_AGG(a, ',') WITHIN GROUP (ORDER BY a);",
    ] {
        let (out, notes) = converted(stmt, Dialect::Postgres);
        assert!(out.contains("[not converted]"), "{stmt}: {out}");
        assert!(
            notes.iter().any(|n| n.2.contains("no FROM")),
            "{stmt}: {notes:?}"
        );
    }
    let (out, _) = converted("SELECT @i += 1, a FROM t;", Dialect::Postgres);
    assert!(out.contains("mixes variable assignment"), "{out}");
}

#[test]
fn a_result_set_select_stays_one() {
    for stmt in ["SELECT @i + 1 FROM t;", "SELECT a, b FROM t;", "SELECT @i;"] {
        let src = format!("CREATE PROCEDURE p AS\nBEGIN\n  DECLARE @i int = 0;\n  {stmt}\nEND\n");
        let c = convert(&src, Dialect::Postgres);
        assert!(!c.output.contains(" INTO v_"), "{stmt}: {}", c.output);
    }
}

#[test]
fn db2_for_i_keeps_reading_only_the_plain_assignment() {
    // Unchanged by the compound rule, which is PostgreSQL only: Db2 for i
    // output still reads these as a result set.
    for stmt in ["SELECT @i += a FROM t;", "SELECT @i -= COUNT(*) FROM t;"] {
        let (out, _) = converted(stmt, Dialect::Db2i);
        assert!(!out.contains("INTO"), "{stmt}: {out}");
    }
    let (out, _) = converted("SELECT @i = COUNT(*), @j = @i FROM t;", Dialect::Db2i);
    assert!(out.contains("INTO v_i, v_j"), "{out}");
    assert!(!out.contains("[not converted]"), "{out}");
}

#[test]
fn a_comment_after_the_compound_operator_stays() {
    let (out, _) = converted("SELECT @i += /* why */ a FROM t;", Dialect::Postgres);
    assert!(out.contains("/* why */"), "{out}");
}

// `WITH … SELECT @v = …` assigns as the SELECT alone does
// (eval/builtins/2026-12-21-select-compound-assign/mssql-cte.sql, pg-cte.sql).

fn with_body(body: &str, to: Dialect) -> (String, Conversion) {
    let src = format!(
        "CREATE PROCEDURE p @k int AS\nBEGIN\n  SET XACT_ABORT ON;\n  DECLARE @n int = 0;\n  {body}\n  INSERT INTO log (n) VALUES (@n);\nEND\n"
    );
    let c = convert(&src, to);
    (c.output.clone(), c)
}

#[test]
fn a_cte_in_front_of_an_assigning_select_takes_the_same_forms() {
    for (stmt, want) in [
        (
            "WITH c AS (SELECT id FROM d WHERE id > @k) SELECT @n = COUNT(*) FROM c;",
            "WITH c AS (SELECT id FROM d WHERE id > p_k) SELECT COUNT(*) INTO v_n FROM c;",
        ),
        (
            "WITH c AS (SELECT id FROM d) SELECT @n += COUNT(*) FROM c;",
            "WITH c AS (SELECT id FROM d) SELECT v_n + (COUNT(*)) INTO v_n FROM c;",
        ),
        (
            "WITH c AS (SELECT id FROM d) SELECT @n = id FROM c;",
            "FOR sqldiff_r IN WITH c AS (SELECT id FROM d) SELECT id AS sqldiff_c1 FROM c LOOP",
        ),
        (
            "WITH r AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM r WHERE i < @k) SELECT @n = i FROM r;",
            "FOR sqldiff_r IN WITH RECURSIVE r AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM r WHERE i < p_k) SELECT i AS sqldiff_c1 FROM r LOOP",
        ),
        // Read twice: converted; the engine does not prove it.
        (
            "WITH c AS (SELECT id FROM d) SELECT @n = COUNT(*) FROM c a JOIN c b ON a.id = b.id;",
            "WITH c AS (SELECT id FROM d) SELECT COUNT(*) INTO v_n FROM c a JOIN c b ON a.id = b.id;",
        ),
    ] {
        let (out, c) = with_body(stmt, Dialect::Postgres);
        assert!(out.contains(want), "{stmt}: {out}");
        let src = format!(
            "CREATE PROCEDURE p @k int AS\nBEGIN\n  SET XACT_ABORT ON;\n  DECLARE @n int = 0;\n  {stmt}\n"
        );
        let u = c
            .units
            .iter()
            .find(|u| u.src.start <= src.find("WITH").unwrap() && src.find("WITH").unwrap() < u.src.end)
            .unwrap();
        assert!(!has_rule(u, CARDINALITY), "{stmt}");
        let proven = u.status <= Status::Assumptions;
        assert_eq!(proven, !stmt.contains("c b ON"), "{stmt}: {:?}", u.notes);
    }
}

#[test]
fn a_cte_select_that_would_need_the_cardinality_assumption_is_refused() {
    for stmt in [
        "WITH c AS (SELECT id FROM d) SELECT @n += id FROM c;",
        "WITH c AS (SELECT id FROM d WHERE id > @n) SELECT @n = id FROM c;",
        "WITH c AS (SELECT id FROM d) SELECT @n = id FROM c ORDER BY ABS(id - @n);",
        "WITH c AS (SELECT id AS sqldiff_r FROM d) SELECT @n = sqldiff_r FROM c;",
        "WITH c AS (SELECT id FROM d) SELECT @n = 1;",
        "WITH c AS (SELECT id FROM d) SELECT TOP 1 @n = (SELECT MAX(id) FROM c);",
        "WITH c AS (SELECT id FROM d) SELECT @n <= 1;",
    ] {
        let (out, c) = with_body(stmt, Dialect::Postgres);
        assert!(
            out.contains("[not converted] WITH before a SELECT"),
            "{stmt}: {out}"
        );
        assert!(c.units.iter().all(|u| !has_rule(u, CARDINALITY)), "{stmt}");
    }
}

#[test]
fn a_cte_result_set_and_db2_are_as_before() {
    let (out, _) = with_body(
        "WITH c AS (SELECT id FROM d) SELECT id FROM c;",
        Dialect::Postgres,
    );
    assert!(out.contains("OPEN result_set_1 FOR WITH c AS"), "{out}");
    // Db2 for i output is unchanged: it still reads a result set.
    let (out, _) = with_body(
        "WITH c AS (SELECT id FROM d) SELECT @n = COUNT(*) FROM c;",
        Dialect::Db2i,
    );
    assert!(out.contains("CURSOR WITH RETURN"), "{out}");
    assert!(!out.contains("INTO v_n"), "{out}");
}

#[test]
fn a_cte_assignment_that_builds_dynamic_sql_is_flagged() {
    let src = "CREATE PROCEDURE p @t sysname AS\nBEGIN\n  DECLARE @sql nvarchar(max);\n  WITH c AS (SELECT name FROM d) SELECT @sql = N'SELECT TOP 1 * FROM ' + MAX(name) FROM c;\n  EXEC (@sql);\nEND\n";
    let c = convert(src, Dialect::Postgres);
    assert!(
        c.units.iter().any(|u| has_rule(u, "dynamic-sql.text")),
        "{}",
        c.output
    );
}

#[test]
fn a_cte_assigning_select_places_commits_as_a_plain_one() {
    // It writes nothing: COMMITs, the dropped wrapping transaction and the
    // exception blocks fall where they do for `SELECT @n = COUNT(*) FROM d`.
    let cte = "WITH c AS (SELECT id FROM d) SELECT @n = COUNT(*) FROM c;";
    let plain = "SELECT @n = COUNT(*) FROM d;";
    let write = "INSERT INTO log (n) VALUES (@n);";
    for body in [
        format!("SET XACT_ABORT ON;\n  {write}\n  {write}\n  {{read}}\n  {write}"),
        format!("SET XACT_ABORT ON;\n  {{read}}\n  BEGIN TRAN;\n  {write}\n  COMMIT;"),
        "{read}\n  {read}".to_string(),
        format!("{{read}}\n  {write}\n  {write}"),
    ] {
        let convert_with = |read: &str| {
            let src = format!(
                "CREATE PROCEDURE p AS\nBEGIN\n  DECLARE @n int = 0;\n  {}\nEND\n",
                body.replace("{read}", read)
            );
            convert(&src, Dialect::Postgres)
                .output
                .lines()
                .filter(|l| !l.trim_start().starts_with("-- [sqldiff"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let want = convert_with(plain).replace(
            "SELECT COUNT(*) INTO v_n FROM d;",
            "WITH c AS (SELECT id FROM d) SELECT COUNT(*) INTO v_n FROM c;",
        );
        assert_eq!(convert_with(cte), want, "{body}");
    }
}
