//! Keyset paging (`docs/decisions.md` section 3 "No data caps"): the rows that come strictly after a
//! given row under a sort order, so the next page starts where the last one ended at any depth, with
//! no `offset` to walk. The order is the one the engine's compiler gives (each term ascending or
//! descending with nulls last, ending in a unique, never-null column for rows: `id`), or a group's
//! keys.
//!
//! For terms `c1 .. ck` and the last row's values `v1 .. vk`, a row is after it when, for some `i`,
//! every earlier term equals its value (a null value: the column is null) and term `i` is after `vi`:
//! ascending `ci > vi`, descending `ci < vi`, or, for a column that may hold nulls, `ci IS NULL`
//! (nulls sort last); nothing is after a null `vi` in its own term. A column that never holds nulls
//! gets no `IS NULL` arm. The condition is written nested, `after1 OR (same1 AND (after2 OR (same2
//! AND ...)))`, so each term appears twice at most and the condition, its nodes and its parameters
//! grow linearly with the terms (the flat sum of products repeats the equality prefix per term:
//! about `k * k / 2` comparisons). Both are the same predicate, also under SQL's three-valued logic,
//! where `AND` distributes over `OR`. When the leading column never holds nulls, the whole condition is also
//! bounded by `c1 >= v1` (`<=` descending), a range an index on the order serves as its index
//! condition, so a deep page starts at the cursor instead of filtering every row before it. Every
//! value is a bound parameter like any filter value, and the condition is plain [`Cond`]: the
//! caller's scope and filter still apply beside it, and a made-up value only moves the start.
//!
//! Under concurrent change keyset paging walks the live table, page by page: a row inserted (or moved)
//! before the cursor is not seen, a row whose key moves from before the cursor to after it is seen
//! twice. Every row is read exactly once only while the data does not change; a consistent full walk
//! needs one snapshot (an export job).

use crate::query::{CmpOp, Col, Cond, Dir, OrderBy, Value};

/// The rows after `after` (one value per term of `order`, `None` for a null) under `order`, where
/// `nullable` says per term whether its column may hold nulls. `Cond::False` when the lengths
/// differ, so a mismatch never widens a page (callers check the length first and answer it as a
/// bad cursor).
#[must_use]
pub fn keyset(order: &[OrderBy], after: &[Option<Value>], nullable: &[bool]) -> Cond {
    if order.len() != after.len() || order.len() != nullable.len() {
        return Cond::False;
    }
    // From the last term back: `tail` is what comes after the cursor within terms `i + 1 ..`, `None`
    // when nothing can.
    let mut tail: Option<Cond> = None;
    for ((term, value), &null) in order.iter().zip(after).zip(nullable).rev() {
        let past = beyond(term, value.as_ref(), null);
        let tied = tail.map(|t| Cond::And(vec![same(&term.col, value.as_ref()), t]));
        tail = match (past, tied) {
            (Some(p), Some(t)) => Some(Cond::Or(vec![p, t])),
            (p, t) => p.or(t),
        };
    }
    let Some(rows) = tail else {
        return Cond::False;
    };
    // The leading term's range, for an index on the order to start at the cursor.
    match (order.first(), after.first(), nullable.first()) {
        (Some(lead), Some(Some(v)), Some(false)) if order.len() > 1 => Cond::And(vec![
            Cond::Cmp {
                col: lead.col.clone(),
                op: match lead.dir {
                    Dir::Asc => CmpOp::Ge,
                    Dir::Desc => CmpOp::Le,
                },
                value: v.clone(),
            },
            rows,
        ]),
        _ => rows,
    }
}

/// `col` holds `value` (a null value: `col IS NULL`).
fn same(col: &Col, value: Option<&Value>) -> Cond {
    match value {
        None => Cond::IsNull {
            col: col.clone(),
            negated: false,
        },
        Some(v) => Cond::Cmp {
            col: col.clone(),
            op: CmpOp::Eq,
            value: v.clone(),
        },
    }
}

