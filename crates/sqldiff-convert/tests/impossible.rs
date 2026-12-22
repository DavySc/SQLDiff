//! SQL Server-only features are marked impossible to convert automatically:
//! still not converted (never converted, never counted as clean), but named
//! per feature and counted in a bucket of their own.

use sqldiff_convert::impossible;
use sqldiff_convert::{convert, Conversion, Status};
use sqldiff_core::Dialect;

fn pg(src: &str) -> Conversion {
    convert(src, Dialect::Tsql, Dialect::Postgres).unwrap()
}

#[track_caller]
fn marked(src: &str, want: impossible::Feature) {
    let c = pg(src);
    let u = c
        .units
        .iter()
        .find(|u| u.impossible().is_some())
        .unwrap_or_else(|| {
            panic!(
                "no impossible unit in {:?}\n{}",
                c.units
                    .iter()
                    .map(|u| (u.status, u.notes.clone()))
                    .collect::<Vec<_>>(),
                c.output
            )
        });
    assert_eq!(u.impossible(), Some(want), "{src}");
    assert_eq!(u.status, Status::NotConverted, "{src}");
    assert!(c.counts.impossible >= 1 && c.counts.not_converted >= c.counts.impossible);
    assert!(c.output.contains("-- [not converted]"), "{}", c.output);
}

#[test]
fn statements_with_no_counterpart_are_marked() {
    marked("USE Sales;\n", impossible::DATABASE_LEVEL);
    marked(
        "ALTER DATABASE Sales SET RECOVERY SIMPLE;\n",
        impossible::DATABASE_LEVEL,
    );
    marked("CREATE DATABASE Sales;\n", impossible::DATABASE_LEVEL);
    marked(
        "CREATE SECURITY POLICY p ADD FILTER PREDICATE dbo.f(a) ON dbo.t;\n",
        impossible::SECURITY_POLICY,
    );
    marked(
        "CREATE SERVER AUDIT a TO FILE (FILEPATH = 'x');\n",
        impossible::SERVER_AUDIT,
    );
    marked(
        "CREATE EXTERNAL DATA SOURCE s WITH (LOCATION = 'x');\n",
        impossible::POLYBASE,
    );
    marked("CREATE FULLTEXT CATALOG c;\n", impossible::FULL_TEXT);
    marked(
        "CREATE XML SCHEMA COLLECTION c AS N'<x/>';\n",
        impossible::XML_SCHEMA,
    );
    marked(
        "CREATE PARTITION FUNCTION f (int) AS RANGE LEFT FOR VALUES (1);\n",
        impossible::PARTITIONING,
    );
    marked(
        "CREATE COLUMN MASTER KEY k WITH (KEY_STORE_PROVIDER_NAME = 'p', KEY_PATH = 'x');\n",
        impossible::ALWAYS_ENCRYPTED,
    );
    marked(
        "CREATE NONCLUSTERED COLUMNSTORE INDEX i ON dbo.t (a);\n",
        impossible::COLUMNSTORE,
    );
    marked(
        "CREATE TABLE dbo.t (a int, h hierarchyid);\n",
        impossible::HIERARCHYID,
    );
    marked(
        "BULK INSERT dbo.t FROM 'C:\\load\\t.csv' WITH (FIELDTERMINATOR = '+|', ROWTERMINATOR = '&|\\n');\n",
        impossible::BULK_INSERT,
    );
    marked(
        "CREATE TABLE dbo.t (a int) WITH (MEMORY_OPTIMIZED = ON, DURABILITY = SCHEMA_ONLY);\n",
        impossible::IN_MEMORY_OLTP,
    );
}

#[test]
fn openrowset_bulk_is_not_marked_as_bulk_insert() {
    let c = pg("INSERT INTO dbo.t SELECT * FROM OPENROWSET(BULK 'f.csv', SINGLE_CLOB) AS r;\n");
    assert!(
        c.units
            .iter()
            .all(|u| u.impossible() != Some(impossible::BULK_INSERT)),
        "{:?}",
        c.units.iter().map(|u| &u.notes).collect::<Vec<_>>()
    );
}

#[test]
fn a_missing_rule_is_not_impossible() {
    let c = pg("TRUNCATE TABLE dbo.t WITH (PARTITIONS (1));\nALTER INDEX i ON dbo.t REBUILD;\n");
    assert_eq!(c.counts.impossible, 0);
    assert_eq!(c.counts.not_converted, 2);
}

