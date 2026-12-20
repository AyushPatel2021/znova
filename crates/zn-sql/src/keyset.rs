//! Keyset paging (`docs/decisions.md` section 3 "No data caps"): the rows that come strictly after a
//! given row under a sort order, so the next page starts where the last one ended at any depth, with
//! no `offset` to walk. The order is the one the engine's compiler gives (each term ascending or
//! descending with nulls last, ending in a unique, never-null column for rows: `id`, descending after
//! an all-descending order, which sorts nulls first on every term when none may hold nulls), or a
//! group's keys.
//!
//! For terms `c1 .. ck` and the last row's values `v1 .. vk`, a row is after it when, for some `i`,
//! every earlier term equals its value (a null value: the column is null) and term `i` is after
//! `vi`: ascending `ci > vi`, descending `ci < vi`, or, for a column that may hold nulls, `ci IS
//! NULL` (nulls sort last); nothing is after a null `vi` in its own term (with nulls first, every
//! value is: `ci IS NOT NULL`). A column that never holds nulls gets no `IS NULL` arm. The
//! condition is written nested, `after1 OR (same1 AND (after2 OR (same2 AND ...)))`, so each term
//! appears twice at most and the condition, its nodes and its parameters grow linearly with the
//! terms (the flat sum of products repeats the equality prefix per term: about `k * k / 2`
//! comparisons). Both are the same predicate, also under SQL's three-valued logic, where `AND`
//! distributes over `OR`. When the leading column never holds nulls, the whole condition is also
//! bounded by `c1 >= v1` (`<=` descending), a range an index on the order serves as its index
//! condition, so a deep page starts at the cursor instead of filtering every row before it.
//!
//! When every term has one direction and no column may hold nulls (the common default orders: a
//! required field then `id`, or `id` alone among several), the condition is instead one row
//! comparison, `(c1, .., ck) > (v1, .., vk)` (`<` all descending), the same predicate written the
//! way Postgres takes all of it as one index condition on the order's index: the scan starts at the
//! cursor itself, not at the first row of the cursor's `c1` group, so a page reads its own rows and
//! no others whatever the ties (`docs/decisions.md` section 3 "Continuations": 204 index buffers to
//! 4 on 200,000 rows). Mixed directions or a nullable term keep the nested form, since a row
//! comparison has one direction and cannot hold nulls. Every value is a bound parameter like any
//! filter value, and the condition is plain [`Cond`]: the caller's scope and filter still apply
//! beside it, and a made-up value only moves the start.
//!
//! The nested form is one range of an index only when the order is one run. [`split`] writes the
//! same predicate as disjoint branches in index order, each an equality prefix and one range of the
//! index that holds the order (`docs/decisions.md` section 3 "Keyset pages split by runs"): a
//! continued search page reads them as a chain of parts, each limited to what the parts before it
//! left (`render::read`), so a page deep among the values of a nullable first term, or deep in the
//! tie group of a mixed order, reads its own rows instead of filtering every row before the cursor.
//! The count, group pages, related lists and every order no index holds keep the nested form.
//!
//! Under concurrent change keyset paging walks the live table, page by page: a row inserted (or moved)
//! before the cursor is not seen, a row whose key moves from before the cursor to after it is seen
//! twice. Every row is read exactly once only while the data does not change; a consistent full walk
//! needs one snapshot (an export job).

use crate::query::{CmpOp, Col, Cond, Dir, Keyset, OrderBy, Value};

