//! The delete job's statements (docs/decisions.md 2.2 "The delete job's statements", part 3b step
//! 5a): the job read every page starts with, the adoption of a job another release started, the
//! walk's page per edge, the re-walk's escapee pages, the fence's start, the move into `checking`,
//! the clean-up pages of a refused or finished job, its deletion after its retention, and a plain
//! state move. Each is one statement on the job's tenant transaction (the job lane, FORCE RLS),
//! every filter and join led by `tenant_id`; each write changes at most the transaction's lock cap
//! of rows ([`crate::db::Tx::lock_cap`], `ZN_LOCK_CAP`), and every read is a keyset page or a
//! "first N" over an index of the job's rows. Nothing here registers a job kind: zn-server's
//! handler (step 5b) runs them.

use std::time::Duration;

use serde_json::Value as Json;

use super::cursor::{After, Cursor, Walk};
use super::{LIVE, LIVE_QUEUE, PHASE, Reach, STATES, VALUE_TABLE, WORK_TABLE};
use crate::db::{Row, Tx};
use crate::error::{DbError, RenderError};
use crate::ident::Ident;
use crate::query::{Statement, Value};

/// A delete job's state ([`STATES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Walking,
    Fencing,
    Checking,
    Deleting,
    Blocked,
    Refused,
    Done,
}

impl JobState {
    /// The state as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Walking => STATES[0],
            Self::Fencing => STATES[1],
            Self::Checking => STATES[2],
            Self::Deleting => STATES[3],
            Self::Blocked => STATES[4],
            Self::Refused => STATES[5],
            Self::Done => STATES[6],
        }
    }

    /// The state a stored text names.
    ///
    /// # Errors
    /// `ZN-S322` for a text that is no state.
    pub fn parse(text: &str) -> Result<Self, DbError> {
        [
            Self::Walking,
            Self::Fencing,
            Self::Checking,
            Self::Deleting,
            Self::Blocked,
            Self::Refused,
            Self::Done,
        ]
        .into_iter()
        .find(|s| s.as_str() == text)
        .ok_or_else(|| DbError::Decode("a delete job's state is unknown".to_owned()))
    }

    /// Whether the job is live ([`LIVE`]).
    #[must_use]
    pub fn live(self) -> bool {
        LIVE.contains(&self.as_str())
    }
}

/// A delete job as each of its pages reads it first ([`Tx::cascade_job`]).
#[derive(Debug, Clone, PartialEq)]
pub struct JobRow {
    /// The root model's table.
    pub model: String,
    pub starter: Option<i64>,
    pub state: JobState,
    /// The last round the walk stamped.
    pub round: i64,
    /// `None` for a job whose cursor was never written (a breaker refused it as the start wrote
    /// it, or a test row).
    pub cursor: Option<Cursor>,
    /// The digest of the references the walk follows.
    pub edges: [u8; super::EDGES_BYTES as usize],
    pub fence_xid: Option<i64>,
    /// Whether every transaction that held an id when the fence started has ended: the oldest
    /// running id of this statement's snapshot is at or past `fence_xid` (false while there is
    /// none).
    pub fenced: bool,
    /// Its queue job (`zn_job.id`).
    pub queue_job: Option<i64>,
    /// Since its last change, by the database clock.
    pub idle: Duration,
}

/// The job read ([`Tx::cascade_job`]): locks the job row (`FOR NO KEY UPDATE`) so two workers of
/// one job (a lease that overlapped) and the install's breaker take turns on it a page at a time,
/// and polls the fence in the same statement.
const JOB_READ: &str = "SELECT j.model, j.starter, j.state, j.round, j.cursor, \
     encode(j.edges, 'hex'), j.fence_xid, \
     coalesce(pg_snapshot_xmin(pg_current_snapshot())::text::int8 >= j.fence_xid, false), \
     j.queue_job, greatest(0, extract(epoch FROM now() - j.updated_at) * 1000000)::int8 \
     FROM zn_cascade AS j WHERE j.tenant_id = $1::int8 AND j.id = $2::int8 FOR NO KEY UPDATE";

/// One walk edge: a cascade reference from the rows of table `from` (the sources) into the inner
/// table `table` by its column `column`, whose rows are the children.
#[derive(Debug, Clone, Copy)]
pub struct WalkEdge<'a> {
    pub from: &'a Ident,
    pub table: &'a Ident,
    pub column: &'a Ident,
}

/// What one walk statement did ([`Tx::cascade_walk`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Walked {
    /// Children read (at most the page asked).
    pub hits: u32,
    /// Work rows written: inserted (members found) or stamped again from an older generation.
    pub stamped: u32,
    /// Of those, the rows inserted: members the job did not hold before.
    pub joined: u32,
    /// Whether the edge has nothing left at this level: the cursor moved to the `next` place.
    pub ended: bool,
    /// The keyset the cursor holds when the edge goes on (`None` when it ended).
    pub at: Option<After>,
    /// Whether the job row took the new cursor (false when the job left `walking` and `fencing`).
    pub written: bool,
    /// Sources read, at most the page asked: with `hits`, what the page counts against its rows
    /// left, so a level of childless sources ends the page too (#935).
    pub sources: u32,
}

