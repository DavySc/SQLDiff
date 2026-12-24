//! Procedure calls and object comments compared across dialects: T-SQL
//! `EXEC` against PostgreSQL `CALL`, `sp_addextendedproperty` against
//! `COMMENT ON`. Each rule has an equal pair and a near miss; anything the
//! model does not read stays unknown.

use sqldiff_core::{diff, Artifact, Dialect, Options, Report, Verdict};

const T: Dialect = Dialect::Tsql;
const P: Dialect = Dialect::Postgres;

const CAT_T: &str = "CREATE SCHEMA Sales;
GO
CREATE TABLE dbo.Things (
    Id int NOT NULL CONSTRAINT PK_Things PRIMARY KEY,
    Name nvarchar(50) NOT NULL,
    Qty int NOT NULL,
    Flag bit NOT NULL,
    CONSTRAINT UQ_Things_Name UNIQUE (Name)
);
GO
CREATE INDEX IX_Things_Qty ON dbo.Things (Qty);
GO
CREATE VIEW dbo.ThingNames AS SELECT Name FROM dbo.Things;
GO
CREATE PROCEDURE dbo.AddThing @Name nvarchar(50), @Qty int = 1, @Flag bit = 0, @Id int OUTPUT
AS
BEGIN
    SET @Id = 1;
END;
GO
CREATE PROCEDURE dbo.Touch @When date, @Amount decimal(10,2)
AS
BEGIN
    RETURN;
END;
GO
CREATE PROCEDURE dbo.Fetch @Id int, @Name nvarchar(50) OUTPUT
AS
BEGIN
    SET @Name = N'x';
END;
";

const CAT_P: &str = "CREATE SCHEMA sales;
CREATE TABLE Things (
    Id integer NOT NULL CONSTRAINT PK_Things PRIMARY KEY,
    Name varchar(50) NOT NULL,
    Qty integer NOT NULL,
    Flag boolean NOT NULL,
    CONSTRAINT UQ_Things_Name UNIQUE (Name)
);
CREATE INDEX IX_Things_Qty ON Things (Qty);
CREATE VIEW ThingNames AS SELECT Name FROM Things;
CREATE PROCEDURE AddThing(p_name varchar(50), p_qty integer DEFAULT 1, p_flag boolean DEFAULT FALSE, INOUT p_id integer DEFAULT NULL)
LANGUAGE plpgsql AS $$ BEGIN p_id := 1; END $$;
CREATE PROCEDURE Touch(p_when date, p_amount numeric(10,2))
LANGUAGE plpgsql AS $$ BEGIN RETURN; END $$;
CREATE PROCEDURE Fetch(p_id integer, OUT p_name varchar(50))
LANGUAGE plpgsql AS $$ BEGIN p_name := 'x'; END $$;
";

fn opts(cat_t: &str, cat_p: &str) -> Options {
    Options {
        catalog_a: vec![Artifact::new("cat.sql", T, cat_t)],
        catalog_b: vec![Artifact::new("cat.pg.sql", P, cat_p)],
        ..Options::default()
    }
}

fn run_with(a: &str, b: &str, o: &Options) -> Report {
    diff(
        &Artifact::new("a.sql", T, a),
        &Artifact::new("b.sql", P, b),
        o,
    )
}

fn run(a: &str, b: &str) -> Report {
    run_with(a, b, &opts(CAT_T, CAT_P))
}

fn rules(r: &Report) -> Vec<&str> {
    r.findings.iter().map(|f| f.rule.as_str()).collect()
}

fn asms(r: &Report) -> Vec<&str> {
    r.assumptions.iter().map(|a| a.id.as_str()).collect()
}

/// No call or comment left undecided, nothing different.
fn equal(a: &str, b: &str) -> Report {
    let r = run(a, b);
    assert!(
        !r.unknown_reasons
            .iter()
            .any(|x| x.contains("call") || x.contains("comment")),
        "{:?}",
        r.unknown_reasons
    );
    assert!(
        !r.findings.iter().any(|f| f.verdict == Verdict::Different),
        "{:#?}",
        r.findings
    );
    r
}

/// Different by `rule`, and the witness mentions `needle`.
fn differs(a: &str, b: &str, rule: &str, needle: &str) {
    let r = run(a, b);
    assert_eq!(r.verdict(), Verdict::Different, "{:#?}", r.unknown_reasons);
    let f = r
        .findings
        .iter()
        .find(|f| f.rule == rule)
        .unwrap_or_else(|| panic!("{rule}: {:?} {:?}", rules(&r), r.unknown_reasons));
    assert!(f.witness.contains(needle), "{}", f.witness);
}

