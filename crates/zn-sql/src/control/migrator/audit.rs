//! The audit log's owner work (docs/decisions.md 7.7 slice 2): every tenant's head made by the
//! install run, and the anchors `zn maintain` writes. Both on the owner connection (rule 19: the
//! install executor and `zn maintain` are owner paths), each tenant under its own row-level
//! security (FORCE applies to the owner too), so no statement reads or writes two tenants' rows.
//!
//! - [`Migrator::audit_heads`]: a tenant's head is made with it, by the first install run that goes
//!   over it (the control role that creates the tenant holds no right on a tenant table), and the
//!   migration that creates the log made every existing tenant's. Idempotent.
//! - [`Migrator::audit_anchors`]: a page of tenants by id from the control table, then each one's
//!   head read under its own tenant setting, all in one simple-protocol round trip.
//! - [`Migrator::audit_drop_records`]: before retention drops a month of the log, each tenant with
//!   records in it gets a drop record naming its last dropped `seq` and hash, which the first kept
//!   record binds to (docs/decisions.md 7.7 "Drop records"). Each tenant's last record is read by
//!   one statement prepared once per run on its generic plan: planned per tenant, the read over
//!   every partition of the log spent about 7 ms planning to 0.7 ms running.

use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;

use tokio_postgres::types::Type;

use super::Migrator;
use crate::audit::{APPEND_FUNCTION, Anchor, Body, HEAD_TABLE, Kind, LOG_TABLE};
use crate::control::TENANT_TABLE;
use crate::error::DbError;
use crate::ident::Ident;
use crate::meter;
use crate::partition::{Month, StatementLimit};
use crate::query::TenantId;

/// How many tenants one statement of [`Migrator::audit_heads`] and one round trip of
/// [`Migrator::audit_anchors`] cover.
pub const AUDIT_TENANT_PAGE: usize = 500;

/// The run's statement timeout for the session, then one page of tenant ids after `after`, by id:
/// the simple-protocol text of one round trip (both numbers are integers, so writing them into the
/// text injects nothing).
fn tenant_page(after: i64, statement: StatementLimit) -> String {
    format!(
        "SET statement_timeout = {}; SELECT id FROM {TENANT_TABLE} WHERE id > {after} ORDER BY id \
         LIMIT {AUDIT_TENANT_PAGE}",
        statement.millis()
    )
}

/// The heads of the tenants of `ids` that have none: each made at the start of a chain (seq 0, 32
/// zero bytes) under that tenant's setting. Nothing when the log does not exist (a database whose
/// framework migrations stop before it, as in the executor's own tests).
fn heads_block(ids: &[TenantId]) -> String {
    let list: Vec<String> = ids.iter().map(|t| t.0.to_string()).collect();
    format!(
        "DO $zn$DECLARE t int8; BEGIN \
         IF pg_catalog.to_regclass('{HEAD_TABLE}') IS NULL THEN RETURN; END IF; \
         FOREACH t IN ARRAY ARRAY[{}]::int8[] LOOP \
         PERFORM pg_catalog.set_config('zn.tenant_id', t::text, true); \
         INSERT INTO {HEAD_TABLE} (tenant_id, seq, hash, last_at) \
         VALUES (t, 0, pg_catalog.decode(pg_catalog.repeat('00', 32), 'hex'), \
         '1970-01-01 00:00:00+00') ON CONFLICT (tenant_id) DO NOTHING; END LOOP; \
         PERFORM pg_catalog.set_config('zn.tenant_id', '', true); END$zn$",
        list.join(", ")
    )
}

/// The head reads of `ids`, one transaction each under its tenant's setting, then the session's
/// statement timeout put back to none (the owner connection's own): the simple-protocol text of one
/// round trip. Tenant ids are integers, so writing them into the text injects nothing.
fn anchors_batch(ids: &[TenantId]) -> String {
    let mut out = String::new();
    for t in ids {
        let _ = write!(
            out,
            "BEGIN; SELECT pg_catalog.set_config('zn.tenant_id', '{id}', true); \
             SELECT tenant_id, seq, encode(hash, 'hex'), \
             to_char(last_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
             FROM {HEAD_TABLE} WHERE tenant_id = {id}; \
             COMMIT; ",
            id = t.0
        );
    }
    out.push_str("SET statement_timeout = 0");
    out
}

