//! A delete job's start (docs/decisions.md 2.2 "The delete job's statements"): one statement of
//! data-modifying parts, every write hanging on one gate, the release's expected foreign keys
//! ([`super::Reach`]). Behind a passing gate it draws both ids (`nextval` of the job's and the
//! queue's identity sequences, never `currval`, whose value a pooled session may hold from an older
//! job), inserts the job `walking` at its first cursor (both ids from the tables' own counters,
//! inserted `OVERRIDING SYSTEM VALUE`: the only framework writer of an id, docs/decisions.md 7.1
//! "Record ids are the framework's"), its roots' work rows at round 0 and its
//! queue job (kind [`super::JOB_KIND`], run as the framework, keyed `cascade:<id>`, payload
//! `{"job": <id>}`) with the queue's own column list ([`crate::queue::ENQUEUE_COLUMNS`]). Behind a
//! failing one it starts no job. A second gate bounds the tenant's live delete jobs
//! ([`Start::live`], `ZN_CASCADE_LIVE_JOBS`, #833 step 5b): with that many live already it starts
//! none either. The same statement first refuses the tenant's dead jobs before their point of
//! no return as the phase move does ([`super::job::dead_refusal`]), and the live count leaves out
//! what it refuses, so a cap filled with dead jobs frees itself (review of #910). The caller sends
//! [`Tx::edge_guard`] before it, in the same transaction.

use std::collections::BTreeSet;

use serde_json::Value as Json;

use super::cursor::Clean;
use super::cursor::Cursor;
use super::job::{Refusal, cursor, dead_refusal, hex, int, shape};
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
    /// The most live delete jobs the tenant may hold ([`super::LIVE`] states), this one included:
    /// with that many live, no job is written. Counted in the start's own statement over the live
    /// jobs' index, leaving out the dead jobs it refuses: it passes over at most `live` plus the
    /// lock cap of entries (those refused are read, then left out). Starts racing each other may
    /// pass it by the number in flight: a fair-share bound, not an exact one.
    pub live: u32,
}

/// What a start did ([`Tx::cascade_start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    /// The job, written with its roots and queue job.
    Job(i64),
    /// The gate failed (Postgres holds other foreign keys than expected): no job written. `dead`:
    /// the tenant's dead jobs the statement refused.
    Gate { dead: u64 },
    /// The tenant holds [`Start::live`] live delete jobs already: no job written. `dead`: the
    /// tenant's dead jobs the statement refused.
    Full { dead: u64 },
}

impl Tx {
    /// Starts a delete job of the transaction's tenant: one statement. Its id, or why no job was
    /// written ([`Started`]): the gate failed, or the tenant holds [`Start::live`] live jobs. A
    /// failed gate answers [`Started::Gate`] whatever the count. Every answer may have refused the
    /// tenant's dead jobs in the same statement. On [`Started::Job`] the caller commits. On
    /// [`Started::Gate`] and [`Started::Full`] it rolls back, so none of its earlier writes stand
    /// beside a refusal (#954), and when `dead` is above 0 it sends
    /// [`Tx::cascade_refuse_dead`] in a fresh transaction and commits that, or those refusals are
    /// lost and a cap filled with dead jobs stays full.
    ///
    /// # Errors
    /// `ZN-S399` (nothing sent) without roots or with a `live` outside 1 to [`MAX_LIVE_JOBS`];
    /// `ZN-S334` (nothing sent) with more distinct roots than the lock cap; `ZN-S321`; `ZN-S322`
    /// for an answer of another shape.
    pub async fn cascade_start(&self, start: &Start<'_>) -> Result<Started, DbError> {
        let roots: BTreeSet<i64> = start.roots.iter().copied().collect();
        let asked = u32::try_from(roots.len()).unwrap_or(u32::MAX);
        if asked > self.lock_cap() {
            return Err(DbError::LockCapSetting {
                asked,
                max: self.lock_cap(),
            });
        }
        let st = start_statement(self.tenant().0, self.lock_cap(), start, &roots);
        let rows = self.rows(self.tenant(), st).await?;
        match rows.first().map(Vec::as_slice) {
            Some(
                [
                    None,
                    Some(Value::Int(0)),
                    Some(Value::Int(0)),
                    Some(Value::Bool(false)),
                    _,
                    Some(Value::Int(refused)),
                    Some(Value::Int(requeued)),
                ],
            ) => Ok(Started::Gate {
                dead: kept(self, [*refused, *requeued])?,
            }),
            Some(
                [
                    None,
                    Some(Value::Int(0)),
                    Some(Value::Int(0)),
                    Some(Value::Bool(true)),
                    Some(Value::Bool(false)),
                    Some(Value::Int(refused)),
                    Some(Value::Int(requeued)),
                ],
            ) => Ok(Started::Full {
                dead: kept(self, [*refused, *requeued])?,
            }),
            Some(
                [
                    Some(Value::Int(id)),
                    Some(Value::Int(n)),
                    Some(Value::Int(1)),
                    Some(Value::Bool(true)),
                    Some(Value::Bool(true)),
                    Some(Value::Int(refused)),
                    Some(Value::Int(requeued)),
                ],
            ) if usize::try_from(*n).ok() == Some(roots.len()) => {
                kept(self, [*refused, *requeued])?;
                Ok(Started::Job(*id))
            }
            _ => Err(shape("a delete job's start")),
        }
    }
}