/// The page's children of one walk edge, `<table>` and `<column>` the edge's: the sources (the
/// job's rows of `$3` at round `$4`, from source `$15`, at most `$7`, over the round index), each
/// one's children past the keyset (`$5`, `$6`) in id order, at most `$7` in all; each child
/// inserted as a work row of round `$8`, or stamped again from an older generation (round below
/// `$12`; never a root, round 0), its `xmax = 0` telling an insert; then the job's cursor (`$9`
/// patched with the keyset, or `$10` once the edge ended, both with the joined and found counts
/// from `$13` and `$14`) and its last round. It answers the children read, the rows written and
/// joined, whether the edge ended, the keyset, whether the job took the cursor, and last the
/// sources read.
const WALK: &str = "WITH src AS (SELECT w.id FROM zn_cascade_work AS w \
     WHERE w.tenant_id = $1::int8 AND w.job = $2::int8 AND w.round = $4::int8 AND w.model = $3::text \
     AND ($15::int8 IS NULL OR w.id >= $15::int8) ORDER BY w.id LIMIT $7::int8), \
     hit AS (SELECT s.id AS src, c.id AS child FROM src AS s CROSS JOIN LATERAL \
     (SELECT c.id FROM <table> AS c WHERE c.tenant_id = $1::int8 AND c.<column> = s.id \
     AND ($5::int8 IS NULL OR s.id > $5::int8 OR c.id > $6::int8) ORDER BY c.id LIMIT $7::int8) AS c \
     ORDER BY s.id, c.id LIMIT $7::int8), \
     ins AS (INSERT INTO zn_cascade_work AS w (tenant_id, model, id, job, round) \
     SELECT $1::int8, $11::text, h.child, $2::int8, $8::int8 FROM hit AS h \
     ON CONFLICT (tenant_id, model, id, job) DO UPDATE SET round = EXCLUDED.round \
     WHERE w.round <> 0 AND w.round < $12::int8 RETURNING (w.xmax = 0) AS joined), \
     k AS (SELECT count(*) AS hits, (SELECT count(*) FROM src) AS srcs, \
     (SELECT max(s.id) FROM src AS s) AS top, \
     (SELECT h.src FROM hit AS h ORDER BY h.src DESC, h.child DESC LIMIT 1) AS ls, \
     (SELECT h.child FROM hit AS h ORDER BY h.src DESC, h.child DESC LIMIT 1) AS lc FROM hit), \
     n AS (SELECT count(*) AS stamped, count(*) FILTER (WHERE i.joined) AS joined FROM ins AS i), \
     p AS (SELECT k.hits < $7::int8 AND k.srcs < $7::int8 AS ended, \
     CASE WHEN k.hits = $7::int8 THEN k.ls ELSE k.top END AS src, \
     CASE WHEN k.hits = $7::int8 THEN k.lc ELSE 9223372036854775807 END AS child, \
     n.stamped, n.joined, k.hits, k.srcs FROM k, n), \
     cur AS (UPDATE zn_cascade AS j SET cursor = jsonb_set(jsonb_set(CASE WHEN p.ended \
     THEN $10::jsonb ELSE jsonb_set(jsonb_set($9::jsonb, '{src}', to_jsonb(p.src)), '{child}', \
     to_jsonb(p.child)) END, '{joined}', to_jsonb($13::int8 + p.joined)), '{found}', \
     to_jsonb($14::int8 + p.stamped)), \
     round = CASE WHEN p.stamped > 0 THEN greatest(j.round, $8::int8) ELSE j.round END, \
     state = 'walking', updated_at = now() FROM p \
     WHERE j.tenant_id = $1::int8 AND j.id = $2::int8 AND j.state IN ('walking', 'fencing') \
     RETURNING 1) \
     SELECT p.hits, p.stamped, p.joined, p.ended, p.src, p.child, (SELECT count(*) FROM cur), \
     p.srcs FROM p";

/// A re-walk's escapee page: the first `$4` of the job's rows a generation starting at round `$3`
/// did not reach (`0 < round < $3`, over the round index) go, and the cursor (`$5`) counts them
/// (`$6` before).
const ESCAPE: &str = "WITH e AS (SELECT w.model, w.id FROM zn_cascade_work AS w \
     WHERE w.tenant_id = $1::int8 AND w.job = $2::int8 AND w.round > 0 AND w.round < $3::int8 \
     ORDER BY w.round, w.model, w.id LIMIT $4::int8), \
     d AS (DELETE FROM zn_cascade_work AS w USING e WHERE w.tenant_id = $1::int8 AND w.job = $2::int8 \
     AND w.model = e.model AND w.id = e.id RETURNING 1), \
     n AS (SELECT count(*) AS gone FROM d), \
     c AS (UPDATE zn_cascade AS j SET cursor = jsonb_set($5::jsonb, '{escapees}', \
     to_jsonb($6::int8 + n.gone)), updated_at = now() FROM n \
     WHERE j.tenant_id = $1::int8 AND j.id = $2::int8 RETURNING 1) \
     SELECT n.gone FROM n";

/// The fence's start, in a page after the last membership commit: the page transaction's own id
/// is stored (taken here if the page has none yet), and the job waits until every transaction
/// below it ended: every transaction that held an id before it holds a smaller one. Never the
/// snapshot's `xmax`: that is the last completed id plus one, which a transaction still running
/// may hold (measured: a writer's open id equal to it passed the fence at once).
const FENCE: &str = "UPDATE zn_cascade SET \
     fence_xid = pg_current_xact_id()::text::int8, state = 'fencing', \
     cursor = $3::jsonb, updated_at = now() \
     WHERE tenant_id = $1::int8 AND id = $2::int8 AND state = 'walking' RETURNING fence_xid";

/// The tenant's first `$3` work rows of job `$2` go (over its job index); the cursor becomes `$4`
/// when they were the last (fewer than `$3`) and `$4` is given.
const CLEAN: &str = "WITH d AS (DELETE FROM <table> AS w USING (SELECT x.model, x.id FROM <table> AS x \
     WHERE x.tenant_id = $1::int8 AND x.job = $2::int8 ORDER BY x.model, x.id LIMIT $3::int8) AS e \
     WHERE w.tenant_id = $1::int8 AND w.job = $2::int8 AND w.model = e.model AND w.id = e.id \
     RETURNING 1), \
     n AS (SELECT count(*) AS gone FROM d), \
     c AS (UPDATE zn_cascade AS j SET cursor = $4::jsonb, updated_at = now() FROM n \
     WHERE j.tenant_id = $1::int8 AND j.id = $2::int8 AND $4::jsonb IS NOT NULL \
     AND n.gone < $3::int8 RETURNING 1) \
     SELECT n.gone FROM n";