impl Migrator {
    /// Makes the head of every tenant of `tenants` that has none (an install run goes over each
    /// tenant it is asked about, so a new tenant gets its head before anything can be done in it),
    /// in one statement per [`AUDIT_TENANT_PAGE`] tenants. Needs no lock beyond the run's.
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S320`.
    pub async fn audit_heads(&self, tenants: &[TenantId]) -> Result<(), DbError> {
        for page in tenants.chunks(AUDIT_TENANT_PAGE) {
            let _sent = meter::send(1);
            self.client.batch_execute(&heads_block(page)).await?;
        }
        Ok(())
    }

    /// The anchors of up to [`AUDIT_TENANT_PAGE`] tenants with an id above `after`, by id, and the
    /// id to start the next page after (`None` after the last page), every statement bounded by
    /// `statement` (`ZN_PARTITION_STATEMENT_MS`, the run's). A tenant without a head is left out.
    /// Two round trips a page: the tenant ids, then every head read; O(tenants) only here, in `zn
    /// maintain`, never per request (docs/decisions.md 7.7 "Anchors").
    ///
    /// # Errors
    /// `ZN-S321` (`57014` past the timeout), `ZN-S320`; `ZN-S322` for an answer of another shape.
    pub async fn audit_anchors(
        &self,
        after: i64,
        statement: StatementLimit,
    ) -> Result<(Vec<Anchor>, Option<i64>), DbError> {
        let listed = {
            let _sent = meter::send(2);
            self.client
                .simple_query(&tenant_page(after, statement))
                .await?
        };
        let mut ids = Vec::new();
        for message in listed {
            if let tokio_postgres::SimpleQueryMessage::Row(row) = message {
                let id = row.get(0).and_then(|id| id.parse().ok()).ok_or_else(|| {
                    DbError::Decode("a tenant id came back of another shape".to_owned())
                })?;
                ids.push(TenantId(id));
            }
        }
        if ids.is_empty() {
            let _sent = meter::send(1);
            self.client
                .batch_execute("SET statement_timeout = 0")
                .await?;
            return Ok((Vec::new(), None));
        }
        let statements =
            u32::try_from(ids.len().saturating_mul(4).saturating_add(1)).unwrap_or(u32::MAX);
        let _sent = meter::send(statements);
        let answers = self.client.simple_query(&anchors_batch(&ids)).await?;
        let mut anchors = Vec::with_capacity(ids.len());
        for message in answers {
            let tokio_postgres::SimpleQueryMessage::Row(row) = message else {
                continue;
            };
            // `set_config` answers one column; a head row four.
            if row.len() != 4 {
                continue;
            }
            anchors.push(anchor_of(row.get(0), row.get(1), row.get(2), row.get(3))?);
        }
        let next = (ids.len() == AUDIT_TENANT_PAGE)
            .then(|| ids.last().map(|t| t.0))
            .flatten();
        Ok((anchors, next))
    }
}

fn anchor_of(
    tenant: Option<&str>,
    seq: Option<&str>,
    hash: Option<&str>,
    at: Option<&str>,
) -> Result<Anchor, DbError> {
    let shape = || DbError::Decode("an audit head came back of another shape".to_owned());
    let tenant: i64 = tenant.and_then(|t| t.parse().ok()).ok_or_else(shape)?;
    let seq: i64 = seq.and_then(|s| s.parse().ok()).ok_or_else(shape)?;
    let hash = hash.ok_or_else(shape)?;
    let at = at.ok_or_else(shape)?;
    Anchor::parse(
        &serde_json::json!({
            "anchor": "zn-audit/1", "at": at, "tenant": tenant, "seq": seq, "hash": hash,
        })
        .to_string(),
    )
    .map_err(|_| shape())
}

// ── Drop records | docs/decisions.md 7.7 "Drop records" ──

/// One page of at most `page` tenant ids after `after`, by id, under the run's own statement
/// timeout.
fn ids_page(after: i64, page: usize) -> String {
    format!("SELECT id FROM {TENANT_TABLE} WHERE id > {after} ORDER BY id LIMIT {page}")
}