/// Not decided, and a reason mentions `needle`.
fn unknown_with(a: &str, b: &str, o: &Options, needle: &str) {
    let r = run_with(a, b, o);
    assert!(
        r.unknown_reasons.iter().any(|x| x.contains(needle)),
        "{needle}: {:?} {:?}",
        r.unknown_reasons,
        rules(&r)
    );
    assert_ne!(r.verdict(), Verdict::Equal);
    assert_ne!(r.verdict(), Verdict::EqualUnderAssumptions);
}

fn unknown(a: &str, b: &str, needle: &str) {
    unknown_with(a, b, &opts(CAT_T, CAT_P), needle)
}

fn caller_t(body: &str) -> String {
    format!(
        "CREATE PROCEDURE dbo.Caller @n nvarchar(50)\nAS\nBEGIN\n    DECLARE @newid int;\n    DECLARE @nm nvarchar(50);\n    {body}\nEND;"
    )
}

fn caller_p(body: &str) -> String {
    format!(
        "CREATE PROCEDURE Caller(p_n varchar(50))\nLANGUAGE plpgsql\nAS $$\nDECLARE\n  v_newid integer;\n  v_nm varchar(50);\nBEGIN\n  {body}\nEND;\n$$;"
    )
}

#[test]
fn named_arguments_defaults_and_output() {
    let r = equal(
        &caller_t("EXEC dbo.AddThing @Name = @n, @Id = @newid OUTPUT;"),
        &caller_p("CALL AddThing(p_name => p_n, p_id => v_newid);"),
    );
    assert!(asms(&r).contains(&"ASM-CALLEE-CONVERTED"), "{:?}", asms(&r));
    // Positional, with every default spelled out on one side.
    equal(
        &caller_t("EXEC dbo.AddThing N'x', @Id = @newid OUTPUT;"),
        &caller_p("CALL AddThing('x', 1, FALSE, v_newid);"),
    );
    equal(
        &caller_t("EXEC dbo.AddThing N'x', DEFAULT, 1, @newid OUTPUT;"),
        &caller_p("CALL AddThing('x', p_flag => TRUE, p_id => v_newid);"),
    );
}

#[test]
fn argument_values_are_compared() {
    differs(
        &caller_t("EXEC dbo.AddThing N'x', @Id = @newid OUTPUT;"),
        &caller_p("CALL AddThing('x', 2, FALSE, v_newid);"),
        "equiv.call-argument",
        "parameter 2",
    );
    differs(
        &caller_t("EXEC dbo.AddThing N'x', @Flag = 1, @Id = @newid OUTPUT;"),
        &caller_p("CALL AddThing('x', p_flag => FALSE, p_id => v_newid);"),
        "equiv.call-argument",
        "parameter 3",
    );
    differs(
        "EXEC dbo.Touch '20200101', 12.5;",
        "CALL Touch('20200102', 12.5);",
        "equiv.call-argument",
        "parameter 1",
    );
    // Variables bound to other parameters.
    unknown(
        &caller_t("EXEC dbo.AddThing @Name = @n, @Id = @newid OUTPUT;"),
        &caller_p("CALL AddThing(p_name => p_n, p_id => v_nm);"),
        "not shown the same",
    );
}

#[test]
fn literal_conversions() {
    let r = equal(
        "EXEC dbo.Touch '20200101', 12.5;",
        "CALL Touch('20200101', 12.5);",
    );
    // PostgreSQL keeps 12.5 as written, SQL Server makes it 12.50.
    assert!(
        asms(&r).contains(&"ASM-PG-PARAMETER-TYPMOD"),
        "{:?}",
        asms(&r)
    );
    // SQL Server rounds to the parameter's scale, PostgreSQL does not.
    unknown(
        "EXEC dbo.Touch '20200101', 1.005;",
        "CALL Touch('20200101', 1.005);",
        "not modelled",
    );
    // SQL Server truncates to nvarchar(50); PostgreSQL ignores the length.
    let long = "x".repeat(51);
    unknown(
        &caller_t(&format!(
            "EXEC dbo.AddThing N'{long}', @Id = @newid OUTPUT;"
        )),
        &caller_p(&format!("CALL AddThing('{long}', p_id => v_newid);")),
        "not modelled",
    );
    // An integer is no boolean argument in PostgreSQL.
    unknown(
        &caller_t("EXEC dbo.AddThing N'x', @Flag = 1, @Id = @newid OUTPUT;"),
        &caller_p("CALL AddThing('x', p_flag => 1, p_id => v_newid);"),
        "not modelled",
    );
}