/// A refused or finished job's row goes once nothing of it is left (its clean-up pages ran), so its
/// foreign keys' cascade deletes nothing.
const FORGET: &str = "DELETE FROM zn_cascade AS j WHERE j.tenant_id = $1::int8 AND j.id = $2::int8 \
     AND j.state IN ('refused', 'done') \
     AND NOT EXISTS (SELECT 1 FROM zn_cascade_work AS w WHERE w.tenant_id = $1::int8 AND w.job = $2::int8) \
     AND NOT EXISTS (SELECT 1 FROM zn_cascade_value AS v WHERE v.tenant_id = $1::int8 \
     AND v.job = $2::int8)";

/// A move from one of the states `$5` to `$3` with the cursor `$4`.
const MOVE: &str = "UPDATE zn_cascade SET state = $3::text, cursor = $4::jsonb, updated_at = now() \
     WHERE tenant_id = $1::int8 AND id = $2::int8 \
     AND state = ANY (ARRAY(SELECT jsonb_array_elements_text($5::jsonb)))";

/// What the move into `checking` did ([`Tx::cascade_phase`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseMove {
    /// The job is `checking`.
    Moved,
    /// Another job of the tenant is in the phase, or an older live one waits in `fencing`: the
    /// job stays `fencing` with `ahead` set to it.
    Behind(i64),
    /// The job was not `fencing`: nothing changed.
    Stayed,
}

impl Tx {
    /// Reads job `job` of the transaction's tenant and locks its row until the transaction ends
    /// ([`JOB_READ`]): one statement. `None` when there is no such job.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` for a row of another shape, an unknown state or a malformed cursor.
    pub async fn cascade_job(&self, job: i64) -> Result<Option<JobRow>, DbError> {
        let st = statement(JOB_READ, vec![int(self.tenant().0), int(job)]);
        let rows = self.rows(self.tenant(), Ok(st)).await?;
        rows.first().map(job_row).transpose()
    }

