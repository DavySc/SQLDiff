//! Cross-dialect witnesses on canonical terms (equiv::xwit): a changed
//! operator, condition, value or dropped WHERE is "different" with a
//! concrete witness, and rewrites that keep the meaning never are.

use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const DDL: &str = "
CREATE TABLE item (item_id integer PRIMARY KEY, name varchar(100) NOT NULL, qty integer, code char(5), flag integer);
CREATE TABLE item_price (item_id integer PRIMARY KEY, unit_price decimal(12,2) NOT NULL, updated_at timestamp);
";

const T: Dialect = Dialect::Tsql;
const P: Dialect = Dialect::Postgres;
const D: Dialect = Dialect::Db2i;

fn run(a: &str, da: Dialect, b: &str, db: Dialect, catalog: bool) -> Report {
    let opts = if catalog {
        Options {
            catalog_a: vec![Artifact::new("catalog.sql", da, DDL)],
            catalog_b: vec![Artifact::new("catalog.sql", db, DDL)],
            ..Options::default()
        }
    } else {
        Options::default()
    };
    diff(
        &Artifact::new("a.sql", da, a),
        &Artifact::new("b.sql", db, b),
        &opts,
    )
}

fn ts(body: &str) -> String {
    format!("CREATE PROCEDURE dbo.p @Id int, @Qty int AS BEGIN {body} END")
}

fn pg(body: &str) -> String {
    format!(
        "CREATE PROCEDURE p(p_id integer, p_qty integer) LANGUAGE plpgsql AS $$
         BEGIN {body} END; $$;"
    )
}

fn db2(body: &str) -> String {
    format!(
        "CREATE PROCEDURE p (IN p_id INTEGER, IN p_qty INTEGER) LANGUAGE SQL MODIFIES SQL DATA
         SET OPTION USRPRF = *USER
         BEGIN {body} END;"
    )
}

fn witness(r: &Report) -> Option<&sqldiff_core::model::Finding> {
    r.findings.iter().find(|f| f.rule == "equiv.witness")
}

fn ids(f: &sqldiff_core::model::Finding) -> Vec<&str> {
    f.assumptions.iter().map(String::as_str).collect()
}

/// The pair is "different" through a witness; returns its text.
fn different(a: &str, da: Dialect, b: &str, db: Dialect) -> String {
    let mut text = String::new();
    for catalog in [false, true] {
        let r = run(a, da, b, db, catalog);
        assert_eq!(
            r.verdict(),
            Verdict::Different,
            "catalog {catalog}: {:#?} {:?}",
            r.findings,
            r.unknown_reasons
        );
        let f = witness(&r).unwrap_or_else(|| panic!("no witness: {:#?}", r.findings));
        assert!(ids(f).contains(&"ASM-WITNESS-DATA") || f.witness.contains("returns"));
        text = f.witness.clone();
    }
    text
}

/// The pair is never "different" through a witness (nor equal when it is not).
fn no_witness(a: &str, da: Dialect, b: &str, db: Dialect) {
    for catalog in [false, true] {
        let r = run(a, da, b, db, catalog);
        assert!(
            witness(&r).is_none(),
            "catalog {catalog}: {:#?}",
            r.findings
        );
    }
}

const BASE: (&str, &str) = (
    "DELETE FROM dbo.item WHERE item_id = @Id;",
    "DELETE FROM item WHERE item_id = p_id;",
);

#[test]
fn the_unchanged_pair_is_equal() {
    for (b, d) in [(pg(BASE.1), P), (db2(BASE.1), D)] {
        let r = run(&ts(BASE.0), T, &b, d, true);
        assert_eq!(
            r.verdict(),
            Verdict::EqualUnderAssumptions,
            "{:?} {:?}",
            r.findings,
            r.unknown_reasons
        );
    }
}

#[test]
fn changed_comparison_operator() {
    let w = different(
        &ts(BASE.0),
        T,
        &pg("DELETE FROM item WHERE item_id <> p_id;"),
        P,
    );
    assert!(
        w.contains("deletes 1 row") && w.contains("deletes no row"),
        "{w}"
    );
    different(
        &ts(BASE.0),
        T,
        &db2("DELETE FROM item WHERE item_id <> p_id;"),
        D,
    );
    different(
        &ts("UPDATE dbo.item SET qty = @Qty WHERE item_id > @Id;"),
        T,
        &pg("UPDATE item SET qty = p_qty WHERE item_id >= p_id;"),
        P,
    );
    different(
        &ts("UPDATE dbo.item SET qty = @Qty WHERE item_id > @Id;"),
        T,
        &db2("UPDATE item SET qty = p_qty WHERE item_id < p_id;"),
        D,
    );
}

#[test]
fn dropped_or_weakened_where() {
    let w = different(&ts(BASE.0), T, &pg("DELETE FROM item;"), P);
    assert!(
        w.contains("deletes no row") || w.contains("deletes 1 row"),
        "{w}"
    );
    different(&ts(BASE.0), T, &db2("DELETE FROM item;"), D);
    different(
        &ts("DELETE FROM dbo.item WHERE item_id = @Id AND qty > @Qty;"),
        T,
        &pg("DELETE FROM item WHERE item_id = p_id OR qty > p_qty;"),
        P,
    );
    different(
        &ts("DELETE FROM dbo.item WHERE item_id = @Id AND qty IS NULL;"),
        T,
        &pg("DELETE FROM item WHERE item_id = p_id;"),
        P,
    );
}

#[test]
fn changed_values_parameters_and_columns() {
    different(
        &ts(BASE.0),
        T,
        &pg("DELETE FROM item WHERE item_id = p_id + 1;"),
        P,
    );
    different(
        &ts(BASE.0),
        T,
        &pg("DELETE FROM item WHERE item_id = 1;"),
        P,
    );
    different(
        &ts(BASE.0),
        T,
        &pg("DELETE FROM item WHERE item_id = p_qty;"),
        P,
    );
    different(&ts(BASE.0), T, &pg("DELETE FROM item WHERE qty = p_id;"), P);
    let w = different(
        &ts("UPDATE dbo.item SET qty = @Qty WHERE item_id = @Id;"),
        T,
        &db2("UPDATE item SET qty = p_qty + 1 WHERE item_id = p_id;"),
        D,
    );
    assert!(w.contains("afterwards"), "{w}");
    let w = different(
        &ts("INSERT INTO dbo.item (item_id, name, qty) VALUES (@Id, 'x', @Qty);"),
        T,
        &pg("INSERT INTO item (item_id, name, qty) VALUES (p_id, 'x', 0);"),
        P,
    );
    assert!(w.contains("inserts"), "{w}");
}

#[test]
fn string_values_respect_the_comparison() {
    // Across dialects a string comparison differs by collation unless both
    // sides compare the same way: PostgreSQL CHAR against Db2 for i
    // (case-sensitive, blank-padded).
    let r = run(
        &pg("DELETE FROM item WHERE code = 'abc';"),
        P,
        &db2("DELETE FROM item WHERE code <> 'abc';"),
        D,
        true,
    );
    let f = witness(&r).unwrap_or_else(|| panic!("{:#?}", r.findings));
    assert!(f.witness.contains("deletes 1 row"), "{}", f.witness);
    // A literal with blanks is not used.
    let r = run(
        &pg("DELETE FROM item WHERE code = 'a b';"),
        P,
        &db2("DELETE FROM item WHERE code <> 'a b';"),
        D,
        true,
    );
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
}

