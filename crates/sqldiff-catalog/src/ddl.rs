//! Reads catalog facts from DDL text in any of the three dialects:
//! `CREATE TABLE`, `CREATE [UNIQUE] INDEX`, `ALTER TABLE ... ADD/DROP COLUMN`,
//! `CREATE VIEW`, `CREATE SCHEMA`, `CREATE PROCEDURE` / `FUNCTION` and
//! Db2 `DECLARE GLOBAL TEMPORARY TABLE`.

use sqldiff_syntax::{parse, Dialect, SyntaxKind, SyntaxNode};

use super::{
    Catalog, Column, DataType, Ident, Index, Key, NameIndex, Param, ParamMode, Routine,
    RoutineKind, Table, TableKind, Trigger, Versioning,
};
use crate::tokens::{self, close_paren, find_kw, qualified, split_commas, Tok};

/// Loads every top-level definition in `text`.
pub fn load(text: &str, dialect: Dialect, origin: &str) -> Catalog {
    let mut cat = Catalog {
        origin: origin.to_string(),
        ..Catalog::default()
    };
    let root = parse(text, dialect).syntax();
    load_tree(&mut cat, &root, dialect);
    cat
}

/// Adds the definitions found at the top level of a parsed tree.
pub fn load_tree(cat: &mut Catalog, root: &SyntaxNode, dialect: Dialect) {
    let mut ix = NameIndex::new(dialect, cat);
    // Top-level nodes are children of the file or of a batch (the parser
    // opens a batch only at the top), so no other subtree is entered: a
    // routine's body is not walked.
    let mut walk = root.preorder();
    while let Some(event) = walk.next() {
        let rowan::WalkEvent::Enter(node) = event else {
            continue;
        };
        let container = matches!(node.kind(), SyntaxKind::SOURCE_FILE | SyntaxKind::BATCH);
        if !container {
            walk.skip_subtree();
        }
        let top = node
            .parent()
            .is_some_and(|p| matches!(p.kind(), SyntaxKind::SOURCE_FILE | SyntaxKind::BATCH));
        if !top {
            continue;
        }
        match node.kind() {
            SyntaxKind::STATEMENT => apply_indexed(cat, &mut ix, &tokens::of_node(&node), dialect),
            SyntaxKind::ROUTINE => {
                if let Some(h) = routine_header(&node, dialect) {
                    match h.view {
                        Some(cols) => {
                            let body: Vec<Tok> = node
                                .children()
                                .filter(|c| c.kind() == SyntaxKind::ROUTINE_BODY)
                                .flat_map(|b| tokens::of_node(&b))
                                .collect();
                            let t = view_table(cat, &ix, dialect, h.name.clone(), cols, &body);
                            ix.put_table(dialect, cat, t);
                        }
                        None => {
                            if h.routine.kind == RoutineKind::Trigger && dialect == Dialect::Tsql {
                                if let Some(t) = tsql_trigger(&tokens::header(&node), dialect) {
                                    cat.put_trigger(t);
                                }
                            }
                            ix.put_routine(dialect, cat, h.routine)
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

const TABLE_PREFIXES: &[&str] = &[
    "GLOBAL",
    "LOCAL",
    "TEMPORARY",
    "TEMP",
    "UNLOGGED",
    "OR",
    "REPLACE",
];

/// Applies one top-level statement.
pub fn apply_statement(cat: &mut Catalog, t: &[Tok], dialect: Dialect) {
    let mut ix = NameIndex::new(dialect, cat);
    apply_indexed(cat, &mut ix, t, dialect);
}

/// [`apply_statement`] with the catalog's index, which it keeps current: a
/// load of many statements finds and replaces tables without scanning.
pub(super) fn apply_indexed(cat: &mut Catalog, ix: &mut NameIndex, t: &[Tok], dialect: Dialect) {
    let Some(first) = t.first() else { return };
    if first.is_kw("CREATE") {
        let mut i = 1;
        while t.get(i).is_some_and(|x| x.is_any_kw(TABLE_PREFIXES)) {
            i += 1;
        }
        match t.get(i).map(Tok::upper).as_deref() {
            Some("TABLE") => {
                if let Some(tb) = create_table(t, dialect) {
                    ix.put_table(dialect, cat, tb);
                }
            }
            Some("UNIQUE" | "INDEX" | "CLUSTERED" | "NONCLUSTERED") => {
                create_index(cat, ix, t, i, dialect)
            }
            Some("VIEW") => {
                let (name, j) = qualified(t, i + 1);
                let mut cols = None;
                let mut j = j;
                if t.get(j).is_some_and(|x| x.is(SyntaxKind::L_PAREN)) {
                    let c = close_paren(t, j);
                    cols = Some(
                        split_commas(&t[j + 1..c])
                            .iter()
                            .filter_map(|e| e.first().map(Tok::ident))
                            .collect(),
                    );
                    j = c + 1;
                }
                if let Some(as_at) = find_kw(t, j, "AS") {
                    let tb = view_table(cat, ix, dialect, name, cols, &t[as_at + 1..]);
                    ix.put_table(dialect, cat, tb);
                }
            }
            Some("SCHEMA") => {
                if let Some(n) = t.get(i + 1).filter(|x| x.is_name()) {
                    cat.schemas.push(n.ident().stored(dialect));
                }
            }
            Some("TRIGGER" | "CONSTRAINT") if dialect == Dialect::Postgres => {
                if let Some(tr) = pg_trigger(t, dialect) {
                    cat.put_trigger(tr);
                }
            }
            _ => {}
        }
    } else if first.is_kw("DECLARE") && t.get(1).is_some_and(|x| x.is_kw("GLOBAL")) {
        if let Some(tb) = create_table(t, dialect) {
            ix.put_table(dialect, cat, tb);
        }
    } else if first.is_kw("ALTER") && t.get(1).is_some_and(|x| x.is_kw("TABLE")) {
        alter_table(cat, ix, t, dialect);
    }
}

fn stored_name(parts: &[Ident], dialect: Dialect) -> Option<(Option<String>, String)> {
    let name = parts.last()?.stored(dialect);
    let schema = (parts.len() >= 2).then(|| parts[parts.len() - 2].stored(dialect));
    Some((schema, name))
}

/// `CREATE [TEMP] TABLE name (...)`, `DECLARE GLOBAL TEMPORARY TABLE name (...)`.
pub fn create_table(t: &[Tok], dialect: Dialect) -> Option<Table> {
    let at = t.iter().position(|x| x.is_kw("TABLE"))?;
    let temp = t[..at]
        .iter()
        .any(|x| x.is_any_kw(&["TEMPORARY", "TEMP", "GLOBAL"]));
    let mut i = at + 1;
    if t.get(i).is_some_and(|x| x.is_kw("IF")) {
        i += 3; // IF NOT EXISTS
    }
    let (parts, j) = qualified(t, i);
    let (schema, name) = stored_name(&parts, dialect)?;
    let hash_temp = dialect == Dialect::Tsql && name.starts_with('#');
    let kind = if temp || hash_temp {
        TableKind::Temporary
    } else {
        TableKind::Table
    };
    let mut tb = Table::new(schema, name, kind);
    if t.get(j).is_some_and(|x| x.is(SyntaxKind::L_PAREN)) {
        let c = close_paren(t, j);
        column_defs(&mut tb, &t[j + 1..c], dialect);
        if dialect == Dialect::Tsql {
            tb.versioning = versioning(&t[j + 1..c], t.get(c + 1..).unwrap_or_default(), dialect);
        }
    } else {
        // `AS SELECT`, `LIKE other`, `AS (subquery) WITH DATA`.
        tb.columns_known = false;
    }
    Some(tb)
}

/// T-SQL `PERIOD FOR SYSTEM_TIME (start, end)` in the column list with
/// `WITH (SYSTEM_VERSIONING = ON [(HISTORY_TABLE = h, …)])` after it.
fn versioning(inner: &[Tok], after: &[Tok], dialect: Dialect) -> Option<Versioning> {
    let period = split_commas(inner).into_iter().find(|e| {
        e.first().is_some_and(|x| x.is_kw("PERIOD"))
            && e.get(1).is_some_and(|x| x.is_kw("FOR"))
            && e.get(2).is_some_and(|x| x.is_kw("SYSTEM_TIME"))
    })?;
    let (cols, _) = paren_names(&period[3..], dialect);
    let [start, end] = <[String; 2]>::try_from(cols).ok()?;
    let at = after.iter().position(|x| x.is_kw("SYSTEM_VERSIONING"))?;
    // SYSTEM_VERSIONING = ON
    if !after.get(at + 1).is_some_and(|x| x.is_op("="))
        || !after.get(at + 2).is_some_and(|x| x.is_kw("ON"))
    {
        return None;
    }
    let mut history = None;
    if after.get(at + 3).is_some_and(|x| x.is(SyntaxKind::L_PAREN)) {
        let c = close_paren(after, at + 3);
        for o in split_commas(&after[at + 4..c]) {
            if o.first().is_some_and(|x| x.is_kw("HISTORY_TABLE"))
                && o.get(1).is_some_and(|x| x.is_op("="))
            {
                let (parts, _) = qualified(o, 2);
                history = Some(parts.iter().map(|p| p.stored(dialect)).collect());
            }
        }
    }
    Some(Versioning {
        start,
        end,
        history,
    })
}

const COLUMN_OPTIONS: &[&str] = &[
    "NOT",
    "NULL",
    "PRIMARY",
    "UNIQUE",
    "DEFAULT",
    "IDENTITY",
    "GENERATED",
    "COLLATE",
    "REFERENCES",
    "CHECK",
    "CONSTRAINT",
    "AS",
    "ALLOCATE",
    "CCSID",
    "FOR",
    "IMPLICITLY",
    "SPARSE",
    "ROWGUIDCOL",
    "FILESTREAM",
    "MASKED",
    "ENCRYPTED",
    "COMPRESSION",
    "STORAGE",
    "HIDDEN",
    "WITH",
    "OUTPUT",
    "OUT",
    "READONLY",
];

const TABLE_CONSTRAINTS: &[&str] = &[
    "CONSTRAINT",
    "PRIMARY",
    "UNIQUE",
    "FOREIGN",
    "CHECK",
    "INDEX",
    "EXCLUDE",
    "PERIOD",
    "LIKE",
];

/// Whether a table element is a constraint (or index, period, LIKE) rather
/// than a column whose name happens to be one of those words (`period int`).
fn is_constraint(el: &[Tok], dialect: Dialect) -> bool {
    let Some(first) = el.first() else {
        return false;
    };
    if first.kind != SyntaxKind::IDENT || !first.is_any_kw(TABLE_CONSTRAINTS) {
        return false;
    }
    let next = el.get(1);
    let paren = |x: Option<&Tok>| x.is_some_and(|x| x.is(SyntaxKind::L_PAREN));
    match first.upper().as_str() {
        "CONSTRAINT" => el.get(2).is_some_and(|x| {
            x.is_any_kw(&[
                "PRIMARY", "UNIQUE", "FOREIGN", "CHECK", "EXCLUDE", "DEFAULT",
            ])
        }),
        "PRIMARY" | "FOREIGN" => next.is_some_and(|x| x.is_kw("KEY")),
        "UNIQUE" => {
            paren(next)
                || next.is_some_and(|x| {
                    x.is_any_kw(&["KEY", "INDEX", "NULLS", "CLUSTERED", "NONCLUSTERED"])
                })
        }
        "CHECK" => paren(next) || next.is_some_and(|x| x.is_kw("NOT")),
        "EXCLUDE" => paren(next) || next.is_some_and(|x| x.is_kw("USING")),
        "PERIOD" => next.is_some_and(|x| x.is_kw("FOR")),
        // T-SQL inline index: `INDEX ix (a, b)` or `INDEX ix CLUSTERED ...`;
        // `index varchar(10)` is a column with a length argument.
        "INDEX" => match el.get(2) {
            Some(x) if x.is(SyntaxKind::L_PAREN) => el[3..].first().is_some_and(|y| y.is_name()),
            Some(x) => x.is_any_kw(&["CLUSTERED", "NONCLUSTERED", "UNIQUE", "COLUMNSTORE"]),
            None => false,
        },
        "LIKE" => next.is_some_and(|x| {
            x.is_name()
                && super::builtins::of(dialect).data_type(&x.upper(), "")
                    == super::builtins::Availability::Unknown
        }),
        _ => false,
    }
}

/// Reads the element list of a table definition (between the parentheses).
pub fn column_defs(tb: &mut Table, inner: &[Tok], dialect: Dialect) {
    for el in split_commas(inner) {
        let Some(first) = el.first() else { continue };
        if is_constraint(el, dialect) {
            if first.is_kw("LIKE") {
                // PostgreSQL `(LIKE other)`: the columns come from another table.
                tb.columns_known = false;
            }
            table_constraint(tb, el, dialect);
            continue;
        }
        if !first.is_name() {
            continue;
        }
        let name = first.ident().stored(dialect);
        let ty_end = type_end(el, 1);
        let data_type = DataType::parse(&tokens::texts(&el[1..ty_end]));
        let mut col = Column {
            name: name.clone(),
            data_type,
            nullable: true,
            identity: false,
            has_default: false,
            generated: false,
            hidden: false,
            collation: None,
        };
        let opts = &el[ty_end..];
        let mut k = 0;
        while k < opts.len() {
            let o = &opts[k];
            match o.upper().as_str() {
                "NOT" if opts.get(k + 1).is_some_and(|x| x.is_kw("NULL")) => {
                    col.nullable = false;
                    k += 1;
                }
                "PRIMARY" => {
                    col.nullable = false;
                    tb.keys.push(Key {
                        name: None,
                        primary: true,
                        columns: vec![name.clone()],
                    });
                }
                "UNIQUE" => tb.keys.push(Key {
                    name: None,
                    primary: false,
                    columns: vec![name.clone()],
                }),
                "IDENTITY" => {
                    col.identity = true;
                    col.nullable = false;
                }
                "GENERATED" => {
                    if opts[k..].iter().any(|x| x.is_kw("IDENTITY")) {
                        col.identity = true;
                        col.nullable = false;
                    } else {
                        col.has_default = true;
                        // GENERATED ALWAYS AS ROW START / END, AS (expr) STORED.
                        col.generated = opts.get(k + 1).is_some_and(|x| x.is_kw("ALWAYS"));
                        // ROW START|END HIDDEN (T-SQL only).
                        col.hidden = dialect == Dialect::Tsql
                            && opts[k..].windows(3).any(|w| {
                                w[0].is_kw("ROW")
                                    && (w[1].is_kw("START") || w[1].is_kw("END"))
                                    && w[2].is_kw("HIDDEN")
                            });
                    }
                }
                "DEFAULT" => col.has_default = true,
                "COLLATE" => {
                    let (name, used) = collation_name(&opts[k + 1..], dialect);
                    // T-SQL DATABASE_DEFAULT names no collation of its own:
                    // the column is recorded as one without the clause.
                    let default = dialect == Dialect::Tsql
                        && opts.get(k + 1).is_some_and(|x| x.is_kw("DATABASE_DEFAULT"));
                    col.collation = name.filter(|_| !default);
                    k += used;
                }
                "AS" if k == 0 => {
                    // T-SQL computed column: `c AS (expr)`.
                    col.has_default = true;
                    col.generated = true;
                    if let Some(ty) = computed_case_type(&opts[1..]) {
                        col.data_type = DataType::parse(&tokens::texts(ty));
                    } else if let Some(ty) = computed_call_type(&opts[1..], tb, dialect) {
                        col.data_type = ty;
                    }
                }
                _ => {}
            }
            k += 1;
        }
        tb.columns
            .retain(|c| super::key(dialect, &c.name) != super::key(dialect, &name));
        tb.columns.push(col);
    }
}

/// The type SQL Server gives a T-SQL computed column `(f(…)) [PERSISTED …]`
/// (checked in `sys.columns` on SQL Server 2022, as `equiv::table` does):
/// `JSON_QUERY` is `nvarchar(max)`, `JSON_VALUE` `nvarchar(4000)`, and
/// `CONCAT` of string literals and varying-string columns declared before
/// it a string as long as its parts together (`(n)varchar(max)` when one
/// part is). `None` for anything else, and for a CONCAT longer than 4,000
/// characters (SQL Server cuts it there).
fn computed_call_type(el: &[Tok], tb: &Table, dialect: Dialect) -> Option<DataType> {
    el.first().filter(|x| x.is(SyntaxKind::L_PAREN))?;
    let mut e = el.get(1..close_paren(el, 0))?;
    while e.len() > 2 && e[0].is(SyntaxKind::L_PAREN) && close_paren(e, 0) == e.len() - 1 {
        e = &e[1..e.len() - 1];
    }
    if e.len() < 4 || !e[1].is(SyntaxKind::L_PAREN) || close_paren(e, 1) != e.len() - 1 {
        return None;
    }
    let args = split_commas(&e[2..e.len() - 1]);
    let text = match e[0].upper().as_str() {
        "JSON_QUERY" if args.len() == 2 => "NVARCHAR(MAX)".to_string(),
        "JSON_VALUE" if args.len() == 2 => "NVARCHAR(4000)".to_string(),
        "CONCAT" if args.len() >= 2 => {
            let (mut len, mut national) = (Some(0u32), false);
            for a in args {
                let [x] = a else { return None };
                if x.is(SyntaxKind::STRING) {
                    let n = x.text.starts_with(['N', 'n']);
                    let body = x.text[usize::from(n)..]
                        .strip_prefix('\'')?
                        .strip_suffix('\'')?;
                    national |= n;
                    len = len.map(|l| l + body.replace("''", "'").encode_utf16().count() as u32);
                } else if x.is_name() {
                    let c = tb.column(dialect, &x.ident())?;
                    let n = match c.data_type.base.as_str() {
                        "NVARCHAR" => true,
                        "VARCHAR" => false,
                        _ => return None,
                    };
                    national |= n;
                    len = match (len, c.data_type.max, c.data_type.args.as_slice()) {
                        (_, true, _) => None,
                        (Some(l), false, [m]) => Some(l + m),
                        (None, false, [_]) => None,
                        _ => return None,
                    };
                } else {
                    return None;
                }
            }
            if len.is_some_and(|l| l > 4000) {
                return None;
            }
            format!(
                "{}VARCHAR({})",
                if national { "N" } else { "" },
                len.map_or("MAX".to_string(), |l| l.to_string())
            )
        }
        _ => return None,
    };
    Some(DataType::parse_str(&text))
}

/// The type of a T-SQL computed column `(CASE … END) [PERSISTED …]` whose
/// every result is `CONVERT(t, …)` or `CAST(… AS t)` of one type `t`: T-SQL
/// gives a CASE the type of its results, so the column has type `t`. Other
/// expressions: `None` (the type stays unknown).
fn computed_case_type(el: &[Tok]) -> Option<&[Tok]> {
    el.first().filter(|x| x.is(SyntaxKind::L_PAREN))?;
    let close = close_paren(el, 0);
    let mut e = el.get(1..close)?;
    while e.len() > 2 && e[0].is(SyntaxKind::L_PAREN) && close_paren(e, 0) == e.len() - 1 {
        e = &e[1..e.len() - 1];
    }
    if !e.first()?.is_kw("CASE") || !e.last()?.is_kw("END") {
        return None;
    }
    // Results: after THEN / ELSE of this CASE, up to its next WHEN / ELSE / END.
    let mut results: Vec<&[Tok]> = Vec::new();
    let (mut depth, mut cases) = (0usize, 0usize);
    let mut start: Option<usize> = None;
    for (i, x) in e.iter().enumerate() {
        match x.kind {
            SyntaxKind::L_PAREN => depth += 1,
            SyntaxKind::R_PAREN => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            _ if x.is_kw("CASE") => cases += 1,
            _ if cases == 1 && (x.is_kw("WHEN") || x.is_kw("ELSE") || x.is_kw("END")) => {
                if let Some(s) = start.take() {
                    results.push(&e[s..i]);
                }
                if x.is_kw("ELSE") {
                    start = Some(i + 1);
                }
                if x.is_kw("END") {
                    cases -= 1;
                }
            }
            _ if cases == 1 && x.is_kw("THEN") => start = Some(i + 1),
            _ if x.is_kw("END") => cases -= 1,
            _ => {}
        }
    }
    let mut ty: Option<&[Tok]> = None;
    for mut r in results {
        while r.len() > 2 && r[0].is(SyntaxKind::L_PAREN) && close_paren(r, 0) == r.len() - 1 {
            r = &r[1..r.len() - 1];
        }
        let f = r.first()?;
        if r.len() < 4 || !r[1].is(SyntaxKind::L_PAREN) || close_paren(r, 1) != r.len() - 1 {
            return None;
        }
        let inner = &r[2..r.len() - 1];
        let t = if f.is_kw("CONVERT") {
            *split_commas(inner).first()?
        } else if f.is_kw("CAST") {
            let mut d = 0usize;
            let at = inner.iter().enumerate().rev().find_map(|(i, x)| {
                match x.kind {
                    SyntaxKind::R_PAREN => d += 1,
                    SyntaxKind::L_PAREN => d = d.saturating_sub(1),
                    _ if d == 0 && x.is_kw("AS") => return Some(i),
                    _ => {}
                }
                None
            })?;
            &inner[at + 1..]
        } else {
            return None;
        };
        let key = |t: &[Tok]| -> Vec<String> {
            t.iter()
                .filter(|x| !matches!(x.kind, SyntaxKind::L_BRACKET | SyntaxKind::R_BRACKET))
                .map(|x| {
                    x.text
                        .trim_matches(|c| c == '[' || c == ']')
                        .to_ascii_uppercase()
                })
                .collect()
        };
        match ty {
            Some(prev) if key(prev) != key(t) => return None,
            _ => ty = Some(t),
        }
    }
    ty
}

/// End of the type words in a column or parameter definition starting at `from`.
pub fn type_end(el: &[Tok], from: usize) -> usize {
    let mut k = from;
    while k < el.len() {
        let x = &el[k];
        match x.kind {
            SyntaxKind::L_PAREN => {
                if k == from {
                    break;
                }
                k = close_paren(el, k) + 1;
                continue;
            }
            SyntaxKind::L_BRACKET | SyntaxKind::R_BRACKET => {}
            SyntaxKind::IDENT => {
                let with_tz = x.is_any_kw(&["WITH", "WITHOUT"])
                    && el
                        .get(k + 1)
                        .is_some_and(|n| n.is_any_kw(&["TIME", "LOCAL"]));
                if !with_tz && x.is_any_kw(COLUMN_OPTIONS) {
                    break;
                }
            }
            SyntaxKind::QUOTED_IDENT | SyntaxKind::DOT => {}
            SyntaxKind::OP if x.text == "%" => {}
            _ => break,
        }
        k += 1;
    }
    k.min(el.len())
}

fn paren_names(t: &[Tok], dialect: Dialect) -> (Vec<String>, usize) {
    let Some(open) = t.iter().position(|x| x.is(SyntaxKind::L_PAREN)) else {
        return (Vec::new(), t.len());
    };
    let c = close_paren(t, open);
    let names = split_commas(&t[open + 1..c])
        .iter()
        .filter_map(|e| e.first().filter(|x| x.is_name()))
        .map(|x| x.ident().stored(dialect))
        .collect();
    (names, c + 1)
}

fn table_constraint(tb: &mut Table, el: &[Tok], dialect: Dialect) {
    let mut i = 0;
    let mut name = None;
    if el[0].is_kw("CONSTRAINT") {
        name = el.get(1).map(|x| x.ident().stored(dialect));
        i = 2;
    }
    let Some(head) = el.get(i) else { return };
    let primary = head.is_kw("PRIMARY");
    if !(primary || head.is_kw("UNIQUE")) {
        return;
    }
    let (cols, _) = paren_names(&el[i..], dialect);
    if primary {
        for c in &mut tb.columns {
            if cols
                .iter()
                .any(|k| super::key(dialect, k) == super::key(dialect, &c.name))
            {
                c.nullable = false;
            }
        }
    }
    tb.keys.push(Key {
        name,
        primary,
        columns: cols,
    });
}

/// `CREATE [UNIQUE] [CLUSTERED|NONCLUSTERED] INDEX name ON table (cols)`.
fn create_index(cat: &mut Catalog, names: &NameIndex, t: &[Tok], from: usize, dialect: Dialect) {
    let unique = t[from..].iter().take(3).any(|x| x.is_kw("UNIQUE"));
    let Some(ix) = t.iter().position(|x| x.is_kw("INDEX")) else {
        return;
    };
    let mut i = ix + 1;
    if t.get(i).is_some_and(|x| x.is_kw("CONCURRENTLY")) {
        i += 1;
    }
    if t.get(i).is_some_and(|x| x.is_kw("IF")) {
        i += 3;
    }
    let name = t
        .get(i)
        .filter(|x| x.is_name() && !x.is_kw("ON"))
        .map(|x| x.ident().stored(dialect))
        .unwrap_or_default();
    let Some(on) = find_kw(t, i, "ON") else {
        return;
    };
    let mut j = on + 1;
    if t.get(j).is_some_and(|x| x.is_kw("ONLY")) {
        j += 1;
    }
    let (parts, mut after) = qualified(t, j);
    // T-SQL / PG `USING method` before the column list.
    if t.get(after).is_some_and(|x| x.is_kw("USING")) {
        after += 2;
    }
    let (cols, _) = paren_names(&t[after..], dialect);
    // Only a plain column list without a filter is a key: an expression
    // element or a WHERE clause (partial, filtered index) is not.
    let plain = t.get(after).is_some_and(|x| x.is(SyntaxKind::L_PAREN)) && {
        let close = close_paren(t, after);
        split_commas(&t[after + 1..close]).iter().all(|el| {
            matches!(el, [c] | [c, _] if c.is_name()
                && el.get(1).map_or(true, |o| o.is_any_kw(&["ASC", "DESC"])))
        }) && !t[close..].iter().any(|x| x.is_kw("WHERE"))
    };
    let unique = unique && plain && !cols.is_empty();
    if let Some(i) = names.table_position(dialect, cat, &parts) {
        cat.tables[i].indexes.push(Index {
            name,
            unique,
            columns: cols,
        });
    }
}

/// `ALTER TABLE t ADD [COLUMN] c type ...`, `DROP [COLUMN] c`.
fn alter_table(cat: &mut Catalog, ix: &NameIndex, t: &[Tok], dialect: Dialect) {
    let mut i = 2;
    if t.get(i).is_some_and(|x| x.is_kw("IF")) {
        i += 2;
    }
    if t.get(i).is_some_and(|x| x.is_kw("ONLY")) {
        i += 1;
    }
    let (parts, j) = qualified(t, i);
    let Some(i) = ix.table_position(dialect, cat, &parts) else {
        return;
    };
    let tb = &mut cat.tables[i];
    // T-SQL lists several items after one verb: `ADD a int, b int`,
    // `DROP COLUMN a, b`; an item without a verb continues the last one.
    #[derive(Clone, Copy, PartialEq)]
    enum Verb {
        Add,
        DropColumn,
        Other,
    }
    let mut last = Verb::Other;
    let verbs = [
        "ADD", "DROP", "ALTER", "ENABLE", "DISABLE", "SET", "RENAME", "WITH", "NOCHECK", "OWNER",
        "VALIDATE",
    ];
    for action in split_commas(&t[j..]) {
        let Some(verb) = action.first() else { continue };
        let (kind, mut k) = if verb.is_kw("ADD") {
            (Verb::Add, 1)
        } else if verb.is_kw("DROP") {
            let column = action.get(1).is_some_and(|x| x.is_kw("COLUMN"))
                || (dialect != Dialect::Tsql
                    && action.get(1).is_some_and(|x| {
                        x.is_name()
                            && !x.is_any_kw(&[
                                "CONSTRAINT",
                                "PRIMARY",
                                "UNIQUE",
                                "FOREIGN",
                                "CHECK",
                                "INDEX",
                                "PERIOD",
                            ])
                    }));
            (
                if column {
                    Verb::DropColumn
                } else {
                    Verb::Other
                },
                1,
            )
        } else if verb.is_any_kw(&verbs) {
            (Verb::Other, 1)
        } else {
            (last, 0)
        };
        last = kind;
        match kind {
            Verb::Add => {
                if action.get(k).is_some_and(|x| x.is_kw("COLUMN")) {
                    k += 1;
                }
                if action.get(k).is_some_and(|x| x.is_kw("IF")) {
                    k += 3; // IF NOT EXISTS
                }
                let item = &action[k.min(action.len())..];
                if is_constraint(item, dialect) {
                    table_constraint(tb, item, dialect);
                } else {
                    column_defs(tb, item, dialect);
                }
            }
            Verb::DropColumn => {
                if action.get(k).is_some_and(|x| x.is_kw("COLUMN")) {
                    k += 1;
                }
                if action.get(k).is_some_and(|x| x.is_kw("IF")) {
                    k += 2;
                }
                if let Some(c) = action.get(k).filter(|x| x.is_name()) {
                    let ck = c.ident().key(dialect);
                    tb.columns.retain(|x| super::key(dialect, &x.name) != ck);
                }
            }
            Verb::Other => {
                if verb.is_kw("ALTER") {
                    alter_column_type(tb, &action[1..], dialect);
                }
            }
        }
    }
}

/// `ALTER COLUMN c type [NULL | NOT NULL]` (T-SQL) and `ALTER [COLUMN] c
/// [SET DATA] TYPE type [USING ...]` (PostgreSQL): the column takes the new
/// type, so what the catalog says about it is current. Other `ALTER COLUMN`
/// forms (defaults, nullability alone, identity) leave the type alone.
fn alter_column_type(tb: &mut Table, a: &[Tok], dialect: Dialect) {
    let mut k = 0;
    if a.get(k).is_some_and(|x| x.is_kw("COLUMN")) {
        k += 1;
    }
    let Some(name) = a.get(k).filter(|x| x.is_name()) else {
        return;
    };
    k += 1;
    let mut rest = &a[k.min(a.len())..];
    if dialect != Dialect::Tsql {
        // PostgreSQL / Db2: `[SET DATA] TYPE type`.
        if rest.first().is_some_and(|x| x.is_kw("SET"))
            && rest.get(1).is_some_and(|x| x.is_kw("DATA"))
        {
            rest = &rest[2..];
        }
        if !rest.first().is_some_and(|x| x.is_kw("TYPE")) {
            return;
        }
        rest = &rest[1..];
        // `TYPE type [COLLATE c] [USING expr]`: the collation is part of the
        // new column definition, the USING expression is not.
        let end = rest
            .iter()
            .position(|x| x.is_kw("USING"))
            .unwrap_or(rest.len());
        rest = &rest[..end];
    } else if rest
        .first()
        .map_or(true, |x| x.is_any_kw(&["ADD", "DROP", "SET"]))
    {
        return;
    }
    // Parse `name type ...` as a column definition on a scratch table.
    let mut scratch = Table::new(None, String::new(), TableKind::Table);
    let mut item = vec![name.clone()];
    item.extend(rest.iter().cloned());
    column_defs(&mut scratch, &item, dialect);
    let Some(new) = scratch.columns.into_iter().next() else {
        return;
    };
    let ck = name.ident().key(dialect);
    if let Some(c) = tb
        .columns
        .iter_mut()
        .find(|x| super::key(dialect, &x.name) == ck)
    {
        c.data_type = new.data_type;
        if dialect == Dialect::Tsql {
            c.nullable = new.nullable;
        }
        c.collation = new.collation;
    }
}

/// The collation named at the start of `toks` (after `COLLATE`) and how many
/// tokens it took. Each part is folded the way the dialect folds identifiers,
/// and a schema-qualified name keeps its qualifier (`s.c`), except in
/// PostgreSQL an exact `pg_catalog`: that schema is searched first, so
/// `pg_catalog."C"` and `"C"` are the same collation and are recorded alike.
/// A part holding a dot or a quote is written quoted, so a dot inside a name
/// is never taken for a separator (`"app.C"` is not `app."C"`).
fn collation_name(toks: &[Tok], dialect: Dialect) -> (Option<String>, usize) {
    let Some(first) = toks.first() else {
        return (None, 0);
    };
    let mut parts = vec![first.ident().stored(dialect)];
    let mut used = 1;
    while toks.get(used).is_some_and(|x| x.kind == SyntaxKind::DOT) && toks.get(used + 1).is_some()
    {
        parts.push(toks[used + 1].ident().stored(dialect));
        used += 2;
    }
    if parts.len() > 1 && dialect == Dialect::Postgres && parts[0] == "pg_catalog" {
        parts.remove(0);
    }
    let part = |p: &String| {
        if p.contains(['.', '"']) {
            format!("\"{}\"", p.replace('"', "\"\""))
        } else {
            p.clone()
        }
    };
    (
        Some(parts.iter().map(part).collect::<Vec<_>>().join(".")),
        used,
    )
}

/// One output column of a query's select list.
#[derive(Debug, Clone)]
pub struct OutputCol {
    pub name: Option<Ident>,
    /// The item is a plain column reference (`a`, `t.a`, `s.t.a`).
    pub source: Option<Vec<Ident>>,
}

/// Output columns of a query starting at its `SELECT` (or `WITH`); `None`
/// when they cannot be listed (`*`, no select list).
pub fn select_outputs(t: &[Tok]) -> Option<Vec<OutputCol>> {
    let mut depth = 0usize;
    let sel = t.iter().enumerate().find_map(|(i, x)| {
        match x.kind {
            SyntaxKind::L_PAREN => depth += 1,
            SyntaxKind::R_PAREN => depth = depth.saturating_sub(1),
            _ if depth == 0 && x.is_kw("SELECT") => return Some(i),
            _ => {}
        }
        None
    })?;
    let mut i = sel + 1;
    while let Some(x) = t.get(i) {
        if x.is_any_kw(&["DISTINCT", "ALL"]) {
            i += 1;
        } else if x.is_kw("ON") && t.get(i + 1).is_some_and(|n| n.is(SyntaxKind::L_PAREN)) {
            i = close_paren(t, i + 1) + 1; // DISTINCT ON (...)
        } else if x.is_kw("TOP") {
            i += 1;
            if t.get(i).is_some_and(|n| n.is(SyntaxKind::L_PAREN)) {
                i = close_paren(t, i) + 1;
            } else {
                i += 1;
            }
            if t.get(i).is_some_and(|n| n.is_kw("PERCENT")) {
                i += 1;
            }
            if t.get(i).is_some_and(|n| n.is_kw("WITH")) {
                i += 2;
            }
        } else {
            break;
        }
    }
    const ENDS: &[&str] = &[
        "FROM",
        "INTO",
        "WHERE",
        "GROUP",
        "HAVING",
        "ORDER",
        "UNION",
        "EXCEPT",
        "INTERSECT",
        "LIMIT",
        "OFFSET",
        "FETCH",
        "FOR",
        "WINDOW",
    ];
    let mut end = i;
    let mut depth = 0usize;
    while end < t.len() {
        let x = &t[end];
        match x.kind {
            SyntaxKind::L_PAREN => depth += 1,
            SyntaxKind::R_PAREN => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            SyntaxKind::SEMICOLON if depth == 0 => break,
            _ if depth == 0 && x.is_any_kw(ENDS) => break,
            _ => {}
        }
        end += 1;
    }
    let mut out = Vec::new();
    for item in split_commas(&t[i..end]) {
        if item.is_empty() {
            continue;
        }
        if item.last().is_some_and(|x| x.is_op("*")) {
            return None;
        }
        // T-SQL `alias = expr`.
        if item.len() >= 3 && item[0].is_name() && item[1].is_op("=") {
            out.push(OutputCol {
                name: Some(item[0].ident()),
                source: None,
            });
            continue;
        }
        let (parts, after) = qualified(item, 0);
        let plain = !parts.is_empty() && after == item.len();
        let n = item.len();
        // `col AS x` and `col x` still copy the column's type.
        let aliased = !parts.is_empty()
            && ((after + 2 == n && item[after].is_kw("AS")) || (after + 1 == n && after > 0))
            && item[n - 1].is_name();
        let source = (plain || aliased).then(|| parts.clone());
        let name = if n >= 2 && item[n - 2].is_kw("AS") && item[n - 1].is_name() {
            Some(item[n - 1].ident())
        } else if plain {
            parts.last().cloned()
        } else if n >= 2
            && item[n - 1].is_name()
            && !item[n - 1].is_any_kw(&["END", "NULL", "TRUE", "FALSE"])
            && matches!(
                item[n - 2].kind,
                SyntaxKind::IDENT
                    | SyntaxKind::QUOTED_IDENT
                    | SyntaxKind::R_PAREN
                    | SyntaxKind::NUMBER
                    | SyntaxKind::STRING
                    | SyntaxKind::VARIABLE
            )
        {
            Some(item[n - 1].ident())
        } else {
            None
        };
        out.push(OutputCol { name, source });
    }
    Some(out)
}

/// A view as a table: output names, with types copied from plain column
/// references to tables already in the catalog.
fn view_table(
    cat: &Catalog,
    ix: &NameIndex,
    dialect: Dialect,
    name: Vec<Ident>,
    cols: Option<Vec<Ident>>,
    query: &[Tok],
) -> Table {
    let (schema, vname) = stored_name(&name, dialect).unwrap_or((None, String::new()));
    let mut tb = Table::new(schema, vname, TableKind::View);
    let outputs = select_outputs(query);
    tb.star_outputs = outputs.is_none();
    // Tables in the top-level FROM, for typing plain column references.
    let mut from_tables: Vec<(Option<Ident>, &Table)> = Vec::new();
    if let Some(f) = find_kw(query, 0, "FROM") {
        let end = ["WHERE", "GROUP", "HAVING", "ORDER", "UNION"]
            .iter()
            .filter_map(|k| find_kw(query, f, k))
            .min()
            .unwrap_or(query.len());
        for item in split_commas(&query[f + 1..end]) {
            let (parts, after) = qualified(item, 0);
            if let Some(t) = ix
                .table_position(dialect, cat, &parts)
                .map(|i| &cat.tables[i])
            {
                let alias = item
                    .get(after)
                    .filter(|x| x.is_kw("AS"))
                    .map(|_| after + 1)
                    .or(Some(after))
                    .and_then(|k| item.get(k))
                    .filter(|x| x.is_name() && !x.is_any_kw(&["JOIN", "INNER", "LEFT", "WITH"]))
                    .map(Tok::ident);
                from_tables.push((alias, t));
            }
        }
    }
    // NOT NULL survives only a plain inner query: outer joins, set operations
    // and grouping extensions can produce NULL in any column.
    let keeps_not_null = !query.iter().any(|x| {
        x.is_any_kw(&[
            "LEFT",
            "RIGHT",
            "FULL",
            "OUTER",
            "APPLY",
            "UNION",
            "EXCEPT",
            "INTERSECT",
            "MINUS",
            "ROLLUP",
            "CUBE",
            "GROUPING",
        ])
    });
    // The column types are those of the one table or view read: no join,
    // comma list, set operation, CTE or derived table, which could put
    // another source's column under a name the one table also has.
    // Only a base table counts: a view's own column types are a guess.
    tb.types_from_source = from_tables.len() == 1
        && from_tables[0].1.kind == TableKind::Table
        && !query.iter().any(|x| {
            x.is_any_kw(&[
                "JOIN",
                "APPLY",
                "UNION",
                "EXCEPT",
                "INTERSECT",
                "MINUS",
                "WITH",
                "PIVOT",
                "UNPIVOT",
            ])
        })
        && find_kw(query, 0, "FROM").is_some_and(|f| {
            let end = ["WHERE", "GROUP", "HAVING", "ORDER"]
                .iter()
                .filter_map(|k| find_kw(query, f, k))
                .min()
                .unwrap_or(query.len());
            split_commas(&query[f + 1..end]).len() == 1
                && !query[f + 1..end].iter().any(|x| x.is(SyntaxKind::L_PAREN))
        });
    if tb.types_from_source {
        tb.source_table = from_tables[0].1.name.clone();
    }
    match (outputs, cols) {
        (Some(outs), explicit) => {
            for (k, o) in outs.iter().enumerate() {
                let Some(n) = explicit
                    .as_ref()
                    .and_then(|c| c.get(k).cloned())
                    .or_else(|| o.name.clone())
                else {
                    continue;
                };
                let src = o.source.as_ref().and_then(|parts| {
                    let col = parts.last()?;
                    from_tables
                        .iter()
                        .filter(|(alias, t)| match parts.len() {
                            1 => true,
                            _ => {
                                let q = &parts[parts.len() - 2];
                                alias
                                    .as_ref()
                                    .is_some_and(|a| a.key(dialect) == q.key(dialect))
                                    || super::key(dialect, &t.name) == q.key(dialect)
                            }
                        })
                        .find_map(|(_, t)| t.column(dialect, col))
                });
                if tb.types_from_source {
                    tb.source_columns.push(src.map(|c| c.name.clone()));
                }
                tb.columns.push(Column {
                    name: n.stored(dialect),
                    data_type: src
                        .map(|c| c.data_type.clone())
                        .unwrap_or_else(DataType::unknown),
                    nullable: !keeps_not_null || src.map(|c| c.nullable).unwrap_or(true),
                    identity: false,
                    has_default: false,
                    generated: false,
                    hidden: false,
                    collation: src.and_then(|c| c.collation.clone()),
                });
            }
        }
        (None, Some(explicit)) => {
            for n in explicit {
                tb.columns.push(Column {
                    name: n.stored(dialect),
                    data_type: DataType::unknown(),
                    nullable: true,
                    identity: false,
                    has_default: false,
                    generated: false,
                    hidden: false,
                    collation: None,
                });
            }
        }
        (None, None) => tb.columns_known = false,
    }
    tb
}

/// The header of a routine definition.
#[derive(Debug, Clone)]
pub struct RoutineHeader {
    pub name: Vec<Ident>,
    pub routine: Routine,
    /// Byte range of each parameter's name, parallel to `routine.params`.
    pub param_spans: Vec<(usize, usize)>,
    pub trigger: Option<TriggerInfo>,
    /// `Some` for a T-SQL view (`CREATE VIEW` parses as a routine): explicit column names.
    pub view: Option<Option<Vec<Ident>>>,
}

#[derive(Debug, Clone, Default)]
pub struct TriggerInfo {
    pub table: Vec<Ident>,
    /// Db2 `REFERENCING NEW [ROW] AS n`: (`NEW`/`OLD`/`NEW TABLE`/`OLD TABLE`, alias).
    pub referencing: Vec<(String, Ident)>,
}

const PG_ROUTINE_OPTIONS: &[&str] = &[
    "LANGUAGE",
    "AS",
    "IMMUTABLE",
    "STABLE",
    "VOLATILE",
    "STRICT",
    "CALLED",
    "SECURITY",
    "SET",
    "COST",
    "ROWS",
    "PARALLEL",
    "LEAKPROOF",
    "WINDOW",
    "BEGIN",
    "RETURN",
    "TRANSFORM",
    "SUPPORT",
    "NOT",
    "EXTERNAL",
    "DETERMINISTIC",
    "READS",
    "MODIFIES",
    "CONTAINS",
    "NO",
    "SPECIFIC",
    "RESULT",
    "DYNAMIC",
    "PROGRAM",
    "FENCED",
    "NOT",
    "WITH",
    "INHERIT",
    "PARAMETER",
    "NEW",
    "OLD",
    "ALLOW",
    "DISALLOW",
    "CARDINALITY",
    "FINAL",
    "SCRATCHPAD",
    "DBINFO",
    "CONCURRENT",
];

/// Whether a T-SQL body has a statement `RETURN expression`.
fn returns_a_value(node: &SyntaxNode) -> bool {
    node.descendants()
        .filter(|d| d.kind() == SyntaxKind::STATEMENT)
        .any(|d| {
            let mut sig = d
                .descendants_with_tokens()
                .filter_map(|e| e.into_token())
                .filter(|t| {
                    !t.kind().is_trivia()
                        && t.kind() != SyntaxKind::SEMICOLON
                        && !t.text().is_empty()
                });
            sig.next()
                .is_some_and(|t| t.text().eq_ignore_ascii_case("RETURN"))
                && sig.next().is_some()
        })
}

/// Reads the name, parameters and return type of a ROUTINE node.
pub fn routine_header(node: &SyntaxNode, dialect: Dialect) -> Option<RoutineHeader> {
    let t = tokens::header(node);
    let kw = t
        .iter()
        .position(|x| x.is_any_kw(&["PROCEDURE", "PROC", "FUNCTION", "TRIGGER", "VIEW"]))?;
    let kind_word = t[kw].upper();
    let (name, mut i) = qualified(&t, kw + 1);
    let (schema, rname) = stored_name(&name, dialect)?;
    let kind = match kind_word.as_str() {
        "FUNCTION" => RoutineKind::Function,
        "TRIGGER" => RoutineKind::Trigger,
        _ => RoutineKind::Procedure,
    };
    let mut h = RoutineHeader {
        name: name.clone(),
        routine: Routine {
            schema,
            name: rname,
            kind,
            params: Vec::new(),
            returns: None,
            returns_status: dialect == Dialect::Tsql
                && kind == RoutineKind::Procedure
                && returns_a_value(node),
            dynamic_result_sets: None,
        },
        param_spans: Vec::new(),
        trigger: None,
        view: None,
    };
    if kind_word == "VIEW" {
        let cols = t.get(i).filter(|x| x.is(SyntaxKind::L_PAREN)).map(|_| {
            let c = close_paren(&t, i);
            split_commas(&t[i + 1..c])
                .iter()
                .filter_map(|e| e.first().map(Tok::ident))
                .collect()
        });
        h.view = Some(cols);
        return Some(h);
    }
    if kind == RoutineKind::Trigger {
        h.trigger = Some(trigger_info(&t, i));
        return Some(h);
    }
    // T-SQL `;n` procedure numbers.
    if t.get(i).is_some_and(|x| x.is(SyntaxKind::SEMICOLON)) {
        i += 2;
    }
    let params: &[Tok] = if t.get(i).is_some_and(|x| x.is(SyntaxKind::L_PAREN)) {
        let c = close_paren(&t, i);
        let p = &t[i + 1..c];
        i = c + 1;
        p
    } else if dialect == Dialect::Tsql {
        // Unparenthesised T-SQL procedure parameters run up to WITH / FOR / AS.
        let end = (i..t.len())
            .find(|&k| {
                t[k].is_any_kw(&["AS", "WITH", "FOR", "RETURNS"])
                    && t.get(k.wrapping_sub(1))
                        .map_or(true, |p| !p.is(SyntaxKind::VARIABLE) || t[k].is_kw("WITH"))
            })
            .unwrap_or(t.len());
        let p = &t[i..end];
        i = end;
        p
    } else {
        &[]
    };
    if dialect == Dialect::Db2i && kind == RoutineKind::Procedure {
        // `[DYNAMIC] RESULT SET[S] n`, with any n but a literal 0. DYNAMIC
        // is optional in the declaration, so it is not required here.
        h.routine.dynamic_result_sets = Some(t.windows(3).any(|w| {
            w[0].is_kw("RESULT") && (w[1].is_kw("SETS") || w[1].is_kw("SET")) && w[2].upper() != "0"
        }));
    }
    for el in split_commas(params) {
        if let Some((p, span)) = param(el, dialect, kind) {
            h.routine.params.push(p);
            h.param_spans.push(span);
        }
    }
    if let Some(r) = find_kw(&t, i, "RETURNS") {
        let mut k = r + 1;
        if t.get(k).is_some_and(|x| x.is(SyntaxKind::VARIABLE)) {
            k += 1; // RETURNS @t TABLE (...)
        }
        if t.get(k).is_some_and(|x| x.is_kw("SETOF")) {
            k += 1;
        }
        let end = (k..t.len())
            .find(|&e| {
                (e > k && t[e].is_any_kw(PG_ROUTINE_OPTIONS))
                    || t[e].kind == SyntaxKind::DOLLAR_STRING
                    || t[e].is(SyntaxKind::SEMICOLON)
            })
            .unwrap_or(t.len());
        let end = type_end(&t[..end], k).max(k + 1).min(t.len());
        h.routine.returns = Some(DataType::parse(&tokens::texts(&t[k..end])));
    }
    Some(h)
}

/// A PL/pgSQL function's `RETURNS TABLE (…)` columns, with the span of each
/// name: output parameters, so the body sees them as variables (PostgreSQL
/// manual, "Declaring Function Parameters"). Empty for any other routine,
/// including a `LANGUAGE sql` one.
pub fn pg_table_columns(node: &SyntaxNode) -> Vec<(Param, (usize, usize))> {
    let t = tokens::header(node);
    let plpgsql = t.windows(2).any(|w| {
        w[0].is_kw("LANGUAGE") && w[1].text.trim_matches('\'').eq_ignore_ascii_case("plpgsql")
    });
    let Some(r) = find_kw(&t, 0, "RETURNS") else {
        return Vec::new();
    };
    if !plpgsql
        || !t.get(r + 1).is_some_and(|x| x.is_kw("TABLE"))
        || !t.get(r + 2).is_some_and(|x| x.is(SyntaxKind::L_PAREN))
    {
        return Vec::new();
    }
    let c = close_paren(&t, r + 2);
    split_commas(&t[r + 3..c.min(t.len())])
        .into_iter()
        .filter_map(|el| param(el, Dialect::Postgres, RoutineKind::Function))
        .collect()
}

fn param(el: &[Tok], dialect: Dialect, kind: RoutineKind) -> Option<(Param, (usize, usize))> {
    let mut k = 0;
    let mut mode = ParamMode::In;
    if let Some(m) = el.first().filter(|x| x.kind == SyntaxKind::IDENT) {
        let explicit = match m.upper().as_str() {
            "IN" => Some(ParamMode::In),
            "OUT" => Some(ParamMode::Out),
            "INOUT" => Some(ParamMode::InOut),
            "VARIADIC" => Some(ParamMode::Variadic),
            _ => None,
        };
        if let Some(md) = explicit {
            // `IN OUT` is a PostgreSQL synonym of INOUT.
            mode = md;
            k = 1;
            if md == ParamMode::In && el.get(1).is_some_and(|x| x.is_kw("OUT")) {
                mode = ParamMode::InOut;
                k = 2;
            }
        }
    }
    let rest = &el[k..];
    let first = rest.first()?;
    // Default: `DEFAULT expr` or `= expr`.
    let def_at = rest.iter().position(|x| x.is_kw("DEFAULT") || x.is_op("="));
    let body = &rest[..def_at.unwrap_or(rest.len())];
    let has_default = def_at.is_some();
    // The default's text, without a trailing T-SQL OUTPUT or READONLY.
    let default = def_at.map(|at| {
        let mut end = rest.len();
        while end > at + 1 && rest[end - 1].is_any_kw(&["OUTPUT", "OUT", "READONLY"]) {
            end -= 1;
        }
        tokens::texts(&rest[at + 1..end]).join(" ")
    });
    let named = match dialect {
        Dialect::Tsql => first.kind == SyntaxKind::VARIABLE,
        _ => first.kind == SyntaxKind::QUOTED_IDENT || (body.len() >= 2 && !is_type_start(body)),
    };
    let (name, span, ty_from) = if named {
        let n = match first.kind {
            SyntaxKind::VARIABLE => first.text.clone(),
            _ => first.ident().stored(dialect),
        };
        (n, (first.start, first.end), 1)
    } else {
        (String::new(), (first.start, first.start), 0)
    };
    let mut ty_from = ty_from;
    if body.get(ty_from).is_some_and(|x| x.is_kw("AS")) {
        ty_from += 1;
    }
    let ty_end = type_end(body, ty_from);
    let data_type = DataType::parse(&tokens::texts(&body[ty_from.min(body.len())..ty_end]));
    // T-SQL `@p int OUTPUT` / `OUT`.
    if dialect == Dialect::Tsql
        && rest.iter().any(|x| x.is_any_kw(&["OUTPUT", "OUT"]))
        && kind == RoutineKind::Procedure
    {
        mode = ParamMode::InOut;
    }
    Some((
        Param {
            name,
            data_type,
            mode,
            has_default,
            default,
        },
        span,
    ))
}

/// Whether a parameter element starts with a type rather than a name
/// (PostgreSQL allows unnamed parameters).
fn is_type_start(body: &[Tok]) -> bool {
    let Some(second) = body.get(1) else {
        return true;
    };
    let multi = second.is_any_kw(&["VARYING", "PRECISION", "WITH", "WITHOUT", "LARGE"])
        || second.is(SyntaxKind::L_PAREN)
        || second.is(SyntaxKind::L_BRACKET);
    multi
        && body[0].is_any_kw(&[
            "CHARACTER",
            "CHAR",
            "DOUBLE",
            "TIMESTAMP",
            "TIME",
            "BIT",
            "NATIONAL",
            "VARCHAR",
            "NUMERIC",
            "DECIMAL",
            "INTERVAL",
            "BINARY",
            "INTEGER",
            "INT",
            "TEXT",
            "BIGINT",
        ])
}

/// PostgreSQL `CREATE [OR REPLACE] [CONSTRAINT] TRIGGER … ON table …
/// [REFERENCING …] … EXECUTE {FUNCTION|PROCEDURE} f(…)`: the function's
/// name parts and the trigger's table and transition tables.
pub fn pg_trigger_statement(t: &[Tok]) -> Option<(Vec<Ident>, TriggerInfo)> {
    let kw = t.iter().position(|x| x.is_kw("TRIGGER"))?;
    if !t[..kw]
        .iter()
        .all(|x| x.is_any_kw(&["CREATE", "OR", "REPLACE", "CONSTRAINT"]))
        || !t.first()?.is_kw("CREATE")
    {
        return None;
    }
    let ex = (kw..t.len()).find(|&i| {
        t[i].is_kw("EXECUTE")
            && t.get(i + 1)
                .is_some_and(|x| x.is_any_kw(&["FUNCTION", "PROCEDURE"]))
    })?;
    let (name, _) = qualified(t, ex + 2);
    if name.is_empty() {
        return None;
    }
    Some((name, trigger_info(&t[..ex], kw)))
}

/// T-SQL `CREATE|ALTER TRIGGER name ON table [WITH …] {FOR|AFTER|INSTEAD
/// OF} events AS`; `None` for a DDL trigger (`ON DATABASE`, `ON ALL
/// SERVER`) or a header not read.
fn tsql_trigger(t: &[Tok], dialect: Dialect) -> Option<Trigger> {
    let kw = t.iter().position(|x| x.is_kw("TRIGGER"))?;
    let (name, on) = qualified(t, kw + 1);
    if name.is_empty() || name.len() > 2 || !t.get(on)?.is_kw("ON") {
        return None;
    }
    if t.get(on + 1)?.is_any_kw(&["DATABASE", "ALL"]) {
        return None;
    }
    let (table, mut i) = qualified(t, on + 1);
    if table.is_empty() || table.len() > 2 {
        return None;
    }
    if t.get(i).is_some_and(|x| x.is_kw("WITH")) {
        i = (i..t.len()).find(|&j| t[j].is_any_kw(&["FOR", "AFTER", "INSTEAD"]))?;
    }
    let instead = t.get(i)?.is_kw("INSTEAD");
    i += if instead { 2 } else { 1 };
    let mut events = Vec::new();
    while let Some(x) = t.get(i) {
        if x.is_any_kw(&["INSERT", "UPDATE", "DELETE"]) {
            let e = x.upper();
            if !events.contains(&e) {
                events.push(e);
            }
        } else if !x.is(SyntaxKind::COMMA) {
            break;
        }
        i += 1;
    }
    if events.is_empty() {
        return None;
    }
    let (schema, name) = stored_name(&name, dialect)?;
    Some(Trigger {
        schema,
        name,
        table: table.iter().map(|p| p.stored(dialect)).collect(),
        events,
        instead,
        function: None,
    })
}

/// PostgreSQL `CREATE [OR REPLACE] [CONSTRAINT] TRIGGER name {BEFORE |
/// AFTER | INSTEAD OF} event [OR …] ON table … EXECUTE {FUNCTION |
/// PROCEDURE} f(…)`.
fn pg_trigger(t: &[Tok], dialect: Dialect) -> Option<Trigger> {
    let (function, info) = pg_trigger_statement(t)?;
    let kw = t.iter().position(|x| x.is_kw("TRIGGER"))?;
    let name = t.get(kw + 1).filter(|x| x.is_name())?.ident();
    let timing = t.get(kw + 2)?;
    if !timing.is_any_kw(&["BEFORE", "AFTER", "INSTEAD"]) || info.table.is_empty() {
        return None;
    }
    let on = find_kw(t, kw + 2, "ON")?;
    let mut events = Vec::new();
    for x in &t[kw + 3..on] {
        if x.is_any_kw(&["INSERT", "UPDATE", "DELETE", "TRUNCATE"]) {
            let e = x.upper();
            if !events.contains(&e) {
                events.push(e);
            }
        }
    }
    if events.is_empty() {
        return None;
    }
    Some(Trigger {
        schema: None,
        name: name.stored(dialect),
        table: info.table.iter().map(|p| p.stored(dialect)).collect(),
        events,
        instead: timing.is_kw("INSTEAD"),
        function: Some(function.iter().map(|p| p.stored(dialect)).collect()),
    })
}

fn trigger_info(t: &[Tok], from: usize) -> TriggerInfo {
    let mut info = TriggerInfo::default();
    if let Some(on) = find_kw(t, from, "ON") {
        info.table = qualified(t, on + 1).0;
    }
    if let Some(r) = find_kw(t, from, "REFERENCING") {
        let mut k = r + 1;
        while let Some(x) = t.get(k) {
            if !x.is_any_kw(&["NEW", "OLD", "NEW_TABLE", "OLD_TABLE"]) {
                break;
            }
            let mut which = x.upper();
            k += 1;
            if t.get(k).is_some_and(|y| y.is_any_kw(&["ROW", "TABLE"])) {
                if t[k].is_kw("TABLE") {
                    which.push_str(" TABLE");
                }
                k += 1;
            }
            if t.get(k).is_some_and(|y| y.is_kw("AS")) {
                k += 1;
            }
            if let Some(alias) = t.get(k).filter(|y| y.is_name()) {
                info.referencing.push((which, alias.ident()));
                k += 1;
            }
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CatalogView, Lookup};

    fn corpus(name: &str) -> String {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/catalog/");
        std::fs::read_to_string(format!("{p}{name}")).unwrap()
    }

    #[test]
    fn corpus_catalogs_load_in_every_dialect() {
        for (file, d) in [
            ("tsql.sql", Dialect::Tsql),
            ("pg.sql", Dialect::Postgres),
            ("db2i.sql", Dialect::Db2i),
        ] {
            let c = load(&corpus(file), d, file);
            assert_eq!(c.tables.len(), 10, "{file}: {:?}", c.tables);
            let v = CatalogView::new(d, &[&c]);
            let Lookup::Found(cust) = v.table(&[Ident::plain("customer")]) else {
                panic!("{file}: customer")
            };
            let first = cust.column(d, &Ident::plain("first_name")).unwrap();
            assert_eq!(first.data_type.char_length(), Some(50), "{file}");
            assert!(first.nullable);
            let email = cust.column(d, &Ident::plain("email")).unwrap();
            assert!(!email.nullable);
            assert!(
                cust.is_unique_on(d, &[&Ident::plain("email").stored(d)]),
                "{file}"
            );
            let Lookup::Found(log) = v.table(&[Ident::plain("stock_log")]) else {
                panic!()
            };
            assert!(log.column(d, &Ident::plain("log_id")).unwrap().identity);
            assert!(
                log.column(d, &Ident::plain("logged_at"))
                    .unwrap()
                    .has_default
            );
            let Lookup::Found(ol) = v.table(&[Ident::plain("order_line")]) else {
                panic!()
            };
            assert!(ol.keys.iter().any(|k| k.primary && k.columns.len() == 2));
            let Lookup::Found(r) = v.routines(&[Ident::plain("log_stock_change")]) else {
                panic!("{file}: routine")
            };
            assert_eq!(r[0].params.len(), 3, "{file}: {:?}", r[0]);
            assert!(r[0].params.iter().all(|p| !p.has_default));
        }
    }

    #[test]
    fn tsql_signature_details() {
        let c = load(
            "CREATE PROCEDURE dbo.p @a int, @b varchar(10) = 'x', @c int OUTPUT AS SELECT 1\nGO\nCREATE FUNCTION dbo.f(@x int) RETURNS varchar(20) AS BEGIN RETURN 'a' END",
            Dialect::Tsql,
            "t",
        );
        let p = &c.routines[0];
        assert_eq!(p.params.len(), 3);
        assert!(p.params[1].has_default);
        assert_eq!(p.params[2].mode, ParamMode::InOut);
        let f = &c.routines[1];
        assert_eq!(f.kind, RoutineKind::Function);
        assert_eq!(f.returns.as_ref().unwrap().char_length(), Some(20));
    }

    #[test]
    fn pg_signature_details() {
        let c = load(
            "CREATE FUNCTION f(integer, b text DEFAULT 'x', OUT c int) RETURNS SETOF record LANGUAGE sql AS $$ SELECT 1 $$;",
            Dialect::Postgres,
            "t",
        );
        let f = &c.routines[0];
        assert_eq!(f.params.len(), 3);
        assert_eq!(f.params[0].name, "");
        assert_eq!(f.params[0].data_type.base, "INTEGER");
        assert!(f.params[1].has_default);
        assert_eq!(f.call_params(Dialect::Postgres).len(), 2);
    }

    #[test]
    fn alter_and_views() {
        let c = load(
            "CREATE TABLE t (a int, b varchar(5));\nALTER TABLE t DROP COLUMN b;\nALTER TABLE t ADD COLUMN c date;\nCREATE VIEW v AS SELECT a, c AS d FROM t;",
            Dialect::Postgres,
            "t",
        );
        let v = CatalogView::new(Dialect::Postgres, &[&c]);
        let Lookup::Found(t) = v.table(&[Ident::plain("t")]) else {
            panic!()
        };
        let names: Vec<_> = t.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "c"]);
        let Lookup::Found(vw) = v.table(&[Ident::plain("v")]) else {
            panic!()
        };
        assert_eq!(vw.kind, TableKind::View);
        assert_eq!(vw.columns[1].name, "d");
        assert_eq!(vw.columns[1].data_type.base, "DATE");
    }

    fn columns(c: &Catalog, d: Dialect, t: &str) -> Vec<String> {
        let v = CatalogView::new(d, &[c]);
        let Lookup::Found(t) = v.table(&[Ident::plain(t)]) else {
            panic!("{t} missing")
        };
        t.columns.iter().map(|c| c.name.clone()).collect()
    }

    /// ALTER COLUMN ... type changes what the catalog says about the column.
    #[test]
    fn alter_column_type_updates_the_catalog() {
        let ty = |d: Dialect, sql: &str| load(sql, d, "t").tables[0].columns[1].data_type.clone();
        let base = "CREATE TABLE t (id int, s varchar(10) NOT NULL);";
        for (d, alter) in [
            (
                Dialect::Tsql,
                "ALTER TABLE t ALTER COLUMN s char(10) NOT NULL;",
            ),
            (
                Dialect::Postgres,
                "ALTER TABLE t ALTER COLUMN s TYPE char(10);",
            ),
            (
                Dialect::Postgres,
                "ALTER TABLE t ALTER s SET DATA TYPE char(10) USING s::char(10);",
            ),
        ] {
            let before = ty(d, base);
            let after = ty(d, &format!("{base} {alter}"));
            assert_ne!(before, after, "{d:?} {alter}");
            assert_eq!(after.base.to_uppercase(), "CHAR", "{d:?} {alter}");
        }
        // T-SQL DATABASE_DEFAULT is the database's default collation: recorded
        // as no clause. Only that name, and only in T-SQL.
        let t = |name: &str| {
            let sql = format!("CREATE TABLE t (id int, s varchar(10) COLLATE {name} NOT NULL);");
            load(&sql, Dialect::Tsql, "t").tables[0].columns[1].clone()
        };
        assert_eq!(t("DATABASE_DEFAULT").collation, None);
        assert_eq!(t("database_default").collation, None);
        assert!(!t("DATABASE_DEFAULT").nullable);
        assert!(t("Latin1_General_CI_AS").collation.is_some());
        assert!(load(
            "CREATE TABLE t (id int, s text COLLATE database_default);",
            Dialect::Postgres,
            "t"
        )
        .tables[0]
            .columns[1]
            .collation
            .is_some());
        // The new column takes the COLLATE clause of the ALTER, and the default
        // collation when it has none (PostgreSQL, T-SQL). USING is not part of
        // the column.
        let coll = |d: Dialect, sql: &str| load(sql, d, "t").tables[0].columns[1].collation.clone();
        // A schema-qualified collation is read whole; `pg_catalog.` is the
        // implicit schema and does not count.
        let q = |sql: &str| coll(Dialect::Postgres, sql);
        assert_eq!(
            q("CREATE TABLE t (id int, s text COLLATE pg_catalog.\"C\" NOT NULL);"),
            q("CREATE TABLE t (id int, s text COLLATE \"C\" NOT NULL);")
        );
        assert!(q("CREATE TABLE t (id int, s text COLLATE pg_catalog.\"C\");").is_some());
        let other = q("CREATE TABLE t (id int, s text COLLATE app.\"C\");");
        assert_ne!(other, q("CREATE TABLE t (id int, s text COLLATE \"C\");"));
        assert_eq!(other.as_deref(), Some("app.C"));
        // Different collations stay different: a dot inside a quoted name is
        // not a separator, quoted parts keep their case, and only an exact
        // `pg_catalog` (folded as PostgreSQL folds it) is dropped.
        let c = |t: &str| q(&format!("CREATE TABLE t (id int, s text COLLATE {t});"));
        assert_ne!(c("\"app.C\""), c("app.\"C\""));
        assert_ne!(c("\"PG_CATALOG\".\"C\""), c("\"C\""));
        assert_ne!(c("\"App\".\"C\""), c("App.\"C\""));
        assert_eq!(c("PG_CATALOG.\"C\""), c("\"C\""));
        let d = |t: &str| {
            coll(
                Dialect::Db2i,
                &format!("CREATE TABLE t (id int, s varchar(10) COLLATE {t});"),
            )
        };
        assert_ne!(d("PG_CATALOG.X"), d("X"));
        assert_eq!(d("S.X"), d("s.x"));
        assert_eq!(
            q("CREATE TABLE t (id int, s text); ALTER TABLE t ALTER COLUMN s TYPE text COLLATE pg_catalog.\"C\";"),
            q("CREATE TABLE t (id int, s text COLLATE \"C\");")
        );
        let base_c = "CREATE TABLE t (id int, s varchar(10) COLLATE \"C\");";
        assert_eq!(
            coll(
                Dialect::Postgres,
                &format!("{base_c} ALTER TABLE t ALTER COLUMN s TYPE text COLLATE \"POSIX\" USING s::text;"),
            )
            .map(|c| c.to_lowercase()),
            Some("posix".to_string())
        );
        assert_eq!(
            coll(
                Dialect::Postgres,
                &format!("{base_c} ALTER TABLE t ALTER COLUMN s TYPE text;"),
            ),
            None
        );
        assert!(coll(
            Dialect::Tsql,
            "CREATE TABLE t (id int, s varchar(10)); ALTER TABLE t ALTER COLUMN s varchar(10) COLLATE Latin1_General_BIN2 NOT NULL;",
        )
        .is_some());
        // A form that does not retype leaves the type alone.
        let kept = ty(
            Dialect::Postgres,
            &format!("{base} ALTER TABLE t ALTER COLUMN s SET NOT NULL;"),
        );
        assert_eq!(kept, ty(Dialect::Postgres, base));
    }

    #[test]
    fn tsql_alter_lists() {
        let c = load(
            "CREATE TABLE t (a int, b int, c int);\nALTER TABLE t ADD x int, y varchar(5) NULL, CONSTRAINT pk PRIMARY KEY (x);\nALTER TABLE t DROP COLUMN a, b;",
            Dialect::Tsql,
            "t",
        );
        assert_eq!(columns(&c, Dialect::Tsql, "t"), ["c", "x", "y"]);
    }

    #[test]
    fn keyword_column_names() {
        let c = load(
            "CREATE TABLE t (period int, index varchar(10), check date, unique_code int, like text, PRIMARY KEY (period), CHECK (period > 0));",
            Dialect::Postgres,
            "t",
        );
        assert_eq!(
            columns(&c, Dialect::Postgres, "t"),
            ["period", "index", "check", "unique_code", "like"]
        );
        let c = load(
            "CREATE TABLE t (id int, INDEX ix_id (id), period int);",
            Dialect::Tsql,
            "t",
        );
        assert_eq!(columns(&c, Dialect::Tsql, "t"), ["id", "period"]);
    }
}
