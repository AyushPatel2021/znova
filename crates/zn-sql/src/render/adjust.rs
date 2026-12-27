//! [`Adjust`] to SQL: a stored sum moved by the deltas of its owners (docs/decisions.md 4 "Delta
//! recompute"), one statement per [`MAX_ADJUST_OWNERS`] owners:
//!
//! ```text
//! UPDATE "t" AS "zn$a" SET "c" = coalesce("zn$a"."c", 0) + "zn$d"."delta"
//! FROM unnest($2::int8[], $3::numeric[]) AS "zn$d" ("id", "delta")
//! WHERE "zn$a"."tenant_id" = $1::int8 AND "zn$a"."id" = "zn$d"."id" AND "zn$d"."delta" <> 0
//! RETURNING "zn$a"."id"
//! ```
//!
//! Two array parameters whatever the number of owners, so the text is the same for every call and
//! the statement prepares once. Owners go in id order (the arrays are sorted), so the per-owner
//! primary key probes lock rows in the same order in every adjust and two overlapping adjusts wait
//! on each other instead of deadlocking; a deadlock that still happens (another statement locking
//! the same rows in another order) is retried by the write path like any other. Every owner is
//! adjusted, never cut: above [`MAX_ADJUST_OWNERS`] the
//! owners go in several statements of the same transaction (CLAUDE.md rule 18, a bound per statement,
//! no cap on data). An owner listed twice would be updated once with one of its deltas (an `UPDATE ...
//! FROM` joins each target row to one source row), so it is refused instead. A value past the
//! column's precision raises `22003` like every write (`ZN-H409` at the write path).
//!
//! With [`Adjust::currencies`] (a sum of children's money into money, docs/decisions.md 7.20 part
//! 5), a third array carries each owner's children's currency, and an owner in another currency
//! raises `ZNM02` in the same statement, a zero delta too:
//!
//! ```text
//! UPDATE "t" AS "zn$a" SET "c" = CASE WHEN zn_money_mixed(("zn$d"."currency" <> "zn$a"."<cur>")
//!   IS TRUE, "zn$a"."id", 0) = 0 THEN coalesce("zn$a"."c", 0) + "zn$d"."delta" END
//! FROM unnest($2::int8[], $3::numeric[], $4::int8[]) AS "zn$d" ("id", "delta", "currency")
//! WHERE ... AND ("zn$d"."delta" <> 0 OR ("zn$d"."currency" <> "zn$a"."<cur>") IS TRUE)
//! ```
//!
//! The row a mix picks passes the `WHERE` whatever its delta, so its `SET` runs and raises; the
//! check sits in the `SET`, never beside the delta in the `WHERE`, whose order of evaluation
//! Postgres does not promise.

use super::writer::{TENANT, Writer};
use super::{RECOMPUTED, check_columns, returned_ids};
use crate::db::Tx;
use crate::error::{DbError, RenderError};
use crate::param::{array_text, id_array_text};
use crate::query::{Adjust, AdjustMix, Statement, Stored, Value};

/// Most owners one adjust statement carries: its two arrays stay below about 1 MB of parameter
/// text with 40-digit deltas, and one statement's row locks stay a bounded batch. More owners go in
/// further statements, never refused.
pub const MAX_ADJUST_OWNERS: usize = 10_000;