#[test]
fn rewrites_with_the_same_meaning_have_no_witness() {
    // Equal for integers; the search only uses integers and finds nothing.
    no_witness(
        &ts("DELETE FROM dbo.item WHERE qty > @Qty;"),
        T,
        &pg("DELETE FROM item WHERE qty >= p_qty + 1;"),
        P,
    );
    no_witness(
        &ts("DELETE FROM dbo.item WHERE qty = @Qty OR qty <> @Qty;"),
        T,
        &pg("DELETE FROM item WHERE qty IS NOT NULL;"),
        P,
    );
    no_witness(
        &ts("UPDATE dbo.item SET qty = @Qty WHERE item_id = @Id;"),
        T,
        &pg("UPDATE item SET qty = p_qty + 0 WHERE item_id = p_id;"),
        P,
    );
    no_witness(
        &ts("DELETE FROM dbo.item WHERE qty BETWEEN @Id AND @Qty;"),
        T,
        &pg("DELETE FROM item WHERE qty >= p_id AND qty <= p_qty;"),
        P,
    );
}

#[test]
fn decimals_and_unknown_shapes_stay_unknown() {
    // Not equivalent for decimals, but the integer search cannot show it.
    let r = run(
        &ts("DELETE FROM dbo.item_price WHERE unit_price > @Qty;"),
        T,
        &pg("DELETE FROM item_price WHERE unit_price >= p_qty + 1;"),
        P,
        true,
    );
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
    assert_ne!(r.verdict(), Verdict::EqualUnderAssumptions);
    // Subqueries are not evaluated.
    no_witness(
        &ts("DELETE FROM dbo.item WHERE item_id IN (SELECT item_id FROM dbo.item_price);"),
        T,
        &pg("DELETE FROM item WHERE item_id NOT IN (SELECT item_id FROM item_price);"),
        P,
    );
}

#[test]
fn reaching_the_statement_is_assumed_when_others_surround_it() {
    let a = ts(
        "DELETE FROM dbo.item_price WHERE item_id = @Id; DELETE FROM dbo.item WHERE item_id = @Id;",
    );
    let b =
        pg("DELETE FROM item_price WHERE item_id = p_id; DELETE FROM item WHERE item_id <> p_id;");
    let r = run(&a, T, &b, P, true);
    assert_eq!(r.verdict(), Verdict::Different);
    let f = witness(&r).expect("witness");
    assert!(ids(f).contains(&"ASM-WITNESS-PATH"), "{:?}", f.assumptions);
    let r = run(
        &ts(BASE.0),
        T,
        &pg("DELETE FROM item WHERE item_id <> p_id;"),
        P,
        true,
    );
    assert!(!ids(witness(&r).unwrap()).contains(&"ASM-WITNESS-PATH"));
}

#[test]
fn parameters_must_line_up() {
    // Different parameter lists: positions do not mean the same input.
    let r = run(
        &ts(BASE.0),
        T,
        "CREATE PROCEDURE p(p_id integer) LANGUAGE plpgsql AS $$
         BEGIN DELETE FROM item WHERE item_id <> p_id; END; $$;",
        P,
        true,
    );
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
}

#[test]
fn tsql_parameters_without_parentheses_and_with_as() {
    let a = "CREATE PROCEDURE dbo.p
        @Id AS int,
        @Qty AS int OUTPUT
    AS
    BEGIN
        DELETE FROM dbo.item WHERE item_id = @Id;
    END";
    let b = "CREATE PROCEDURE p(p_id integer, INOUT p_qty integer) LANGUAGE plpgsql AS $$
         BEGIN DELETE FROM item WHERE item_id = p_id; END; $$;";
    let r = run(a, T, b, P, true);
    assert!(
        !r.unknown_reasons
            .iter()
            .any(|x| x.contains("unrecognised parameter")),
        "{:?}",
        r.unknown_reasons
    );
    assert_eq!(
        r.verdict(),
        Verdict::EqualUnderAssumptions,
        "{:#?} {:?}",
        r.findings,
        r.unknown_reasons
    );
    let b2 = b.replace("item_id = p_id", "item_id <> p_id");
    let r = run(a, T, &b2, P, true);
    assert_eq!(r.verdict(), Verdict::Different);
    assert!(witness(&r).is_some(), "{:#?}", r.findings);
}

#[test]
fn looked_up_values_and_out_parameters() {
    // A function returning a looked-up value (assignment and RETURN are
    // lowered to one statement).
    let ts_fn = "CREATE FUNCTION dbo.qty_of(@Id int) RETURNS int AS
    BEGIN
      DECLARE @q int;
      SELECT @q = qty FROM dbo.item WHERE flag = @Id;
      RETURN @q;
    END";
    let pg_fn = |cond: &str| {
        format!(
            "CREATE FUNCTION qty_of(p_id integer) RETURNS integer LANGUAGE plpgsql AS $$
             DECLARE v_q integer;
             BEGIN SELECT qty INTO v_q FROM item WHERE {cond}; RETURN v_q; END; $$;"
        )
    };
    let r = run(ts_fn, T, &pg_fn("flag = p_id"), P, true);
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
    let w = different(ts_fn, T, &pg_fn("flag <> p_id"), P);
    assert!(w.contains("returns") && w.contains("item holds"), "{w}");
    // TOP 1 / LIMIT 1 over at most one qualifying row.
    let w = different(
        &ts_fn.replace("SELECT @q", "SELECT TOP 1 @q"),
        T,
        &pg_fn("flag < p_id LIMIT 1"),
        P,
    );
    assert!(w.contains("returns"), "{w}");

    // An OUT parameter set by the only statement; the zero-row behaviour
    // differs anyway (T-SQL keeps the value, PostgreSQL sets NULL).
    let ts_out = "CREATE PROCEDURE dbo.qty_of @Id int, @q int OUTPUT AS
      BEGIN SET @q = @Id + 1; END";
    let pg_out = |e: &str| {
        format!(
            "CREATE PROCEDURE qty_of(p_id integer, INOUT p_q integer) LANGUAGE plpgsql AS $$
             BEGIN p_q := {e}; END; $$;"
        )
    };
    let r = run(ts_out, T, &pg_out("p_id + 1"), P, true);
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
    let w = different(ts_out, T, &pg_out("p_id + 2"), P);
    assert!(w.contains("returns 1") && w.contains("returns 2"), "{w}");
    // A variable read later is not decided here.
    let r = run(
        "CREATE PROCEDURE dbo.qty_of @Id int, @q int OUTPUT AS
          BEGIN SET @q = @Id + 1; DELETE FROM dbo.item WHERE qty = @q; END",
        T,
        "CREATE PROCEDURE qty_of(p_id integer, INOUT p_q integer) LANGUAGE plpgsql AS $$
         BEGIN p_q := p_id + 2; DELETE FROM item WHERE qty = p_q; END; $$;",
        P,
        true,
    );
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
}