#[test]
fn modes_and_output_arguments() {
    // T-SQL does not copy back without OUTPUT; PostgreSQL always does.
    unknown(
        &caller_t("EXEC dbo.AddThing @Name = @n, @Id = @newid;"),
        &caller_p("CALL AddThing(p_name => p_n, p_id => v_newid);"),
        "output is not passed",
    );
    // An OUT parameter does not receive the value T-SQL's OUTPUT passes in.
    unknown(
        &caller_t("EXEC dbo.Fetch 1, @nm OUTPUT;"),
        &caller_p("CALL Fetch(1, v_nm);"),
        "does not",
    );
    unknown(
        &caller_t("EXEC dbo.Touch '20200101', 1 OUTPUT;"),
        &caller_p("CALL Touch('20200101', 1);"),
        "input parameter",
    );
}

#[test]
fn variable_types_must_pass_unchanged() {
    let t = "CREATE PROCEDURE dbo.Caller @n nvarchar(80)\nAS\nBEGIN\n    DECLARE @newid int;\n    EXEC dbo.AddThing @Name = @n, @Id = @newid OUTPUT;\nEND;";
    let p = "CREATE PROCEDURE Caller(p_n varchar(80))\nLANGUAGE plpgsql\nAS $$\nDECLARE\n  v_newid integer;\nBEGIN\n  CALL AddThing(p_name => p_n, p_id => v_newid);\nEND;\n$$;";
    unknown(t, p, "does not pass unchanged");
    let t = "CREATE PROCEDURE dbo.Caller @n nvarchar(50)\nAS\nBEGIN\n    DECLARE @newid bigint;\n    EXEC dbo.AddThing @Name = @n, @Id = @newid OUTPUT;\nEND;";
    let p = "CREATE PROCEDURE Caller(p_n varchar(50))\nLANGUAGE plpgsql\nAS $$\nDECLARE\n  v_newid bigint;\nBEGIN\n  CALL AddThing(p_name => p_n, p_id => v_newid);\nEND;\n$$;";
    unknown(t, p, "does not pass unchanged");
    // PostgreSQL refuses an INOUT variable that needs a cast, even
    // varchar(50) to text ("argument is not writable").
    let cat_t = format!(
        "{CAT_T}\nGO\nCREATE PROCEDURE dbo.Fix @s nvarchar(50) OUTPUT AS BEGIN SET @s = @s; END;"
    );
    let fix_p = |ty: &str| {
        format!("{CAT_P}\nCREATE PROCEDURE Fix(INOUT p_s {ty}) LANGUAGE plpgsql AS $$ BEGIN p_s := p_s; END $$;")
    };
    let t = caller_t("EXEC dbo.Fix @nm OUTPUT;");
    let p = caller_p("CALL Fix(v_nm);");
    unknown_with(
        &t,
        &p,
        &opts(&cat_t, &fix_p("text")),
        "only of the parameter's own type",
    );
    let r = run_with(&t, &p, &opts(&cat_t, &fix_p("character varying(50)")));
    assert!(
        !r.unknown_reasons.iter().any(|x| x.contains("call")),
        "{:?}",
        r.unknown_reasons
    );
    assert!(
        asms(&r).contains(&"ASM-PG-PARAMETER-TYPMOD"),
        "{:?}",
        asms(&r)
    );
}

