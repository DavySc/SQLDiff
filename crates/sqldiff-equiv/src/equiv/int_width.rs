//! What a statement computes from an integer column that PostgreSQL holds in
//! a wider type than SQL Server does (issue #541): `int` against `bigint`,
//! `smallint` against `integer`, `tinyint` against `smallint`.
//!
//! A column read lowers to the same term whatever the column's type, and the
//! values are within both types (ASM-COLUMN-RANGE). What is computed from
//! them need not be: arithmetic overflows at the width of its operands'
//! type, and PostgreSQL has no `left(text, bigint)` or `date + bigint` at
//! all. So the value of such a column may only be carried or compared. Every
//! term head not listed here counts as a computation.
//!
//! Only integers: PostgreSQL's operators and functions on `numeric`, `text`
//! and `varchar` do not depend on the declared precision or length, and SQL
//! Server's depend on the type on its own side, which is the narrower one.

use super::term::Term;
use std::collections::BTreeMap;

/// A table's key and a column's lower-case name, as the term writes them.
pub(crate) type Column = (String, String);

/// The bits of an integer column's type in SQL Server and in PostgreSQL
/// (`tinyint` is 8), for every integer column the statement reads.
pub(crate) type Widths = BTreeMap<Column, (u32, u32)>;

/// What a term's value is, as far as integer widths go.
#[derive(Clone, Default)]
struct Val {
    /// The bits SQL Server and PostgreSQL compute it in, where known.
    bits: Option<(u32, u32)>,
    /// The column whose wider type it may have.
    from: Option<Column>,
}

/// The first computation on a value of a wider integer column: the column,
/// and what computes on it.
pub(crate) fn computed(term: &Term, widths: &Widths) -> Option<(Column, String)> {
    let wider = widths.iter().find(|(_, (t, p))| p > t)?;
    let mut walk = Walk {
        widths,
        // A column read through a derived table or a CTE names no catalog
        // column, so any of them may be a wider one.
        any: wider.0.clone(),
        found: None,
    };
    walk.val(term);
    walk.found
}

struct Walk<'a> {
    widths: &'a Widths,
    any: Column,
    found: Option<(Column, String)>,
}

impl Walk<'_> {
    fn val(&mut self, t: &Term) -> Val {
        let Term::N(head, kids) = t else {
            return Val::default();
        };
        match head.as_str() {
            "col" => return self.column(kids.first(), kids.get(1)),
            "image" => return self.column(kids.get(1), kids.get(2)),
            "num" => {
                let int = t
                    .kid(0)
                    .and_then(Term::atom)
                    .is_some_and(|x| x.parse::<i32>().is_ok());
                return Val {
                    bits: int.then_some((32, 32)),
                    from: None,
                };
            }
            _ => {}
        }
        let vals: Vec<Val> = kids.iter().map(|k| self.val(k)).collect();
        let from = vals.iter().find_map(|v| v.from.clone());
        let carried = Val {
            bits: None,
            from: from.clone(),
        };
        let used = match head.as_str() {
            // Compared, tested or counted: exact at any width, and the
            // result is not the column's value.
            "cmp" | "isnull" | "between" | "in" | "inq" | "exists" | "and" | "or" | "not"
            | "count" => return Val::default(),
            // Carries the value on, or holds it: a query and its clauses,
            // the branches of CASE, a store (its conversion, where one is
            // needed, is a term of its own).
            "assign" | "case" | "delete" | "from" | "group" | "insert1" | "insertn" | "insertq"
            | "insret" | "into" | "item" | "items" | "join" | "kv" | "list" | "ord" | "order"
            | "output-into" | "output-rows" | "q" | "rec-cte" | "resultset" | "return" | "row"
            | "rownum" | "rows" | "scalar" | "set" | "setop" | "subq" | "targets" | "tuple"
            | "update" | "values" | "when" | "win" | "ctl-if" | "ctl-while" => return carried,
            // A derived table; with two operands `sub` is a subtraction.
            "sub" if kids.len() == 1 => return carried,
            "fn" => match t.kid(0).and_then(Term::atom) {
                // One of the arguments' values.
                Some("coalesce" | "greatest" | "least" | "max" | "min" | "nullif") => {
                    return carried
                }
                name => name.unwrap_or("a function").to_string(),
            },
            // The decimal digits of an integer are the same at any width.
            "tostr" => return Val::default(),
            "add" | "sub" | "mul" | "div" | "mod" => {
                let bits = match vals.as_slice() {
                    [x, y] => x
                        .bits
                        .zip(y.bits)
                        .map(|(x, y)| (x.0.max(y.0), x.1.max(y.1))),
                    _ => None,
                };
                if from.is_none() || bits.is_some_and(|(t, p)| t == p) {
                    return Val { bits, from: None };
                }
                // A quotient or remainder by a constant other than -1 stays
                // inside either type: the same number, of the wider type.
                let constant = |d: &Term| {
                    d.is("num")
                        && d.kid(0)
                            .and_then(Term::atom)
                            .and_then(|x| x.parse::<i32>().ok())
                            .is_some_and(|x| x != -1)
                };
                if matches!(head.as_str(), "div" | "mod") && kids.get(1).is_some_and(constant) {
                    return Val { bits, from };
                }
                head.clone()
            }
            other => other.to_string(),
        };
        if let (Some(column), None) = (from, &self.found) {
            self.found = Some((column, used));
        }
        carried
    }

    fn column(&mut self, table: Option<&Term>, col: Option<&Term>) -> Val {
        let (Some(table), Some(col)) = (table.and_then(Term::atom), col.and_then(Term::atom))
        else {
            return Val::default();
        };
        if table.starts_with("sub:") || table.starts_with("rec:") {
            return Val {
                bits: None,
                from: Some(self.any.clone()),
            };
        }
        let column = (
            super::canon::Canon::base_table(table).to_string(),
            col.to_string(),
        );
        match self.widths.get(&column) {
            Some(&(t, p)) => Val {
                bits: Some((t, p)),
                from: (p > t).then_some(column),
            },
            None => Val::default(),
        }
    }
}