#[test]
fn changes_that_compensate_each_other_have_no_witness() {
    // Review of #64: each pair differs, the routines do not.
    let cases = [
        (
            "CREATE PROCEDURE dbo.p @p int, @x int OUTPUT AS BEGIN SET @x = @p + 1; SET @x = @x * 2; END",
            "CREATE PROCEDURE p(p_p integer, INOUT p_x integer) LANGUAGE plpgsql AS $$
             BEGIN p_x := p_p + 2; p_x := (p_x - 1) * 2; END; $$;",
        ),
        (
            &*ts("UPDATE dbo.item SET qty = @Qty WHERE item_id = @Id; UPDATE dbo.item SET qty = qty + 1 WHERE item_id = @Id;"),
            &*pg("UPDATE item SET qty = p_qty + 1 WHERE item_id = p_id; UPDATE item SET qty = qty WHERE item_id = p_id;"),
        ),
        (
            &*ts("DELETE FROM dbo.item WHERE item_id = @Id; DELETE FROM dbo.item WHERE item_id <> @Id;"),
            &*pg("DELETE FROM item WHERE item_id <> p_id; DELETE FROM item WHERE item_id = p_id;"),
        ),
        (
            &*ts("INSERT INTO dbo.item (item_id, qty) VALUES (@Id, @Qty); UPDATE dbo.item SET qty = @Qty WHERE item_id = @Id;"),
            &*pg("INSERT INTO item (item_id, qty) VALUES (p_id, 0); UPDATE item SET qty = p_qty WHERE item_id = p_id;"),
        ),
    ];
    for (a, b) in cases {
        for catalog in [false, true] {
            let r = run(a, T, b, P, catalog);
            assert!(witness(&r).is_none(), "{a}\n{b}\n{:#?}", r.findings);
            assert!(!r.verdict().label().starts_with("equal"), "{a}");
        }
    }
    // One changed statement, but another statement writes its table first.
    let r = run(
        &ts("DELETE FROM dbo.item WHERE qty > @Qty; DELETE FROM dbo.item WHERE item_id = @Id;"),
        T,
        &pg("DELETE FROM item WHERE qty > p_qty; DELETE FROM item WHERE item_id <> p_id;"),
        P,
        true,
    );
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
    // Or assigns a parameter it reads.
    let r = run(
        "CREATE PROCEDURE dbo.p @Id int, @Qty int AS BEGIN SET @Id = 5; DELETE FROM dbo.item WHERE item_id = @Id; END",
        T,
        "CREATE PROCEDURE p(p_id integer, p_qty integer) LANGUAGE plpgsql AS $$
         BEGIN p_id := 5; DELETE FROM item WHERE item_id <> p_id; END; $$;",
        P,
        true,
    );
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
}

// ---- SELECT assigning several variables ---------------------------------

/// A procedure that sets two OUT parameters from one row, as T-SQL writes
/// it and as the converter writes it for PostgreSQL.
fn ts_row(cond: &str) -> String {
    format!(
        "CREATE PROCEDURE dbo.p @Id int, @a int OUTPUT, @b int OUTPUT AS BEGIN
         SELECT TOP 1 @a = item_id, @b = qty FROM dbo.item WHERE {cond}; END"
    )
}

fn pg_row_as(params: &str, cond: &str, sets: &str, rest: &str) -> String {
    format!(
        "CREATE PROCEDURE p({params}) LANGUAGE plpgsql AS $$
         BEGIN
           DECLARE r record;
           BEGIN
             FOR r IN SELECT item_id AS c1, qty AS c2 FROM item WHERE {cond} LIMIT 1 LOOP
               {sets}
             END LOOP;
           END;
           {rest}
         END; $$;"
    )
}

const ROW_PARAMS: &str = "p_id integer, INOUT p_a integer, INOUT p_b integer";
const ROW_SETS: &str = "p_a := r.c1; p_b := r.c2;";

fn pg_row(cond: &str) -> String {
    pg_row_as(ROW_PARAMS, cond, ROW_SETS, "")
}

#[test]
fn several_assigned_variables() {
    let w = different(&ts_row("flag = @Id"), T, &pg_row("flag <> p_id"), P);
    assert!(w.contains("sets (a / p_a, b / p_b) to ("), "{w}");
    assert!(
        w.contains("item holds the rows") && w.contains("sets them to ("),
        "{w}"
    );
    // Another column picks another row.
    different(&ts_row("flag = @Id"), T, &pg_row("qty = p_id"), P);
}

#[test]
fn several_assigned_variables_rewritten() {
    for cond in ["p_id = flag", "(flag = p_id)", "NOT (flag <> p_id)"] {
        no_witness(&ts_row("flag = @Id"), T, &pg_row(cond), P);
    }
    // With no row the targets keep what the caller passed on one side and
    // may not on the other: these differ only there.
    no_witness(
        &ts_row("flag = @Id"),
        T,
        &pg_row("flag = p_id AND qty > 5"),
        P,
    );
    // Several qualifying rows on one side only: which one is read is not
    // decided.
    no_witness(&ts_row("flag = @Id"), T, &pg_row("flag >= p_id"), P);
    // Only with several qualifying rows.
    no_witness(
        &ts_row("flag = @Id ORDER BY qty"),
        T,
        &pg_row("flag = p_id ORDER BY qty DESC"),
        P,
    );
}

#[test]
fn several_assigned_variables_give_up() {
    let (a, b) = (ts_row("flag = @Id"), pg_row("flag <> p_id"));
    // A target that is not an OUT parameter, on either side.
    no_witness(&a.replace(" OUTPUT", ""), T, &b, P);
    no_witness(&a, T, &b.replace("INOUT ", ""), P);
    // Different targets.
    no_witness(
        "CREATE PROCEDURE dbo.p @Id int, @a int OUTPUT, @b int OUTPUT, @c int OUTPUT AS BEGIN
         SELECT TOP 1 @a = item_id, @b = qty FROM dbo.item WHERE flag = @Id; END",
        T,
        &pg_row_as(
            "p_id integer, INOUT p_a integer, INOUT p_b integer, INOUT p_c integer",
            "flag <> p_id",
            "p_a := r.c1; p_c := r.c2;",
            "",
        ),
        P,
    );
    // A target another statement reads.
    no_witness(
        &a.replace(
            "; END",
            "; DELETE FROM dbo.item_price WHERE item_id = @a; END",
        ),
        T,
        &pg_row_as(
            ROW_PARAMS,
            "flag <> p_id",
            ROW_SETS,
            "DELETE FROM item_price WHERE item_id = p_a;",
        ),
        P,
    );
    // An ORDER BY key that can fail.
    no_witness(
        &ts_row("flag = @Id ORDER BY 100 / qty"),
        T,
        &pg_row("flag <> p_id ORDER BY 100 / qty"),
        P,
    );
}

// ---- UPDATE … FROM OPENJSON ----------------------------------------------

/// The converter's PostgreSQL form of `OPENJSON(src) WITH (…) AS alias`.
fn pg_json(src: &str, cols: &[(&str, &str, &str)], alias: &str) -> String {
    let list: Vec<String> = cols
        .iter()
        .map(|(name, key, ty)| format!("CAST(e ->> '{key}' AS {ty}) AS {name}"))
        .collect();
    format!(
        "(SELECT {} FROM jsonb_array_elements(CASE jsonb_typeof(CAST({src} AS jsonb)) WHEN 'object' THEN CASE CAST({src} AS jsonb) WHEN '{{}}' THEN '[]' ELSE jsonb_build_array(CAST({src} AS jsonb)) END ELSE CAST({src} AS jsonb) END) AS e) AS {alias}",
        list.join(", ")
    )
}

const NAME: &[(&str, &str, &str)] = &[("name", "name", "varchar(50)")];

fn ts_doc(sets: &str, with: &str, cond: &str) -> String {
    format!(
        "CREATE PROCEDURE dbo.p @Doc nvarchar(max), @Id int, @Qty int AS BEGIN
         UPDATE dbo.item SET {sets} FROM OPENJSON(@Doc) WITH ({with}) AS j WHERE {cond}; END"
    )
}