    /// Records that this release's walk edges, digest `mine`, take over job `job` the worker read
    /// with `seen`, and only while Postgres holds exactly the foreign keys `expected` into
    /// `tables` of `schema` ([`super::edges_match`]): a live job before its point of no return
    /// walks again from its roots (`walk`'s first round set to the job's round plus one), one past
    /// it recounts first (`recount`). One statement; the state it holds now, or `None` when the
    /// job holds other edges than `seen` (another worker adopted it first), is not live, or the
    /// catalog differs from `expected`.
    ///
    /// # Errors
    /// `ZN-S399` (nothing sent) when `walk` is no walk; as [`Tx::cascade_job`].
    pub async fn cascade_adopt(
        &self,
        job: i64,
        seen: &[u8; super::EDGES_BYTES as usize],
        mine: &[u8; super::EDGES_BYTES as usize],
        reach: &Reach<'_>,
        walk: &Cursor,
        recount: &Cursor,
    ) -> Result<Option<JobState>, DbError> {
        let st = adopt_statement(self.tenant().0, job, (seen, mine), reach, walk, recount);
        let rows = self.rows(self.tenant(), st).await?;
        match rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Some(Value::Text(s))]) => JobState::parse(s).map(Some),
            Some(_) => Err(shape("an adoption")),
        }
    }

    /// One statement of the walk ([`WALK`]): the children of the sources at `walk`'s level and
    /// keyset along `edge`, at most `left` (and at most the lock cap), stamped round
    /// `walk.s0 + walk.level`; the job's cursor patched with the new keyset, or set to `next` (with
    /// the counts carried) once the edge has nothing left at this level. It answers the sources it
    /// read too ([`Walked::sources`]): the caller counts the larger of them and the children
    /// against its page, so a page of childless sources ends as a page of children does.
    ///
    /// # Errors
    /// `ZN-S399` (nothing sent) when `next` is no walk or `left` is 0; `ZN-S334` (nothing sent)
    /// above the lock cap; as [`Tx::cascade_job`].
    pub async fn cascade_walk(
        &self,
        job: i64,
        edge: WalkEdge<'_>,
        walk: &Walk,
        left: u32,
        next: &Cursor,
    ) -> Result<Walked, DbError> {
        capped(left, self.lock_cap())?;
        let st = walk_statement(self.tenant().0, job, edge, walk, left, next);
        let rows = self.rows(self.tenant(), st).await?;
        let Some(row) = rows.first() else {
            return Err(shape("a walk page"));
        };
        let count = |at: usize| match row.get(at) {
            Some(Some(Value::Int(n))) => u32::try_from(*n).map_err(|_| shape("a walk page")),
            _ => Err(shape("a walk page")),
        };
        let ended = matches!(row.get(3), Some(Some(Value::Bool(true))));
        let at = match (row.get(4), row.get(5)) {
            (Some(Some(Value::Int(src))), Some(Some(Value::Int(child)))) if !ended => Some(After {
                src: *src,
                child: *child,
            }),
            _ => None,
        };
        Ok(Walked {
            hits: count(0)?,
            stamped: count(1)?,
            joined: count(2)?,
            ended,
            at,
            written: count(6)? == 1,
            sources: count(7)?,
        })
    }

    /// One escapee page of a re-walk whose first round was `s0` ([`ESCAPE`]): the first lock cap
    /// of the job's rows it did not reach go, and the cursor becomes `escape` with them counted.
    /// How many went: fewer than the lock cap means none is left.
    ///
    /// # Errors
    /// `ZN-S399` (nothing sent) when `escape` is no escapee cursor; as [`Tx::cascade_job`].
    pub async fn cascade_escape(&self, job: i64, escape: &Cursor) -> Result<u64, DbError> {
        let st = escape_statement(self.tenant().0, job, self.lock_cap(), escape);
        self.gone(st, "an escapee page").await
    }

    /// Starts the fence of a `walking` job ([`FENCE`]): stores the transaction's own id and
    /// moves it to `fencing` with `cursor`. The id stored, or `None` when the job was not
    /// `walking`.
    ///
    /// # Errors
    /// As [`Tx::cascade_job`].
    pub async fn cascade_fence(&self, job: i64, at: &Cursor) -> Result<Option<i64>, DbError> {
        let st = cursor(at).map(|c| statement(FENCE, vec![int(self.tenant().0), int(job), c]));
        let rows = self.rows(self.tenant(), st).await?;
        match rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Some(Value::Int(x))]) => Ok(Some(*x)),
            Some(_) => Err(shape("a fence start")),
        }
    }

    /// The move of a `fencing` job into `checking`, with `cursor` (docs/decisions.md 2.2): one per
    /// tenant, oldest first. It stays `fencing`, `ahead` naming the other job, while another job of
    /// the tenant is in the phase ([`PHASE`]) with its queue job live ([`LIVE_QUEUE`]) or past its
    /// point of no return (`deleting`, `blocked`: an operator's requeue resumes such a job, so it
    /// keeps the phase), or an older one (by `(created_at, id)`) waits in `fencing` with its queue
    /// job live (a dead queue job is not waited for). The same statement refuses the tenant's jobs
    /// still before their point of no return ([`super::BEFORE_NO_RETURN`]) whose queue job is dead
    /// (buried, or given up) or gone (purged), at most the lock cap of them and none another
    /// transaction holds ([`dead_refusal`]): each becomes `refused` at its clean-up's first step,
    /// with no code, and its queue job `ready` again at once with its attempts restarted (a purged
    /// one enqueued anew), so the handler's refused branch clears its rows and lets its records go
    /// (#833 step 5b, system review 2026-12-28b). A dead job it could not refuse (another
    /// transaction holds it, or past the lock cap) still holds the phase until one does. Send
    /// [`Tx::phase_entry`] first, in the same transaction. One statement.
    ///
    /// # Errors
    /// As [`Tx::cascade_job`].
    pub async fn cascade_phase(&self, job: i64, at: &Cursor) -> Result<Phased, DbError> {
        let refused = Cursor::Refused {
            refusal: None,
            clean: super::cursor::Clean::Work,
        };
        let st = cursor(at).and_then(|c| {
            let gone = cursor(&refused)?;
            Ok(Statement {
                sql: phase_sql(),
                params: vec![
                    int(self.tenant().0),
                    int(job),
                    c,
                    int(i64::from(self.lock_cap())),
                    gone,
                    Some(Value::Text(super::JOB_KIND.to_owned())),
                ],
            })
        });
        let rows = self.rows(self.tenant(), st).await?;
        let moved = match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Int(0)), None, ..]) => PhaseMove::Stayed,
            Some([Some(Value::Int(1)), None, ..]) => PhaseMove::Moved,
            Some([Some(Value::Int(1)), Some(Value::Int(ahead)), ..]) => PhaseMove::Behind(*ahead),
            _ => return Err(shape("a phase move")),
        };
        let count = |at: usize| match rows.first().and_then(|r| r.get(at)) {
            Some(Some(Value::Int(n))) => u64::try_from(*n).map_err(|_| shape("a phase move")),
            _ => Err(shape("a phase move")),
        };
        let phased = Phased {
            moved,
            refused: count(2)?,
            requeued: count(3)?,
        };
        self.keep_dead([phased.refused, phased.requeued, 0, 0]);
        Ok(phased)
    }

    /// One clean-up page of the job's work rows ([`CLEAN`]): the first lock cap of them go, and
    /// the cursor becomes `next`, when given, once none is left. How many went.
    ///
    /// # Errors
    /// As [`Tx::cascade_job`].
    pub async fn cascade_clean_work(
        &self,
        job: i64,
        next: Option<&Cursor>,
    ) -> Result<u64, DbError> {
        self.clean(WORK_TABLE, job, next).await
    }

    /// [`Tx::cascade_clean_work`] for the job's check-pass values (`zn_cascade_value`): a refused
    /// job's second clean-up step, and the check pass's clearing before the phase move (step 6).
    ///
    /// # Errors
    /// As [`Tx::cascade_job`].
    pub async fn cascade_clean_values(
        &self,
        job: i64,
        next: Option<&Cursor>,
    ) -> Result<u64, DbError> {
        self.clean(VALUE_TABLE, job, next).await
    }

    /// Deletes the row of a refused or finished job once its clean-up left nothing of it
    /// ([`FORGET`]): whether it went.
    ///
    /// # Errors
    /// As [`Tx::cascade_job`].
    pub async fn cascade_forget(&self, job: i64) -> Result<bool, DbError> {
        let st = statement(FORGET, vec![int(self.tenant().0), int(job)]);
        Ok(self.count(self.tenant(), Ok(st)).await? == 1)
    }

    /// Moves job `job` from one of `from` to `to` with `cursor` ([`MOVE`]): whether it moved.
    ///
    /// # Errors
    /// As [`Tx::cascade_job`].
    pub async fn cascade_move(
        &self,
        job: i64,
        from: &[JobState],
        to: JobState,
        at: &Cursor,
    ) -> Result<bool, DbError> {
        let st = cursor(at).map(|c| {
            let from: Vec<&str> = from.iter().map(|s| s.as_str()).collect();
            statement(
                MOVE,
                vec![
                    int(self.tenant().0),
                    int(job),
                    Some(Value::Text(to.as_str().to_owned())),
                    c,
                    Some(Value::Json(Json::from(from))),
                ],
            )
        });
        Ok(self.count(self.tenant(), st).await? == 1)
    }

    async fn clean(&self, table: &str, job: i64, next: Option<&Cursor>) -> Result<u64, DbError> {
        let st = next.map(cursor).transpose().map(|next| {
            statement(
                &CLEAN.replace("<table>", table),
                vec![
                    int(self.tenant().0),
                    int(job),
                    int(i64::from(self.lock_cap())),
                    next.flatten(),
                ],
            )
        });
        self.gone(st, "a clean-up page").await
    }

    async fn gone(
        &self,
        st: Result<Statement, RenderError>,
        what: &'static str,
    ) -> Result<u64, DbError> {
        let rows = self.rows(self.tenant(), st).await?;
        match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Int(n))]) => u64::try_from(*n).map_err(|_| shape(what)),
            _ => Err(shape(what)),
        }
    }
}

