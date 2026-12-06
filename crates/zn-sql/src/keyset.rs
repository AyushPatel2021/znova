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
//! gets no `IS NULL` arm. When the leading column never holds nulls, the whole condition is also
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
    let mut ors = Vec::with_capacity(order.len());
    let mut equal: Vec<Cond> = Vec::with_capacity(order.len());
    for ((term, value), &null) in order.iter().zip(after).zip(nullable) {
        if let Some(next) = beyond(term, value.as_ref(), null) {
            let mut parts = equal.clone();
            parts.push(next);
            ors.push(all(parts));
        }
        equal.push(same(&term.col, value.as_ref()));
    }
    let rows = match ors.len() {
        0 => return Cond::False,
        1 => ors.pop().unwrap_or(Cond::False),
        _ => Cond::Or(ors),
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

fn all(mut parts: Vec<Cond>) -> Cond {
    if parts.len() == 1 {
        parts.pop().unwrap_or(Cond::False)
    } else {
        Cond::And(parts)
    }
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
}