fn pg_doc(sets: &str, cols: &[(&str, &str, &str)], cond: &str) -> String {
    format!(
        "CREATE PROCEDURE p(p_doc text, p_id integer, p_qty integer) LANGUAGE plpgsql AS $$
         BEGIN UPDATE item SET {sets} FROM {} WHERE {cond}; END; $$;",
        pg_json("p_doc", cols, "j")
    )
}

const WITH: &str = "name nvarchar(50)";
const TS_SETS: &str = "name = j.name, qty = @Qty";
const PG_SETS: &str = "name = j.name, qty = p_qty";

/// An UPDATE from a document has a witness only with the column types known:
/// none without the catalog.
fn doc_different(a: &str, b: &str) -> String {
    let r = run(a, T, b, P, false);
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
    let r = run(a, T, b, P, true);
    assert_eq!(
        r.verdict(),
        Verdict::Different,
        "{:#?} {:?}",
        r.findings,
        r.unknown_reasons
    );
    let f = witness(&r).unwrap_or_else(|| panic!("no witness: {:#?}", r.findings));
    assert!(ids(f).contains(&"ASM-WITNESS-DATA"));
    f.witness.clone()
}

fn doc_pair(cond_a: &str, cond_b: &str) -> (String, String) {
    (ts_doc(TS_SETS, WITH, cond_a), pg_doc(PG_SETS, NAME, cond_b))
}

#[test]
fn update_from_a_json_document() {
    let (a, b) = doc_pair("item.item_id = @Id", "item.item_id <> p_id");
    let w = doc_different(&a, &b);
    assert!(
        w.contains("parameter 1 (doc / p_doc) is one JSON object that holds every property the statement reads (name)")
            && w.contains("(columns item_id, qty)"),
        "{w}"
    );
    let (a, b) = doc_pair(
        "item.item_id = @Id AND item.qty > @Qty",
        "item.item_id = p_id OR item.qty > p_qty",
    );
    doc_different(&a, &b);
    // A column set from the document and read by the filter is not shown in
    // the result: its new value is unknown.
    let n = ("n", "n", "integer");
    let w = doc_different(
        &ts_doc("flag = j.n, qty = @Qty", "n int", "item.flag = @Id"),
        &pg_doc("flag = j.n, qty = p_qty", &[n], "item.flag <> p_id"),
    );
    assert!(
        w.contains("afterwards item holds (<value 2>) on side A (T-SQL) and (<value 1>) on side B (PostgreSQL) (columns qty)"),
        "{w}"
    );
    let (a, _) = doc_pair("item.item_id = @Id", "");
    doc_different(&a, &pg_doc(PG_SETS, NAME, "1 = 1"));
}

#[test]
fn update_from_a_json_document_rewritten() {
    for cond in [
        "p_id = item.item_id",
        "(item.item_id = p_id)",
        "NOT (item.item_id <> p_id)",
    ] {
        let (a, b) = doc_pair("item.item_id = @Id", cond);
        no_witness(&a, T, &b, P);
    }
    // Only the columns set from the document could differ.
    no_witness(
        &ts_doc("name = j.name", WITH, "item.item_id = @Id"),
        T,
        &pg_doc("name = j.name", NAME, "item.item_id <> p_id"),
        P,
    );
}

/// A column that cannot take the type its document property is read as fails
/// both statements for every document: they do not differ.
#[test]
fn update_from_a_json_document_into_an_ill_typed_column_gives_up() {
    for (column, with, pg_ty) in [
        ("qty", "date", "date"),
        ("qty", "nvarchar(50)", "varchar(50)"),
        ("name", "int", "integer"),
        ("qty", "bit", "boolean"),
    ] {
        let sets = format!("{column} = j.v, flag = @Qty");
        let pg_sets = format!("{column} = j.v, flag = p_qty");
        no_witness(
            &ts_doc(&sets, &format!("v {with}"), "item.item_id = @Id"),
            T,
            &pg_doc(&pg_sets, &[("v", "v", pg_ty)], "item.item_id <> p_id"),
            P,
        );
    }
}

/// An identity column takes no value from an UPDATE.
#[test]
fn update_from_a_json_document_into_an_identity_column_gives_up() {
    let catalog = |d, qty: &str| {
        let ddl =
            format!("CREATE TABLE item (item_id integer PRIMARY KEY, qty {qty}, flag integer);");
        vec![Artifact::new("catalog.sql", d, ddl.as_str())]
    };
    let a = ts_doc("qty = j.n, flag = @Qty", "n int", "item.item_id = @Id");
    let n = ("n", "n", "integer");
    let b = pg_doc("qty = j.n, flag = p_qty", &[n], "item.item_id <> p_id");
    let verdict = |ts_qty: &str, pg_qty: &str| {
        let opts = Options {
            catalog_a: catalog(T, ts_qty),
            catalog_b: catalog(P, pg_qty),
            ..Options::default()
        };
        let r = diff(
            &Artifact::new("a.sql", T, &a),
            &Artifact::new("b.sql", P, &b),
            &opts,
        );
        witness(&r).is_some()
    };
    assert!(verdict("int", "integer"));
    assert!(!verdict("int IDENTITY(1,1)", "integer"));
    assert!(!verdict("int", "integer GENERATED ALWAYS AS IDENTITY"));
}

/// Each pair deletes its guard's ground: none may get a witness.
#[test]
fn update_from_a_json_document_gives_up() {
    let (a, b) = doc_pair("item.item_id = @Id", "item.item_id <> p_id");
    // The document is also stored.
    no_witness(
        &a.replace("qty = @Qty", "qty = @Qty, code = @Doc"),
        T,
        &b.replace("qty = p_qty", "qty = p_qty, code = p_doc"),
        P,
    );
    // A column of the source in the filter.
    let n = ("n", "n", "integer");
    no_witness(
        &ts_doc(
            "qty = @Qty",
            "n int",
            "item.item_id = @Id AND item.qty = j.n",
        ),
        T,
        &pg_doc(
            "qty = p_qty",
            &[n],
            "item.item_id <> p_id AND item.qty = j.n",
        ),
        P,
    );
    // Another property is read on one side.
    no_witness(
        &a,
        T,
        &pg_doc(
            PG_SETS,
            &[("name", "Name", "varchar(50)")],
            "item.item_id <> p_id",
        ),
        P,
    );
    // A value computed from the document.
    let with = "name nvarchar(50), n int";
    let cols: &[_] = &[("name", "name", "varchar(50)"), ("n", "n", "integer")];
    no_witness(
        &ts_doc("flag = j.n + 1, qty = @Qty", with, "item.item_id = @Id"),
        T,
        &pg_doc("flag = j.n + 1, qty = p_qty", cols, "item.item_id <> p_id"),
        P,
    );
    // Another source column, or no source column, on one side.
    let with2 = "m int, n int";
    let cols2: &[_] = &[("m", "m", "integer"), ("n", "n", "integer")];
    for b_sets in ["flag = j.m, qty = p_qty", "flag = p_id, qty = p_qty"] {
        no_witness(
            &ts_doc("flag = j.n, qty = @Qty", with2, "item.item_id = @Id"),
            T,
            &pg_doc(b_sets, cols2, "item.item_id <> p_id"),
            P,
        );
    }
    // A column only one side sets.
    no_witness(&a, T, &b.replace(", qty = p_qty", ""), P);
    // One property read as two types.
    no_witness(
        &ts_doc(
            "name = j.name, qty = @Qty",
            "name nvarchar(50) '$.x', n int '$.x'",
            "item.item_id = @Id",
        ),
        T,
        &pg_doc(
            PG_SETS,
            &[("name", "x", "varchar(50)"), ("n", "x", "integer")],
            "item.item_id <> p_id",
        ),
        P,
    );
    // The parameter cannot hold the document.
    no_witness(
        &a.replace("nvarchar(max)", "nvarchar(10)"),
        T,
        &b.replace("p_doc text", "p_doc varchar(10)"),
        P,
    );
    // Another statement sets the parameter first.
    no_witness(
        &a.replace("BEGIN", "BEGIN SET @Doc = N'{}';"),
        T,
        &b.replace("BEGIN", "BEGIN p_doc := '{}';"),
        P,
    );
    // A second source.
    no_witness(
        &ts_doc(
            "qty = @Qty",
            "n int) AS k, OPENJSON(@Doc) WITH (m int",
            "item.item_id = @Id",
        ),
        T,
        &format!(
            "CREATE PROCEDURE p(p_doc text, p_id integer, p_qty integer) LANGUAGE plpgsql AS $$
             BEGIN UPDATE item SET qty = p_qty FROM {}, {} WHERE item.item_id <> p_id; END; $$;",
            pg_json("p_doc", &[("n", "n", "integer")], "k"),
            pg_json("p_doc", &[("m", "m", "integer")], "j")
        ),
        P,
    );
    // A plain UPDATE on one side, either one.
    let plain_pg =
        "CREATE PROCEDURE p(p_doc text, p_id integer, p_qty integer) LANGUAGE plpgsql AS $$
         BEGIN UPDATE item SET qty = p_qty WHERE item_id <> p_id; END; $$;";
    let plain_ts = "CREATE PROCEDURE dbo.p @Doc nvarchar(max), @Id int, @Qty int AS BEGIN
         UPDATE dbo.item SET qty = @Qty WHERE item_id = @Id; END";
    no_witness(
        &ts_doc("qty = @Qty", WITH, "item.item_id = @Id"),
        T,
        plain_pg,
        P,
    );
    no_witness(
        plain_ts,
        T,
        &pg_doc("qty = p_qty", NAME, "item.item_id <> p_id"),
        P,
    );
}

