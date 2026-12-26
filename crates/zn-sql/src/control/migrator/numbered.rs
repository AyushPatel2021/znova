//! A numbered field's unique index that its rows refuse (docs/decisions.md 7.17 part 4, #573): a
//! field installed numbered before the planner built that index may hold a number twice, and the
//! concurrent build then fails with `23505` and leaves an `INVALID` index behind. The install run
//! drops that index ([`Migrator::apply_op`] of a `DROP INDEX CONCURRENTLY`) and counts the numbers
//! held more than once with [`Migrator::numbered_duplicates`], so its refusal names the field and
//! how many, never a value; the run logs each tenant whose rows repeat numbers with its count.
//!
//! The count is read tenant by tenant, each under its own row-level security (FORCE applies to the
//! owner too), as the audit anchors are (`audit.rs`): a page of [`AUDIT_TENANT_PAGE`] tenant ids by
//! id, then one statement per tenant in one simple-protocol round trip, each bounded by the run's
//! statement limit. Every tenant's read goes through its tenant-led primary key, so the pages
//! together read the table about once. It runs only after a build failed, never on the normal path.

use std::fmt::Write as _;

use super::Migrator;
use super::audit::AUDIT_TENANT_PAGE;
use crate::control::TENANT_TABLE;
use crate::ddl::{IndexFilter, PartialIndex, TENANT_COLUMN};
use crate::error::DbError;
use crate::meter;
use crate::partition::StatementLimit;

/// The numbers `index` would refuse, counted in each tenant of `ids` under its own setting: one
/// transaction per tenant. `None` when `index` is not a numbered field's. Tenant ids are integers and
/// names are identifiers, so writing them into the text injects nothing.
fn counts_batch(index: &PartialIndex, ids: &[i64]) -> Option<String> {
    let IndexFilter::Numbered { column } = &index.filter else {
        return None;
    };
    let table = &index.index.table;
    let group: Vec<String> = index
        .index
        .columns
        .iter()
        .map(ToString::to_string)
        .collect();
    let group = group.join(", ");
    let mut out = String::new();
    for id in ids {
        // Two columns, so the count is told from `set_config`'s one.
        let _ = write!(
            out,
            "BEGIN; SELECT pg_catalog.set_config('zn.tenant_id', '{id}', true); \
             SELECT {id}, count(*) FROM (SELECT 1 FROM {table} WHERE \"{TENANT_COLUMN}\" = {id} \
             AND {column} IS NOT NULL GROUP BY {group} HAVING count(*) > 1) AS d; COMMIT; "
        );
    }
    Some(out)
}

/// The run's statement timeout for the session, then one page of tenant ids after `after`, by id.
fn ids_page(after: i64, statement: StatementLimit) -> String {
    format!(
        "SET statement_timeout = {}; SELECT id FROM {TENANT_TABLE} WHERE id > {after} ORDER BY id \
         LIMIT {AUDIT_TENANT_PAGE}",
        statement.millis()
    )
}

impl Migrator {
    /// The tenants whose rows hold numbers more than once under `index`, a numbered field's unique
    /// index (`(tenant_id, scope columns..., column)`, nulls equal, unnumbered rows left out, as the
    /// index compares them), each with how many numbers, by tenant id; the others are left out. Two round trips per [`AUDIT_TENANT_PAGE`] tenants;
    /// O(tenants) only here, after a failed build, never per request. Each statement runs under
    /// `statement` (`ZN_PARTITION_STATEMENT_MS`, the run's owner statement limit).
    ///
    /// # Errors
    /// `ZN-S321` (`57014` past the timeout), `ZN-S320`; `ZN-S322` when `index` is not a numbered
    /// field's or a count comes back of another shape.
    pub async fn numbered_duplicates(
        &self,
        index: &PartialIndex,
        statement: StatementLimit,
    ) -> Result<Vec<(i64, u64)>, DbError> {
        if counts_batch(index, &[]).is_none() {
            return Err(DbError::Decode(
                "duplicates are counted only for a numbered field's unique index".to_owned(),
            ));
        }
        let counted = self.count_pages(index, statement).await;
        // Also after a failure: a statement past its timeout left its tenant's transaction open
        // and aborted, and the session's timeout set.
        let _sent = meter::send(2);
        let restored = self
            .client
            .batch_execute("ROLLBACK; SET statement_timeout = 0")
            .await;
        let repeated = counted?;
        restored?;
        Ok(repeated)
    }

