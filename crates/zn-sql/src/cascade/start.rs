//! A delete job's start (docs/decisions.md 2.2 "The delete job's statements"): one statement of
//! data-modifying parts, every write hanging on one gate, the release's expected foreign keys
//! ([`super::Reach`]). Behind a passing gate it draws both ids (`nextval` of the job's and the
//! queue's identity sequences, never `currval`, whose value a pooled session may hold from an older
//! job), inserts the job `walking` at its first cursor, its roots' work rows at round 0 and its
//! queue job (kind [`super::JOB_KIND`], run as the framework, keyed `cascade:<id>`, payload
//! `{"job": <id>}`) with the queue's own column list ([`crate::queue::ENQUEUE_COLUMNS`]). Behind a
//! failing one it writes nothing. The caller sends [`Tx::edge_guard`] before it, in the same
//! transaction.

use std::collections::BTreeSet;

use serde_json::Value as Json;

use super::cursor::Cursor;
use super::job::{cursor, hex, int, shape};
use super::{EDGES_BYTES, JOB_KIND, Reach};
use crate::db::Tx;
use crate::error::{DbError, RenderError};
use crate::ident::Ident;
use crate::query::{Statement, Value};

/// What a delete job starts from.
#[derive(Debug, Clone, Copy)]
pub struct Start<'a> {
    /// The root model's table.
    pub model: &'a Ident,
    /// The records to delete (each at most once; at most the lock cap of them).
    pub roots: &'a [i64],
    /// Who started it: data for the jobs route, never the job's principal.
    pub starter: Option<i64>,
    /// The digest of the references the walk follows.
    pub edges: &'a [u8; EDGES_BYTES as usize],
    /// The tables it may delete from and the foreign keys this release expects into them.
    pub reach: Reach<'a>,
    /// The queue job's attempts.
    pub max_attempts: u32,
}

impl Tx {
    /// Starts a delete job of the transaction's tenant: one statement. Its id, or `None` when the
    /// gate failed (Postgres holds other foreign keys than `start.reach.expected`) and nothing was
    /// written.
    ///
    /// # Errors
    /// `ZN-S399` (nothing sent) without roots; `ZN-S334` (nothing sent) with more distinct roots
    /// than the lock cap; `ZN-S321`; `ZN-S322` for an answer of another shape.
    pub async fn cascade_start(&self, start: &Start<'_>) -> Result<Option<i64>, DbError> {
        let roots: BTreeSet<i64> = start.roots.iter().copied().collect();
        let asked = u32::try_from(roots.len()).unwrap_or(u32::MAX);
        if asked > self.lock_cap() {
            return Err(DbError::LockCapSetting {
                asked,
                max: self.lock_cap(),
            });
        }
        let st = start_statement(self.tenant().0, start, &roots);
        let rows = self.rows(self.tenant(), st).await?;
        match rows.first().map(Vec::as_slice) {
            Some([None, Some(Value::Int(0)), Some(Value::Int(0))]) => Ok(None),
            Some(
                [
                    Some(Value::Int(id)),
                    Some(Value::Int(n)),
                    Some(Value::Int(1)),
                ],
            ) if usize::try_from(*n).ok() == Some(roots.len()) => Ok(Some(*id)),
            _ => Err(shape("a delete job's start")),
        }
    }
}

fn start_statement(
    tenant: i64,
    start: &Start<'_>,
    roots: &BTreeSet<i64>,
) -> Result<Statement, RenderError> {
    if roots.is_empty() {
        return Err(RenderError::Cascade("a delete job without roots"));
    }
    let mut params = vec![
        int(tenant),
        Some(Value::Text(start.model.as_str().to_owned())),
        start.starter.map(Value::Int),
        Some(Value::Text(hex(start.edges))),
        cursor(&Cursor::start())?,
        Some(Value::Json(Json::from(
            roots.iter().copied().collect::<Vec<_>>(),
        ))),
        Some(Value::Text(JOB_KIND.to_owned())),
        int(i64::from(start.max_attempts)),
    ];
    let gate = super::edges::gate(&start.reach, &mut params);
    let columns = crate::queue::ENQUEUE_COLUMNS;
    let sql = format!(
        "WITH g AS (SELECT {gate} AS ok), \
         n AS MATERIALIZED (SELECT nextval('\"zn_cascade__id__seq\"'::regclass) AS j, \
         nextval('\"zn_job__id__seq\"'::regclass) AS q FROM g WHERE g.ok), \
         j AS (INSERT INTO zn_cascade (tenant_id, id, model, starter, state, edges, cursor, queue_job) \
         SELECT $1::int8, n.j, $2::text, $3::int8, 'walking', decode($4::text, 'hex'), $5::jsonb, n.q \
         FROM n RETURNING id), \
         w AS (INSERT INTO zn_cascade_work (tenant_id, model, id, job, round) \
         SELECT $1::int8, $2::text, r.id, n.j, 0 FROM n \
         CROSS JOIN (SELECT jsonb_array_elements_text($6::jsonb)::int8 AS id) AS r RETURNING 1), \
         q AS (INSERT INTO \"zn_job\" (\"id\", {columns}) \
         SELECT n.q, $1::int8, $7::text, jsonb_build_object('job', n.j), NULL::int8, NULL::text, \
         $8::int8, now(), 'cascade:' || n.j::text FROM n RETURNING 1) \
         SELECT (SELECT j.id FROM j), (SELECT count(*) FROM w), (SELECT count(*) FROM q)"
    );
    Ok(Statement { sql, params })
}