/// The same SET value on both sides, or one spelling per side, with the
/// operator of the filter changed on the PostgreSQL side.
fn wrapped_pair(with: &str, col: &str, pg_ty: &str, sets: [&str; 2]) -> (String, String) {
    (
        ts_doc(
            &format!("{}, flag = @Qty", sets[0]),
            &format!("{col} {with}"),
            "item.item_id = @Id",
        ),
        pg_doc(
            &format!("{}, flag = p_qty", sets[1]),
            &[(col, col, pg_ty)],
            "item.item_id <> p_id",
        ),
    )
}

#[test]
fn update_from_a_json_document_with_a_wrapped_value() {
    for (with, col, pg_ty, sets) in [
        // Converted to the column's length, or padded to it.
        (
            "nvarchar(200)",
            "name",
            "varchar(200)",
            ["name = j.name"; 2],
        ),
        ("nvarchar(50)", "code", "varchar(50)", ["code = j.code"; 2]),
        // Replaced by the column itself where NULL.
        (
            "nvarchar(100)",
            "name",
            "varchar(100)",
            [
                "name = ISNULL(j.name, item.name)",
                "name = COALESCE(j.name, item.name)",
            ],
        ),
        (
            "int",
            "qty",
            "integer",
            ["qty = COALESCE(j.qty, item.qty)"; 2],
        ),
        (
            "int",
            "qty",
            "integer",
            ["qty = ISNULL(j.qty, NULL)", "qty = COALESCE(j.qty, NULL)"],
        ),
        // Both, one inside the other.
        (
            "nvarchar(200)",
            "name",
            "varchar(200)",
            ["name = COALESCE(j.name, item.name)"; 2],
        ),
        (
            "int",
            "qty",
            "integer",
            ["qty = COALESCE(COALESCE(j.qty, item.qty), NULL)"; 2],
        ),
    ] {
        let (a, b) = wrapped_pair(with, col, pg_ty, sets);
        let w = doc_different(&a, &b);
        assert!(w.contains("one JSON object"), "{w}");
        // Dropping the filter shows the same way.
        doc_different(&a, &b.replace("item.item_id <> p_id", "1 = 1"));
        // A rewritten filter shows nothing.
        no_witness(
            &a,
            T,
            &b.replace("item.item_id <> p_id", "p_id = item.item_id"),
            P,
        );
    }
}

/// Values that could fail the statement, or that the two sides compute
/// differently, give up although the filter differs.
#[test]
fn update_from_a_json_document_with_a_wrapped_value_gives_up() {
    let text = ("nvarchar(100)", "name", "varchar(100)");
    let int = ("int", "qty", "integer");
    for ((with, col, pg_ty), sets) in [
        // Another column, or a literal, takes part in the result type.
        (int, ["qty = COALESCE(j.qty, item.item_id)"; 2]),
        (text, ["name = COALESCE(j.name, item.code)"; 2]),
        (text, ["name = COALESCE(j.name, 0)"; 2]),
        (int, ["qty = COALESCE(j.qty, 'x')"; 2]),
        (int, ["qty = COALESCE(j.qty, 0)"; 2]),
        // The column's own value comes first.
        (int, ["qty = COALESCE(item.qty, j.qty)"; 2]),
        // Computed from the source column.
        (int, ["qty = j.qty + 1"; 2]),
        (int, ["qty = 100 / j.qty"; 2]),
        (int, ["qty = COALESCE(j.qty, item.qty) + 1"; 2]),
        (int, ["qty = NULLIF(j.qty, item.qty)"; 2]),
        // The two sides' values are not equal to the comparison.
        (text, ["name = ISNULL(j.name, item.name)", "name = j.name"]),
        (
            text,
            ["name = j.name", "name = COALESCE(j.name, item.name)"],
        ),
    ] {
        let (a, b) = wrapped_pair(with, col, pg_ty, sets);
        no_witness(&a, T, &b, P);
    }
    // ISNULL cuts the column's value to the shorter type of the property;
    // COALESCE does not.
    let (a, b) = wrapped_pair(
        "nvarchar(50)",
        "name",
        "varchar(50)",
        [
            "name = ISNULL(j.name, item.name)",
            "name = COALESCE(j.name, item.name)",
        ],
    );
    no_witness(&a, T, &b, P);
}

// ---- date and time literals ---------------------------------------------

const EV_TSQL: &str = "CREATE TABLE ev (id integer PRIMARY KEY, validto datetime2(7), day date, flag integer, qty integer);";
const EV_PG: &str = "CREATE TABLE ev (id integer PRIMARY KEY, validto timestamp(6), day date, flag integer, qty integer);";
const END: &str = "'9999-12-31 23:59:59.999999'";