#[test]
fn calls_not_read_stay_unknown() {
    // The return code: not even read as a call.
    unknown(
        "DECLARE @rc int;\nEXEC @rc = dbo.Touch '20200101', 1;",
        "CALL Touch('20200101', 1);",
        "`EXEC @RC =` is not covered",
    );
    unknown(
        "EXEC dbo.Touch '20200101', 1 WITH RECOMPILE;",
        "CALL Touch('20200101', 1);",
        "WITH",
    );
    // T-SQL accepts only constants and variables as arguments.
    unknown(
        "EXEC dbo.Touch '20200101', 1 + 1;",
        "CALL Touch('20200101', 1 + 1);",
        "only constants",
    );
    unknown(
        "EXEC dbo.Touch '20200101', 1;",
        "CALL Touch(p_when := '20200101', p_amount := 1);",
        "name := value",
    );
    unknown(
        "EXEC dbo.Touch @When = '20200101', 1;",
        "CALL Touch('20200101', 1);",
        "positional after a named",
    );
    unknown(
        "EXEC dbo.Touch @When = '20200101', @Nope = 1;",
        "CALL Touch('20200101', 1);",
        "no parameter @nope",
    );
    // Not in the catalogs, or no catalogs at all.
    unknown(
        "EXEC dbo.Missing 1;",
        "CALL Missing(1);",
        "catalog has no procedure",
    );
    unknown_with(
        "EXEC dbo.Touch '20200101', 1;",
        "CALL Touch('20200101', 1);",
        &Options::default(),
        "has no catalog",
    );
    // Overloaded in PostgreSQL (same number of parameters, other types).
    let cat_p = format!(
        "{CAT_P}\nCREATE PROCEDURE Touch(p_when text, p_amount numeric) LANGUAGE plpgsql AS $$ BEGIN RETURN; END $$;"
    );
    unknown_with(
        "EXEC dbo.Touch '20200101', 1;",
        "CALL Touch('20200101', 1);",
        &opts(CAT_T, &cat_p),
        "several procedures",
    );
    // Parameter types that differ: the callee's own comparison says so.
    let cat_p = CAT_P.replace("Touch(p_when date", "Touch(p_when text");
    unknown_with(
        "EXEC dbo.Touch '20200101', 1;",
        "CALL Touch('20200101', 1);",
        &opts(CAT_T, &cat_p),
        "parameter types differ",
    );
    // A call on one side only.
    unknown(
        "EXEC dbo.Touch '20200101', 1;\nEXEC dbo.Touch '20200102', 1;",
        "CALL Touch('20200101', 1);",
        "no counterpart",
    );
}

#[test]
fn calls_keep_their_place() {
    unknown(
        &caller_t("EXEC dbo.AddThing @Name = @n, @Id = @newid OUTPUT;\n    SET @nm = @n;"),
        &caller_p("v_nm := p_n;\n  CALL AddThing(p_name => p_n, p_id => v_newid);"),
        "same place",
    );
}

#[test]
fn a_failed_call_lets_tsql_continue() {
    differs(
        &caller_t("EXEC dbo.AddThing @Name = @n, @Id = @newid OUTPUT;\n    UPDATE dbo.Things SET Qty = 0 WHERE Id = @newid;"),
        &caller_p("CALL AddThing(p_name => p_n, p_id => v_newid);\n  UPDATE Things SET Qty = 0 WHERE Id = v_newid;"),
        "equiv.error-continues",
        "continues",
    );
}

fn extprop(value: &str, levels: &str) -> String {
    format!("EXEC sys.sp_addextendedproperty @name = N'Description', @value = {value}, @level0type = N'SCHEMA', @level0name = N'dbo', {levels};")
}

#[test]
fn extended_properties_become_comments() {
    let cases = [
        (
            "@level1type = N'TABLE', @level1name = N'Things'",
            "COMMENT ON TABLE public.Things IS 'Kept things';",
        ),
        (
            "@level1type = N'TABLE', @level1name = N'Things', @level2type = N'COLUMN', @level2name = N'Qty'",
            "COMMENT ON COLUMN public.Things.qty IS 'Kept things';",
        ),
        (
            "@level1type = N'VIEW', @level1name = N'ThingNames'",
            "COMMENT ON VIEW public.ThingNames IS 'Kept things';",
        ),
        (
            "@level1type = N'TABLE', @level1name = N'Things', @level2type = N'INDEX', @level2name = N'IX_Things_Qty'",
            "COMMENT ON INDEX public.IX_Things_Qty IS 'Kept things';",
        ),
        (
            "@level1type = N'TABLE', @level1name = N'Things', @level2type = N'CONSTRAINT', @level2name = N'UQ_Things_Name'",
            "COMMENT ON CONSTRAINT UQ_Things_Name ON public.Things IS 'Kept things';",
        ),
        (
            "@level1type = N'PROCEDURE', @level1name = N'Touch'",
            "COMMENT ON PROCEDURE public.Touch IS 'Kept things';",
        ),
    ];
    for (levels, pg) in cases {
        let r = equal(&extprop("N'Kept things'", levels), pg);
        assert!(
            asms(&r).contains(&"ASM-EXTPROP-COMMENT"),
            "{pg}: {:?}",
            asms(&r)
        );
        assert_eq!(r.verdict(), Verdict::EqualUnderAssumptions, "{pg}");
    }
    let schema = "EXEC sys.sp_addextendedproperty @name = N'Description', @value = N'Sales data', @level0type = N'SCHEMA', @level0name = N'Sales';";
    equal(schema, "COMMENT ON SCHEMA Sales IS 'Sales data';");
}

