//! [`InsertLinks`] to SQL: the links of many source records of one `ref_many` field added in one
//! statement per [`MAX_LINK_PAIRS`] pairs (CLAUDE.md rule 17: one statement per model and field, not
//! one per record):
//!
//! ```text
//! INSERT INTO "link" ("tenant_id", "source", "target")
//! SELECT $1::int8, "zn$l"."s", "zn$l"."t" FROM unnest($2::int8[], $3::int8[]) AS "zn$l" ("s", "t")
//! ```
//!
//! Two array parameters whatever the number of pairs, so the wire protocol's 65,535 parameters never
//! limit a write and the text is the same for every call. The pairs are bound in (source, target)
//! order, so in practice two writes adding overlapping links probe the primary key in the same order
//! (SQL promises no order for `unnest` rows; nothing relies on it for correctness). Every pair is
//! added, never cut: above [`MAX_LINK_PAIRS`] the pairs go in further statements of the same
//! transaction (a bound per statement, no cap on data, rule 18).

use super::writer::{TENANT, Writer};
use crate::db::Tx;
use crate::error::{DbError, RenderError};
use crate::param::id_array_text;
use crate::query::{InsertLinks, Statement, Value};

/// Most pairs one link insert carries: its two arrays stay below about 400 KB of parameter text
/// with 19-digit ids. More pairs go in further statements, never refused.
pub const MAX_LINK_PAIRS: usize = 10_000;

/// The statements of an [`InsertLinks`]: one per [`MAX_LINK_PAIRS`] pairs, in (source, target)
/// order.
///
/// # Errors
/// `ZN-S302` no pairs.
pub fn insert_links(q: &InsertLinks) -> Result<Vec<Statement>, RenderError> {
    if q.pairs.is_empty() {
        return Err(RenderError::Empty("insert link pairs"));
    }
    let mut pairs = q.pairs.clone();
    pairs.sort_unstable();
    pairs
        .chunks(MAX_LINK_PAIRS)
        .map(|chunk| statement(q, chunk))
        .collect()
}

fn statement(q: &InsertLinks, pairs: &[(i64, i64)]) -> Result<Statement, RenderError> {
    let sources: Vec<i64> = pairs.iter().map(|(s, _)| *s).collect();
    let targets: Vec<i64> = pairs.iter().map(|(_, t)| *t).collect();
    let mut w = Writer::new(q.tenant.0);
    w.push("INSERT INTO ");
    w.ident(&q.table);
    w.push(" (\"tenant_id\", ");
    w.ident(&q.source);
    w.push(", ");
    w.ident(&q.target);
    w.push(") SELECT ");
    w.push(TENANT);
    w.push(", \"zn$l\".\"s\", \"zn$l\".\"t\" FROM unnest(");
    w.bound(Value::Text(id_array_text(&sources)), "int8", "[], ");
    w.bound(Value::Text(id_array_text(&targets)), "int8", "[])");
    w.push(" AS \"zn$l\" (\"s\", \"t\")");
    w.finish()
}

impl Tx {
    /// Runs an [`InsertLinks`] ([`insert_links`]): one statement per [`MAX_LINK_PAIRS`] pairs, in
    /// this transaction; returns how many links it added.
    ///
    /// # Errors
    /// As [`Tx::select`] (a link already held is `23505`).
    pub async fn insert_links(&self, q: &InsertLinks) -> Result<u64, DbError> {
        let mut added = 0;
        for statement in insert_links(q)? {
            added += self.count(q.tenant, Ok(statement)).await?;
        }
        Ok(added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ident;
    use crate::query::TenantId;

    fn id(name: &str) -> Ident {
        Ident::new(name).unwrap_or_else(|e| panic!("{e}"))
    }

    fn q(pairs: Vec<(i64, i64)>) -> InsertLinks {
        InsertLinks {
            tenant: TenantId(7),
            table: id("demo_item__tags"),
            source: id("source"),
            target: id("target"),
            pairs,
        }
    }

    #[test]
    fn one_statement_with_two_arrays_in_pair_order() -> Result<(), RenderError> {
        let all = insert_links(&q(vec![(4, 9), (3, 2), (4, 1)]))?;
        assert_eq!(all.len(), 1);
        let s = &all[0];
        assert_eq!(
            s.sql,
            "INSERT INTO \"demo_item__tags\" (\"tenant_id\", \"source\", \"target\") SELECT \
             $1::int8, \"zn$l\".\"s\", \"zn$l\".\"t\" FROM unnest($2::int8[], $3::int8[]) AS \
             \"zn$l\" (\"s\", \"t\")"
        );
        assert_eq!(
            s.params,
            vec![
                Some(Value::Int(7)),
                Some(Value::Text("{3,4,4}".into())),
                Some(Value::Text("{2,1,9}".into())),
            ]
        );
        Ok(())
    }

    #[test]
    fn the_same_text_up_to_the_bound_and_one_statement_more_past_it() -> Result<(), RenderError> {
        let n = i64::try_from(MAX_LINK_PAIRS).unwrap_or(0);
        let at: Vec<(i64, i64)> = (1..=n).map(|t| (1, t)).collect();
        let one = insert_links(&q(at.clone()))?;
        assert_eq!(one.len(), 1);
        let small = insert_links(&q(vec![(1, 1)]))?;
        assert_eq!(one[0].sql, small[0].sql);
        let mut past = at;
        past.push((2, 1));
        let split = insert_links(&q(past))?;
        assert_eq!(split.len(), 2);
        assert_eq!(split[1].sql, small[0].sql);
        assert_eq!(split[1].params[1], Some(Value::Text("{2}".into())));
        Ok(())
    }

    #[test]
    fn no_pairs_is_refused() {
        assert_eq!(
            insert_links(&q(Vec::new())),
            Err(RenderError::Empty("insert link pairs"))
        );
    }
}