/// The rows after `after` (one value per term of `order`, `None` for a null) under `order`, where
/// `nullable` says per term whether its column may hold nulls: a row comparison when every term has
/// one direction and none holds nulls, else the nested form. `Cond::False` when the lengths
/// differ, so a mismatch never widens a page (callers check the length first and answer it as a
/// bad cursor).
#[must_use]
pub fn keyset(order: &[OrderBy], after: &[Option<Value>], nullable: &[bool]) -> Cond {
    if order.len() != after.len() || order.len() != nullable.len() {
        return Cond::False;
    }
    if let Some(row) = row(order, after, nullable) {
        return row;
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

/// `term`'s column sorts after `value`; `None` when nothing can (a null sorting last). After a null
/// sorting first comes every value: `IS NOT NULL`, also for a column said to hold none, since the
/// null key proves it does (a field made optional while an instance that still reads it as
/// required serves, docs/decisions.md section 3 "Tie-break and nulls of a descending order"), so
/// the rows with a value are never skipped.
fn beyond(term: &OrderBy, value: Option<&Value>, nullable: bool) -> Option<Cond> {
    let Some(v) = value else {
        return term.nulls_first.then(|| Cond::IsNull {
            col: term.col.clone(),
            negated: true,
        });
    };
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

/// The row comparison `(c1, .., ck) > (v1, .., vk)` (`<` all descending) when it is the same
/// predicate as the nested form and an index can take all of it: at least two terms, one direction
/// for all of them, no column that may hold nulls and no null value (SQL compares rows pair by pair
/// and a null makes the comparison unknown, so a null could never be after or before anything).
/// `None` otherwise: mixed directions or a nullable term keep the nested form.
fn row(order: &[OrderBy], after: &[Option<Value>], nullable: &[bool]) -> Option<Cond> {
    let dir = order.first()?.dir;
    if order.len() < 2 || nullable.contains(&true) || order.iter().any(|t| t.dir != dir) {
        return None;
    }
    let terms = order
        .iter()
        .zip(after)
        .map(|(t, v)| v.clone().map(|v| (t.col.clone(), v)))
        .collect::<Option<Vec<_>>>()?;
    Some(Cond::Row {
        terms,
        op: match dir {
            Dir::Asc => CmpOp::Gt,
            Dir::Desc => CmpOp::Lt,
        },
    })
}

// ── Keyset pages split by runs (docs/decisions.md section 3 "Keyset pages split by runs") ──

/// The rows after `after` under `order` both as [`keyset`]'s nested condition and as disjoint
/// branches in index order, each an equality prefix and one range of an index that holds the order
/// (docs/decisions.md section 3 "Keyset pages split by runs").
///
/// The order is cut into runs: a stretch of consecutive terms of one direction whose columns never
/// hold nulls and whose cursor values are not null (a row comparison holds all of it); every other
/// term (a column that may hold nulls, or a null value, which no row comparison can hold) is a run
/// of its own. From the last run back to the first, the rows whose earlier runs equal the cursor's
/// values (`c IS NULL` for a null value) and whose run is past its values come next: one comparison
/// or one row comparison, then, for a nullable run with a value sorted nulls last, the same prefix
/// with the column null. A null value sorted nulls last has nothing after it in its own term; one
/// sorted nulls first has every value after its null group (`IS NOT NULL`), whatever the column's
/// declared nullability (a field made optional during a rolling deploy).
///
/// `held` is how many leading terms of `order` an index holds, term by term in this order or all
/// of them reversed (`zn_engine`'s `Model::held`); only runs that end inside it are split. The rest
/// of the order is one last branch, the equalities of the split runs then [`keyset`] over the rest.
/// The split runs are lowered while the branches would pass `budget`
/// (`ZN_KEYSET_SPLIT_BRANCHES`); a `budget` below 2, `held` 0 or a length mismatch gives the nested
/// condition as the one branch. The cut is a speed choice only: every branch is part of the same
/// predicate, so no row is ever left out.
#[must_use]
pub fn split(
    order: &[OrderBy],
    after: &[Option<Value>],
    nullable: &[bool],
    held: usize,
    budget: usize,
) -> Keyset {
    let nested = keyset(order, after, nullable);
    let whole = |nested: Cond| Keyset {
        branches: vec![nested.clone()],
        nested,
    };
    if budget < 2 || order.len() != after.len() || order.len() != nullable.len() {
        return whole(nested);
    }
    let runs = runs(order, after, nullable);
    let own: Vec<Vec<Cond>> = runs
        .iter()
        .map(|r| run_branches(order, after, nullable, r))
        .collect();
    // The branches when the first `cut` runs are split: one per branch of each, and the tail.
    let count =
        |cut: usize| own[..cut].iter().map(Vec::len).sum::<usize>() + usize::from(cut < runs.len());
    let mut cut = runs.iter().take_while(|r| r.end <= held).count();
    while cut > 0 && count(cut) > budget {
        cut -= 1;
    }
    if cut == 0 {
        return whole(nested);
    }
    let mut branches = Vec::with_capacity(count(cut));
    if let Some(r) = runs.get(cut) {
        let rest = keyset(&order[r.start..], &after[r.start..], &nullable[r.start..]);
        branches.push(prefixed(order, after, r.start, rest));
    }
    for (r, conds) in runs[..cut].iter().zip(&own[..cut]).rev() {
        for c in conds {
            branches.push(prefixed(order, after, r.start, c.clone()));
        }
    }
    // Only a cursor with nothing after it in any run (a null `id`, never a real row's) leaves none.
    if branches.is_empty() {
        branches.push(Cond::False);
    }
    Keyset { nested, branches }
}

/// The runs of `order` as ranges of its terms: consecutive terms join while each has a value, a
/// column that never holds nulls and the direction of the one before.
fn runs(
    order: &[OrderBy],
    after: &[Option<Value>],
    nullable: &[bool],
) -> Vec<std::ops::Range<usize>> {
    let plain = |i: usize| !nullable[i] && after[i].is_some();
    let mut out: Vec<std::ops::Range<usize>> = Vec::with_capacity(order.len());
    for i in 0..order.len() {
        match out.last_mut() {
            Some(last) if plain(i) && plain(i - 1) && order[i].dir == order[i - 1].dir => {
                last.end = i + 1;
            }
            _ => out.push(i..i + 1),
        }
    }
    out
}

/// What comes after the cursor within run `r` alone, in index order: one comparison or one row
/// comparison past its values, then the null group of a nullable term sorted nulls last; nothing
/// after a null sorted last; every value after a null sorted first.
fn run_branches(
    order: &[OrderBy],
    after: &[Option<Value>],
    nullable: &[bool],
    r: &std::ops::Range<usize>,
) -> Vec<Cond> {
    let op = |dir: Dir| match dir {
        Dir::Asc => CmpOp::Gt,
        Dir::Desc => CmpOp::Lt,
    };
    if r.len() > 1 {
        let terms = order[r.clone()]
            .iter()
            .zip(&after[r.clone()])
            .filter_map(|(t, v)| v.clone().map(|v| (t.col.clone(), v)))
            .collect();
        return vec![Cond::Row {
            terms,
            op: op(order[r.start].dir),
        }];
    }
    let (term, null) = (&order[r.start], nullable[r.start]);
    let Some(v) = &after[r.start] else {
        return if term.nulls_first {
            vec![Cond::IsNull {
                col: term.col.clone(),
                negated: true,
            }]
        } else {
            Vec::new()
        };
    };
    let past = Cond::Cmp {
        col: term.col.clone(),
        op: op(term.dir),
        value: v.clone(),
    };
    if null && !term.nulls_first {
        let nulls = Cond::IsNull {
            col: term.col.clone(),
            negated: false,
        };
        return vec![past, nulls];
    }
    vec![past]
}

/// `branch` among the rows whose first `upto` terms equal the cursor's values.
fn prefixed(order: &[OrderBy], after: &[Option<Value>], upto: usize, branch: Cond) -> Cond {
    if upto == 0 {
        return branch;
    }
    let mut all: Vec<Cond> = order[..upto]
        .iter()
        .zip(&after[..upto])
        .map(|(t, v)| same(&t.col, v.as_ref()))
        .collect();
    all.push(branch);
    Cond::And(all)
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
        // Mixed directions (a row comparison has one): the nested form, bounded by the lead.
        for (dir, bound, past, id_dir, id_past) in [
            (Dir::Asc, CmpOp::Ge, CmpOp::Gt, Dir::Desc, CmpOp::Lt),
            (Dir::Desc, CmpOp::Le, CmpOp::Lt, Dir::Asc, CmpOp::Gt),
        ] {
            let order = [term("n", dir), term("id", id_dir)];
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
                        Cond::And(vec![cmp("n", CmpOp::Eq, 3), cmp("id", id_past, 9)]),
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
            keyset(&[t.clone()], &[Some(Value::Int(1))], &[true]),
            cmp("k", CmpOp::Gt, 1)
        );
        // After a null that sorts first, every value.
        assert_eq!(
            keyset(&[t], &[None], &[true]),
            Cond::IsNull {
                col: col("k"),
                negated: true
            }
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

    /// `c` on a row of the columns `a`, `b`, `c` and, when given, `id` (`None` a null) under SQL's
    /// three-valued logic: a comparison with a null is unknown (`None`), `AND` and `OR` are Kleene's.
    fn eval(c: &Cond, row: &[Option<i64>]) -> Option<bool> {
        let at = |col: &Col| match col.column.as_str() {
            "a" => row[0],
            "b" => row[1],
            "c" => row[2],
            "id" => row[3],
            other => panic!("no column {other}"),
        };
        match c {
            Cond::True => Some(true),
            Cond::False => Some(false),
            Cond::Cmp { col, op, value } => {
                let Value::Int(v) = value else {
                    panic!("ints only: {value:?}");
                };
                let x = at(col)?;
                Some(match op {
                    CmpOp::Eq => x == *v,
                    CmpOp::Ne => x != *v,
                    CmpOp::Lt => x < *v,
                    CmpOp::Le => x <= *v,
                    CmpOp::Gt => x > *v,
                    CmpOp::Ge => x >= *v,
                })
            }
            Cond::IsNull { col, negated } => Some(at(col).is_none() != *negated),
            // Kleene: a false part decides an AND (a true one an OR), else an unknown part leaves
            // it unknown.
            Cond::And(cs) | Cond::Or(cs) => {
                let decides = matches!(c, Cond::Or(_));
                let parts: Vec<Option<bool>> = cs.iter().map(|c| eval(c, row)).collect();
                if parts.contains(&Some(decides)) {
                    Some(decides)
                } else if parts.contains(&None) {
                    None
                } else {
                    Some(!decides)
                }
            }
            // SQL's row comparison: pair by pair, the first pair not equal decides; a null in a
            // pair it reaches leaves the whole comparison unknown; all pairs equal is equal.
            Cond::Row { terms, op } => {
                let mut decided = std::cmp::Ordering::Equal;
                for (col, value) in terms {
                    let Value::Int(v) = value else {
                        panic!("ints only: {value:?}");
                    };
                    let x = at(col)?;
                    decided = x.cmp(v);
                    if decided.is_ne() {
                        break;
                    }
                }
                Some(match op {
                    CmpOp::Eq => decided.is_eq(),
                    CmpOp::Ne => decided.is_ne(),
                    CmpOp::Lt => decided.is_lt(),
                    CmpOp::Le => decided.is_le(),
                    CmpOp::Gt => decided.is_gt(),
                    CmpOp::Ge => decided.is_ge(),
                })
            }
            other => panic!("keyset never writes {other:?}"),
        }
    }

    /// How `x` sorts against `y` under `term`: nulls last, or first with `nulls_first`, in both
    /// directions.
    fn sort(term: &OrderBy, x: Option<i64>, y: Option<i64>) -> std::cmp::Ordering {
        use std::cmp::Ordering::{Greater, Less};
        match (x, y) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => {
                if term.nulls_first {
                    Less
                } else {
                    Greater
                }
            }
            (Some(_), None) => {
                if term.nulls_first {
                    Greater
                } else {
                    Less
                }
            }
            (Some(x), Some(y)) => match term.dir {
                Dir::Asc => x.cmp(&y),
                Dir::Desc => y.cmp(&x),
            },
        }
    }

    #[test]
    fn every_row_strictly_after_the_cursor_and_no_other_for_every_mix() {
        let values = [None, Some(1), Some(2)];
        let mut checked = 0_u32;
        let mut row_forms = 0_u32;
        // Per term: the direction, nulls first or last, and whether the column may hold nulls.
        for mix in 0..512_u32 {
            let bit = |term: u32, k: u32| mix >> (term * 3 + k) & 1 == 1;
            let order: Vec<OrderBy> = ["a", "b", "c"]
                .iter()
                .zip(0..)
                .map(|(name, i)| OrderBy {
                    col: col(name),
                    dir: if bit(i, 0) { Dir::Desc } else { Dir::Asc },
                    nulls_first: bit(i, 1),
                })
                .collect();
            let nullable: Vec<bool> = (0..3).map(|i| bit(i, 2)).collect();
            // Every row of {null, 1, 2}^3, a column that never holds nulls only its values.
            let mut rows = Vec::new();
            for a in values {
                for b in values {
                    for c in values {
                        let row = [a, b, c];
                        if row.iter().zip(&nullable).all(|(v, &n)| n || v.is_some()) {
                            rows.push(row);
                        }
                    }
                }
            }
            for cursor in &rows {
                let after: Vec<Option<Value>> = cursor.iter().map(|v| v.map(Value::Int)).collect();
                let k = keyset(&order, &after, &nullable);
                row_forms += u32::from(matches!(k, Cond::Row { .. }));
                for row in &rows {
                    let later = order
                        .iter()
                        .zip(row.iter().zip(cursor))
                        .map(|(t, (x, y))| sort(t, *x, *y))
                        .find(|o| o.is_ne())
                        == Some(std::cmp::Ordering::Greater);
                    // A filter keeps a row only when its condition is true: unknown is left out.
                    assert_eq!(
                        eval(&k, row) == Some(true),
                        later,
                        "order {order:?} nullable {nullable:?} cursor {cursor:?} row {row:?}: {k:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 100_000, "{checked}");
        // Both directions of every never-null mix with one direction take the row form (8 of the
        // nulls-first settings each, 8 cursors each).
        assert_eq!(row_forms, 2 * 8 * 8, "row forms");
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

    fn row(op: CmpOp, terms: &[(&str, i64)]) -> Cond {
        Cond::Row {
            terms: terms
                .iter()
                .map(|(c, v)| (col(c), Value::Int(*v)))
                .collect(),
            op,
        }
    }

    #[test]
    fn one_direction_without_nulls_is_one_row_comparison() {
        let v = [
            Some(Value::Int(1)),
            Some(Value::Int(2)),
            Some(Value::Int(3)),
            Some(Value::Int(4)),
        ];
        for (dir, op) in [(Dir::Asc, CmpOp::Gt), (Dir::Desc, CmpOp::Lt)] {
            let order = ["a", "b", "c", "id"].map(|c| term(c, dir));
            assert_eq!(
                keyset(&order, &v, &[false; 4]),
                row(op, &[("a", 1), ("b", 2), ("c", 3), ("id", 4)]),
                "{dir:?}"
            );
            // Nulls first or last says nothing about columns that hold none.
            let first = order.clone().map(|mut t| {
                t.nulls_first = true;
                t
            });
            assert_eq!(
                keyset(&first, &v, &[false; 4]),
                keyset(&order, &v, &[false; 4])
            );
        }
        // Rendered: the columns in order against one parameter each, beside the tenant.
        let order = [term("n", Dir::Desc), term("id", Dir::Desc)];
        let select = crate::query::Select {
            tenant: crate::query::TenantId(1),
            from: crate::query::TableRef {
                table: Ident::new("demo_row").unwrap_or_else(|e| panic!("{e}")),
                alias: Ident::new("t0").unwrap_or_else(|e| panic!("{e}")),
            },
            columns: vec![col("id")],
            filter: keyset(&order, &v[..2], &[false, false]),
            order: order.to_vec(),
            limit: Some(10),
            offset: None,
        };
        let st = crate::render::scoped_select(&select).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            st.sql
                .contains(r#"AND ("t0"."n", "t0"."id") < ($2::int8, $3::int8) ORDER BY"#),
            "{}",
            st.sql
        );
    }

    #[test]
    fn mixed_directions_a_nullable_term_or_a_null_value_keep_the_nested_form() {
        let v = [Some(Value::Int(1)), Some(Value::Int(2))];
        let asc = [term("a", Dir::Asc), term("id", Dir::Asc)];
        let nested = |past: CmpOp, nullable: bool| {
            let lead = if nullable {
                Cond::Or(vec![cmp("a", past, 1), null("a")])
            } else {
                cmp("a", past, 1)
            };
            Cond::Or(vec![
                lead,
                Cond::And(vec![cmp("a", CmpOp::Eq, 1), cmp("id", CmpOp::Gt, 2)]),
            ])
        };
        // A nullable term, leading or not.
        assert_eq!(keyset(&asc, &v, &[true, false]), nested(CmpOp::Gt, true));
        assert!(!matches!(
            keyset(&asc, &v, &[false, true]),
            Cond::Row { .. }
        ));
        // Mixed directions: the compiler's `id ASC` after a descending term.
        let mixed = [term("a", Dir::Desc), term("id", Dir::Asc)];
        assert_eq!(
            keyset(&mixed, &v, &[false, false]),
            Cond::And(vec![cmp("a", CmpOp::Le, 1), nested(CmpOp::Lt, false)])
        );
        // A null value for a column said to hold none (a made-up cursor): nothing is after it in
        // its own term, as before, never a row comparison with a null.
        assert_eq!(
            keyset(&asc, &[None, Some(Value::Int(2))], &[false, false]),
            Cond::And(vec![null("a"), cmp("id", CmpOp::Gt, 2)])
        );
        // One term stays a plain comparison.
        assert_eq!(
            keyset(&[term("id", Dir::Desc)], &[Some(Value::Int(7))], &[false]),
            cmp("id", CmpOp::Lt, 7)
        );
    }

    #[test]
    fn after_a_null_sorting_first_comes_every_value_even_in_a_column_said_to_hold_none() {
        // `x DESC NULLS FIRST, id DESC NULLS FIRST` with `x` read as required, after a row whose
        // `x` is null: the rows with a value follow it, never only the nulls with a lower id.
        let mut x = term("x", Dir::Desc);
        x.nulls_first = true;
        let mut id = term("id", Dir::Desc);
        id.nulls_first = true;
        assert_eq!(
            keyset(&[x, id], &[None, Some(Value::Int(9))], &[false, false]),
            Cond::Or(vec![
                Cond::IsNull {
                    col: col("x"),
                    negated: true
                },
                Cond::And(vec![null("x"), cmp("id", CmpOp::Lt, 9)]),
            ])
        );
    }

    // ── Keyset pages split by runs ──

    /// A small deterministic generator (xorshift), so the cases are the same on every run.
    struct Draw(u64);

    impl Draw {
        fn next(&mut self, below: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % below as u64).unwrap_or(0)
        }
    }

    /// The rows `c` keeps among `rows` (true, never unknown), in the order of `order`.
    fn kept(c: &Cond, rows: &[[Option<i64>; 4]], order: &[OrderBy]) -> Vec<i64> {
        let mut out: Vec<&[Option<i64>; 4]> = rows
            .iter()
            .filter(|r| eval(c, &r[..]) == Some(true))
            .collect();
        out.sort_by(|x, y| full(order, x, y));
        out.iter().filter_map(|r| r[3]).collect()
    }

    /// The place of `t`'s column in a row of `a`, `b`, `c`, `id`.
    fn index(t: &OrderBy) -> usize {
        match t.col.column.as_str() {
            "a" => 0,
            "b" => 1,
            "c" => 2,
            _ => 3,
        }
    }

    /// How row `x` sorts against row `y` under `order` (columns `a`, `b`, `c`, `id`).
    fn full(order: &[OrderBy], x: &[Option<i64>; 4], y: &[Option<i64>; 4]) -> std::cmp::Ordering {
        order
            .iter()
            .map(|t| sort(t, x[index(t)], y[index(t)]))
            .find(|o| o.is_ne())
            .unwrap_or(std::cmp::Ordering::Equal)
    }

    /// Every order of up to three terms over `a`, `b`, `c` (each direction, nullable or not, nulls
    /// last or first) then `id` by the compiler's rule (descending after an all-descending order),
    /// with random cursors over small domains with ties and nulls, a null value on a column said to
    /// hold none among them, every boundary `held` and budgets from 1 up: the branches each keep
    /// rows of their own, and concatenated in order they are exactly the rows of the nested
    /// condition in the full sort, which, where the data holds no null a column is said not to, are
    /// the rows after the cursor.
    #[test]
    fn the_branches_in_order_are_the_rows_after_the_cursor() {
        let mut draw = Draw(0x9e37_79b9_7f4a_7c15);
        let mut tally = Tally::default();
        for (order, nullable) in split_orders() {
            let (every, conforming) = split_rows(&order, &nullable);
            for _ in 0..6 {
                let mut cursor: Vec<Option<Value>> = order[..order.len() - 1]
                    .iter()
                    .map(|_| DOMAIN[draw.next(DOMAIN.len())].map(Value::Int))
                    .collect();
                let id = i64::try_from(draw.next(every.len() + 1)).unwrap_or(0);
                cursor.push(Some(Value::Int(id)));
                check_split(
                    &order,
                    &nullable,
                    &cursor,
                    (&every, &conforming),
                    &mut tally,
                );
            }
        }
        assert!(tally.cases > 100_000, "{}", tally.cases);
        assert!(tally.split > 5_000, "{}", tally.split);
        // Three nullable terms with values: two branches each, then `id`.
        assert_eq!(tally.widest, 7);
    }

    /// Rows hold {null, 0, 1}; cursors also 2, past every row.
    const DOMAIN: [Option<i64>; 4] = [None, Some(0), Some(1), Some(2)];

    /// What the property test checked.
    #[derive(Default)]
    struct Tally {
        cases: u32,
        split: u32,
        widest: usize,
    }

    /// Every order of up to three terms over `a`, `b`, `c` (each direction, nullable or not, nulls
    /// last or first), then `id` by the compiler's rule, with each term's nullability.
    fn split_orders() -> Vec<(Vec<OrderBy>, Vec<bool>)> {
        let mut out = Vec::new();
        for terms in 0..=3_u32 {
            for mix in 0..8_u32.pow(terms) {
                let bit = |i: u32, k: u32| (mix >> (i * 3 + k)) & 1 == 1;
                let mut order: Vec<OrderBy> = ["a", "b", "c"][..terms as usize]
                    .iter()
                    .zip(0..)
                    .map(|(name, i)| OrderBy {
                        col: col(name),
                        dir: if bit(i, 0) { Dir::Desc } else { Dir::Asc },
                        nulls_first: bit(i, 1),
                    })
                    .collect();
                let mut nullable: Vec<bool> = (0..terms).map(|i| bit(i, 2)).collect();
                let desc = terms > 0 && order.iter().all(|t| t.dir == Dir::Desc);
                order.push(OrderBy {
                    col: col("id"),
                    dir: if desc { Dir::Desc } else { Dir::Asc },
                    nulls_first: desc && !nullable.contains(&true),
                });
                nullable.push(false);
                out.push((order, nullable));
            }
        }
        out
    }

    /// Every combination of `a`, `b`, `c` over {null, 0, 1} twice (ties), each with its own `id`;
    /// and those where no column said to hold no nulls has one.
    fn split_rows(order: &[OrderBy], nullable: &[bool]) -> (Vec<Row4>, Vec<Row4>) {
        let mut every: Vec<Row4> = Vec::new();
        for a in &DOMAIN[..3] {
            for b in &DOMAIN[..3] {
                for c in &DOMAIN[..3] {
                    for _ in 0..2 {
                        let id = i64::try_from(every.len()).unwrap_or(0);
                        every.push([*a, *b, *c, Some(id)]);
                    }
                }
            }
        }
        let conforming = every
            .iter()
            .filter(|r| {
                order
                    .iter()
                    .zip(nullable)
                    .all(|(t, &n)| n || r[index(t)].is_some())
            })
            .copied()
            .collect();
        (every, conforming)
    }

    type Row4 = [Option<i64>; 4];

    /// The split of one cursor at every boundary and budget against the nested condition's rows
    /// (all of them) and the rows after the cursor (where the data keeps every column's nullability).
    fn check_split(
        order: &[OrderBy],
        nullable: &[bool],
        cursor: &[Option<Value>],
        (every, conforming): (&[Row4], &[Row4]),
        tally: &mut Tally,
    ) {
        let mut point = [None; 4];
        for (t, v) in order.iter().zip(cursor) {
            point[index(t)] = match v {
                Some(Value::Int(n)) => Some(*n),
                _ => None,
            };
        }
        let nested = keyset(order, cursor, nullable);
        let mut later: Vec<&Row4> = conforming
            .iter()
            .filter(|r| full(order, r, &point).is_gt())
            .collect();
        later.sort_by(|x, y| full(order, x, y));
        let after: Vec<i64> = later.iter().filter_map(|r| r[3]).collect();
        assert_eq!(kept(&nested, conforming, order), after, "nested");
        let truths = [(every, kept(&nested, every, order)), (conforming, after)];
        // Each distinct set of branches is checked against the rows once.
        let mut seen: Vec<Vec<Cond>> = Vec::new();
        for held in 0..=order.len() {
            for budget in [1, 2, 3, 4, 5, 7, 61] {
                let k = split(order, cursor, nullable, held, budget);
                tally.cases += 1;
                assert_eq!(k.nested, nested);
                assert!(
                    (1..=budget).contains(&k.branches.len()),
                    "{} branches over {budget}",
                    k.branches.len()
                );
                if budget == 1 || held == 0 {
                    assert_eq!(k.branches, vec![nested.clone()]);
                }
                if seen.contains(&k.branches) {
                    continue;
                }
                seen.push(k.branches.clone());
                tally.split += u32::from(k.branches.len() > 1);
                tally.widest = tally.widest.max(k.branches.len());
                for (rows, truth) in &truths {
                    let joined: Vec<i64> = k
                        .branches
                        .iter()
                        .flat_map(|b| kept(b, rows, order))
                        .collect();
                    assert_eq!(
                        &joined, truth,
                        "order {order:?} nullable {nullable:?} cursor {cursor:?} held {held} \
                         budget {budget}: {:?}",
                        k.branches
                    );
                }
            }
        }
    }

    #[test]
    fn a_cursor_with_nothing_after_it_is_one_false_branch() {
        // A null `id` sorted last (never a real row's): no run has anything after it, and the
        // split is the nested form's `false`, never an empty set of branches.
        let order = [
            OrderBy {
                col: col("a"),
                dir: Dir::Asc,
                nulls_first: false,
            },
            OrderBy {
                col: col("id"),
                dir: Dir::Asc,
                nulls_first: false,
            },
        ];
        let k = split(&order, &[None, None], &[true, false], 2, 9);
        assert_eq!(k.nested, Cond::False);
        assert_eq!(k.branches, vec![Cond::False]);
        // A length mismatch is `false` too, one branch.
        let k = split(&order, &[None], &[true, false], 2, 9);
        assert_eq!((k.nested, k.branches), (Cond::False, vec![Cond::False]));
    }
}