fn run_ev(a: &str, b: &str, ddl_a: &str, ddl_b: &str) -> Report {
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

fn ev_different(a: &str, b: &str) -> String {
    let r = run_ev(a, b, EV_TSQL, EV_PG);
    assert_eq!(r.verdict(), Verdict::Different, "{:#?}", r.findings);
    let f = witness(&r).unwrap_or_else(|| panic!("no witness: {:#?}", r.findings));
    assert!(ids(f).contains(&"ASM-WITNESS-DATA"));
    f.witness.clone()
}

fn ev_no_witness(a: &str, b: &str, ddl_a: &str, ddl_b: &str) {
    let r = run_ev(a, b, ddl_a, ddl_b);
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
}

fn ev_update(cond: &str) -> (String, String) {
    (
        ts(&format!("UPDATE ev SET flag = 1 WHERE {cond};")),
        pg(&format!("UPDATE ev SET flag = 1 WHERE {cond};")),
    )
}

#[test]
fn a_date_or_time_literal_is_an_abstract_value() {
    let (a, _) = ev_update(&format!("validto = {END} AND qty = 1"));
    let (_, b) = ev_update(&format!("validto <> {END} AND qty = 1"));
    let w = ev_different(&a, &b);
    assert!(
        w.contains("validto = TIMESTAMP '9999-12-31 23:59:59.999999'")
            || w.contains("validto = another value"),
        "{w}"
    );
    // AND to OR next to the comparison, either operand order, two literals.
    let (a, _) = ev_update(&format!("{END} = validto AND qty = 1"));
    let (_, b) = ev_update(&format!("{END} = validto OR qty = 1"));
    ev_different(&a, &b);
    let (a, _) = ev_update("day = '2020-01-01' OR day = '2020-02-29'");
    let (_, b) = ev_update("day = '2020-01-01' AND day <> '2020-02-29'");
    let w = ev_different(&a, &b);
    assert!(w.contains("day = DATE '2020-02-29'"), "{w}");
}

#[test]
fn a_literal_in_the_filter_of_an_assignment_or_a_query() {
    let head_ts = "CREATE PROCEDURE dbo.p @Id int, @Flag int OUTPUT, @Qty int OUTPUT AS BEGIN";
    let head_pg = "CREATE PROCEDURE p(p_id integer, INOUT p_flag integer, INOUT p_qty integer) LANGUAGE plpgsql AS $$ BEGIN";
    // One variable.
    let w = ev_different(
        &format!("{head_ts} SET @Flag = (SELECT flag FROM ev WHERE id = @Id AND validto = {END}); END"),
        &format!("{head_pg} p_flag := (SELECT flag FROM ev WHERE id = p_id AND validto <> {END}); END; $$;"),
    );
    assert!(w.contains("returns") || w.contains("sets"), "{w}");
    // Several variables from one row.
    let w = ev_different(
        &format!("{head_ts} SELECT @Flag = flag, @Qty = qty FROM ev WHERE validto = {END}; END"),
        &format!(
            "{head_pg} DECLARE sqldiff_r record; BEGIN
             FOR sqldiff_r IN SELECT flag AS c1, qty AS c2 FROM ev WHERE validto <> {END} LOOP
               p_flag := sqldiff_r.c1; p_qty := sqldiff_r.c2;
             END LOOP; END; END; $$;"
        ),
    );
    assert!(w.contains("sets"), "{w}");
    // Rows returned.
    let w = ev_different(
        &format!("CREATE FUNCTION dbo.p() RETURNS TABLE AS RETURN (SELECT flag FROM ev WHERE validto = {END});"),
        &format!("CREATE FUNCTION p() RETURNS TABLE (flag integer) LANGUAGE sql AS $$ SELECT flag FROM ev WHERE validto <> {END} $$;"),
    );
    assert!(w.contains("returns"), "{w}");
}

#[test]
fn rewrites_around_a_literal_have_no_witness() {
    let (a, _) = ev_update(&format!("validto = {END} AND qty = 1"));
    for cond in [
        format!("{END} = validto AND qty = 1"),
        format!("qty = 1 AND (validto = {END})"),
        format!("NOT (validto <> {END}) AND qty = 1"),
    ] {
        let (_, b) = ev_update(&cond);
        ev_no_witness(&a, &b, EV_TSQL, EV_PG);
    }
}

/// Each pair deletes its guard's ground: none may get a witness.
#[test]
fn a_date_or_time_literal_gives_up() {
    let (a, _) = ev_update(&format!("validto = {END}"));
    let (_, b) = ev_update(&format!("validto <> {END}"));
    // The column is also selected, set, ordered by or tested for NULL.
    ev_no_witness(
        &format!("CREATE FUNCTION dbo.p() RETURNS TABLE AS RETURN (SELECT validto FROM ev WHERE validto = {END});"),
        &format!("CREATE FUNCTION p() RETURNS TABLE (validto timestamp) LANGUAGE sql AS $$ SELECT validto FROM ev WHERE validto <> {END} $$;"),
        EV_TSQL,
        EV_PG,
    );
    ev_no_witness(
        &a.replace("flag = 1", "validto = NULL"),
        &b.replace("flag = 1", "validto = NULL"),
        EV_TSQL,
        EV_PG,
    );
    let (x, _) = ev_update(&format!("validto = {END} AND validto IS NOT NULL"));
    let (_, y) = ev_update(&format!("validto <> {END} AND validto IS NOT NULL"));
    ev_no_witness(&x, &y, EV_TSQL, EV_PG);
    // Compared with a column too, or ordered.
    let (x, _) = ev_update(&format!("validto = {END} OR validto = day"));
    let (_, y) = ev_update(&format!("validto <> {END} OR validto = day"));
    ev_no_witness(&x, &y, EV_TSQL, EV_PG);
    let (x, _) = ev_update(&format!("validto = {END}"));
    let (_, y) = ev_update(&format!("validto >= {END}"));
    ev_no_witness(&x, &y, EV_TSQL, EV_PG);
    // Compared with a parameter too.
    ev_no_witness(
        &format!("CREATE PROCEDURE dbo.p @At datetime2(6) AS BEGIN UPDATE ev SET flag = 1 WHERE validto = {END} OR validto = @At; END"),
        &format!("CREATE PROCEDURE p(p_at timestamp) LANGUAGE plpgsql AS $$ BEGIN UPDATE ev SET flag = 1 WHERE validto <> {END} OR validto = p_at; END; $$;"),
        EV_TSQL,
        EV_PG,
    );
    // A column that cannot hold the value: on either side.
    for (ta, pb) in [
        ("datetime", "timestamp(6)"),
        ("smalldatetime", "timestamp(6)"),
        ("datetime2(3)", "timestamp(6)"),
        ("datetime2(7)", "timestamp(0)"),
        ("datetime2(7)", "timestamptz"),
        ("datetime2(7)", "date"),
    ] {
        ev_no_witness(
            &a,
            &b,
            &EV_TSQL.replace("datetime2(7)", ta),
            &EV_PG.replace("timestamp(6)", pb),
        );
    }
    // A column neither catalog types, one side only, and a computed column.
    ev_no_witness(&a, &b, "CREATE TABLE ev (id integer, flag integer);", EV_PG);
    ev_no_witness(
        &a,
        &b,
        EV_TSQL,
        "CREATE TABLE ev (id integer, flag integer);",
    );
    ev_no_witness(
        &a,
        &b,
        EV_TSQL,
        &EV_PG.replace(
            "validto timestamp(6)",
            "validto timestamp(6) GENERATED ALWAYS AS (NULL) STORED",
        ),
    );
}

#[test]
fn a_column_compared_with_too_many_literals_gives_up() {
    let days: Vec<String> = (1..=9).map(|d| format!("day = '2020-01-0{d}'")).collect();
    let (a, _) = ev_update(&days.join(" OR "));
    let (_, b) = ev_update(&days[1..].join(" OR "));
    ev_no_witness(&a, &b, EV_TSQL, EV_PG);
    let (a, _) = ev_update(&days[..8].join(" OR "));
    ev_different(&a, &b.replace(" OR day = '2020-01-09'", ""));
}

/// T-SQL datetime holds multiples of 10 ms, smalldatetime whole minutes.
#[test]
fn a_literal_datetime_and_smalldatetime_can_hold() {
    for (ta, lit) in [
        ("datetime", "'2020-01-01 10:00:00.01'"),
        ("smalldatetime", "'2020-01-01 10:01:00'"),
    ] {
        let (a, _) = ev_update(&format!("validto = {lit}"));
        let (_, b) = ev_update(&format!("validto <> {lit}"));
        let r = run_ev(
            &a,
            &b,
            &EV_TSQL.replace("datetime2(7)", ta),
            &EV_PG.replace("timestamp(6)", "timestamp(3)"),
        );
        assert!(witness(&r).is_some(), "{ta}: {:#?}", r.findings);
    }
}

/// A literal cast to a finer type reaches the column as a `tval` whatever the
/// column's own type: the witness reads the catalog's type itself.
#[test]
fn a_cast_literal_still_needs_a_column_that_holds_it() {
    let pair = |lit: &str| {
        let x = format!("validto = CAST('{lit}' AS datetime2(7))");
        let y = format!("validto <> CAST('{lit}' AS timestamp)");
        (ev_update(&x).0, ev_update(&y).1)
    };
    let pg3 = EV_PG.replace("timestamp(6)", "timestamp(3)");
    for (ta, lit) in [
        ("datetime", "2020-01-01 10:00:00.005"),
        ("datetime", "1700-01-01 10:00:00"),
        ("smalldatetime", "2020-01-01 10:00:29"),
        ("smalldatetime", "1899-01-01 10:00:00"),
    ] {
        let (a, b) = pair(lit);
        ev_no_witness(&a, &b, &EV_TSQL.replace("datetime2(7)", ta), &pg3);
    }
    // A column only one catalog knows.
    let (a, b) = pair("2020-01-01 10:00:00");
    ev_no_witness(&a, &b, "CREATE TABLE ev (id integer, flag integer);", EV_PG);
    ev_different(&a, &b);
}

// ---- bit columns that are PostgreSQL booleans ------------------------------

const BIT_TS: &str =
    "CREATE TABLE item (item_id int PRIMARY KEY, active bit NOT NULL, opt bit NULL, qty int NULL);";
const BIT_PG: &str = "CREATE TABLE item (item_id integer PRIMARY KEY, active boolean NOT NULL, opt boolean, qty integer);";

/// A T-SQL statement against a PostgreSQL one, each with its own catalog.
fn with_catalogs(ta: &str, pa: &str, ca: &str, cb: &str) -> Report {
    let opts = Options {
        catalog_a: vec![Artifact::new("catalog.sql", T, ta)],
        catalog_b: vec![Artifact::new("catalog.sql", P, pa)],
        ..Options::default()
    };
    diff(
        &Artifact::new("a.sql", T, ts(ca)),
        &Artifact::new("b.sql", P, pg(cb)),
        &opts,
    )
}

fn bit_run(a: &str, b: &str) -> Report {
    with_catalogs(BIT_TS, BIT_PG, a, b)
}

/// The witness's text for two DELETE conditions on the bit table.
fn bit_delete(a: &str, b: &str) -> String {
    let r = bit_run(
        &format!("DELETE FROM dbo.item WHERE {a};"),
        &format!("DELETE FROM item WHERE {b};"),
    );
    assert_eq!(r.verdict(), Verdict::Different, "{a} / {b}: {r:#?}");
    let f = witness(&r).unwrap_or_else(|| panic!("no witness: {:#?}", r.findings));
    assert!(ids(f).contains(&"ASM-WITNESS-DATA"));
    assert!(ids(f).contains(&"ASM-BIT-BOOLEAN-COLUMN"));
    f.witness.clone()
}

fn bit_no_witness(a: &str, b: &str) {
    let r = bit_run(a, b);
    assert!(witness(&r).is_none(), "{a} / {b}: {:#?}", r.findings);
}

#[test]
fn a_bit_column_compared_with_0_or_1_has_a_witness() {
    // Both statements select the row for one of the values only.
    let w = bit_delete("active = 0", "active <> FALSE");
    assert!(
        w.contains("item holds the row (active = 0 (false))")
            && w.contains("(T-SQL) deletes 1 row")
            && w.contains("(PostgreSQL) deletes no row"),
        "{w}"
    );
    let w = bit_delete("active = 1", "NOT active");
    assert!(w.contains("(active = 0 (false))"), "{w}");
    let w = bit_delete("active <> 1", "active");
    assert!(w.contains("(active = 0 (false))"), "{w}");
    // Only NULL tells these apart.
    let w = bit_delete("opt = 0", "opt <> TRUE OR opt IS NULL");
    assert!(w.contains("(opt = NULL)"), "{w}");
    // The values an UPDATE leaves are shown as both sides hold them.
    let r = bit_run(
        "UPDATE dbo.item SET qty = @Qty WHERE active = 1;",
        "UPDATE item SET qty = p_qty WHERE active = FALSE;",
    );
    let f = witness(&r).unwrap_or_else(|| panic!("{:#?}", r.findings));
    assert!(
        f.witness.contains("(0 (false), <value 1>)"),
        "{}",
        f.witness
    );
    let w = bit_delete("active = 1", "active AND qty = 5");
    assert!(w.contains("(active = 1 (true), qty = "), "{w}");
}

#[test]
fn a_bit_column_rewritten_has_no_witness() {
    for (a, b) in [
        ("active = 0", "NOT active"),
        ("active = 0", "active <> TRUE"),
        ("active <> 1", "active = FALSE"),
        ("active = 1", "active <> FALSE"),
        ("active = 1", "active"),
        ("opt = 0", "opt <> TRUE"),
        ("opt <> 0", "opt"),
        // `active` is NOT NULL: no row tells these apart.
        ("active = 0", "active = FALSE OR active IS NULL"),
    ] {
        bit_no_witness(
            &format!("DELETE FROM dbo.item WHERE {a};"),
            &format!("DELETE FROM item WHERE {b};"),
        );
    }
}

#[test]
fn a_bit_column_used_otherwise_gives_up() {
    for (a, b) in [
        // Another number: SQL Server compares it with the bit as int.
        ("active = 2", "active::integer <> 2"),
        // Ordering, a parameter, another column.
        ("active < 1", "active::integer <= 1"),
        ("active = @Id", "active::integer <> p_id"),
        ("active = opt", "active <> opt"),
    ] {
        bit_no_witness(
            &format!("DELETE FROM dbo.item WHERE {a};"),
            &format!("DELETE FROM item WHERE {b};"),
        );
    }
    // Set by the statement.
    bit_no_witness(
        "UPDATE dbo.item SET active = 1 WHERE active = 0;",
        "UPDATE item SET active = TRUE WHERE active <> FALSE;",
    );
}

#[test]
fn a_bit_column_the_catalogs_do_not_pair_gives_up() {
    let (a, b) = (
        "DELETE FROM dbo.item WHERE active = 0;",
        "DELETE FROM item WHERE active <> FALSE;",
    );
    assert!(witness(&bit_run(a, b)).is_some());
    for (ta, pa, b) in [
        // Not a bit on T-SQL.
        (
            BIT_TS.replace("active bit", "active int"),
            BIT_PG.to_string(),
            b,
        ),
        // Not a boolean on PostgreSQL.
        (
            BIT_TS.to_string(),
            BIT_PG.replace("active boolean", "active date"),
            b,
        ),
        // Computed by the database.
        (
            BIT_TS.to_string(),
            BIT_PG.replace(
                "active boolean NOT NULL",
                "active boolean GENERATED ALWAYS AS (qty > 0) STORED NOT NULL",
            ),
            b,
        ),
    ] {
        let r = with_catalogs(&ta, &pa, a, b);
        assert!(witness(&r).is_none(), "{ta} {pa}: {:#?}", r.findings);
    }
}

// ---- the period end of a current row ----------------------------------------

const PERIOD_TS: &str = "CREATE TABLE item (item_id int PRIMARY KEY, flag int NULL,
    vf datetime2(7) GENERATED ALWAYS AS ROW START NOT NULL,
    vt datetime2(7) GENERATED ALWAYS AS ROW END NOT NULL,
    PERIOD FOR SYSTEM_TIME (vf, vt))
    WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.item_history));";