/// The newest record of the tenant `$1` in `partition` (attached or detached: it is read by its own
/// name), prepared once per run. A tenant whose chain already holds a drop record of `partition` (a
/// run that wrote it and then failed to detach or drop the month) answers no row, so a rerun writes
/// none twice. The name is an identifier, so writing it injects nothing.
fn last_record(partition: &Ident) -> String {
    format!(
        "SELECT tenant_id, seq, encode(hash, 'hex') FROM {partition} WHERE tenant_id = $1::int8 \
         AND NOT EXISTS (SELECT 1 FROM {LOG_TABLE} AS d WHERE d.tenant_id = $1::int8 \
         AND d.subject = '{partition}' AND d.kind = '{drop}') \
         ORDER BY at DESC, seq DESC LIMIT 1",
        partition = partition.as_str(),
        drop = Kind::AuditDrop.as_str(),
    )
}

/// Opens tenant `t`'s transaction for [`last_record`]: its tenant setting and the generic plan (the
/// read is the same for every tenant, so a custom plan would only plan it again over every
/// partition), both local to the transaction, in one statement. The id is an integer.
fn last_record_begin(t: TenantId) -> String {
    format!(
        "BEGIN; SELECT pg_catalog.set_config('zn.tenant_id', '{}', true), \
         pg_catalog.set_config('plan_cache_mode', 'force_generic_plan', true)",
        t.0
    )
}

/// One request of a page's last-record reads: no row (`BEGIN`, `COMMIT`, a tenant without
/// records there) or the record.
type LastReply = Result<Option<tokio_postgres::Row>, tokio_postgres::Error>;

/// Each tenant's drop record appended in its own transaction under its setting, its lock wait on
/// the tenant's head bounded by `lock_ms` (a head held by a long action fails the step rather than
/// stall the run): the simple-protocol text of one round trip. A body is printable ASCII written as
/// hex digits, so writing it into the text injects nothing.
fn drop_records_batch(records: &[(TenantId, Vec<u8>)], lock_ms: u32) -> String {
    let mut out = String::new();
    for (t, bytes) in records {
        let _ = write!(
            out,
            "BEGIN; SELECT pg_catalog.set_config('zn.tenant_id', '{id}', true), \
             pg_catalog.set_config('lock_timeout', '{lock}ms', true); \
             SELECT {APPEND_FUNCTION}('\\x{hex}'::bytea); COMMIT; ",
            id = t.0,
            lock = lock_ms.max(1),
            hex = crate::audit::lower_hex(bytes)
        );
    }
    out
}

/// The first instant of `month` in UTC, as a drop record states what is kept.
fn first_instant(month: Month) -> String {
    format!("{:04}-{:02}-01T00:00:00Z", month.year(), month.month())
}