fn start_statement(
    tenant: i64,
    cap: u32,
    start: &Start<'_>,
    roots: &BTreeSet<i64>,
) -> Result<Statement, RenderError> {
    if roots.is_empty() {
        return Err(RenderError::Cascade("a delete job without roots"));
    }
    if !(1..=MAX_LIVE_JOBS).contains(&start.live) {
        return Err(RenderError::Cascade(
            "a delete job's live job cap outside 1 to MAX_LIVE_JOBS",
        ));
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
    params.push(int(i64::from(start.live)));
    let live = params.len();
    params.push(int(i64::from(cap)));
    let cap = params.len();
    params.push(cursor(&Cursor::Refused {
        refusal: None,
        clean: Clean::Work,
    })?);
    let gone = params.len();
    let dead = dead_refusal(&Refusal {
        skip: "",
        cap,
        gone,
        kind: 7,
        attempts: "$8::int8",
    });
    let states = super::job::quoted(&super::LIVE);
    let columns = crate::queue::ENQUEUE_COLUMNS;
    let sql = format!(
        "WITH {dead}, g AS (SELECT {gate} AS ok, (SELECT count(*) FROM (SELECT 1 FROM zn_cascade AS l \
         WHERE l.tenant_id = $1::int8 AND l.state IN ({states}) AND l.id NOT IN (SELECT d.id FROM d) \
         LIMIT ${live}::int8) AS l) < ${live}::int8 AS room), \
         n AS MATERIALIZED (SELECT nextval('\"zn_cascade__id__seq\"'::regclass) AS j, \
         nextval('\"zn_job__id__seq\"'::regclass) AS q FROM g WHERE g.ok AND g.room), \
         j AS (INSERT INTO zn_cascade (tenant_id, id, model, starter, state, edges, cursor, queue_job) \
         OVERRIDING SYSTEM VALUE SELECT $1::int8, n.j, $2::text, $3::int8, 'walking', decode($4::text, 'hex'), $5::jsonb, n.q \
         FROM n RETURNING id), \
         w AS (INSERT INTO zn_cascade_work (tenant_id, model, id, job, round) \
         SELECT $1::int8, $2::text, r.id, n.j, 0 FROM n \
         CROSS JOIN (SELECT jsonb_array_elements_text($6::jsonb)::int8 AS id) AS r RETURNING 1), \
         q AS (INSERT INTO \"zn_job\" (\"id\", {columns}) OVERRIDING SYSTEM VALUE \
         SELECT n.q, $1::int8, $7::text, jsonb_build_object('job', n.j), NULL::int8, NULL::text, \
         $8::int8, now(), 'cascade:' || n.j::text FROM n RETURNING 1) \
         SELECT (SELECT j.id FROM j), (SELECT count(*) FROM w), (SELECT count(*) FROM q), \
         (SELECT g.ok FROM g), (SELECT g.room FROM g), (SELECT count(*) FROM r), \
         (SELECT count(*) FROM rq) + (SELECT count(*) FROM ri)"
    );
    Ok(Statement { sql, params })
}

// ── the live delete jobs a tenant may hold | #833 step 5b ──

/// `ZN_CASCADE_LIVE_JOBS`'s default ([`Start::live`]): a tenant's live delete jobs at once. Each
/// walks on its own and they enter the phase one at a time, so more in flight only wait longer
/// while they keep their records frozen.
pub const LIVE_JOBS: u32 = 16;

/// The largest `ZN_CASCADE_LIVE_JOBS` (rule 18): the start's count passes over at most this plus
/// the lock cap of entries for one tenant (the dead jobs it refuses are read and left out), and
/// the phase move's read of older `fencing` jobs at most the tenant's live jobs.
pub const MAX_LIVE_JOBS: u32 = 1_000;

// ── dead jobs refused at the start | #833 step 5b, review of #910 ──

/// Keeps the start's refused dead jobs and their requeued queue jobs (`[refused, requeued]`) to
/// count on `COMMIT` ([`Tx::keep_dead`]); the number refused.
fn kept(tx: &Tx, counts: [i64; 2]) -> Result<u64, DbError> {
    let n = |v: i64| u64::try_from(v).map_err(|_| shape("a delete job's start"));
    let refused = n(counts[0])?;
    tx.keep_dead([refused, n(counts[1])?, 0, 0]);
    Ok(refused)
}

// ── a refused start's dead refusals, alone in a fresh transaction | #954 ──

/// What [`Tx::cascade_refuse_dead`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadRefused {
    /// The tenant's jobs refused for a dead (or purged) queue job before their point of no return.
    pub refused: u64,
    /// Of their queue jobs, those made `ready` again or enqueued anew.
    pub requeued: u64,
}