/// A bracketed identifier is the name string, positional or named, for
/// any schema, table, view or column name (spaces included).
#[test]
fn extended_properties_with_bracketed_names() {
    let t = "EXECUTE [sys].[sp_addextendedproperty] N'Description', N'Kept things', N'SCHEMA', [dbo], N'TABLE', [Things], N'COLUMN', [Qty];";
    equal(t, "COMMENT ON COLUMN public.Things.qty IS 'Kept things';");
    let named = "EXEC sys.sp_addextendedproperty @name = N'Description', @value = N'Kept things', @level0type = N'SCHEMA', @level0name = [dbo], @level1type = N'VIEW', @level1name = [ThingNames];";
    equal(named, "COMMENT ON VIEW public.ThingNames IS 'Kept things';");
    // Another column is a different comment target.
    unknown(
        t,
        "COMMENT ON COLUMN public.Things.name IS 'Kept things';",
        "no counterpart",
    );
}

/// The converter drops `dbo`, so its comment targets are unqualified.
#[test]
fn unqualified_comment_targets_are_in_the_default_schema() {
    let cases = [
        ("@level1type = N'TABLE', @level1name = N'Things'", "COMMENT ON TABLE Things IS 'Kept things';"),
        ("@level1type = N'TABLE', @level1name = N'Things', @level2type = N'COLUMN', @level2name = N'Qty'", "COMMENT ON COLUMN Things.Qty IS 'Kept things';"),
        ("@level1type = N'VIEW', @level1name = N'ThingNames'", "COMMENT ON VIEW ThingNames IS 'Kept things';"),
        ("@level1type = N'TABLE', @level1name = N'Things', @level2type = N'INDEX', @level2name = N'IX_Things_Qty'", "COMMENT ON INDEX IX_Things_Qty IS 'Kept things';"),
        ("@level1type = N'TABLE', @level1name = N'Things', @level2type = N'CONSTRAINT', @level2name = N'UQ_Things_Name'", "COMMENT ON CONSTRAINT UQ_Things_Name ON Things IS 'Kept things';"),
        ("@level1type = N'PROCEDURE', @level1name = N'Touch'", "COMMENT ON PROCEDURE Touch IS 'Kept things';"),
    ];
    for (levels, pg) in cases {
        let r = equal(&extprop("N'Kept things'", levels), pg);
        assert_eq!(r.verdict(), Verdict::EqualUnderAssumptions, "{pg}");
    }
    // The wrong object is still no match.
    unknown(
        &extprop(
            "N'Kept things'",
            "@level1type = N'TABLE', @level1name = N'Things'",
        ),
        "COMMENT ON TABLE ThingNames IS 'Kept things';",
        "no counterpart",
    );
}