impl Migrator {
    /// Before the partition `partition` of the month before `kept` goes, appends to the chain of
    /// every tenant with records in it a drop record ([`Body::audit_drop`]) naming its last record
    /// there; answers how many it wrote. Per page of `page` tenants ([`AUDIT_TENANT_PAGE`] in the
    /// partition run; at least 1) two round trips, the ids and the last records, and a third, the
    /// appends, when any tenant of the page has records there; four statements per tenant in each
    /// of the last two. The last-record read is prepared once per run, in the first page's round
    /// trip, and runs on its generic plan for every tenant. Statements run under the run's statement timeout
    /// (`ZN_PARTITION_STATEMENT_MS`), each append's wait for its tenant's head under the run's DDL
    /// `lock_timeout`. A failed append rolls its tenant back and stops the step, so the partition
    /// stays; the tenants before it committed, and the next run skips every tenant whose chain
    /// already holds a drop record of this partition, so none is written twice.
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S320`; `ZN-S322` for an answer of another shape or a body the writer would
    /// refuse.
    pub async fn audit_drop_records(
        &self,
        partition: &Ident,
        kept: Month,
        page: usize,
    ) -> Result<u64, DbError> {
        let page = page.max(1);
        let before = first_instant(kept);
        let mut after = 0_i64;
        let mut written = 0_u64;
        // The read is prepared in the first page's round trip, beside its ids.
        let (first, read) = {
            let read = last_record(partition);
            let ids = ids_page(after, page);
            let _wave = meter::hold();
            tokio::join!(
                async {
                    let _sent = meter::send(1);
                    self.client.simple_query(&ids).await
                },
                async {
                    let _sent = meter::prepare();
                    self.client.prepare_typed(&read, &[Type::INT8]).await
                },
            )
        };
        let read = read?;
        let mut listed = Some(first?);
        loop {
            let listed = if let Some(first) = listed.take() {
                first
            } else {
                let _sent = meter::send(1);
                self.client.simple_query(&ids_page(after, page)).await?
            };
            let mut ids = Vec::new();
            for message in listed {
                if let tokio_postgres::SimpleQueryMessage::Row(row) = message {
                    let id = row.get(0).and_then(|id| id.parse().ok()).ok_or_else(|| {
                        DbError::Decode("a tenant id came back of another shape".to_owned())
                    })?;
                    ids.push(TenantId(id));
                }
            }
            let Some(last) = ids.last().map(|t| t.0) else {
                return Ok(written);
            };
            let records = self.last_records(&read, partition, &ids, &before).await?;
            if !records.is_empty() {
                let statements = u32::try_from(records.len().saturating_mul(4)).unwrap_or(u32::MAX);
                let sent = {
                    let _sent = meter::send(statements);
                    self.client
                        .simple_query(&drop_records_batch(&records, self.lock_timeout_ms))
                        .await
                };
                if let Err(e) = sent {
                    self.end_batch().await;
                    return Err(e.into());
                }
                written += records.len() as u64;
            }
            if ids.len() < page {
                return Ok(written);
            }
            after = last;
        }
    }

    /// The drop record bodies of the tenants of `ids` with records in `partition`: per tenant its
    /// transaction under its setting ([`last_record_begin`]), the prepared `read` and `COMMIT`, four
    /// statements, every tenant of the page pipelined in one round trip.
    async fn last_records(
        &self,
        read: &tokio_postgres::Statement,
        partition: &Ident,
        ids: &[TenantId],
        before: &str,
    ) -> Result<Vec<(TenantId, Vec<u8>)>, DbError> {
        let client: &tokio_postgres::Client = &self.client;
        let begins: Vec<(String, i64)> = ids.iter().map(|t| (last_record_begin(*t), t.0)).collect();
        let mut requests: Vec<Pin<Box<dyn Future<Output = LastReply> + Send + '_>>> =
            Vec::with_capacity(begins.len().saturating_mul(3));
        for (begin, id) in &begins {
            requests.push(Box::pin(async move {
                let _sent = meter::send(2);
                client.batch_execute(begin).await.map(|()| None)
            }));
            requests.push(Box::pin(async move {
                let _sent = meter::send(1);
                client.query_opt(read, &[id]).await
            }));
            requests.push(Box::pin(async move {
                let _sent = meter::send(1);
                client.batch_execute("COMMIT").await.map(|()| None)
            }));
        }
        let replies = {
            let _wave = meter::hold();
            // A request the client could not queue stops the ones behind it.
            crate::db::together(requests, |r: &LastReply| {
                r.as_ref().is_err_and(|e| e.as_db_error().is_none())
            })
            .await
        };
        let mut rows = Vec::new();
        for reply in replies {
            match reply {
                Some(Ok(Some(row))) => rows.push(row),
                Some(Ok(None)) => {}
                Some(Err(e)) => {
                    self.end_batch().await;
                    return Err(e.into());
                }
                None => {
                    self.end_batch().await;
                    return Err(DbError::Decode(
                        "a last audit record read was never sent".to_owned(),
                    ));
                }
            }
        }
        let shape = || DbError::Decode("a last audit record came back of another shape".to_owned());
        let mut out = Vec::new();
        for row in rows {
            let tenant: i64 = row.try_get(0).map_err(|_| shape())?;
            let seq: i64 = row.try_get(1).map_err(|_| shape())?;
            let hash = row
                .try_get::<_, &str>(2)
                .ok()
                .and_then(crate::audit::unhex32)
                .ok_or_else(shape)?;
            let body = Body::audit_drop(partition.as_str(), seq, &hash, before)
                .map_err(|e| DbError::Decode(e.to_string()))?;
            out.push((TenantId(tenant), body.bytes()));
        }
        Ok(out)
    }

    /// Ends a transaction a failed batch left open (a simple-protocol text stops at its first
    /// error, inside the `BEGIN` it was in); a failure here changes nothing the caller reports.
    async fn end_batch(&self) {
        let _sent = meter::send(1);
        let _ = self.client.batch_execute("ROLLBACK").await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads_are_made_per_tenant_under_its_setting_and_only_when_missing() {
        let sql = heads_block(&[TenantId(3), TenantId(10)]);
        assert!(sql.contains("ARRAY[3, 10]::int8[]"), "{sql}");
        assert!(
            sql.contains("set_config('zn.tenant_id', t::text, true)"),
            "{sql}"
        );
        assert!(sql.contains("ON CONFLICT (tenant_id) DO NOTHING"), "{sql}");
        assert!(
            sql.contains("to_regclass('zn_audit_head') IS NULL THEN RETURN"),
            "{sql}"
        );
    }

    #[test]
    fn each_head_is_read_in_its_own_tenant_transaction() {
        let sql = anchors_batch(&[TenantId(7), TenantId(8)]);
        assert_eq!(sql.matches("BEGIN;").count(), 2, "{sql}");
        assert!(sql.contains("set_config('zn.tenant_id', '7', true); SELECT tenant_id, seq"));
        assert!(
            sql.contains("WHERE tenant_id = 8; COMMIT; SET statement_timeout = 0"),
            "{sql}"
        );
        let page = tenant_page(41, StatementLimit::DEFAULT);
        assert_eq!(
            page,
            "SET statement_timeout = 60000; SELECT id FROM zn_tenant WHERE id > 41 ORDER BY id \
             LIMIT 500"
        );
    }

    #[test]
    fn an_anchor_is_read_from_a_head_row_or_refused() {
        let hash = "ab".repeat(32);
        let at = "2026-12-23T10:11:12.131415Z";
        let a = anchor_of(Some("4"), Some("12"), Some(&hash), Some(at));
        assert_eq!(
            a.map(|a| (a.tenant, a.seq, a.hash, a.at)),
            Ok((TenantId(4), 12, [0xab; 32], at.to_owned()))
        );
        let h = Some(hash.as_str());
        for (t, s, h, at) in [
            (None, Some("1"), h, Some(at)),
            (Some("x"), Some("1"), h, Some(at)),
            (Some("4"), None, h, Some(at)),
            (Some("4"), Some("1"), Some("00"), Some(at)),
            (Some("4"), Some("1"), None, Some(at)),
            (Some("4"), Some("1"), h, None),
            (Some("4"), Some("1"), h, Some("2026-12-23 10:11:12+00")),
        ] {
            assert!(anchor_of(t, s, h, at).is_err(), "{t:?} {s:?} {h:?} {at:?}");
        }
    }

    #[test]
    fn drop_records_read_and_append_per_tenant_under_its_setting() -> Result<(), DbError> {
        let partition =
            Ident::new("zn_audit_p202601").map_err(|e| DbError::Decode(e.to_string()))?;
        assert_eq!(
            last_record(&partition),
            "SELECT tenant_id, seq, encode(hash, 'hex') FROM zn_audit_p202601 WHERE tenant_id = \
             $1::int8 AND NOT EXISTS (SELECT 1 FROM zn_audit AS d WHERE d.tenant_id = $1::int8 AND \
             d.subject = 'zn_audit_p202601' AND d.kind = 'audit.drop') ORDER BY at DESC, seq DESC \
             LIMIT 1"
        );
        assert_eq!(
            last_record_begin(TenantId(9)),
            "BEGIN; SELECT pg_catalog.set_config('zn.tenant_id', '9', true), \
             pg_catalog.set_config('plan_cache_mode', 'force_generic_plan', true)"
        );
        let write = drop_records_batch(&[(TenantId(3), b"{}".to_vec())], 3000);
        assert_eq!(
            write,
            "BEGIN; SELECT pg_catalog.set_config('zn.tenant_id', '3', true), \
             pg_catalog.set_config('lock_timeout', '3000ms', true); SELECT \
             zn_audit_append('\\x7b7d'::bytea); COMMIT; "
        );
        // A lock wait is always bounded: no `0` (no timeout) reaches the session.
        assert!(drop_records_batch(&[(TenantId(3), b"{}".to_vec())], 0).contains("'1ms'"));
        assert_eq!(
            ids_page(12, AUDIT_TENANT_PAGE),
            "SELECT id FROM zn_tenant WHERE id > 12 ORDER BY id LIMIT 500"
        );
        assert_eq!(
            ids_page(0, 2),
            "SELECT id FROM zn_tenant WHERE id > 0 ORDER BY id LIMIT 2"
        );
        let month = Month::new(2026, 2).ok_or_else(|| DbError::Decode("month".to_owned()))?;
        assert_eq!(first_instant(month), "2026-02-01T00:00:00Z");
        Ok(())
    }
}
