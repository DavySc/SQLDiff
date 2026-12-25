//! Cardinality explanations (`equiv.cardinality`, `equiv.no-rows`) come from
//! markers canon derives from the catalog's unique keys. A marker mismatch is
//! a difference only when it cannot be key detection failing on one
//! spelling of an equivalent filter.

use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const KEY_ID: &str = "CREATE TABLE item (item_id integer PRIMARY KEY, code integer, qty integer);";
const NO_KEY: &str = "CREATE TABLE item (item_id integer, code integer, qty integer);";
const KEY_CODE: &str =
    "CREATE TABLE item (item_id integer NOT NULL, code integer PRIMARY KEY, qty integer);";

const T: Dialect = Dialect::Tsql;
const P: Dialect = Dialect::Postgres;

fn run(a: &str, b: &str, ddl_a: &str, ddl_b: &str) -> Report {
    diff(
        &Artifact::new("a.sql", T, a),
        &Artifact::new("b.sql", P, b),
        &Options {
            catalog_a: vec![Artifact::new("catalog.sql", T, ddl_a)],
            catalog_b: vec![Artifact::new("catalog.sql", P, ddl_b)],
            ..Options::default()
        },
    )
}

/// `RETURN (SELECT …)`: error on several rows, NULL on none, on both.
fn ts(query: &str) -> String {
    format!("CREATE FUNCTION dbo.f (@Id int, @Code int) RETURNS int AS BEGIN RETURN ({query}); END")
}

fn pg(query: &str) -> String {
    format!(
        "CREATE FUNCTION f(p_id integer, p_code integer) RETURNS integer LANGUAGE plpgsql AS $$
         BEGIN RETURN ({query}); END; $$;"
    )
}

/// `SELECT … INTO` keeps the first row in PL/pgSQL.
fn pg_into(filter: &str) -> String {
    format!(
        "CREATE FUNCTION f(p_id integer, p_code integer) RETURNS integer LANGUAGE plpgsql AS $$
         DECLARE v integer; BEGIN SELECT qty INTO v FROM item WHERE {filter}; RETURN v; END; $$;"
    )
}

fn claims(r: &Report) -> Vec<&str> {
    r.findings
        .iter()
        .filter(|f| f.verdict == Verdict::Different)
        .map(|f| f.rule.as_str())
        .collect()
}

#[test]
fn a_rewritten_filter_on_a_key_is_not_a_difference() {
    let r = run(
        &ts("SELECT qty FROM item WHERE item_id = @Id"),
        &pg("SELECT qty FROM item WHERE NOT (item_id <> p_id)"),
        KEY_ID,
        KEY_ID,
    );
    assert_eq!(r.verdict(), Verdict::Unknown, "{:#?}", r.findings);
    assert!(claims(&r).is_empty(), "{:#?}", r.findings);
}

/// Both filters are spelled so the key is not found, and only the reaction to
/// several rows differs: there can never be several.
#[test]
fn an_unrecognised_key_filter_does_not_claim_several_rows() {
    let a = ts("SELECT qty FROM item WHERE NOT (item_id <> @Id)");
    let b = pg_into("NOT (item_id <> p_id)");
    let r = run(&a, &b, KEY_ID, KEY_ID);
    assert!(claims(&r).is_empty(), "{:#?}", r.findings);
}

/// A has a key on `code`, B one on `item_id`, which the filter fixes in a
/// form the key detection does not read.
#[test]
fn a_key_the_filter_only_mentions_makes_several_rows_unknown() {
    let a = ts("SELECT qty FROM item WHERE code = @Code AND NOT (item_id <> @Id)");
    let b = pg("SELECT qty FROM item WHERE code = p_code AND NOT (item_id <> p_id)");
    let r = run(&a, &b, KEY_CODE, KEY_ID);
    assert!(claims(&r).is_empty(), "{:#?}", r.findings);
}

#[test]
fn a_key_on_one_side_only_stays_a_difference() {
    let r = run(
        &ts("SELECT qty FROM item WHERE item_id = @Id"),
        &pg("SELECT qty FROM item WHERE item_id = p_id"),
        KEY_ID,
        NO_KEY,
    );
    assert_eq!(claims(&r), ["equiv.cardinality"], "{:#?}", r.findings);
}

/// With other filters the markers alone do not show a difference.
#[test]
fn other_filters_get_no_cardinality_explanation() {
    let r = run(
        &ts("SELECT qty FROM item WHERE item_id = @Id"),
        &pg("SELECT qty FROM item WHERE qty = p_id"),
        KEY_ID,
        KEY_ID,
    );
    assert!(
        !claims(&r).contains(&"equiv.cardinality"),
        "{:#?}",
        r.findings
    );
}

/// An aggregate over no rows is NULL, which is what the subquery gives.
#[test]
fn an_aggregate_against_null_on_no_rows_is_not_a_difference() {
    let r = run(
        &ts("SELECT MAX(qty) FROM item WHERE item_id = @Id"),
        &pg("SELECT qty FROM item WHERE item_id = p_id"),
        KEY_ID,
        KEY_ID,
    );
    assert!(!claims(&r).contains(&"equiv.no-rows"), "{:#?}", r.findings);
}

/// Limited to one row, the raising side never sees a second one.
#[test]
fn a_one_row_limit_never_raises_for_several_rows() {
    let r = run(
        "CREATE FUNCTION dbo.f (@Id int, @Code int) RETURNS int AS
         BEGIN DECLARE @v int; SELECT TOP 1 @v = qty FROM item WHERE code = @Code; RETURN @v; END",
        "CREATE FUNCTION f(p_id integer, p_code integer) RETURNS integer LANGUAGE plpgsql AS $$
         DECLARE v integer;
         BEGIN v := (SELECT qty FROM item WHERE code = p_code LIMIT 1); RETURN v; END; $$;",
        NO_KEY,
        NO_KEY,
    );
    assert!(
        !claims(&r).contains(&"equiv.cardinality"),
        "{:#?}",
        r.findings
    );
}