#[test]
fn comment_near_misses() {
    let table = "@level1type = N'TABLE', @level1name = N'Things'";
    differs(
        &extprop("N'Kept things'", table),
        "COMMENT ON TABLE public.Things IS 'Kept thing';",
        "equiv.comment-text",
        "Kept thing'",
    );
    // Another object: no counterpart.
    unknown(
        &extprop("N'Kept things'", table),
        "COMMENT ON TABLE public.ThingNames IS 'Kept things';",
        "no counterpart",
    );
    // A view commented as a table.
    unknown(
        &extprop(
            "N'Kept things'",
            "@level1type = N'VIEW', @level1name = N'ThingNames'",
        ),
        "COMMENT ON TABLE public.ThingNames IS 'Kept things';",
        "no counterpart",
    );
    // The object is not in the target catalog.
    unknown(
        &extprop(
            "N'Kept things'",
            "@level1type = N'TABLE', @level1name = N'Gone'",
        ),
        "COMMENT ON TABLE public.Gone IS 'Kept things';",
        "catalog has no table",
    );
    // A quoted PostgreSQL name with capitals is another object.
    unknown(
        &extprop("N'Kept things'", table),
        "COMMENT ON TABLE public.\"Things\" IS 'Kept things';",
        "catalog has no table public.Things",
    );
    // Commented twice: PostgreSQL keeps only the last comment.
    let two = format!(
        "{}\nGO\n{}",
        extprop("N'Kept things'", table),
        extprop("N'Other'", table).replace("N'Description'", "N'Note'")
    );
    unknown(
        &two,
        "COMMENT ON TABLE public.Things IS 'Kept things';\nCOMMENT ON TABLE public.Things IS 'Other';",
        "more than once",
    );
    // Something after the comment could change the object again.
    unknown(
        &format!(
            "{}\nGO\nDROP TABLE dbo.Things;",
            extprop("N'Kept things'", table)
        ),
        "COMMENT ON TABLE public.Things IS 'Kept things';\nDROP TABLE Things;",
        "last change",
    );
    unknown(
        &extprop("N'Kept things'", table),
        "COMMENT ON TABLE public.Things IS E'Kept things';",
        "plain string literal",
    );
    unknown(
        &extprop("N'Kept\\things'", table),
        "COMMENT ON TABLE public.Things IS 'Kept\\things';",
        "backslash",
    );
    // A property value that is not a string.
    unknown(
        &extprop("42", table),
        "COMMENT ON TABLE public.Things IS '42';",
        "not a string literal",
    );
}

#[test]
fn comments_follow_the_tables_they_describe() {
    // The usual SSDT shape: the table, then its properties, after GO.
    let t = format!(
        "CREATE TABLE dbo.Notes (Id int NOT NULL);\nGO\n{}",
        extprop("N'Notes'", "@level1type = N'TABLE', @level1name = N'Notes'")
    );
    let p = "CREATE TABLE Notes (Id integer NOT NULL);\nCOMMENT ON TABLE public.Notes IS 'Notes';";
    let o = opts(
        &format!("{CAT_T}\nGO\nCREATE TABLE dbo.Notes (Id int NOT NULL);"),
        &format!("{CAT_P}\nCREATE TABLE Notes (Id integer NOT NULL);"),
    );
    let r = run_with(&t, p, &o);
    assert!(r.unknown_reasons.is_empty(), "{:?}", r.unknown_reasons);
    assert_eq!(
        r.verdict(),
        Verdict::EqualUnderAssumptions,
        "{:#?}",
        r.findings
    );
}

/// `diff` with a trace that links the two routines and the two calls only:
/// the statements around the calls pair through the routines' anchor.
fn traced(a: &str, b: &str, call: (&str, &str)) -> Report {
    let span = |t: &str, s: &str| {
        let at = t.find(s).unwrap();
        (at, at + s.len())
    };
    let mut o = opts(CAT_T, CAT_P);
    o.anchors = vec![
        sqldiff_core::equiv::Anchor {
            a: (0, a.len()),
            b: (0, b.len()),
        },
        sqldiff_core::equiv::Anchor {
            a: span(a, call.0),
            b: span(b, call.1),
        },
    ];
    run_with(a, b, &o)
}

#[test]
fn a_traced_call_keeps_its_place_among_the_paired_statements() {
    let call = (
        "EXEC dbo.Touch '20200101', 1;",
        "CALL Touch('20200101', 1);",
    );
    let place = |r: &Report| r.unknown_reasons.iter().any(|x| x.contains("same place"));
    // A statement only one side has does not move the call.
    let a = caller_t(&format!("SET @nm = @n;\n    {}", call.0));
    let b = caller_p(&format!("v_nm := p_n;\n  v_newid := 0;\n  {}", call.1));
    let r = traced(&a, &b, call);
    assert!(!place(&r), "{:?}", r.unknown_reasons);
    // A statement that pairs through the routines' anchor and sits on the
    // other side of the call does.
    let a = caller_t(&format!(
        "UPDATE dbo.Things SET Qty = 1 WHERE Id = 1;\n    {}",
        call.0
    ));
    let b = caller_p(&format!(
        "{}\n  UPDATE Things SET Qty = 1 WHERE Id = 1;",
        call.1
    ));
    let r = traced(&a, &b, call);
    assert!(place(&r), "{:?}", r.unknown_reasons);
    assert_ne!(r.verdict(), Verdict::Equal);
    assert_ne!(r.verdict(), Verdict::EqualUnderAssumptions);
}

