//! The type of a value that is one of several (CASE, IIF, COALESCE) holds
//! every one of them (#535): `ISNULL(a, ...)` cuts it to `a`'s type only if
//! it fits there, and a store of it converts as a store of its widest value
//! does.

use sqldiff_core::equiv::compare::ci_collation_scope;
use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const MS_DDL: &str = "CREATE TABLE dbo.M (Id int NOT NULL PRIMARY KEY, S varchar(2) NULL,
  W varchar(20) NULL, T0 datetime2(0) NULL, T6 datetime2(6) NULL, Day date NULL,
  Dt datetime NULL);";
const PG_DDL: &str = "CREATE TABLE M (Id integer NOT NULL PRIMARY KEY, S varchar(2) NULL,
  W varchar(20) NULL, T0 timestamp(0) NULL, T6 timestamp(6) NULL, Day date NULL,
  Dt timestamp(3) NULL);";

fn run(a: &str, b: &str) -> Report {
    let opts = Options {
        catalog_a: vec![Artifact::new("c.sql", Dialect::Tsql, MS_DDL)],
        catalog_b: vec![Artifact::new("c.sql", Dialect::Postgres, PG_DDL)],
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

/// `ISNULL(first, rest)` against `COALESCE(first, pg)`.
fn isnull(first: &str, rest: &str, pg: &str) -> Report {
    run(
        &format!("SELECT ISNULL({first}, {rest}) AS v FROM dbo.M;"),
        &format!("SELECT COALESCE({first}, {pg}) AS v FROM M;"),
    )
}

#[test]
fn a_later_branch_longer_than_the_first_argument_is_not_cut_off_unseen() {
    let _ci = ci_collation_scope(true);
    for (narrow, wide) in [("S", "W"), ("T0", "T6"), ("Day", "T6")] {
        let case = format!("CASE WHEN Id = 1 THEN {narrow} ELSE {wide} END");
        let iif = format!("IIF(Id = 1, {narrow}, {wide})");
        let coalesce = format!("COALESCE({narrow}, {wide})");
        for (rest, pg) in [(&case, &case), (&iif, &case), (&coalesce, &coalesce)] {
            let r = isnull(narrow, rest, pg);
            assert!(!equal(&r), "ISNULL({narrow}, {rest}) equal");
        }
        // Through a derived table and a subquery, which carry the type.
        let r = run(
            &format!("SELECT ISNULL({narrow}, d.x) AS v FROM (SELECT {narrow}, {case} AS x FROM dbo.M) AS d;"),
            &format!("SELECT COALESCE({narrow}, d.x) AS v FROM (SELECT {narrow}, {case} AS x FROM M) AS d;"),
        );
        assert!(!equal(&r), "derived {narrow}/{wide} equal");
    }
    // A literal branch counts its own length.
    let case = "CASE WHEN Id = 1 THEN 'abc' ELSE S END";
    assert!(!equal(&isnull("S", case, case)));
    // A branch of unknown type may hold anything.
    let case = "CASE WHEN Id = 1 THEN S ELSE dbo.f(Id) END";
    let r = isnull("S", case, "CASE WHEN Id = 1 THEN S ELSE f(Id) END");
    // Not shown equal, and not claimed different either.
    assert_eq!(r.verdict(), Verdict::Unknown, "{:?}", r.findings);
}

#[test]
fn a_store_of_a_case_converts_like_its_widest_branch() {
    let _ci = ci_collation_scope(true);
    // SET T0 = T6 rounds differently; so does a CASE that may give T6.
    let q = "UPDATE {S}M SET T0 = CASE WHEN Id = 1 THEN T0 ELSE T6 END;";
    let r = run(&q.replace("{S}", "dbo."), &q.replace("{S}", ""));
    assert!(!equal(&r), "{:?}", r.verdict());
}

#[test]
fn branches_that_fit_the_first_argument_stay_equal() {
    let _ci = ci_collation_scope(true);
    for (first, case) in [
        ("W", "CASE WHEN Id = 1 THEN S ELSE W END"),
        ("W", "CASE WHEN Id = 1 THEN 'a' ELSE S END"),
        ("S", "CASE WHEN Id = 1 THEN S ELSE NULL END"),
        ("S", "CASE WHEN Id = 1 THEN 'ab' ELSE S END"),
        ("T6", "CASE WHEN Id = 1 THEN T0 ELSE T6 END"),
    ] {
        let r = isnull(first, case, case);
        assert!(
            equal(&r),
            "ISNULL({first}, {case}): {:?}",
            r.unknown_reasons
        );
    }
}

/// A `datetime` column keeps its tick whatever branch comes first
/// (ASM-DATETIME-TICK does not cover comparing it with a finer value).
#[test]
fn a_datetime_branch_is_tracked_in_either_order() {
    let _ci = ci_collation_scope(true);
    for case in [
        "CASE WHEN Id = 1 THEN Dt ELSE T0 END",
        "CASE WHEN Id = 1 THEN T0 ELSE Dt END",
    ] {
        let q = format!("SELECT Id FROM {{S}}M WHERE {case} = T6;");
        let r = run(&q.replace("{S}", "dbo."), &q.replace("{S}", ""));
        assert!(!equal(&r), "{case}: equal");
    }
}