/// The statements of an [`Adjust`]: one per [`MAX_ADJUST_OWNERS`] owners, in order.
///
/// # Errors
/// `ZN-S302` no owners, `ZN-S303` not one delta (or currency) per owner, `ZN-S305` a system column
/// (also as the owner's currency column), `ZN-S310` an
/// owner twice, `ZN-S313` a delta that is not a canonical decimal, `ZN-S312` a delta with more
/// decimals than a `Fixed` column keeps (or a column of precision 0); all checked over every owner
/// before any statement is rendered.
pub fn adjust(q: &Adjust) -> Result<Vec<Statement>, RenderError> {
    if q.owners.is_empty() {
        return Err(RenderError::Empty("adjust owners"));
    }
    if q.deltas.len() != q.owners.len() {
        return Err(RenderError::RowWidth {
            row: 0,
            expected: q.owners.len(),
            got: q.deltas.len(),
        });
    }
    check_columns(std::slice::from_ref(&q.column))?;
    if let Some(mix) = &q.currencies {
        if mix.of.len() != q.owners.len() {
            return Err(RenderError::RowWidth {
                row: 0,
                expected: q.owners.len(),
                got: mix.of.len(),
            });
        }
        check_columns(std::slice::from_ref(&mix.owner))?;
    }
    if !q.deltas.iter().all(|d| canonical(d)) {
        return Err(RenderError::MalformedDecimal);
    }
    let misuse = |why| RenderError::ComputedMisuse {
        column: q.column.as_str().to_owned(),
        why,
    };
    match q.stored {
        Stored::Fixed { precision: 0, .. } => {
            return Err(misuse("is declared with numeric precision 0"));
        }
        Stored::Fixed { scale, .. }
            if q.deltas.iter().any(|d| decimals(d) > usize::from(scale)) =>
        {
            return Err(misuse("gets a delta with more decimals than it keeps"));
        }
        Stored::Fixed { .. } | Stored::Exact => {}
    }
    let currency = |i: usize| q.currencies.as_ref().and_then(|m| m.of[i]);
    let mut pairs: Vec<(i64, &String, Option<i64>)> = q
        .owners
        .iter()
        .copied()
        .zip(&q.deltas)
        .enumerate()
        .map(|(i, (id, d))| (id, d, currency(i)))
        .collect();
    pairs.sort_unstable_by_key(|(id, _, _)| *id);
    if let Some(twice) = pairs.windows(2).find(|w| w[0].0 == w[1].0) {
        return Err(RenderError::DuplicateId(twice[0].0));
    }
    pairs
        .chunks(MAX_ADJUST_OWNERS)
        .map(|chunk| {
            let owners: Vec<i64> = chunk.iter().map(|(id, _, _)| *id).collect();
            let deltas: Vec<&String> = chunk.iter().map(|(_, d, _)| *d).collect();
            let currencies: Vec<Option<i64>> = chunk.iter().map(|(_, _, c)| *c).collect();
            statement(q, &owners, &deltas, &currencies)
        })
        .collect()
}

/// Digits after the point of a canonical decimal.
fn decimals(d: &str) -> usize {
    d.split_once('.').map_or(0, |(_, f)| f.len())
}

fn statement(
    q: &Adjust,
    owners: &[i64],
    deltas: &[&String],
    currencies: &[Option<i64>],
) -> Result<Statement, RenderError> {
    let mut w = Writer::new(q.tenant.0);
    w.push("UPDATE ");
    w.ident(&q.table);
    w.push(" AS ");
    w.push(RECOMPUTED);
    w.push(" SET ");
    w.ident(&q.column);
    w.push(" = ");
    if let Some(mix) = &q.currencies {
        w.push("CASE WHEN ");
        w.push(crate::money::MIXED_FUNCTION);
        w.push("(");
        mixed(&mut w, mix);
        w.push(", ");
        w.push(RECOMPUTED);
        w.push(".\"id\", 0) = 0 THEN ");
    }
    w.push("coalesce(");
    w.push(RECOMPUTED);
    w.push(".");
    w.ident(&q.column);
    w.push(", 0) + \"zn$d\".\"delta\"");
    if q.currencies.is_some() {
        w.push(" END");
    }
    w.push(" FROM unnest(");
    w.bound(Value::Text(id_array_text(owners)), "int8", "[], ");
    let deltas: Vec<Value> = deltas
        .iter()
        .map(|d| Value::Decimal((*d).clone()))
        .collect();
    if q.currencies.is_some() {
        w.bound(Value::Text(array_text(&deltas)), "numeric", "[], ");
        w.bound(Value::Text(currency_array_text(currencies)), "int8", "[])");
        w.push(" AS \"zn$d\" (\"id\", \"delta\", \"currency\") WHERE ");
    } else {
        w.bound(Value::Text(array_text(&deltas)), "numeric", "[])");
        w.push(" AS \"zn$d\" (\"id\", \"delta\") WHERE ");
    }
    w.push(RECOMPUTED);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(RECOMPUTED);
    w.push(".\"id\" = \"zn$d\".\"id\" AND ");
    match &q.currencies {
        Some(mix) => {
            w.push("(\"zn$d\".\"delta\" <> 0 OR ");
            mixed(&mut w, mix);
            w.push(")");
        }
        None => w.push("\"zn$d\".\"delta\" <> 0"),
    }
    w.push(" RETURNING ");
    w.push(RECOMPUTED);
    w.push(".\"id\"");
    w.finish()
}

/// An `int8[]` literal of currency ids, `NULL` for none (`{7,NULL,9}`).
fn currency_array_text(of: &[Option<i64>]) -> String {
    let parts: Vec<String> = of
        .iter()
        .map(|c| c.map_or_else(|| "NULL".to_owned(), |id| id.to_string()))
        .collect();
    format!("{{{}}}", parts.join(","))
}