const PERIOD_PG: &str =
    "CREATE TABLE item (item_id integer PRIMARY KEY, flag integer, vf timestamp NOT NULL, vt timestamp(6) NOT NULL);";

const END7: &str = "'9999-12-31 23:59:59.9999999'";
const END6: &str = "'9999-12-31 23:59:59.999999'";

/// Two OUT parameters set from the one row of `item` that meets a condition:
/// T-SQL's procedure and PostgreSQL's.
fn period_pair(a: &str, b: &str) -> (String, String) {
    (
        ts_row(a).replace("@b = qty", "@b = flag"),
        pg_row(b).replace("qty AS c2", "flag AS c2"),
    )
}

fn period_report(ta: &str, pa: &str, a: &str, b: &str) -> Report {
    let (a, b) = period_pair(a, b);
    with_catalog_text(ta, pa, &a, &b)
}

/// The two routines' text against the two catalogs.
fn with_catalog_text(ta: &str, pa: &str, a: &str, b: &str) -> Report {
    let opts = Options {
        catalog_a: vec![Artifact::new("catalog.sql", T, ta)],
        catalog_b: vec![Artifact::new("catalog.sql", P, pa)],
        ..Options::default()
    };
    diff(
        &Artifact::new("a.sql", T, a),
        &Artifact::new("b.sql", P, b),
        &opts,
    )
}