/// A converted procedure that returns a status gets a last `INOUT
/// return_code integer DEFAULT NULL`. A PL/pgSQL CALL cannot leave it out
/// ("argument is not writable"), so a call that ignores the status passes a
/// variable nothing reads.
#[test]
fn an_ignored_status_goes_to_a_variable_nobody_reads() {
    let cat_t = format!("{CAT_T}\nGO\nCREATE PROCEDURE dbo.Status @a int AS BEGIN RETURN 1; END;");
    let cat_p = |tail: &str| {
        format!(
            "{CAT_P}\nCREATE PROCEDURE Status(p_a integer{tail}) LANGUAGE plpgsql AS $$ BEGIN return_code := 1; END $$;"
        )
    };
    let good = cat_p(", INOUT return_code integer DEFAULT NULL");
    let t = caller_t("EXEC dbo.Status 5;");
    let p = |decl: &str, body: &str| {
        format!(
            "CREATE PROCEDURE Caller(p_n varchar(50))\nLANGUAGE plpgsql\nAS $$\nDECLARE\n  v_newid integer;\n  {decl}\nBEGIN\n  {body}\nEND;\n$$;"
        )
    };
    let scratch = p(
        "rc_scratch integer;",
        "CALL Status(5, return_code => rc_scratch);",
    );
    let r = run_with(&t, &scratch, &opts(&cat_t, &good));
    assert!(
        !r.unknown_reasons.iter().any(|x| x.contains("call")),
        "{:?}",
        r.unknown_reasons
    );
    assert!(asms(&r).contains(&"ASM-RETURN-CODE"), "{:?}", asms(&r));
    let o = opts(&cat_t, &good);
    // Leaving it out raises in PL/pgSQL, T-SQL does not.
    unknown_with(&t, &caller_p("CALL Status(5);"), &o, "cannot do");
    // The variable must be unread: here it is assigned from and used again.
    unknown_with(
        &t,
        &p(
            "rc_scratch integer;",
            "CALL Status(5, return_code => rc_scratch);\n  v_newid := rc_scratch;",
        ),
        &o,
        "besides return_code",
    );
    // Not a variable, not an integer.
    unknown_with(
        &t,
        &caller_p("CALL Status(5, return_code => NULL);"),
        &o,
        "not a local variable",
    );
    unknown_with(
        &t,
        &p(
            "rc_scratch bigint;",
            "CALL Status(5, return_code => rc_scratch);",
        ),
        &o,
        "not an integer",
    );
    // The extra parameter must be the converter's: INOUT, defaulted to NULL.
    for tail in [
        ", INOUT return_code integer",
        ", INOUT return_code integer DEFAULT 0",
        ", OUT return_code integer",
        ", INOUT status integer DEFAULT NULL",
        ", extra integer DEFAULT NULL",
    ] {
        unknown_with(&t, &scratch, &opts(&cat_t, &cat_p(tail)), "parameter(s)");
    }
    // A call outside PL/pgSQL returns the INOUT value to the client as a row.
    unknown_with(
        "EXEC dbo.Status 5;",
        "CALL Status(5, return_code => NULL);",
        &o,
        "as a row",
    );
}

/// Issue #535 item 1: the call comparison reads no columns (an argument is a
/// literal or a variable), so it needs no check of column types: an argument
/// that reads a column the two catalogs type differently is not compared,
/// nor is a column name in an argument's place.
#[test]
fn a_column_read_in_a_call_argument_is_not_compared() {
    let cat_t = format!("{CAT_T}GO\nCREATE TABLE dbo.M (Id int NOT NULL, Mix datetime NULL);\n");
    let cat_p = format!("{CAT_P}CREATE TABLE M (Id integer NOT NULL, Mix date NULL);\n");
    let o = opts(&cat_t, &cat_p);
    unknown_with(
        "EXEC dbo.Touch (SELECT MAX(Mix) FROM dbo.M), 1;",
        "CALL Touch((SELECT MAX(Mix) FROM M), 1);",
        &o,
        "only constants, variables and DEFAULT are compared",
    );
    // PostgreSQL's side alone reading it.
    unknown_with(
        "CREATE PROCEDURE dbo.p @d date AS\nBEGIN\n  EXEC dbo.Touch @d, 1;\nEND\n",
        "CREATE PROCEDURE p(p_d date) LANGUAGE plpgsql AS $$\nBEGIN\n  CALL Touch((SELECT MAX(Mix) FROM M), 1);\nEND $$;\n",
        &o,
        "the value `( SELECT MAX ( Mix ) FROM M )` is not compared",
    );
}