#[test]
fn hashes_and_instance_metadata_in_a_body_are_marked() {
    let c = pg("CREATE PROCEDURE dbo.p AS\nBEGIN\n  DECLARE @h varbinary(32)\n  SET @h = CHECKSUM('x')\nEND\n");
    let u = c
        .units
        .iter()
        .find(|u| u.impossible().is_some())
        .expect("marked");
    assert_eq!(u.impossible(), Some(impossible::HASH_FUNCTIONS));
    let c = pg("CREATE PROCEDURE dbo.p AS\nBEGIN\n  DECLARE @v sql_variant\n  SET @v = SERVERPROPERTY('Edition')\nEND\n");
    assert!(
        c.units
            .iter()
            .any(|u| u.impossible() == Some(impossible::INSTANCE_METADATA)),
        "{:?}",
        c.units.iter().map(|u| &u.notes).collect::<Vec<_>>()
    );
}

#[test]
fn a_marked_unit_never_counts_as_converted() {
    let c = pg("USE Sales;\nSELECT 1;\n");
    assert!(c.counts.impossible == 1);
    assert_eq!(c.counts.converted + c.counts.assumptions, c.units.len() - 1);
}

#[test]
fn xml_and_columnstore_indexes_are_marked() {
    marked(
        "CREATE PRIMARY XML INDEX px ON dbo.t (x);\n",
        impossible::XML_INDEX,
    );
    marked(
        "CREATE XML INDEX sx ON dbo.t (x) USING XML INDEX px FOR PATH;\n",
        impossible::XML_INDEX,
    );
    marked(
        "CREATE SELECTIVE XML INDEX sel ON dbo.t (x) FOR (p = '/a/b');\n",
        impossible::XML_INDEX,
    );
    // Not valid T-SQL: the CREATE INDEX path names the feature all the same.
    marked(
        "CREATE NONCLUSTERED XML INDEX nx ON dbo.t (x);\n",
        impossible::XML_INDEX,
    );
    marked(
        "CREATE COLUMNSTORE INDEX i ON dbo.t (a);\n",
        impossible::COLUMNSTORE,
    );
    let c = pg("CREATE INDEX i ON dbo.t (a);\n");
    assert_eq!(c.counts.impossible, 0);
    assert_eq!(c.counts.not_converted, 0, "{}", c.output);
}

/// The instance's name, version string and service name: SQL Server's own
/// metadata. Other globals only lack a rule.
#[test]
fn instance_globals_are_marked() {
    for (global, why) in [
        ("@@SERVERNAME", "PostgreSQL has no instance name"),
        ("@@VERSION", "version() returns PostgreSQL's own text"),
        (
            "@@SERVICENAME",
            "@@SERVICENAME is the SQL Server service (instance) name; PostgreSQL has no counterpart",
        ),
    ] {
        let src = format!("SELECT {global};\n");
        marked(&src, impossible::INSTANCE_METADATA);
        let c = pg(&src);
        assert!(
            c.units.iter().flat_map(|u| &u.notes).any(|n| {
                n.text
                    .starts_with("impossible to convert automatically [instance-metadata]")
                    && n.text.contains(why)
            }),
            "{global}: {:?}",
            c.units.iter().map(|u| &u.notes).collect::<Vec<_>>()
        );
        // Db2 for i: as before, not marked.
        let c = convert(&src, Dialect::Tsql, Dialect::Db2i).unwrap();
        assert_eq!(c.counts.impossible, 0, "{global}");
        assert!(
            c.units
                .iter()
                .flat_map(|u| &u.notes)
                .any(|n| n.text == "T-SQL global variable with no Db2 for i equivalent"),
            "{global}"
        );
    }
    for global in [
        "@@SPID",
        "@@ERROR",
        "@@ROWCOUNT",
        "@@TRANCOUNT",
        "@@IDENTITY",
        "@@FETCH_STATUS",
        "@@PROCID",
        "@@LANGUAGE",
    ] {
        let c = pg(&format!("SELECT {global};\n"));
        assert_eq!(c.counts.impossible, 0, "{global}: {}", c.output);
        assert_eq!(c.counts.not_converted, 1, "{global}: {}", c.output);
    }
}