/// `ZN-S334` (nothing sent) when a page of `left` rows is above the lock cap.
fn capped(left: u32, cap: u32) -> Result<(), DbError> {
    if left > cap {
        return Err(DbError::LockCapSetting {
            asked: left,
            max: cap,
        });
    }
    Ok(())
}

fn adopt_statement(
    tenant: i64,
    job: i64,
    (seen, mine): (
        &[u8; super::EDGES_BYTES as usize],
        &[u8; super::EDGES_BYTES as usize],
    ),
    reach: &Reach<'_>,
    walk: &Cursor,
    recount: &Cursor,
) -> Result<Statement, RenderError> {
    if !matches!(walk, Cursor::Walk(_)) {
        return Err(RenderError::Cascade("an adoption's walk is no walk"));
    }
    let mut params = vec![
        int(tenant),
        int(job),
        Some(Value::Text(hex(mine))),
        Some(Value::Text(hex(seen))),
        cursor(walk)?,
        cursor(recount)?,
    ];
    let gate = super::edges::gate(reach, &mut params);
    let before = quoted(&super::BEFORE_NO_RETURN);
    let sql = format!(
        "UPDATE zn_cascade SET edges = decode($3::text, 'hex'), \
         state = CASE WHEN state IN ({before}) THEN 'walking' ELSE state END, \
         cursor = CASE WHEN state IN ({before}) \
         THEN jsonb_set($5::jsonb, '{{s0}}', to_jsonb(round + 1)) ELSE $6::jsonb END, \
         ahead = NULL, updated_at = now() \
         WHERE tenant_id = $1::int8 AND id = $2::int8 AND edges = decode($4::text, 'hex') \
         AND state IN ({}) AND {gate} RETURNING state",
        quoted(&LIVE)
    );
    Ok(Statement { sql, params })
}

fn walk_statement(
    tenant: i64,
    job: i64,
    edge: WalkEdge<'_>,
    walk: &Walk,
    left: u32,
    next: &Cursor,
) -> Result<Statement, RenderError> {
    if left == 0 {
        return Err(RenderError::Cascade("a walk page of no rows"));
    }
    if !matches!(next, Cursor::Walk(_)) {
        return Err(RenderError::Cascade("a walk's next place is no walk"));
    }
    let source = if walk.level == 0 {
        0
    } else {
        walk.s0 + walk.level - 1
    };
    let sql = WALK
        .replace("<table>", &edge.table.to_string())
        .replace("<column>", &edge.column.to_string());
    let params = vec![
        int(tenant),
        int(job),
        Some(Value::Text(edge.from.as_str().to_owned())),
        int(source),
        walk.after.map(|a| Value::Int(a.src)),
        walk.after.map(|a| Value::Int(a.child)),
        int(i64::from(left)),
        int(walk.s0 + walk.level),
        cursor(&Cursor::Walk(*walk))?,
        cursor(next)?,
        Some(Value::Text(edge.table.as_str().to_owned())),
        int(walk.s0),
        int(walk.joined),
        int(walk.found),
        // The first source: the keyset's, or the one after it once its children are all read.
        walk.after.map(|a| {
            Value::Int(if a.child == i64::MAX {
                a.src.saturating_add(1)
            } else {
                a.src
            })
        }),
    ];
    Ok(Statement { sql, params })
}

fn escape_statement(
    tenant: i64,
    job: i64,
    cap: u32,
    escape: &Cursor,
) -> Result<Statement, RenderError> {
    let Cursor::Escape { s0, escapees, .. } = escape else {
        return Err(RenderError::Cascade(
            "an escapee page's cursor is no escape",
        ));
    };
    let params = vec![
        int(tenant),
        int(job),
        int(*s0),
        int(i64::from(cap)),
        cursor(escape)?,
        int(*escapees),
    ];
    Ok(Statement {
        sql: ESCAPE.to_owned(),
        params,
    })
}

fn job_row(row: &Row) -> Result<JobRow, DbError> {
    let bad = || shape("the job read");
    let text = |at: usize| match row.get(at) {
        Some(Some(Value::Text(s))) => Ok(s.as_str()),
        _ => Err(bad()),
    };
    let opt = |at: usize| match row.get(at) {
        Some(Some(Value::Int(n))) => Ok(Some(*n)),
        Some(None) => Ok(None),
        _ => Err(bad()),
    };
    if row.len() != 10 {
        return Err(bad());
    }
    let cursor = match row.get(4) {
        Some(Some(Value::Json(j))) => {
            Some(Cursor::decode(j).map_err(|e| DbError::Decode(e.to_string()))?)
        }
        Some(None) => None,
        _ => return Err(bad()),
    };
    let edges = unhex(text(5)?).ok_or_else(bad)?;
    let idle = opt(9)?.ok_or_else(bad)?;
    Ok(JobRow {
        model: text(0)?.to_owned(),
        starter: opt(1)?,
        state: JobState::parse(text(2)?)?,
        round: opt(3)?.ok_or_else(bad)?,
        cursor,
        edges,
        fence_xid: opt(6)?,
        fenced: matches!(row.get(7), Some(Some(Value::Bool(true)))),
        queue_job: opt(8)?,
        idle: Duration::from_micros(u64::try_from(idle).unwrap_or(0)),
    })
}

pub(super) fn statement(sql: &str, params: Vec<Option<Value>>) -> Statement {
    Statement {
        sql: sql.to_owned(),
        params,
    }
}

#[expect(clippy::unnecessary_wraps, reason = "a bound parameter, null or not")]
pub(super) fn int(n: i64) -> Option<Value> {
    Some(Value::Int(n))
}

/// The cursor as a bound `jsonb`, or `ZN-S399` when it is too long.
pub(super) fn cursor(c: &Cursor) -> Result<Option<Value>, RenderError> {
    c.encode()
        .map(|j| Some(Value::Json(j)))
        .map_err(|_| RenderError::Cascade("a cursor above its octets"))
}