/// `term`'s column sorts after `value`; `None` when nothing can (a null is last in both directions).
fn beyond(term: &OrderBy, value: Option<&Value>, nullable: bool) -> Option<Cond> {
    let v = value?;
    let op = match term.dir {
        Dir::Asc => CmpOp::Gt,
        Dir::Desc => CmpOp::Lt,
    };
    let past = Cond::Cmp {
        col: term.col.clone(),
        op,
        value: v.clone(),
    };
    // Nulls sort last: after every value, unless the column holds none or nulls come first.
    if !nullable || term.nulls_first {
        return Some(past);
    }
    Some(Cond::Or(vec![
        past,
        Cond::IsNull {
            col: term.col.clone(),
            negated: false,
        },
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ident;

    fn col(name: &str) -> Col {
        Col {
            alias: Ident::new("t0").unwrap_or_else(|e| panic!("{e}")),
            column: Ident::new(name).unwrap_or_else(|e| panic!("{e}")),
        }
    }

    fn term(name: &str, dir: Dir) -> OrderBy {
        OrderBy {
            col: col(name),
            dir,
            nulls_first: false,
        }
    }

    fn cmp(name: &str, op: CmpOp, v: i64) -> Cond {
        Cond::Cmp {
            col: col(name),
            op,
            value: Value::Int(v),
        }
    }

    fn null(name: &str) -> Cond {
        Cond::IsNull {
            col: col(name),
            negated: false,
        }
    }

    #[test]
    fn an_id_order_is_one_index_range() {
        let k = keyset(&[term("id", Dir::Asc)], &[Some(Value::Int(7))], &[false]);
        assert_eq!(k, cmp("id", CmpOp::Gt, 7));
    }

    #[test]
    fn a_nullable_term_lets_its_nulls_follow() {
        let order = [term("date", Dir::Desc), term("id", Dir::Asc)];
        let k = keyset(
            &order,
            &[Some(Value::Int(3)), Some(Value::Int(9))],
            &[true, false],
        );
        assert_eq!(
            k,
            Cond::Or(vec![
                Cond::Or(vec![cmp("date", CmpOp::Lt, 3), null("date")]),
                Cond::And(vec![cmp("date", CmpOp::Eq, 3), cmp("id", CmpOp::Gt, 9)]),
            ])
        );
    }

    #[test]
    fn a_leading_column_without_nulls_bounds_the_range() {
        for (dir, bound, past) in [
            (Dir::Asc, CmpOp::Ge, CmpOp::Gt),
            (Dir::Desc, CmpOp::Le, CmpOp::Lt),
        ] {
            let order = [term("n", dir), term("id", Dir::Asc)];
            let k = keyset(
                &order,
                &[Some(Value::Int(3)), Some(Value::Int(9))],
                &[false, false],
            );
            assert_eq!(
                k,
                Cond::And(vec![
                    cmp("n", bound, 3),
                    Cond::Or(vec![
                        cmp("n", past, 3),
                        Cond::And(vec![cmp("n", CmpOp::Eq, 3), cmp("id", CmpOp::Gt, 9)]),
                    ]),
                ])
            );
        }
    }

    #[test]
    fn nothing_is_after_a_null_in_its_own_term() {
        let order = [term("date", Dir::Asc), term("id", Dir::Asc)];
        let k = keyset(&order, &[None, Some(Value::Int(9))], &[true, false]);
        assert_eq!(k, Cond::And(vec![null("date"), cmp("id", CmpOp::Gt, 9)]));
        assert_eq!(
            keyset(&[term("k", Dir::Asc)], &[None], &[true]),
            Cond::False
        );
    }

    #[test]
    fn nulls_first_terms_compare_only() {
        let mut t = term("k", Dir::Asc);
        t.nulls_first = true;
        assert_eq!(
            keyset(&[t], &[Some(Value::Int(1))], &[true]),
            cmp("k", CmpOp::Gt, 1)
        );
    }

    #[test]
    fn a_length_mismatch_matches_nothing() {
        assert_eq!(keyset(&[term("id", Dir::Asc)], &[], &[]), Cond::False);
        assert_eq!(
            keyset(&[term("id", Dir::Asc)], &[Some(Value::Int(1))], &[]),
            Cond::False
        );
        assert_eq!(keyset(&[], &[], &[]), Cond::False);
    }

    #[test]
    fn later_terms_nest_inside_the_tie_of_earlier_ones() {
        let order = [
            term("a", Dir::Asc),
            term("b", Dir::Desc),
            term("id", Dir::Asc),
        ];
        let v = [
            Some(Value::Int(1)),
            Some(Value::Int(2)),
            Some(Value::Int(3)),
        ];
        assert_eq!(
            keyset(&order, &v, &[true, false, false]),
            Cond::Or(vec![
                Cond::Or(vec![cmp("a", CmpOp::Gt, 1), null("a")]),
                Cond::And(vec![
                    cmp("a", CmpOp::Eq, 1),
                    Cond::Or(vec![
                        cmp("b", CmpOp::Lt, 2),
                        Cond::And(vec![cmp("b", CmpOp::Eq, 2), cmp("id", CmpOp::Gt, 3)]),
                    ]),
                ]),
            ])
        );
        // A null in the middle: nothing is after it in its own term, only within its tie.
        let v = [Some(Value::Int(1)), None, Some(Value::Int(3))];
        assert_eq!(
            keyset(&order, &v, &[false, true, false]),
            Cond::And(vec![
                cmp("a", CmpOp::Ge, 1),
                Cond::Or(vec![
                    cmp("a", CmpOp::Gt, 1),
                    Cond::And(vec![
                        cmp("a", CmpOp::Eq, 1),
                        Cond::And(vec![null("b"), cmp("id", CmpOp::Gt, 3)]),
                    ]),
                ]),
            ])
        );
    }

    /// The statement of a page after a cursor of `k` terms (`k - 1` nullable ones, then `id`).
    fn page(k: usize) -> crate::query::Statement {
        let mut order: Vec<OrderBy> = (1..k).map(|i| term(&format!("c{i}"), Dir::Asc)).collect();
        order.push(term("id", Dir::Asc));
        let after: Vec<Option<Value>> = (0_i64..).take(k).map(|i| Some(Value::Int(i))).collect();
        let mut nullable = vec![true; k];
        if let Some(last) = nullable.last_mut() {
            *last = false;
        }
        let select = crate::query::Select {
            tenant: crate::query::TenantId(1),
            from: crate::query::TableRef {
                table: Ident::new("demo_row").unwrap_or_else(|e| panic!("{e}")),
                alias: Ident::new("t0").unwrap_or_else(|e| panic!("{e}")),
            },
            columns: vec![col("id")],
            filter: keyset(&order, &after, &nullable),
            order,
            limit: Some(10),
            offset: None,
        };
        crate::render::scoped_select(&select).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn parameters_grow_linearly_with_the_terms() {
        // Two parameters a term (its comparison and its tie; the last has no tie), beside the tenant
        // and the limit: the flat form sent k * (k + 1) / 2 (100 terms: 5,050; 200 terms: 20,100).
        let base = page(1).params.len();
        for k in [2, 100, 200] {
            assert_eq!(page(k).params.len(), base + 2 * (k - 1), "{k} terms");
        }
        let (k, two_k) = (page(100), page(200));
        // A hundred more terms, two hundred more parameters.
        assert_eq!(two_k.params.len() - k.params.len(), 200);
        // The text is linear too: under 200 bytes a term (the flat form grew with the square).
        for (terms, st) in [(100, &k), (200, &two_k)] {
            assert!(
                st.sql.len() < 200 * terms,
                "{terms} terms: {}",
                st.sql.len()
            );
        }
    }
}