    async fn count_pages(
        &self,
        index: &PartialIndex,
        statement: StatementLimit,
    ) -> Result<Vec<(i64, u64)>, DbError> {
        let mut after = 0_i64;
        let mut repeated = Vec::new();
        loop {
            let listed = {
                let _sent = meter::send(2);
                self.client
                    .simple_query(&ids_page(after, statement))
                    .await?
            };
            let mut ids = Vec::new();
            for message in listed {
                if let tokio_postgres::SimpleQueryMessage::Row(row) = message {
                    let id = row.get(0).and_then(|id| id.parse().ok()).ok_or_else(|| {
                        DbError::Decode("a tenant id came back of another shape".to_owned())
                    })?;
                    ids.push(id);
                }
            }
            let Some(batch) = counts_batch(index, &ids).filter(|_| !ids.is_empty()) else {
                return Ok(repeated);
            };
            let statements = u32::try_from(ids.len().saturating_mul(4)).unwrap_or(u32::MAX);
            let answers = {
                let _sent = meter::send(statements);
                self.client.simple_query(&batch).await?
            };
            for message in answers {
                let tokio_postgres::SimpleQueryMessage::Row(row) = message else {
                    continue;
                };
                if row.len() != 2 {
                    continue;
                }
                let shape =
                    || DbError::Decode("a duplicate count came back of another shape".to_owned());
                let tenant: i64 = row.get(0).and_then(|t| t.parse().ok()).ok_or_else(shape)?;
                let count: u64 = row.get(1).and_then(|c| c.parse().ok()).ok_or_else(shape)?;
                if count > 0 {
                    repeated.push((tenant, count));
                }
            }
            match ids.last() {
                Some(last) if ids.len() == AUDIT_TENANT_PAGE => after = *last,
                _ => return Ok(repeated),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddl::Index;
    use crate::ddl::Literal;
    use crate::ident::Ident;

    fn id(s: &str) -> Ident {
        Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
    }

    fn numbered() -> PartialIndex {
        PartialIndex {
            index: Index {
                name: id("doc__number__uq"),
                table: id("doc"),
                columns: vec![id("tenant_id"), id("company"), id("number")],
                unique: true,
                desc_nulls_last: vec![],
            },
            filter: IndexFilter::Numbered {
                column: id("number"),
            },
        }
    }

    #[test]
    fn each_tenant_counts_its_numbers_held_twice_under_its_own_setting() {
        let batch = counts_batch(&numbered(), &[3, 9]).unwrap_or_default();
        assert_eq!(
            batch,
            "BEGIN; SELECT pg_catalog.set_config('zn.tenant_id', '3', true); \
             SELECT 3, count(*) FROM (SELECT 1 FROM \"doc\" WHERE \"tenant_id\" = 3 \
             AND \"number\" IS NOT NULL GROUP BY \"tenant_id\", \"company\", \"number\" \
             HAVING count(*) > 1) AS d; COMMIT; \
             BEGIN; SELECT pg_catalog.set_config('zn.tenant_id', '9', true); \
             SELECT 9, count(*) FROM (SELECT 1 FROM \"doc\" WHERE \"tenant_id\" = 9 \
             AND \"number\" IS NOT NULL GROUP BY \"tenant_id\", \"company\", \"number\" \
             HAVING count(*) > 1) AS d; COMMIT; "
        );
    }

    #[test]
    fn only_a_numbered_fields_index_is_counted() {
        let mut other = numbered();
        other.filter = IndexFilter::Equals {
            column: id("state"),
            value: Literal::Int(1),
        };
        assert_eq!(counts_batch(&other, &[1]), None);
    }

    #[test]
    fn a_page_of_ids_runs_under_the_statement_limit() {
        assert_eq!(
            ids_page(500, StatementLimit::DEFAULT),
            format!(
                "SET statement_timeout = 60000; SELECT id FROM {TENANT_TABLE} WHERE id > 500 \
                 ORDER BY id LIMIT {AUDIT_TENANT_PAGE}"
            )
        );
    }
}