pub(super) fn shape(what: &str) -> DbError {
    DbError::Decode(format!("{what} answered a row of another shape"))
}

/// `'a', 'b'`: the constants as SQL literals (each is a fixed lowercase word).
pub(super) fn quoted(values: &[&str]) -> String {
    values
        .iter()
        .map(|v| format!("'{v}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Lowercase hex, as `encode(..., 'hex')` writes it.
pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The 32 bytes a hex text holds, or `None`.
fn unhex(text: &str) -> Option<[u8; super::EDGES_BYTES as usize]> {
    let mut out = [0u8; super::EDGES_BYTES as usize];
    if text.len() != 2 * out.len() {
        return None;
    }
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

// ── Dead queue jobs at the phase move (docs/decisions.md 2.2, #833 step 5b) ──

/// What one phase move did ([`Tx::cascade_phase`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Phased {
    /// The job's own move.
    pub moved: PhaseMove,
    /// The tenant's jobs refused for a dead queue job before their point of no return.
    pub refused: u64,
    /// Of their queue jobs, those made `ready` again or enqueued anew for a purged one (all of
    /// them, unless one was requeued meanwhile).
    pub requeued: u64,
}

/// Where [`dead_refusal`]'s parts read their values: parameter numbers, and the attempt limit's
/// expression. The tenant is always `$1`.
pub(super) struct Refusal<'a> {
    /// A condition appended to the dead jobs' filter (the moving job left out), or empty.
    pub skip: &'a str,
    /// The lock cap's parameter: the most jobs one statement refuses.
    pub cap: usize,
    /// The refused cursor's parameter (`jsonb`).
    pub gone: usize,
    /// The queue kind's parameter ([`super::JOB_KIND`]).
    pub kind: usize,
    /// The attempt limit of a purged job's new queue row, an SQL expression.
    pub attempts: &'a str,
}

/// The dead refusal's parts, shared by the phase move and the start (docs/decisions.md 2.2, #833
/// step 5b): `d` locks the tenant's jobs before their point of no return whose queue job is dead
/// or gone (a purged row reads as dead through the left join), oldest id first, at most the lock
/// cap and none another transaction holds; `dq` then locks their queue rows (`FOR UPDATE`, waiting
/// for a purge in flight: a row deleted meanwhile is not returned), and a job whose queue row `dq`
/// did not return is lost; `nq` carries every `d` row, with a new queue id drawn only for a lost
/// one (one join, never an anti-join per row: measured 605-794 ms to 91-129 ms at 999 purged rows,
/// review 2026-12-29a); `r` makes them `refused` at the clean-up's first step; `rq` makes a dead
/// queue job `ready` again with its attempts restarted (an operator's requeue committing while the
/// statement waits leaves the row ready, so the job is still refused and cleared, but `rq` matches
/// nothing and it is not counted as requeued); for a lost one `ri` inserts the queue row the start would (keyed `cascade:<id>`), and `r` points the job at
/// it, since an update of the missing row would match nothing and leave the job refused with no
/// clean-up. Lost is read from `dq`, never from `d`'s snapshot: a purge committing while the
/// statement runs would read as present there, and `rq` would then update nothing (rv910d).
/// Counted by the caller as `count(r)` and `count(rq) + count(ri)`.
pub(super) fn dead_refusal(p: &Refusal<'_>) -> String {
    format!(
        "d AS MATERIALIZED (SELECT o.id, o.queue_job FROM zn_cascade AS o \
         LEFT JOIN zn_job AS q ON q.tenant_id = o.tenant_id AND q.id = o.queue_job \
         WHERE o.tenant_id = $1::int8 AND o.state IN ({before}){skip} \
         AND (q.state = 'dead' OR q.id IS NULL) ORDER BY o.id LIMIT ${cap}::int8 \
         FOR UPDATE OF o SKIP LOCKED), \
         dq AS MATERIALIZED (SELECT g.id FROM zn_job AS g WHERE g.tenant_id = $1::int8 \
         AND g.id IN (SELECT d.queue_job FROM d) ORDER BY g.id FOR UPDATE OF g), \
         nq AS MATERIALIZED (SELECT d.id, CASE WHEN dq.id IS NULL \
         THEN nextval('\"zn_job__id__seq\"'::regclass) END AS q \
         FROM d LEFT JOIN dq ON dq.id = d.queue_job), \
         r AS (UPDATE zn_cascade AS x SET state = 'refused', ahead = NULL, code = NULL, \
         cursor = ${gone}::jsonb, queue_job = coalesce(nq.q, x.queue_job), updated_at = now() \
         FROM nq WHERE x.tenant_id = $1::int8 AND x.id = nq.id RETURNING 1), \
         rq AS (UPDATE zn_job AS g SET state = 'ready', attempts = 0, run_at = now(), \
         finished_at = NULL FROM dq WHERE g.tenant_id = $1::int8 AND g.id = dq.id \
         AND g.state = 'dead' RETURNING 1), \
         ri AS (INSERT INTO \"zn_job\" (\"id\", {columns}) OVERRIDING SYSTEM VALUE \
         SELECT nq.q, $1::int8, ${kind}::text, jsonb_build_object('job', nq.id), NULL::int8, \
         NULL::text, {attempts}, now(), 'cascade:' || nq.id::text FROM nq \
         WHERE nq.q IS NOT NULL RETURNING 1)",
        before = quoted(&super::BEFORE_NO_RETURN),
        skip = p.skip,
        cap = p.cap,
        gone = p.gone,
        kind = p.kind,
        attempts = p.attempts,
        columns = crate::queue::ENQUEUE_COLUMNS,
    )
}

// ── the phase holder rule, one copy (#936) ──

/// The phase states past the point of no return ([`PHASE`] without
/// [`super::BEFORE_NO_RETURN`]): a job in one keeps the phase whatever its queue job is, since an
/// operator's requeue resumes it.
pub(crate) const PAST: [&str; 2] = ["deleting", "blocked"];

/// Whether job `{o}` (its queue row `{q}`, left joined) holds the tenant's phase: in [`PHASE`],
/// and past its point of no return or with its queue job live ([`LIVE_QUEUE`]), or with its queue
/// job dead or gone unless `refused` (an SQL condition: the statement refuses it). The phase move
/// and the jobs route read the rule from here. The start's live count is another rule (the live
/// jobs, not the phase) and does not use it.
pub(crate) fn in_phase(o: &str, q: &str, refused: &str) -> String {
    format!(
        "({o}.state IN ({phase}) AND ({o}.state IN ({past}) OR {q}.state IN ({live}) \
         OR (({q}.state = 'dead' OR {q}.id IS NULL) AND NOT ({refused}))))",
        phase = quoted(&PHASE),
        past = quoted(&PAST),
        live = quoted(&LIVE_QUEUE),
    )
}

/// Whether job `{o}` (its queue row `{q}`) waits in `fencing` before job `{me}` (by
/// `(created_at, id)`) with its queue job live: `{me}` waits behind it.
pub(crate) fn fencing_before(o: &str, q: &str, me: &str) -> String {
    format!(
        "({o}.state = 'fencing' AND ({o}.created_at, {o}.id) < ({me}.created_at, {me}.id) \
         AND {q}.state IN ({live}))",
        live = quoted(&LIVE_QUEUE),
    )
}

/// The move into `checking` ([`Tx::cascade_phase`]): `$1` the tenant, `$2` the job, `$3` its
/// cursor once moved, `$4` the lock cap, `$5` the refused cursor, `$6` the queue kind. `a` is
/// materialized so it runs once, after `d` (review 2026-12-29a).
fn phase_sql() -> String {
    // The refused jobs' new queue rows take the attempt limit of the moving job's own queue row
    // (every start of a server gives the same one).
    let dead = dead_refusal(&Refusal {
        skip: " AND o.id <> $2::int8",
        cap: 4,
        gone: 5,
        kind: 6,
        attempts: "coalesce((SELECT mq.max_attempts FROM zn_cascade AS m \
                   JOIN zn_job AS mq ON mq.tenant_id = m.tenant_id AND mq.id = m.queue_job \
                   WHERE m.tenant_id = $1::int8 AND m.id = $2::int8), 1)",
    });
    format!(
        "WITH me AS (SELECT m.created_at, m.id FROM zn_cascade AS m \
         WHERE m.tenant_id = $1::int8 AND m.id = $2::int8), {dead}, \
         a AS MATERIALIZED (SELECT coalesce((SELECT o.id FROM zn_cascade AS o \
         LEFT JOIN zn_job AS q ON q.tenant_id = o.tenant_id AND q.id = o.queue_job \
         WHERE o.tenant_id = $1::int8 AND o.id <> $2::int8 AND {holds} \
         ORDER BY o.id LIMIT 1), \
         (SELECT o.id FROM zn_cascade AS o CROSS JOIN me \
         JOIN zn_job AS q ON q.tenant_id = o.tenant_id AND q.id = o.queue_job \
         WHERE o.tenant_id = $1::int8 AND {older} \
         ORDER BY o.created_at, o.id LIMIT 1)) AS id), \
         m AS (UPDATE zn_cascade AS c SET \
         state = CASE WHEN a.id IS NULL THEN 'checking' ELSE 'fencing' END, ahead = a.id, \
         cursor = CASE WHEN a.id IS NULL THEN $3::jsonb ELSE c.cursor END, \
         updated_at = now() FROM a \
         WHERE c.tenant_id = $1::int8 AND c.id = $2::int8 AND c.state = 'fencing' \
         RETURNING c.ahead) \
         SELECT (SELECT count(*) FROM m), (SELECT m.ahead FROM m), (SELECT count(*) FROM r), \
         (SELECT count(*) FROM rq) + (SELECT count(*) FROM ri)",
        holds = in_phase("o", "q", "o.id IN (SELECT d.id FROM d)"),
        older = fencing_before("o", "q", "me"),
    )
}

// ── the sweep's revisit of dead delete jobs (docs/decisions.md 2.2, #934) ──

/// The states of a job that ended: [`STATES`] less [`LIVE`].
pub(crate) const ENDED: [&str; 2] = ["refused", "done"];

/// `ZN_CASCADE_REVIVALS`'s default ([`Revive::cap`]): how many times the sweep makes an ended
/// job's dead queue job ready again before it leaves it dead for an operator.
pub const REVIVALS: u32 = 3;

/// The largest `ZN_CASCADE_REVIVALS` (rule 18): the backoff before the tenth revival is the sweep
/// period times 2^9, 512 hours (about 21 days) at an hourly sweep. The server also refuses a cap
/// whose last backoff, the period times 2^(cap - 1), is at least the dead retention
/// (`ZN_JOBS_KEEP_DEAD_H`, `ZN-H530`), so the purge never deletes a row before its last revival:
/// at the shortest retention (24 h) the cap is at most 5, at the default (30 days) at most 10.
pub const MAX_REVIVALS: u32 = 10;

/// How the revisit revives ended jobs' dead queue jobs ([`Tx::cascade_revisit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revive {
    /// The most revivals of one queue job (`ZN_CASCADE_REVIVALS`, 0 to [`MAX_REVIVALS`]); past
    /// it the queue job stays dead and is counted abandoned once.
    pub cap: u32,
    /// The sweep's period: a queue job revived `n` times is revived again only once it has been
    /// dead for this times 2^n (a backoff that doubles per revival).
    pub period: Duration,
}

/// What one revisit did ([`Tx::cascade_revisit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revisited {
    /// The tenant's jobs refused for a dead queue job before their point of no return.
    pub refused: u64,
    /// Of their queue jobs, those made `ready` again or enqueued anew.
    pub requeued: u64,
    /// Ended jobs' dead queue jobs made `ready` again.
    pub resumed: u64,
    /// Ended jobs' dead queue jobs past [`Revive::cap`] revivals, left dead and marked, each counted
    /// once.
    pub abandoned: u64,
    /// Whether the refusal read the lock cap of jobs, so more may be left (the revivals never chain:
    /// the next hourly revisit takes the rest).
    pub full: bool,
}