/// An OUTPUT value copied back into a shorter string variable: SQL Server
/// cuts it off, PostgreSQL raises; equal only under ASM-VARIABLE-LENGTH.
#[test]
fn output_into_a_shorter_string_variable() {
    let t = |ty: &str| {
        format!("CREATE PROCEDURE dbo.Caller @n nvarchar(50)\nAS\nBEGIN\n    DECLARE @s {ty};\n    EXEC dbo.Fetch 1, @s OUTPUT;\nEND;")
    };
    let p = |ty: &str| {
        format!("CREATE PROCEDURE Caller(p_n varchar(50))\nLANGUAGE plpgsql\nAS $$\nDECLARE\n  v_s {ty};\nBEGIN\n  CALL Fetch(1, v_s);\nEND;\n$$;")
    };
    // Fetch's Name is OUT in the PostgreSQL catalog; use INOUT here.
    let cat_p = CAT_P.replace(
        "CREATE PROCEDURE Fetch(p_id integer, OUT p_name varchar(50))",
        "CREATE PROCEDURE Fetch(p_id integer, INOUT p_name varchar(50))",
    );
    let o = opts(CAT_T, &cat_p);
    // Into nvarchar, from the nvarchar(50) parameter; varchar into varchar.
    let narrow_t = CAT_T.replace("@Name nvarchar(50) OUTPUT", "@Name varchar(50) OUTPUT");
    let narrow = opts(&narrow_t, &cat_p);
    for (ty, o) in [("nvarchar(30)", &o), ("varchar(30)", &narrow)] {
        let r = run_with(&t(ty), &p("varchar(30)"), o);
        assert!(
            !r.unknown_reasons.iter().any(|x| x.contains("call")),
            "{ty}: {:?}",
            r.unknown_reasons
        );
        assert!(
            !r.findings.iter().any(|f| f.verdict == Verdict::Different),
            "{ty}: {:#?}",
            r.findings
        );
        assert!(asms(&r).contains(&"ASM-VARIABLE-LENGTH"), "{:?}", asms(&r));
    }
    // A local passed to EXEC is written there, so its declaration takes the
    // assumption anyway. A routine parameter has no such pairing: here only
    // the call's copy-back asks for it, and not at the same width.
    let by_param = |n: u32| {
        run_with(
            &format!("CREATE PROCEDURE dbo.Caller @s nvarchar({n})\nAS\nBEGIN\n    EXEC dbo.Fetch 1, @s OUTPUT;\nEND;"),
            &format!("CREATE PROCEDURE Caller(p_s varchar({n}))\nLANGUAGE plpgsql\nAS $$\nBEGIN\n  CALL Fetch(1, p_s);\nEND;\n$$;"),
            &o,
        )
    };
    for (n, needs) in [(30, true), (50, false)] {
        let r = by_param(n);
        assert!(
            !r.unknown_reasons.iter().any(|x| x.contains("call")),
            "{n}: {:?}",
            r.unknown_reasons
        );
        assert_eq!(
            asms(&r).contains(&"ASM-VARIABLE-LENGTH"),
            needs,
            "{n}: {:?}",
            asms(&r)
        );
    }
    // A non-national variable cannot hold what nvarchar holds: not this.
    unknown_with(&t("varchar(30)"), &p("varchar(30)"), &o, "copy back");
    // A fixed-length variable is not passed to the parameter unchanged.
    for ty in ["nchar(30)", "char(30)"] {
        unknown_with(&t(ty), &p("char(30)"), &o, "does not pass unchanged");
    }
    // A number too wide for the variable is not cut off like a string: not
    // this assumption.
    let int_t = CAT_T.replace("@Name nvarchar(50) OUTPUT", "@Name int OUTPUT");
    let int_p = cat_p.replace("INOUT p_name varchar(50)", "INOUT p_name integer");
    let int_p = int_p.replace("p_name := 'x'", "p_name := 1");
    unknown_with(
        &t("smallint"),
        &p("smallint"),
        &opts(&int_t, &int_p),
        "copy back",
    );
}