/// `("zn$d"."currency" <> "zn$a"."<owner currency>") IS TRUE`: the owner is in another currency
/// than its children's (a null on either side never mixes).
fn mixed(w: &mut Writer, mix: &AdjustMix) {
    w.push("(\"zn$d\".\"currency\" <> ");
    w.push(RECOMPUTED);
    w.push(".");
    w.ident(&mix.owner);
    w.push(") IS TRUE");
}

/// `-?(0|[1-9][0-9]*)(\.[0-9]+)?`. No digit limit: a delta is a sum of stored values, bounded by
/// `numeric` itself (`22003` past it).
fn canonical(x: &str) -> bool {
    let digits = x.strip_prefix('-').unwrap_or(x);
    let (int, frac) = match digits.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (digits, None),
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (int == "0" || (all_digits(int) && !int.starts_with('0'))) && frac.is_none_or(all_digits)
}

// Here while `waves` owns `db/tx.rs`, like `Tx::recompute` in `render.rs`.
impl Tx {
    /// Runs an [`Adjust`] ([`adjust`]): one statement per [`MAX_ADJUST_OWNERS`] owners, in this
    /// transaction; returns the ids of the rows it changed.
    ///
    /// # Errors
    /// As [`Tx::select`] (a value past the column's precision is `22003`); `ZN-S322` when a returned
    /// id is not an integer.
    pub async fn adjust(&self, q: &Adjust) -> Result<Vec<i64>, DbError> {
        let mut changed = Vec::new();
        for statement in adjust(q)? {
            changed.extend(returned_ids(&self.rows(q.tenant, Ok(statement)).await?)?);
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ident;
    use crate::query::TenantId;

    fn q(owners: Vec<i64>, deltas: &[&str]) -> Adjust {
        Adjust {
            tenant: TenantId(7),
            table: Ident::new("sales_order").unwrap_or_else(|e| panic!("{e}")),
            column: Ident::new("total").unwrap_or_else(|e| panic!("{e}")),
            stored: Stored::Exact,
            owners,
            deltas: deltas.iter().map(|d| (*d).to_owned()).collect(),
            currencies: None,
        }
    }

    #[test]
    fn one_statement_with_two_arrays() -> Result<(), RenderError> {
        let all = adjust(&q(vec![3, 1], &["1.50", "-0.25"]))?;
        assert_eq!(all.len(), 1);
        let s = &all[0];
        assert_eq!(
            s.sql,
            "UPDATE \"sales_order\" AS \"zn$a\" SET \"total\" = coalesce(\"zn$a\".\"total\", 0) + \
             \"zn$d\".\"delta\" FROM unnest($2::int8[], $3::numeric[]) AS \"zn$d\" (\"id\", \"delta\") \
             WHERE \"zn$a\".\"tenant_id\" = $1::int8 AND \"zn$a\".\"id\" = \"zn$d\".\"id\" AND \
             \"zn$d\".\"delta\" <> 0 RETURNING \"zn$a\".\"id\""
        );
        // In id order, each delta with its owner.
        assert_eq!(
            s.params,
            vec![
                Some(Value::Int(7)),
                Some(Value::Text("{1,3}".into())),
                Some(Value::Text("{\"-0.25\",\"1.50\"}".into())),
            ]
        );
        // The same text at the bound: one statement that prepares once; one owner more, two.
        let many: Vec<i64> = (1..=i64::try_from(MAX_ADJUST_OWNERS).unwrap_or(0)).collect();
        let deltas = vec!["1"; MAX_ADJUST_OWNERS];
        let at = adjust(&q(many.clone(), &deltas))?;
        assert_eq!(at.len(), 1);
        assert_eq!(at[0].sql, s.sql);
        let mut past = many;
        past.push(i64::try_from(MAX_ADJUST_OWNERS).unwrap_or(0) + 1);
        let mut deltas = deltas;
        deltas.push("2");
        let split = adjust(&q(past, &deltas))?;
        assert_eq!(split.len(), 2);
        assert_eq!(split[1].sql, s.sql);
        assert_eq!(
            split[1].params[1..],
            [
                Some(Value::Text(format!("{{{}}}", MAX_ADJUST_OWNERS + 1))),
                Some(Value::Text("{\"2\"}".into())),
            ]
        );
        Ok(())
    }

    #[test]
    fn misuse_is_refused_before_sending() {
        let code = |r: Result<Vec<Statement>, RenderError>| r.err().map(|e| e.code());
        assert_eq!(code(adjust(&q(vec![], &[]))), Some("ZN-S302"));
        assert_eq!(code(adjust(&q(vec![1, 2], &["1"]))), Some("ZN-S303"));
        assert_eq!(code(adjust(&q(vec![1, 1], &["1", "2"]))), Some("ZN-S310"));
        // An owner twice in different statements is refused too: checked over all owners first.
        let mut far: Vec<i64> = (1..=i64::try_from(MAX_ADJUST_OWNERS).unwrap_or(0)).collect();
        far.push(1);
        let ones = vec!["1"; far.len()];
        assert_eq!(code(adjust(&q(far, &ones))), Some("ZN-S310"));
        for bad in ["1e3", "01", ".5", "1.", "", "--1", "1,5", "NaN"] {
            assert_eq!(code(adjust(&q(vec![1], &[bad]))), Some("ZN-S313"), "{bad}");
        }
        let mut system = q(vec![1], &["1"]);
        system.column = Ident::new("id").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(code(adjust(&system)), Some("ZN-S305"));
        assert!(adjust(&q(vec![1], &["-0.001"])).is_ok());
        // A `numeric(14,2)` column: two decimals are fine, a third is refused, never rounded.
        let fixed = |delta: &str| Adjust {
            stored: Stored::Fixed {
                precision: 14,
                scale: 2,
            },
            ..q(vec![1], &[delta])
        };
        assert!(adjust(&fixed("0.01")).is_ok());
        assert!(adjust(&fixed("-12")).is_ok());
        assert_eq!(code(adjust(&fixed("0.005"))), Some("ZN-S312"));
        let zero = Adjust {
            stored: Stored::Fixed {
                precision: 0,
                scale: 0,
            },
            ..q(vec![1], &["1"])
        };
        assert_eq!(code(adjust(&zero)), Some("ZN-S312"));
        assert!(
            adjust(&q(
                vec![1],
                &["123456789012345678901234567890123456789012345.5"]
            ))
            .is_ok()
        );
    }

    // ── the currency check of a money sum (docs/decisions.md 7.20 part 5) ──

    fn mixed(owners: Vec<i64>, deltas: &[&str], of: Vec<Option<i64>>) -> Adjust {
        Adjust {
            currencies: Some(AdjustMix {
                owner: Ident::new("currency").unwrap_or_else(|e| panic!("{e}")),
                of,
            }),
            ..q(owners, deltas)
        }
    }

    #[test]
    fn a_money_sum_carries_each_deltas_currency() -> Result<(), RenderError> {
        let all = adjust(&mixed(
            vec![3, 1, 2],
            &["1", "0", "2"],
            vec![Some(9), None, Some(7)],
        ))?;
        assert_eq!(all.len(), 1);
        // A zero delta is written when its currency is another than its owner's, to raise.
        assert_eq!(
            all[0].sql,
            "UPDATE \"sales_order\" AS \"zn$a\" SET \"total\" = CASE WHEN zn_money_mixed((\"zn$d\".\
             \"currency\" <> \"zn$a\".\"currency\") IS TRUE, \"zn$a\".\"id\", 0) = 0 THEN \
             coalesce(\"zn$a\".\"total\", 0) + \"zn$d\".\"delta\" END FROM unnest($2::int8[], \
             $3::numeric[], $4::int8[]) AS \"zn$d\" (\"id\", \"delta\", \"currency\") WHERE \
             \"zn$a\".\"tenant_id\" = $1::int8 AND \"zn$a\".\"id\" = \"zn$d\".\"id\" AND \
             (\"zn$d\".\"delta\" <> 0 OR (\"zn$d\".\"currency\" <> \"zn$a\".\"currency\") IS TRUE) \
             RETURNING \"zn$a\".\"id\""
        );
        // In id order, each currency with its owner.
        assert_eq!(
            all[0].params[1..],
            [
                Some(Value::Text("{1,2,3}".into())),
                Some(Value::Text("{\"0\",\"2\",\"1\"}".into())),
                Some(Value::Text("{NULL,7,9}".into())),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_money_sum_without_a_currency_per_owner_is_refused() {
        let code = |r: Result<Vec<Statement>, RenderError>| r.err().map(|e| e.code());
        assert_eq!(
            code(adjust(&mixed(vec![1, 2], &["1", "2"], vec![Some(7)]))),
            Some("ZN-S303")
        );
        let mut system = mixed(vec![1], &["1"], vec![Some(7)]);
        if let Some(m) = system.currencies.as_mut() {
            m.owner = Ident::new("tenant_id").unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(code(adjust(&system)), Some("ZN-S305"));
    }
}