/// The revisit's revival of ended jobs' dead queue jobs, after the dead refusal's parts: `e` locks
/// the tenant's dead delete-job queue rows (over `zn_job__dead_kind__ix`, in id order, at most the
/// lock cap `$2`, `SKIP LOCKED` so it never waits) not yet marked abandoned whose job (the payload's
/// `job`, read only when it is a whole number) is ended and still points at them, and that are
/// either past the cap `$6` of revivals (the payload's `revivals`, 0 when absent or malformed) or
/// dead for at least the period `$7` (seconds) times 2^revivals; `eq` makes those under the cap
/// `ready` with their attempts restarted and their revivals counted in the payload, and `ea` marks
/// the others abandoned (`"abandoned": true`), so they age out with the dead retention. The jobs are
/// disjoint from `d`'s and their rows are not written, so the lock order (job rows, then queue
/// rows) holds.
fn revive_parts() -> String {
    format!(
        "e AS MATERIALIZED (SELECT g.id, c.n FROM zn_job AS g \
         CROSS JOIN LATERAL (SELECT CASE WHEN g.payload->>'revivals' ~ '^[0-9]{{1,4}}$' \
         THEN (g.payload->>'revivals')::int8 ELSE 0 END AS n) AS c \
         JOIN zn_cascade AS o ON o.tenant_id = g.tenant_id AND o.id = CASE \
         WHEN g.payload->>'job' ~ '^[0-9]{{1,18}}$' THEN (g.payload->>'job')::int8 END \
         WHERE g.tenant_id = $1::int8 AND g.kind = $4::text AND g.state = 'dead' \
         AND NOT (g.payload ? 'abandoned') AND o.queue_job = g.id AND o.state IN ({ended}) \
         AND (c.n >= $6::int8 OR coalesce(g.finished_at, '-infinity'::timestamptz) \
         <= now() - make_interval(secs => $7::float8 * power(2::float8, least(c.n, 30)))) \
         ORDER BY g.id LIMIT $2::int8 FOR UPDATE OF g SKIP LOCKED), \
         eq AS (UPDATE zn_job AS g SET state = 'ready', attempts = 0, run_at = now(), \
         finished_at = NULL, payload = g.payload || jsonb_build_object('revivals', e.n + 1) \
         FROM e WHERE g.tenant_id = $1::int8 AND g.id = e.id AND e.n < $6::int8 \
         AND g.state = 'dead' RETURNING 1), \
         ea AS (UPDATE zn_job AS g SET payload = g.payload || jsonb_build_object('abandoned', true) \
         FROM e WHERE g.tenant_id = $1::int8 AND g.id = e.id AND e.n >= $6::int8 \
         AND g.state = 'dead' RETURNING 1)",
        ended = quoted(&ENDED),
    )
}