impl Tx {
    /// The start's dead refusal alone ([`super::job::dead_refusal`]): the tenant's delete jobs
    /// before their point of no return whose queue job is dead or gone, at most the lock cap and
    /// none another transaction holds, made `refused` at their clean-up's first step, their queue
    /// jobs `ready` again with their attempts restarted (a purged one enqueued anew with
    /// `max_attempts`). A start the gate or the live job cap refused had refused them in its own
    /// statement; its caller rolls that transaction back, so its earlier writes never stand beside
    /// a refusal, and sends this in a fresh one (#954). One statement; counted on `COMMIT` like the
    /// start's ([`Tx::keep_dead`]).
    ///
    /// # Errors
    /// As [`Tx::cascade_start`] (`ZN-S321`, `ZN-S322` for an answer of another shape).
    pub async fn cascade_refuse_dead(&self, max_attempts: u32) -> Result<DeadRefused, DbError> {
        let st = refuse_dead_statement(self.tenant().0, self.lock_cap(), max_attempts);
        let rows = self.rows(self.tenant(), st).await?;
        let Some([Some(Value::Int(refused)), Some(Value::Int(requeued))]) =
            rows.first().map(Vec::as_slice)
        else {
            return Err(shape("a dead refusal"));
        };
        let refused = kept(self, [*refused, *requeued])?;
        let requeued = u64::try_from(*requeued).map_err(|_| shape("a dead refusal"))?;
        Ok(DeadRefused { refused, requeued })
    }
}

/// `$1` the tenant, `$2` the lock cap, `$3` the refused cursor, `$4` the queue kind, `$5` a purged
/// job's new queue row's attempts.
fn refuse_dead_statement(
    tenant: i64,
    cap: u32,
    max_attempts: u32,
) -> Result<Statement, RenderError> {
    let gone = cursor(&Cursor::Refused {
        refusal: None,
        clean: Clean::Work,
    })?;
    let dead = dead_refusal(&Refusal {
        skip: "",
        cap: 2,
        gone: 3,
        kind: 4,
        attempts: "$5::int8",
    });
    Ok(Statement {
        sql: format!(
            "WITH {dead} SELECT (SELECT count(*) FROM r), \
             (SELECT count(*) FROM rq) + (SELECT count(*) FROM ri)"
        ),
        params: vec![
            int(tenant),
            int(i64::from(cap)),
            gone,
            Some(Value::Text(JOB_KIND.to_owned())),
            int(i64::from(max_attempts)),
        ],
    })
}