/// `flag = @Id` against `flag <> p_id`, each with its side's condition on the
/// period.
fn period_changed(ta: &str, pa: &str, a: &str, b: &str) -> Report {
    period_report(
        ta,
        pa,
        &format!("flag = @Id AND {a}"),
        &format!("flag <> p_id AND {b}"),
    )
}

fn period_no_witness(ta: &str, pa: &str, a: &str, b: &str) {
    let r = period_changed(ta, pa, a, b);
    assert!(witness(&r).is_none(), "{a} / {b}: {:#?}", r.findings);
}

#[test]
fn the_period_end_of_a_current_row_is_end_of_time() {
    let r = period_changed(
        PERIOD_TS,
        PERIOD_PG,
        &format!("vt = {END7}"),
        &format!("{END6} = vt"),
    );
    assert_eq!(r.verdict(), Verdict::Different, "{r:#?}");
    let f = witness(&r).unwrap_or_else(|| panic!("no witness: {:#?}", r.findings));
    assert!(ids(f).contains(&"ASM-WITNESS-DATA"));
    assert!(ids(f).contains(&"ASM-END-OF-TIME"));
    let w = &f.witness;
    assert!(
        w.contains("item holds the rows (flag = 1, item_id = <value 2>, vt = end of time) and (flag = 0, item_id = <value 1>, vt = end of time)")
            && w.contains("each row is a current row, whose vt is TIMESTAMP '9999-12-31 23:59:59.9999999' on side A (T-SQL) and TIMESTAMP '9999-12-31 23:59:59.999999' on side B (PostgreSQL)")
            && w.contains("sets (a / p_a, b / p_b) to (<value 1>, 0)")
            && w.contains("sets them to (<value 2>, 1)"),
        "{w}"
    );
}

#[test]
fn a_current_row_condition_rewritten_has_no_witness() {
    for b in [
        format!("vt = {END6} AND p_id = flag"),
        format!("NOT (flag <> p_id) AND {END6} = vt"),
        // Every row of the table is current, so dropping the condition
        // changes nothing.
        "flag = p_id".to_string(),
    ] {
        let r = period_report(
            PERIOD_TS,
            PERIOD_PG,
            &format!("flag = @Id AND vt = {END7}"),
            &b,
        );
        assert!(witness(&r).is_none(), "{b}: {:#?}", r.findings);
    }
}

#[test]
fn a_period_column_used_otherwise_gives_up() {
    let (a, b) = (format!("vt = {END7}"), format!("vt = {END6}"));
    let check = |a: &str, b: &str| period_no_witness(PERIOD_TS, PERIOD_PG, a, b);
    // The start of the period.
    check(&format!("vf = {END7}"), &format!("vf = {END6}"));
    // Another value, or the other side's end of time.
    check("vt = '2020-01-01'", "vt = '2020-01-01'");
    check(&format!("vt = {END6}"), &b);
    check(&a, &format!("vt = {END7}"));
    // Another comparison, a null test, an ORDER BY.
    check(&format!("vt <> {END7}"), &format!("vt <> {END6}"));
    check(&format!("vt < {END7}"), &format!("vt < {END6}"));
    check(
        &format!("{a} AND vt IS NOT NULL"),
        &format!("{b} AND vt IS NOT NULL"),
    );
    check(&format!("{a} ORDER BY vt"), &format!("{b} ORDER BY vt"));
    // Read as of another time.
    let (ta, pb) = period_pair(
        &format!("flag = @Id AND {a}"),
        &format!("flag <> p_id AND {b}"),
    );
    let r = with_catalog_text(
        PERIOD_TS,
        PERIOD_PG,
        &ta.replace("FROM dbo.item", "FROM dbo.item FOR SYSTEM_TIME ALL"),
        &pb,
    );
    assert!(witness(&r).is_none(), "{:#?}", r.findings);
}

#[test]
fn a_written_period_table_gives_up() {
    let opts = |a: &str, b: &str| with_catalog_text(PERIOD_TS, PERIOD_PG, &ts(a), &pg(b));
    for (a, b) in [
        ("DELETE FROM dbo.item", "DELETE FROM item"),
        (
            "UPDATE dbo.item SET flag = @Qty",
            "UPDATE item SET flag = p_qty",
        ),
    ] {
        let r = opts(
            &format!("{a} WHERE item_id = @Id AND vt = {END7};"),
            &format!("{b} WHERE item_id <> p_id AND vt = {END6};"),
        );
        assert!(witness(&r).is_none(), "{a}: {:#?}", r.findings);
    }
}

#[test]
fn a_period_column_the_catalogs_do_not_pair_gives_up() {
    let (a, b) = (format!("vt = {END7}"), format!("vt = {END6}"));
    assert!(witness(&period_changed(PERIOD_TS, PERIOD_PG, &a, &b)).is_some());
    let pg_vt = |ty: &str| PERIOD_PG.replace("vt timestamp(6) NOT NULL", &format!("vt {ty}"));
    for pa in [
        // Cannot hold the value.
        pg_vt("timestamp(3) NOT NULL"),
        pg_vt("timestamptz NOT NULL"),
        // Computed by the database.
        pg_vt("timestamp GENERATED ALWAYS AS (NULL) STORED"),
        // One current row per table: no two rows.
        pg_vt("timestamp(6) NOT NULL UNIQUE"),
    ] {
        period_no_witness(PERIOD_TS, &pa, &a, &b);
    }
    // A period end that cannot hold T-SQL's end of time.
    period_no_witness(
        &PERIOD_TS.replace("datetime2(7)", "datetime2(3)"),
        PERIOD_PG,
        &a,
        &b,
    );
}