impl Tx {
    /// The hourly sweep's part `cascade`: the dead refusal of the phase move and the start
    /// ([`dead_refusal`]), so a dead job no later start or phase move of its tenant visits is
    /// refused and its queue job made ready, then the revival of ended jobs' dead queue jobs
    /// ([`revive_parts`]) under `revive`'s backoff and cap, so a refused job's clean-up and a
    /// finished one's retention resume, and a queue job that keeps failing is left to an
    /// operator's `zn jobs requeue`. A purged job's new queue row takes `max_attempts`. One
    /// statement; a second revisit at once changes nothing the first changed.
    ///
    /// # Errors
    /// `ZN-S399` (nothing sent) for a cap above [`MAX_REVIVALS`]; as [`Tx::cascade_job`].
    pub async fn cascade_revisit(
        &self,
        max_attempts: u32,
        revive: Revive,
    ) -> Result<Revisited, DbError> {
        let st = revisit_statement(self.tenant().0, self.lock_cap(), max_attempts, revive);
        let rows = self.rows(self.tenant(), st).await?;
        let Some(
            [
                Some(Value::Int(refused)),
                Some(Value::Int(requeued)),
                Some(Value::Int(resumed)),
                Some(Value::Int(abandoned)),
                Some(Value::Bool(full)),
            ],
        ) = rows.first().map(Vec::as_slice)
        else {
            return Err(shape("a revisit"));
        };
        let n = |v: i64| u64::try_from(v).map_err(|_| shape("a revisit"));
        let revisited = Revisited {
            refused: n(*refused)?,
            requeued: n(*requeued)?,
            resumed: n(*resumed)?,
            abandoned: n(*abandoned)?,
            full: *full,
        };
        self.keep_dead([
            revisited.refused,
            revisited.requeued,
            revisited.resumed,
            revisited.abandoned,
        ]);
        Ok(revisited)
    }
}

fn revisit_statement(
    tenant: i64,
    cap: u32,
    max_attempts: u32,
    revive: Revive,
) -> Result<Statement, RenderError> {
    if revive.cap > MAX_REVIVALS {
        return Err(RenderError::Cascade("a revival cap above MAX_REVIVALS"));
    }
    let gone = cursor(&Cursor::Refused {
        refusal: None,
        clean: super::cursor::Clean::Work,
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
            "WITH {dead}, {revive} SELECT (SELECT count(*) FROM r), \
             (SELECT count(*) FROM rq) + (SELECT count(*) FROM ri), \
             (SELECT count(*) FROM eq), (SELECT count(*) FROM ea), \
             (SELECT count(*) FROM d) >= $2::int8",
            revive = revive_parts(),
        ),
        params: vec![
            int(tenant),
            int(i64::from(cap)),
            gone,
            Some(Value::Text(super::JOB_KIND.to_owned())),
            int(i64::from(max_attempts)),
            int(i64::from(revive.cap)),
            Some(Value::Float(revive.period.as_secs_f64())),
        ],
    })
}

#[cfg(test)]
mod tests;
