//! The job queue's statements (docs/decisions.md 2.3): fixed and parameterised, each run in a [`Tx`] of
//! one tenant and filtered on that tenant besides row-level security. The query model has no `FOR
//! UPDATE SKIP LOCKED`, `ON CONFLICT` or advisory locks, and only the queue needs them, so they live
//! here, next to the tables they read ([`tables`]).
//!
//! Every time is the database's (`now()` of the statement's transaction), so workers on different
//! machines agree on when a lease ends. Times cross as whole epoch seconds, except a lease's length
//! (fractional seconds, so a worker's own deadline never outlives it).

mod give_back;
mod requeue;
mod tables;
mod tick;

use serde_json::Value as Json;

use crate::db::{Answer, Fixed, Row, Tx};
use crate::error::DbError;
use crate::query::{Statement, TenantId, Value};

pub use give_back::{GIVE_BACK, give_back_item, given_back};
pub use requeue::{
    PICK_BY_ID, PICK_BY_KIND, Picked, RequeueScope, pick_item, picked_of, requeue_item,
};
pub use tables::{
    dead_kind_index, lease_indexes, lease_kind_indexes, purge_index, running_kind_index, tables,
};
// Appended: the state index leaves (#595).
pub use requeue::REQUEUE;
pub use tables::state_index_drop;
// Appended: parked jobs (#753).
pub use tables::parked_states;
pub use tick::{
    FIRINGS, Firings, defer_due_item, defer_unknown_item, firings_item, firings_of, schedules_item,
    schedules_of, set_schedules_item, tick_item, tick_of,
};
// Appended: schedules keep their firings (#994).
pub use tables::parked_kind_index;
pub use tick::{schedules_held_item, schedules_held_of, tick_wait_item, wake_missed_item};
// Appended: the older parked index leaves (#1028).
pub use tables::parked_index_drop;

/// The queue: one row per job.
pub const JOB_TABLE: &str = "zn_job";
/// When each schedule of the tenant fires next.
pub const SCHEDULE_TABLE: &str = "zn_job_schedule";
/// Job states: waiting for `run_at`, leased by a worker, finished, given up, then (`jobs-0010-parked`,
/// #753) set aside while the tenant is suspended ([`unpark_item`] makes it `ready` again), and held
/// by a live job until it releases it (reserved for #749, written by nothing yet). The first four
/// are the ones `jobs-0001-queue` was released with ([`RELEASED_STATES`]).
pub const STATES: [&str; 6] = ["ready", "running", "done", "dead", "parked", "held"];
/// How many of [`STATES`] the check of `jobs-0001-queue` allows: a released migration builds what it
/// was released with, and `jobs-0010-parked` widens it.
pub const RELEASED_STATES: usize = 4;
/// The most expired last-attempt jobs one lease buries ([`Ask::bury`], the top of `ZN_JOBS_BURY_PAGE`):
/// a lease's burial stays a few milliseconds and its locks a bounded set however large the backlog.
pub const BURY_MAX: u32 = 10_000;
/// The kinds a lease's walk of the tenant's ready (and of its running) kinds reads past the ones the
/// worker knows, when it looks for jobs no worker ran within the grace ([`Unhandled`]): the walk is
/// one index descent per kind, so a tenant holding more unknown kinds than this has the first ones
/// by name buried first, and the walk reaches the rest once those are gone.
pub const KIND_WALK: u32 = 1_000;
/// The most kind names of the jobs one lease buried for having no handler that it reports (in
/// [`LEASE`]'s text as the literal 10): the log line names them, bounded however many kinds there are.
pub const UNHANDLED_NAMES: usize = 10;
/// The cron of a schedule state written where the schedule is born (an install, an upgrade, a new
/// tenant): matching no cron, it makes the next tick compute the first firing (never one in the
/// past), and its `next_at` of now makes the tenant due for that tick.
pub const PENDING_CRON: &str = "";
/// The advisory-lock namespace of the tick (`znjb`): the seed of the 64-bit hash of the tenant id
/// that keys the tenant's tick lock.
pub const TICK_LOCK: i32 = 0x7a6e_6a62;

const ENQUEUE: &str = "INSERT INTO \"zn_job\" (\"tenant_id\", \"kind\", \"payload\", \"run_as_user\", \
     \"run_as_role\", \"max_attempts\", \"run_at\", \"idempotency_key\") VALUES ($1::int8, $2::text, \
     $3::jsonb, $4::int8, $5::text, $6::int8, now() + make_interval(secs => $7::float8), $8::text) \
     ON CONFLICT (\"tenant_id\", \"idempotency_key\") DO NOTHING RETURNING \"id\"";
/// One kind set's candidates for [`LEASE`], `$kinds` its kinds (a JSON array) and `$limit` its most
/// rows. Two index-ordered branches, never one `OR` that sorts the tenant's whole due set (audit 3
/// T6): per kind the oldest ready jobs (`(tenant_id, kind, run_at, id) WHERE state = 'ready'`), and
/// per kind the running jobs whose lease ran out with attempts left (`(tenant_id, kind, lease_until)
/// WHERE state = 'running' AND attempts < max_attempts`, #598: one range per kind, so a backlog of
/// expired jobs of kinds the worker does not run is never read), each at most `$limit` rows; the
/// oldest `$limit` of them by `run_at` are leased. The expired branch runs only when `sk` walked a
/// kind, and `sk` walks only when the tenant holds a lease that ran out (one descent of
/// `zn_job__running__ix (tenant_id, lease_until) WHERE state = 'running'`, the due listing's lease
/// half), so an idle tenant, and a busy one whose leases all hold, pays that one descent, never one
/// per kind (rv659: 200 kinds cost 406 buffers on every lease before). A limit of 0 reads nothing (the `Limit` node never starts its
/// input). Each candidate also says since when it was due (`due`): a ready job since its `run_at`, an
/// expired one since its lease ran out (`lease_until`, never null there: the branch reads
/// `lease_until < now()`), so the lease a dead worker held is never counted as queue wait.
macro_rules! candidates {
    ($kinds:literal, $limit:literal) => {
        concat!(
            "SELECT d.\"id\", d.\"run_at\", d.\"due\" FROM (SELECT r.\"id\", r.\"run_at\", ",
            "r.\"run_at\" AS \"due\" ",
            "FROM unnest(ARRAY(SELECT jsonb_array_elements_text(",
            $kinds,
            "::jsonb))) AS k(\"kind\") CROSS JOIN LATERAL (SELECT q.\"id\", q.\"run_at\" ",
            "FROM \"zn_job\" AS q WHERE q.\"tenant_id\" = $1::int8 AND q.\"state\" = 'ready' ",
            "AND q.\"kind\" = k.\"kind\" AND q.\"run_at\" <= now() ORDER BY q.\"run_at\", q.\"id\" ",
            "LIMIT ",
            $limit,
            "::int8 FOR UPDATE SKIP LOCKED) AS r UNION ALL SELECT e.\"id\", e.\"run_at\", ",
            "e.\"lease_until\" ",
            "FROM unnest(ARRAY(SELECT jsonb_array_elements_text(",
            $kinds,
            "::jsonb))) AS v(\"kind\") CROSS JOIN LATERAL (SELECT x.\"id\", x.\"run_at\", ",
            "x.\"lease_until\" FROM \"zn_job\" AS x WHERE x.\"tenant_id\" = $1::int8 ",
            "AND x.\"state\" = 'running' AND x.\"kind\" = v.\"kind\" AND x.\"lease_until\" < now() ",
            "AND x.\"attempts\" < x.\"max_attempts\" ORDER BY x.\"lease_until\" LIMIT ",
            $limit,
            "::int8 FOR UPDATE SKIP LOCKED) AS e WHERE EXISTS (SELECT 1 FROM sk ",
            "WHERE sk.\"kind\" IS NOT NULL)) AS d ORDER BY d.\"run_at\", d.\"id\" LIMIT ",
            $limit,
            "::int8"
        )
    };
}

/// The distinct kinds of the tenant's jobs in one state, one index descent each in kind order (a loose
/// index scan), at most `$10` of them: `$name` the CTE, `$state` the state's condition on `q`, `$gate`
/// the anchor's condition.
macro_rules! kinds_walk {
    ($name:literal, $state:literal, $gate:literal) => {
        concat!(
            $name,
            " (\"n\", \"kind\") AS (SELECT 1, (SELECT q.\"kind\" FROM \"zn_job\" AS q ",
            "WHERE q.\"tenant_id\" = $1::int8 AND ",
            $state,
            " ORDER BY q.\"kind\" LIMIT 1)",
            $gate,
            " UNION ALL SELECT r.\"n\" + 1, (SELECT q.\"kind\" FROM \"zn_job\" AS q ",
            "WHERE q.\"tenant_id\" = $1::int8 AND ",
            $state,
            " AND q.\"kind\" > r.\"kind\" ORDER BY q.\"kind\" LIMIT 1) FROM ",
            $name,
            " AS r WHERE r.\"kind\" IS NOT NULL AND r.\"n\" < $10::int8)"
        )
    };
}

/// The jobs of one state whose kind is none of `$8` (the kinds the worker knows) and which have been
/// due for longer than the grace `$9` (seconds; NULL buries nothing): per walked kind (`$walk`) one
/// range of its index (`$cond` and `$order` on `q`), at most `$7` in all.
macro_rules! unhandled {
    ($walk:literal, $cond:literal, $order:literal) => {
        concat!(
            "(SELECT y.\"id\" FROM ",
            $walk,
            " CROSS JOIN LATERAL (SELECT q.\"id\" FROM \"zn_job\" AS q ",
            "WHERE q.\"tenant_id\" = $1::int8 AND q.\"kind\" = ",
            $walk,
            ".\"kind\" AND ",
            $cond,
            " ORDER BY ",
            $order,
            " LIMIT $7::int8 FOR UPDATE SKIP LOCKED) AS y WHERE ",
            $walk,
            ".\"kind\" IS NOT NULL AND ",
            $walk,
            ".\"kind\" NOT IN (SELECT jsonb_array_elements_text($8::jsonb)) LIMIT $7::int8)"
        )
    };
}

/// The kinds a lease parks (#753): those of `$8` (every kind the worker knows) that it does not
/// lease now (none of `$4` and `$6`), and none at all unless `$11` (the tenant is suspended,
/// `Ask::park`), so every other lease reads nothing here. Kinds outside `$8` are left to the burial
/// of kinds no worker runs (`o`), so no row is in both.
macro_rules! park_kinds {
    () => {
        concat!(
            "unnest(ARRAY(SELECT e.\"kind\" FROM jsonb_array_elements_text($8::jsonb) AS e(\"kind\") ",
            "WHERE $11::bool AND NOT $4::jsonb ? e.\"kind\" AND NOT $6::jsonb ? e.\"kind\"))"
        )
    };
}

/// A visit's whole lease in one statement (MR-5, docs/decisions.md 2.3): the burial of up to `$7` of
/// the running jobs whose lease ran out on their last attempt (`x` picks them over
/// `zn_job__last_attempt__ix`, oldest lease first and skipping rows another transaction holds, and
/// `b` buries them; the rows the lease's expired branch never takes: `attempts >= max_attempts`
/// against `<`; a backlog past `$7` is left to the next leases, so one lease never locks or writes an
/// unbounded set), the burial of up to `$7` ready and up to `$7` expired jobs (attempts left) of kinds
/// none of `$8`, due for longer than the grace `$9` (`o` and `ob`, `ZN-J820`, #598: `rk` and `sk` walk
/// the tenant's distinct ready and running kinds, one descent each and at most `$10`; the ready walk
/// starts only when the tenant's oldest ready job is past the grace, the running walk only when its
/// oldest lease ran out, one descent each), up to `$2` plain
/// jobs of the kinds `$4` (`p`) and up to `$5` effect jobs of the kinds `$6` (`f`), each set with its
/// own limit, so an effect job never takes a writer slot's place and the per-tenant caps stay those of
/// two leases. `$8` holds `$4` and `$6` ([`lease_statement`] adds them), so `o` never takes a row `p` or
/// `f` may lease. The two kind sets are disjoint by contract ([`Ask`]); should one kind be in both,
/// its job is still leased once, as a plain one (`f` leaves out what `p` took). The candidates are
/// `MATERIALIZED` CTEs, evaluated exactly once: as `UPDATE ... WHERE id IN (SELECT ... LIMIT n FOR
/// UPDATE SKIP LOCKED)` the planner may run the subquery again for each row, and a rerun skips the
/// rows the statement itself just updated, so one lease could take more than its limit. Each lease
/// counts an attempt, sets `lease_until` `$3` seconds after the transaction's start and a new token.
///
/// Rows: the burial count first on every row, then the leased job, whether it is an effect job and
/// how long it had been due (microseconds from its `due`, the `run_at` of a ready job or the
/// `lease_until` of an expired one, to the transaction's start, never negative), then the count of
/// jobs buried for having no handler and the first [`UNHANDLED_NAMES`] of their kinds by name (a JSON
/// array, for the log line), then, for a lease that took nothing, the milliseconds until its first
/// burial of a job no worker runs ([`Leases::bury_in`], #776: `dk` walks the tenant's distinct ready
/// kinds with the oldest `run_at` of each, one descent of `zn_job__kind_ready__ix` per kind and at
/// most `$10`, only when `c` took nothing; NULL when a due one is of a kind of `$8`, when `sk` walked
/// a kind, or when the walk reached `$10`); plain jobs first, each set in lease order (`run_at`, then
/// `id`), and last the count of jobs it parked. A lease that took nothing answers one row with the
/// counts and no job.
///
/// Under `$11` (a suspended tenant, [`Ask::park`], #753) `pk` and `pb` also park up to `$7` ready
/// jobs and up to `$7` running jobs whose lease ran out with attempts left, of the kinds the worker
/// knows and does not lease now ([`park_kinds`]): per kind one range of `zn_job__kind_ready__ix`
/// and of `zn_job__kind_lease__ix` (the running branch only when `sk` walked a kind, as the lease's
/// expired branch), skipping rows another transaction holds. A parked job keeps its attempts,
/// payload and key, loses its lease, and keeps its `run_at` (a running one gets now), so the unpark
/// ([`unpark_item`]) needs to know nothing of where it came from. The rows are none of `x`'s (attempts
/// left against none), `o`'s (kinds of `$8` against none of them) and `p`'s and `f`'s (kinds outside
/// `$4` and `$6`), so no row is in two data-modifying CTEs. Without `$11` the kinds are empty and
/// `pk` reads nothing.
/// Public so the plan gate (`tests/queue_plans.rs`) explains exactly this text.
pub const LEASE: &str = concat!(
    "WITH RECURSIVE x AS MATERIALIZED (SELECT z.\"id\" FROM \"zn_job\" AS z ",
    "WHERE z.\"tenant_id\" = $1::int8 ",
    "AND z.\"state\" = 'running' AND z.\"lease_until\" < now() ",
    "AND z.\"attempts\" >= z.\"max_attempts\" ORDER BY z.\"lease_until\" LIMIT $7::int8 ",
    "FOR UPDATE SKIP LOCKED), ",
    "b AS (UPDATE \"zn_job\" AS g SET \"state\" = 'dead', \"finished_at\" = now(), ",
    "\"lease_until\" = NULL, \"lease_token\" = NULL, ",
    "\"last_error\" = 'ZN-J704: the lease ran out on the last attempt' ",
    "FROM x WHERE g.\"tenant_id\" = $1::int8 AND g.\"id\" = x.\"id\" RETURNING 1), ",
    kinds_walk!(
        "rk",
        "q.\"state\" = 'ready'",
        " WHERE (SELECT w.\"run_at\" FROM \"zn_job\" AS w WHERE w.\"tenant_id\" = $1::int8 \
         AND w.\"state\" = 'ready' ORDER BY w.\"run_at\" LIMIT 1) < now() - \
         make_interval(secs => $9::float8)"
    ),
    ", ",
    kinds_walk!(
        "sk",
        "q.\"state\" = 'running' AND q.\"attempts\" < q.\"max_attempts\"",
        " WHERE (SELECT w.\"lease_until\" FROM \"zn_job\" AS w WHERE w.\"tenant_id\" = $1::int8 \
         AND w.\"state\" = 'running' ORDER BY w.\"lease_until\" LIMIT 1) < now()"
    ),
    ", o AS MATERIALIZED (",
    unhandled!(
        "rk",
        "q.\"state\" = 'ready' AND q.\"run_at\" < now() - make_interval(secs => $9::float8)",
        "q.\"run_at\", q.\"id\""
    ),
    " UNION ALL ",
    unhandled!(
        "sk",
        "q.\"state\" = 'running' AND q.\"lease_until\" < now() - \
         make_interval(secs => $9::float8) AND q.\"attempts\" < q.\"max_attempts\"",
        "q.\"lease_until\""
    ),
    "), ob AS (UPDATE \"zn_job\" AS g SET \"state\" = 'dead', \"finished_at\" = now(), ",
    "\"lease_until\" = NULL, \"lease_token\" = NULL, ",
    "\"last_error\" = 'ZN-J820: no worker ran this kind within the grace' ",
    "FROM o WHERE g.\"tenant_id\" = $1::int8 AND g.\"id\" = o.\"id\" RETURNING g.\"kind\"), ",
    "pk AS MATERIALIZED ((SELECT y.\"id\" FROM ",
    park_kinds!(),
    " AS v(\"kind\") CROSS JOIN LATERAL (SELECT q.\"id\" FROM \"zn_job\" AS q ",
    "WHERE q.\"tenant_id\" = $1::int8 AND q.\"state\" = 'ready' AND q.\"kind\" = v.\"kind\" ",
    "ORDER BY q.\"run_at\", q.\"id\" LIMIT $7::int8 FOR UPDATE SKIP LOCKED) AS y LIMIT $7::int8) ",
    "UNION ALL (SELECT y.\"id\" FROM ",
    park_kinds!(),
    " AS v(\"kind\") CROSS JOIN LATERAL (SELECT q.\"id\" FROM \"zn_job\" AS q ",
    "WHERE q.\"tenant_id\" = $1::int8 AND q.\"state\" = 'running' AND q.\"kind\" = v.\"kind\" ",
    "AND q.\"lease_until\" < now() AND q.\"attempts\" < q.\"max_attempts\" ",
    "ORDER BY q.\"lease_until\" LIMIT $7::int8 FOR UPDATE SKIP LOCKED) AS y ",
    "WHERE EXISTS (SELECT 1 FROM sk WHERE sk.\"kind\" IS NOT NULL) LIMIT $7::int8)), ",
    "pb AS (UPDATE \"zn_job\" AS g SET \"state\" = 'parked', ",
    "\"run_at\" = CASE WHEN g.\"state\" = 'running' THEN now() ELSE g.\"run_at\" END, ",
    "\"lease_until\" = NULL, \"lease_token\" = NULL ",
    "FROM pk WHERE g.\"tenant_id\" = $1::int8 AND g.\"id\" = pk.\"id\" RETURNING 1), ",
    "p AS MATERIALIZED (",
    candidates!("$4", "$2"),
    "), f AS MATERIALIZED (",
    candidates!("$6", "$5"),
    "), c AS MATERIALIZED (SELECT p.\"id\", p.\"run_at\", p.\"due\", false AS \"effect\" FROM p ",
    "UNION ALL SELECT f.\"id\", f.\"run_at\", f.\"due\", true FROM f ",
    "WHERE f.\"id\" NOT IN (SELECT p.\"id\" FROM p)), ",
    "dk (\"n\", \"kind\", \"run_at\") AS ((SELECT 1, q.\"kind\", q.\"run_at\" FROM \"zn_job\" AS q ",
    "WHERE q.\"tenant_id\" = $1::int8 AND q.\"state\" = 'ready' AND $9::float8 IS NOT NULL ",
    "AND NOT EXISTS (SELECT 1 FROM c) ORDER BY q.\"kind\", q.\"run_at\" LIMIT 1) ",
    "UNION ALL SELECT r.\"n\" + 1, s.\"kind\", s.\"run_at\" FROM dk AS r CROSS JOIN LATERAL ",
    "(SELECT q.\"kind\", q.\"run_at\" FROM \"zn_job\" AS q WHERE q.\"tenant_id\" = $1::int8 ",
    "AND q.\"state\" = 'ready' AND q.\"kind\" > r.\"kind\" ORDER BY q.\"kind\", q.\"run_at\" ",
    "LIMIT 1) AS s WHERE r.\"n\" < $10::int8), ",
    "u AS (UPDATE \"zn_job\" AS j SET \"state\" = 'running', \"attempts\" = j.\"attempts\" + 1, ",
    "\"lease_until\" = now() + make_interval(secs => $3::float8), ",
    "\"lease_token\" = gen_random_uuid()::text ",
    "FROM c WHERE j.\"tenant_id\" = $1::int8 AND j.\"id\" = c.\"id\" ",
    "RETURNING j.\"id\", j.\"kind\", j.\"payload\", j.\"run_as_user\", j.\"run_as_role\", ",
    "j.\"attempts\", j.\"max_attempts\", j.\"lease_token\", j.\"created_at\"), ",
    "n AS (SELECT (SELECT count(*) FROM b) AS \"buried\", ",
    "(SELECT count(*) FROM ob) AS \"unhandled\", ",
    "(SELECT coalesce(jsonb_agg(k.\"kind\" ORDER BY k.\"kind\"), '[]'::jsonb) FROM (SELECT DISTINCT ",
    "ob.\"kind\" FROM ob ORDER BY 1 LIMIT 10) AS k) AS \"kinds\", ",
    "(SELECT CASE WHEN w.\"stop\" THEN NULL WHEN w.\"secs\" < 0 THEN 0 ",
    "ELSE ceil(w.\"secs\" * 1000)::int8 END FROM (SELECT count(*) >= $10::int8 ",
    "OR bool_or(d.\"run_at\" <= now() AND $8::jsonb ? d.\"kind\") ",
    "OR EXISTS (SELECT 1 FROM sk WHERE sk.\"kind\" IS NOT NULL) AS \"stop\", ",
    "extract(epoch FROM min(d.\"run_at\") FILTER (WHERE NOT $8::jsonb ? d.\"kind\") ",
    "+ make_interval(secs => $9::float8) - now()) AS \"secs\" FROM dk AS d) AS w) ",
    "AS \"bury_in\", (SELECT count(*) FROM pb) AS \"parked\") ",
    "SELECT n.\"buried\", u.\"id\", u.\"kind\", u.\"payload\", u.\"run_as_user\", u.\"run_as_role\", ",
    "u.\"attempts\", u.\"max_attempts\", u.\"lease_token\", c.\"effect\", ",
    "greatest(0, extract(epoch FROM now() - c.\"due\") * 1000000)::int8, n.\"unhandled\", n.\"kinds\", ",
    "n.\"bury_in\", n.\"parked\", ",
    "greatest(0, extract(epoch FROM now() - u.\"created_at\") * 1000000)::int8 ",
    "FROM n LEFT JOIN (u JOIN c ON c.\"id\" = u.\"id\") ON true ",
    "ORDER BY c.\"effect\", c.\"run_at\", c.\"id\""
);
/// Matches only while the lease is the caller's: same token, still running.
const HELD: &str = "WHERE \"tenant_id\" = $1::int8 AND \"id\" = $2::int8 AND \"state\" = 'running' \
     AND \"lease_token\" = $3::text";
const COMPLETE: &str = "UPDATE \"zn_job\" SET \"state\" = 'done', \"finished_at\" = now(), \
     \"lease_until\" = NULL, \"lease_token\" = NULL, \"last_error\" = NULL ";
const RETRY: &str = "UPDATE \"zn_job\" SET \"state\" = 'ready', \
     \"run_at\" = now() + make_interval(secs => $4::float8), \"lease_until\" = NULL, \
     \"lease_token\" = NULL, \"last_error\" = $5::text ";
const BURY: &str = "UPDATE \"zn_job\" SET \"state\" = 'dead', \"finished_at\" = now(), \
     \"lease_until\" = NULL, \"lease_token\" = NULL, \"last_error\" = $4::text ";
/// The tenant's lock keyed on 64 bits (`hashtextextended` of its id, seeded with [`TICK_LOCK`]): two
/// tenants share one practically never (a 64-bit hash collision; they would only take turns), never
/// because their ids agree in the low 32 bits as with the old `int4` key.
const TICK: &str = "SELECT pg_try_advisory_xact_lock(hashtextextended($2::int8::text, $1::int8)), \
     floor(extract(epoch FROM now()))::int8";
const SCHEDULES: &str = "SELECT \"name\", \"cron\", floor(extract(epoch FROM \"next_at\"))::int8, \
     \"missed\" FROM \"zn_job_schedule\" WHERE \"tenant_id\" = $1::int8";
/// Every state of `$2` (`[{name, cron, next_at, missed}]`, names distinct) in one statement.
const SET_SCHEDULES: &str = "INSERT INTO \"zn_job_schedule\" (\"tenant_id\", \"name\", \"cron\", \
     \"next_at\", \"missed\") SELECT $1::int8, x.\"name\", x.\"cron\", to_timestamp(x.\"next_at\"), \
     x.\"missed\" FROM jsonb_to_recordset($2::jsonb) AS x(\"name\" text, \"cron\" text, \
     \"next_at\" float8, \"missed\" bool) ON CONFLICT (\"tenant_id\", \"name\") DO UPDATE SET \"cron\" = EXCLUDED.\"cron\", \
     \"next_at\" = EXCLUDED.\"next_at\", \"missed\" = EXCLUDED.\"missed\"";
/// Of the kinds `$2`, those with a job waiting, running or parked: a schedule of such a kind skips its
/// firing. Per kind one `LATERAL` probe with `LIMIT 1` on the ready index (`(tenant_id, kind, run_at,
/// id) WHERE state = 'ready'`), on `zn_job__running_kind__ix` and on `zn_job__parked_kind__ix`; never
/// a scan of the tenant's backlog. Not
/// `EXISTS ... OR EXISTS`: the planner may turn that into a hashed subplan that reads every ready row
/// of the tenant (13,336 buffers with 1,000,000 ready jobs of another kind, `tests/queue_plans.rs`),
/// while a `LATERAL ... LIMIT` stays a parameterized probe. The ready probe is ordered as its index:
/// with one kind in the table the planner takes `kind = k.kind` to match every row and would read
/// the table until the first match (a sequential scan of the whole backlog when the kind has none).
/// Public so the plan gate (`tests/queue_plans.rs`) explains exactly this text.
pub const BUSY_KINDS: &str = "SELECT k.\"kind\" FROM \
     unnest(ARRAY(SELECT jsonb_array_elements_text($2::jsonb))) AS k(\"kind\") \
     CROSS JOIN LATERAL (SELECT 1 FROM ((SELECT 1 FROM \"zn_job\" AS q \
     WHERE q.\"tenant_id\" = $1::int8 AND q.\"state\" = 'ready' AND q.\"kind\" = k.\"kind\" \
     ORDER BY q.\"kind\", q.\"run_at\", q.\"id\" LIMIT 1) \
     UNION ALL (SELECT 1 FROM \"zn_job\" AS x WHERE x.\"tenant_id\" = $1::int8 \
     AND x.\"state\" = 'running' AND x.\"kind\" = k.\"kind\" LIMIT 1) \
     UNION ALL (SELECT 1 FROM \"zn_job\" AS y WHERE y.\"tenant_id\" = $1::int8 \
     AND y.\"state\" = 'parked' AND y.\"kind\" = k.\"kind\" LIMIT 1)) AS b LIMIT 1) AS busy";
/// The tenant's schedule states for exactly the schedules `$2` (`[{name, cron}]`): a missing one, or
/// one whose cron changed, becomes pending ([`PENDING_CRON`], due now) with no firing missed (one
/// missed under the old cron is not made up); one already at its cron, or already pending, is left
/// alone (an overdue firing still fires once); one no longer listed is deleted, so no stale state
/// keeps a tenant due.
const SCHEDULE_STATE: &str = "WITH s AS (SELECT x.\"name\", x.\"cron\" \
     FROM jsonb_to_recordset($2::jsonb) AS x(\"name\" text, \"cron\" text)), \
     gone AS (DELETE FROM \"zn_job_schedule\" AS g WHERE g.\"tenant_id\" = $1::int8 \
     AND g.\"name\" NOT IN (SELECT s.\"name\" FROM s)) \
     INSERT INTO \"zn_job_schedule\" (\"tenant_id\", \"name\", \"cron\", \"next_at\") \
     SELECT $1::int8, s.\"name\", '', now() FROM s WHERE NOT EXISTS (SELECT 1 \
     FROM \"zn_job_schedule\" AS j WHERE j.\"tenant_id\" = $1::int8 AND j.\"name\" = s.\"name\" \
     AND (j.\"cron\" = s.\"cron\" OR j.\"cron\" = '')) \
     ON CONFLICT (\"tenant_id\", \"name\") DO UPDATE SET \"cron\" = EXCLUDED.\"cron\", \
     \"next_at\" = EXCLUDED.\"next_at\", \"missed\" = false";
/// Makes due now every schedule of the tenant that missed a firing while it was not admitted, so the
/// next tick runs it once (one run for every missed firing) and clears the mark.
const WAKE_MISSED: &str = "UPDATE \"zn_job_schedule\" SET \"next_at\" = now() \
     WHERE \"tenant_id\" = $1::int8 AND \"missed\" AND \"next_at\" > now()";
/// Moves every due schedule of the tenant `$2` seconds ahead: after a tick that failed, so no row
/// stays overdue (an overdue row takes a place in the cross-tenant listing's window of the oldest
/// due rows, docs/decisions.md 7.1). Rows another transaction holds are skipped, never waited for
/// (the tick may have failed on exactly that lock); the candidates are read once (a materialized
/// CTE, as the lease).
const DEFER_DUE: &str = "WITH d AS MATERIALIZED (SELECT \"name\" FROM \"zn_job_schedule\" \
     WHERE \"tenant_id\" = $1::int8 AND \"next_at\" <= now() FOR UPDATE SKIP LOCKED) \
     UPDATE \"zn_job_schedule\" AS s SET \"next_at\" = now() + make_interval(secs => $2::float8) \
     FROM d WHERE s.\"tenant_id\" = $1::int8 AND s.\"name\" = d.\"name\"";
/// The same for the due schedules not among `$3` (names): schedules this worker does not run (a
/// newer release's during a rolling deploy). Rows another transaction holds are skipped.
const DEFER_UNKNOWN: &str = "WITH d AS MATERIALIZED (SELECT \"name\" FROM \"zn_job_schedule\" \
     WHERE \"tenant_id\" = $1::int8 AND \"next_at\" <= now() \
     AND \"name\" NOT IN (SELECT jsonb_array_elements_text($3::jsonb)) FOR UPDATE SKIP LOCKED) \
     UPDATE \"zn_job_schedule\" AS s SET \"next_at\" = now() + make_interval(secs => $2::float8) \
     FROM d WHERE s.\"tenant_id\" = $1::int8 AND s.\"name\" = d.\"name\"";
/// Deletes up to `$4` jobs of tenant `$1` finished (`done`) more than `$2` seconds ago or buried
/// (`dead`) more than `$3` seconds ago. Each branch names its state as a constant, so the condition
/// implies the filter of `zn_job__finished__ix` ([`purge_index`]) and the purge reads that index.
/// The page `m` is locked first and its rows are then deleted by their place, the form of [`UNPARK`]
/// (#1028), so the outer `DELETE` names no state.
///
/// `FOR UPDATE` waits for a row another transaction holds and then checks the page's conditions on
/// the row as that transaction left it: one a requeue made `ready` meanwhile ([`requeue_item`]) drops
/// out of the page and is kept (#660), and the next due row takes its place. A row changed but still
/// due is locked and not deleted, because its new place is later than the statement's snapshot. A
/// page can then delete fewer than `$4` while due rows remain; the next sweep takes them.
///
/// The purge and the requeue's pick by kind ([`PICK_BY_KIND`]) both wait for the rows they lock, the
/// pick in the order of `id` and the purge in the order its scan finds them, which is not fixed. They
/// stay apart because the pick takes the rows finished at or after `now() - keep` and the purge the
/// ones before it, both with `ZN_JOBS_KEEP_DEAD_H`. A row that crosses that line between the two
/// `now()`, or a command run with another keep, can be in both pages. Two such rows locked in opposite
/// orders deadlock: Postgres ends one side (`40P01`), which rolls back whole, and the other goes on.
pub const PURGE: &str = "WITH m AS MATERIALIZED (SELECT ctid AS \"at\", 1 AS \"a\", 1 AS \"b\" \
     FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 AND ((\"state\" = 'done' \
     AND \"finished_at\" < now() - make_interval(secs => $2::float8)) OR (\"state\" = 'dead' \
     AND \"finished_at\" < now() - make_interval(secs => $3::float8))) LIMIT $4::int8 FOR UPDATE) \
     DELETE FROM \"zn_job\" AS g USING m \
     WHERE g.\"tenant_id\" = $1::int8 AND g.ctid = m.\"at\" AND m.\"a\" = 1 AND m.\"b\" = 1";
/// Every job of `$2` (`[{kind, payload, run_as_user, run_as_role, max_attempts, delay, key}]`) in one
/// statement, as [`ENQUEUE`] row by row: a key the tenant already holds (or one listed twice) adds
/// nothing. A JSON `null` payload stays one (the record reads it as SQL NULL).
const ENQUEUE_ALL: &str = "INSERT INTO \"zn_job\" (\"tenant_id\", \"kind\", \"payload\", \
     \"run_as_user\", \"run_as_role\", \"max_attempts\", \"run_at\", \"idempotency_key\") \
     SELECT $1::int8, x.\"kind\", coalesce(x.\"payload\", 'null'::jsonb), x.\"run_as_user\", \
     x.\"run_as_role\", x.\"max_attempts\", now() + make_interval(secs => x.\"delay\"), x.\"key\" \
     FROM jsonb_to_recordset($2::jsonb) AS x(\"kind\" text, \"payload\" jsonb, \"run_as_user\" int8, \
     \"run_as_role\" text, \"max_attempts\" int8, \"delay\" float8, \"key\" text) \
     ON CONFLICT (\"tenant_id\", \"idempotency_key\") DO NOTHING RETURNING \"id\"";

/// A job to add to the queue of the transaction's tenant.
#[derive(Clone, PartialEq)]
pub struct Enqueue {
    /// Which handler runs it.
    pub kind: String,
    pub payload: Json,
    /// The user it runs as, or the role (a schedule's), or neither (a framework job).
    pub run_as_user: Option<i64>,
    pub run_as_role: Option<String>,
    /// Leases at most this many times, at least once.
    pub max_attempts: u32,
    /// Seconds from now until it may run.
    pub delay_secs: u32,
    /// Enqueueing a key the tenant already holds adds nothing.
    pub idempotency_key: Option<String>,
}

/// A job a worker leased: run it, then [`complete`], [`retry`] or [`bury`] it with `token`.
#[derive(Clone, PartialEq)]
pub struct Leased {
    pub id: i64,
    pub kind: String,
    pub payload: Json,
    pub run_as_user: Option<i64>,
    pub run_as_role: Option<String>,
    /// Leases so far, this one included.
    pub attempts: i64,
    pub max_attempts: i64,
    /// Proves the lease; a new lease of the same job gets a new one.
    pub token: String,
    /// How long it had been due when it was leased (from its `run_at`, a retry's backoff included,
    /// or for a job whose lease ran out from that lease's end, to the leasing transaction's start,
    /// by the database clock).
    pub waited: std::time::Duration,
    /// How long ago it was enqueued (its `created_at`, to the leasing transaction's start, by the
    /// database clock): what a handler that keeps waiting measures its own give-up against
    /// (#833, a schedule page refused by a delete job's reliance).
    pub age: std::time::Duration,
}

/// Never prints the payload (it may carry user data or secrets), rules 11 and 19.
impl std::fmt::Debug for Enqueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Enqueue")
            .field("kind", &self.kind)
            .field("run_as_user", &self.run_as_user)
            .field("run_as_role", &self.run_as_role)
            .field("max_attempts", &self.max_attempts)
            .field("delay_secs", &self.delay_secs)
            .field("idempotency_key", &self.idempotency_key)
            .finish_non_exhaustive()
    }
}

/// Never prints the payload or the lease token (rules 11 and 19).
impl std::fmt::Debug for Leased {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Leased")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("run_as_user", &self.run_as_user)
            .field("run_as_role", &self.run_as_role)
            .field("attempts", &self.attempts)
            .field("max_attempts", &self.max_attempts)
            .field("waited", &self.waited)
            .field("age", &self.age)
            .finish_non_exhaustive()
    }
}

/// A schedule's state: its name, the cron `next_at` was computed from, `next_at` in epoch seconds, and
/// whether a firing was missed while the tenant was not admitted (it runs once on admission).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleState {
    pub name: String,
    pub cron: String,
    pub next_at: i64,
    pub missed: bool,
}

fn statement(sql: String, params: Vec<Option<Value>>) -> Statement {
    Statement { sql, params }
}

fn int(v: i64) -> Value {
    Value::Int(v)
}

fn text(v: &str) -> Value {
    Value::Text(v.to_owned())
}

/// Parameters none of which is NULL.
fn bound(values: Vec<Value>) -> Vec<Option<Value>> {
    values.into_iter().map(Some).collect()
}

fn decode<T>(what: &str, v: Option<T>) -> Result<T, DbError> {
    v.ok_or_else(|| DbError::Decode(format!("the queue returned a malformed {what}")))
}

fn cell_int(row: &Row, i: usize) -> Option<i64> {
    match row.get(i) {
        Some(Some(Value::Int(v))) => Some(*v),
        _ => None,
    }
}

fn cell_text(row: &Row, i: usize) -> Option<String> {
    match row.get(i) {
        Some(Some(Value::Text(v))) => Some(v.clone()),
        _ => None,
    }
}

/// Adds `job` to the queue; its id, or `None` when its idempotency key is already taken.
///
/// # Errors
/// `ZN-S321` and the other statement errors of [`Tx`].
pub async fn enqueue(tx: &Tx, job: &Enqueue) -> Result<Option<i64>, DbError> {
    let tenant = tx.tenant();
    let params = vec![
        Some(int(tenant.0)),
        Some(text(&job.kind)),
        Some(Value::Json(job.payload.clone())),
        job.run_as_user.map(Value::Int),
        job.run_as_role.as_deref().map(text),
        Some(int(i64::from(job.max_attempts.max(1)))),
        Some(int(i64::from(job.delay_secs))),
        job.idempotency_key.as_deref().map(text),
    ];
    let rows = tx
        .rows(tenant, Ok(statement(ENQUEUE.to_owned(), params)))
        .await?;
    Ok(rows.first().and_then(|r| cell_int(r, 0)))
}

/// One visit's lease ([`Ask`], [`LEASE`]) in the open transaction `tx`: the burial of up to `bury` of
/// the jobs whose lease ran out on their last attempt (later leases bury the rest), then up to `limit` due jobs of `kinds` and up to
/// `effect_limit` of `effect_kinds`, for `lease`: ready ones whose time came, and running ones whose
/// lease ran out with attempts left. Rows another transaction holds are skipped, never waited for;
/// jobs of other kinds are left to the workers that handle them. The lease ends `lease` after the
/// transaction's start (`now()`). One statement; [`lease_item`] is the same as a wave item.
///
/// # Errors
/// As [`enqueue`]; `ZN-S322` for a row the queue cannot have written.
pub async fn lease(tx: &Tx, ask: &Ask<'_>) -> Result<Leases, DbError> {
    let tenant = tx.tenant();
    let rows = tx.rows(tenant, Ok(lease_statement(tenant, ask))).await?;
    leases(&rows)
}

async fn release(tx: &Tx, id: i64, token: &str, how: &Release<'_>) -> Result<bool, DbError> {
    let tenant = tx.tenant();
    let n = tx
        .count(tenant, Ok(release_statement(tenant, id, token, how)))
        .await?;
    Ok(n == 1)
}

/// Marks the job `done`; `false` when the lease is no longer `token`'s (it ran out and the job was
/// leased again, or was buried): the caller must then roll its work back.
///
/// # Errors
/// As [`enqueue`].
pub async fn complete(tx: &Tx, id: i64, token: &str) -> Result<bool, DbError> {
    release(tx, id, token, &Release::Complete).await
}

/// Puts the job back, due in `delay_secs`, with `error`; `false` as for [`complete`].
///
/// # Errors
/// As [`enqueue`].
pub async fn retry(
    tx: &Tx,
    id: i64,
    token: &str,
    delay_secs: u32,
    error: &str,
) -> Result<bool, DbError> {
    release(tx, id, token, &Release::Retry { delay_secs, error }).await
}

/// Gives the job up (`dead`) with `error`; `false` as for [`complete`].
///
/// # Errors
/// As [`enqueue`].
pub async fn bury(tx: &Tx, id: i64, token: &str, error: &str) -> Result<bool, DbError> {
    release(tx, id, token, &Release::Bury { error }).await
}

/// Takes the tenant's tick lock for the rest of the transaction without waiting: the database's now in
/// epoch seconds when it is taken, `None` when another transaction holds it.
///
/// # Errors
/// As [`enqueue`].
pub async fn try_tick(tx: &Tx) -> Result<Option<i64>, DbError> {
    let tenant = tx.tenant();
    let rows = tx.rows(tenant, Ok(tick::tick_statement(tenant))).await?;
    tick::ticked(&rows)
}

/// Every schedule state of the tenant.
///
/// # Errors
/// As [`enqueue`].
pub async fn schedules(tx: &Tx) -> Result<Vec<ScheduleState>, DbError> {
    let tenant = tx.tenant();
    let rows = tx
        .rows(tenant, Ok(tick::schedules_statement(tenant)))
        .await?;
    tick::states(&rows)
}

/// Writes, in one statement, each state of `states`: when its schedule fires next (`next_at`, epoch
/// seconds), the cron that says so, and whether a firing was missed while the tenant was not
/// admitted. A name listed twice is written once, as its last entry; no statement for no states.
///
/// # Errors
/// As [`enqueue`].
pub async fn set_schedules(tx: &Tx, states: &[ScheduleState]) -> Result<(), DbError> {
    let tenant = tx.tenant();
    let Some(st) = tick::set_schedules_statement(tenant, states) else {
        return Ok(());
    };
    tx.count(tenant, Ok(st)).await?;
    Ok(())
}

/// Deletes up to `limit` jobs finished `done` more than `done_secs` ago or `dead` more than
/// `dead_secs` ago; how many.
///
/// # Errors
/// As [`enqueue`].
pub async fn purge(tx: &Tx, done_secs: u32, dead_secs: u32, limit: u32) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    let params = bound(vec![
        int(tenant.0),
        int(i64::from(done_secs)),
        int(i64::from(dead_secs)),
        int(i64::from(limit)),
    ]);
    tx.count(tenant, Ok(statement(PURGE.to_owned(), params)))
        .await
}

/// Of `kinds`, those with a job of the tenant `ready` or `running`; no statement for no kinds.
///
/// # Errors
/// As [`enqueue`].
pub async fn busy_kinds(tx: &Tx, kinds: &[String]) -> Result<Vec<String>, DbError> {
    if kinds.is_empty() {
        return Ok(Vec::new());
    }
    let tenant = tx.tenant();
    let params = bound(vec![int(tenant.0), Value::Json(Json::from(kinds.to_vec()))]);
    let rows = tx
        .rows(tenant, Ok(statement(BUSY_KINDS.to_owned(), params)))
        .await?;
    rows.iter()
        .map(|r| decode("kind", cell_text(r, 0)))
        .collect()
}

/// Writes the tenant's schedule states for exactly `schedules` (`(name, cron)` pairs), where a
/// schedule is born: a new or changed one becomes pending (the next tick computes its first firing,
/// and the cross-tenant due listing finds the tenant) and loses the mark of a firing missed under its
/// old cron, an unchanged one keeps its next firing and its mark, and the states of schedules no
/// longer listed are deleted. One statement; how many states became pending.
///
/// # Errors
/// As [`enqueue`].
pub async fn schedule_state(tx: &Tx, schedules: &[(String, String)]) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    let list: Vec<Json> = schedules
        .iter()
        .map(|(name, cron)| serde_json::json!({ "name": name, "cron": cron }))
        .collect();
    let params = bound(vec![int(tenant.0), Value::Json(Json::Array(list))]);
    tx.count(tenant, Ok(statement(SCHEDULE_STATE.to_owned(), params)))
        .await
}

/// Where a tenant is admitted again (a hold released): its schedules that missed a firing meanwhile
/// become due now, so the cross-tenant listing finds the tenant and the next tick runs each of them
/// once. How many.
///
/// # Errors
/// As [`enqueue`].
pub async fn wake_missed(tx: &Tx) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    tx.count(tenant, Ok(tick::wake_statement(tenant))).await
}

/// Moves every due schedule state of the tenant `secs` ahead (after a failed tick); how many.
///
/// # Errors
/// As [`enqueue`].
pub async fn defer_due(tx: &Tx, secs: u32) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    let params = bound(vec![int(tenant.0), int(i64::from(secs))]);
    tx.count(tenant, Ok(statement(DEFER_DUE.to_owned(), params)))
        .await
}

/// Moves the tenant's due schedule states whose name is not in `known` `secs` ahead; how many.
///
/// # Errors
/// As [`enqueue`].
pub async fn defer_unknown(tx: &Tx, known: &[String], secs: u32) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    let params = bound(vec![
        int(tenant.0),
        int(i64::from(secs)),
        Value::Json(Json::from(known.to_vec())),
    ]);
    tx.count(tenant, Ok(statement(DEFER_UNKNOWN.to_owned(), params)))
        .await
}

/// Adds every job of `jobs` to the queue in one statement; the ids of those added, ascending (a job
/// whose idempotency key is already taken, or listed earlier, adds nothing). No statement for no jobs.
/// The caller bounds the list (the tick: one job per schedule).
///
/// # Errors
/// As [`enqueue`].
pub async fn enqueue_all(tx: &Tx, jobs: &[Enqueue]) -> Result<Vec<i64>, DbError> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let tenant = tx.tenant();
    let params = bound(vec![int(tenant.0), tick::jobs_json(jobs)]);
    let rows = tx
        .rows(tenant, Ok(statement(ENQUEUE_ALL.to_owned(), params)))
        .await?;
    let mut ids = rows
        .iter()
        .map(|r| decode("job id", cell_int(r, 0)))
        .collect::<Result<Vec<_>, _>>()?;
    ids.sort_unstable();
    Ok(ids)
}

/// A job that waits without spending an attempt (an effect job's `Finish::Later`, a plain handler's
/// or a claim's `Failure::Later`): `ready` again `$4` seconds after the transaction's now, its
/// lease's attempt given back (the lease counted it), guarded like [`complete`]. `last_error` is
/// kept: a wait is not a failure.
const LATER: &str = "UPDATE \"zn_job\" SET \"state\" = 'ready', \
     \"run_at\" = now() + make_interval(secs => $4::float8), \
     \"attempts\" = greatest(\"attempts\" - 1, 0), \"lease_until\" = NULL, \"lease_token\" = NULL ";

/// A failed run that committed work first ([`Release::Progressed`], #898): as [`RETRY`], `ready`
/// again `$4` seconds from now with `$5` as its error, and its lease's attempt given back as
/// [`LATER`] gives it, guarded like [`complete`].
const PROGRESSED: &str = "UPDATE \"zn_job\" SET \"state\" = 'ready', \
     \"run_at\" = now() + make_interval(secs => $4::float8), \
     \"attempts\" = greatest(\"attempts\" - 1, 0), \"lease_until\" = NULL, \
     \"lease_token\" = NULL, \"last_error\" = $5::text ";

/// Puts the job back, due `delay` after the transaction's now, without counting the attempt its lease
/// took (an effect job waiting for a rate limit, an open breaker or deferred units, a plain job
/// waiting for a spent shared budget); `false` as for [`complete`]. The caller bounds `delay`.
///
/// # Errors
/// As [`enqueue`].
pub async fn later(
    tx: &Tx,
    id: i64,
    token: &str,
    delay: std::time::Duration,
) -> Result<bool, DbError> {
    release(tx, id, token, &Release::Later { delay }).await
}

/// The texts of the statements the install executor's data half sends through this module
/// ([`schedule_state`], [`wake_missed`], [`tick_wait`]): part of the key of its tenants already up to
/// date (`docs/decisions.md` section 5 "Tenants already up to date"), so a change to one of them
/// moves every tenant once more after an upgrade.
#[must_use]
pub fn install_statements() -> [&'static str; 3] {
    [SCHEDULE_STATE, WAKE_MISSED, TICK_WAIT]
}

// ── One lease statement and finishes in the commit's round trip (MR-5) ──

/// What one visit leases ([`lease`], [`lease_item`]): up to `limit` jobs of `kinds` (the plain kinds,
/// one per writer slot) and up to `effect_limit` jobs of `effect_kinds` (one per effect slot), each
/// limit on its own. A limit of 0, or no kinds, leases nothing of that set; the burial runs anyway.
/// The two kind sets are disjoint: a kind is either plain or an effect (the worker's
/// `leased_kinds` builds them from one handler each); a debug build asserts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask<'a> {
    pub limit: u32,
    pub kinds: &'a [String],
    pub effect_limit: u32,
    pub effect_kinds: &'a [String],
    /// How long each lease lasts from the transaction's start.
    pub lease: std::time::Duration,
    /// The most jobs whose lease ran out on their last attempt the lease buries (1 to [`BURY_MAX`];
    /// `ZN_JOBS_BURY_PAGE`), and as many ready and as many expired jobs of a kind no worker ran
    /// within the grace; the rest are buried by the next leases.
    pub bury: u32,
    /// The burial of jobs of a kind no worker ran within a grace ([`Unhandled`], `ZN-J820`); `None`
    /// buries none (a caller that does not know every kind of its worker).
    pub unhandled: Option<Unhandled<'a>>,
    /// Whether the tenant is suspended (#753): the lease also parks up to `bury` ready jobs and as
    /// many running jobs whose lease ran out with attempts left, of the kinds of
    /// [`Unhandled::known`] it does not lease ([`LEASE`]), so the due listing stops returning the
    /// tenant once they are all parked. With no [`Ask::unhandled`] nothing is parked.
    pub park: bool,
}

/// Which jobs a lease buries for having no handler (#598): those of a kind outside `known` (the
/// lease's own kind sets are added) due for longer than `grace`, a ready job since its `run_at`, a
/// running one with attempts left since its lease ran out. `known` is every kind the worker has a
/// handler for, whatever the tenant's admission lets run now, so a suspended tenant's module jobs are
/// never buried as unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unhandled<'a> {
    pub known: &'a [String],
    pub grace: std::time::Duration,
}

/// What one lease did: the jobs it buried (their lease ran out on their last attempt) and the jobs
/// it leased, the plain ones and the effect ones apart, each in lease order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Leases {
    pub expired: u64,
    /// Jobs buried because no worker ran their kind within the grace (`ZN-J820`).
    pub unhandled: u64,
    /// The first [`UNHANDLED_NAMES`] of their kinds by name.
    pub unhandled_kinds: Vec<String>,
    pub jobs: Vec<Leased>,
    pub effects: Vec<Leased>,
    /// When the lease took nothing and every due job of the tenant is of a kind outside the
    /// worker's known ones (no lease ran out either): how long until the first of them is buried
    /// for having no handler, the earliest such ready job's `run_at` plus the grace (#776). `None`
    /// when it leased a job, when a due job is of a known kind, when a lease ran out, when the walk
    /// of the tenant's ready kinds reached its `$10` kinds, or with no grace ([`Ask::unhandled`]).
    pub bury_in: Option<std::time::Duration>,
    /// Jobs it parked ([`Ask::park`], #753).
    pub parked: u64,
}

/// How a leased job leaves its lease, guarded by its token ([`release_item`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release<'a> {
    /// `done` ([`complete`]).
    Complete,
    /// `ready` again `delay_secs` from now, with `error` ([`retry`]).
    Retry { delay_secs: u32, error: &'a str },
    /// `dead`, with `error` ([`bury`]).
    Bury { error: &'a str },
    /// `ready` again `delay` after now, the attempt given back ([`later`]).
    Later { delay: std::time::Duration },
    /// `ready` again `delay_secs` from now, with `error`, as [`Release::Retry`], the attempt given
    /// back: a run that committed work before it failed (a bulk job's later page, #898), so only
    /// runs that fail before any progress spend attempts.
    Progressed { delay_secs: u32, error: &'a str },
}

fn lease_statement(tenant: TenantId, ask: &Ask<'_>) -> Statement {
    debug_assert!(
        ask.kinds.iter().all(|k| !ask.effect_kinds.contains(k)),
        "a kind is plain or an effect, never both"
    );
    // No kinds, no rows: a limit of 0 also keeps the expired branch from reading the tenant's
    // expired running rows of other kinds.
    let limit = |n: u32, kinds: &[String]| int(if kinds.is_empty() { 0 } else { i64::from(n) });
    let params = bound(vec![
        int(tenant.0),
        limit(ask.limit, ask.kinds),
        Value::Float(ask.lease.as_secs_f64()),
        Value::Json(Json::from(ask.kinds.to_vec())),
        limit(ask.effect_limit, ask.effect_kinds),
        Value::Json(Json::from(ask.effect_kinds.to_vec())),
        int(bury_page(ask.bury)),
    ]);
    let (known, grace) = match ask.unhandled {
        Some(u) => {
            let mut known: Vec<&str> = u
                .known
                .iter()
                .chain(ask.kinds)
                .chain(ask.effect_kinds)
                .map(String::as_str)
                .collect();
            known.sort_unstable();
            known.dedup();
            (known, Some(Value::Float(u.grace.as_secs_f64())))
        }
        None => (Vec::new(), None),
    };
    let walk = i64::try_from(known.len())
        .unwrap_or(i64::MAX)
        .saturating_add(i64::from(KIND_WALK));
    let mut params = params;
    params.extend([
        Some(Value::Json(Json::from(known))),
        grace,
        Some(int(walk)),
        Some(Value::Bool(ask.park)),
    ]);
    statement(LEASE.to_owned(), params)
}

/// The burial page a lease binds: `bury` kept within 1 to [`BURY_MAX`]. The worker refuses a page
/// outside that range at start (`ZN-J721`), so the clamp only guards a direct caller: a floor of 1
/// keeps every lease burying (a page of 0 would never bury), the top keeps one statement's locks
/// bounded; debug builds assert it is never reached.
fn bury_page(bury: u32) -> i64 {
    debug_assert!(
        (1..=BURY_MAX).contains(&bury),
        "a burial page of {bury} is outside 1 to {BURY_MAX}"
    );
    i64::from(bury.clamp(1, BURY_MAX))
}

/// [`lease`] as a wave item: sent with the `BEGIN` of `zn_sql::Db::open`, the lease costs no round
/// trip of its own. Its answer is read back with [`leases_of`].
#[must_use]
pub fn lease_item(tenant: TenantId, ask: &Ask<'_>) -> Fixed {
    Fixed {
        tenant,
        statement: lease_statement(tenant, ask),
        rows: true,
        what: "job lease",
        audit: None,
    }
}

/// What a [`lease_item`] answered.
///
/// # Errors
/// `ZN-S322` when the answer is not the lease's rows.
pub fn leases_of(answer: Option<&Answer>) -> Result<Leases, DbError> {
    match answer {
        Some(Answer::Rows(rows)) => leases(rows),
        _ => Err(DbError::Decode("the job lease answered no rows".into())),
    }
}

/// The rows of [`LEASE`]: the burial count on each, then a job and its set, or no job at all.
fn leases(rows: &[Row]) -> Result<Leases, DbError> {
    let Some(first) = rows.first() else {
        return Err(DbError::Decode("the job lease answered no row".into()));
    };
    let count = |what: &str, i: usize| -> Result<u64, DbError> {
        u64::try_from(decode(what, cell_int(first, i))?)
            .map_err(|_| DbError::Decode(format!("the job lease answered a negative {what}")))
    };
    let mut out = Leases {
        expired: count("burial count", 0)?,
        unhandled: count("unhandled count", 11)?,
        unhandled_kinds: names(first.get(12))?,
        bury_in: bury_in(first)?,
        parked: count("parked count", 14)?,
        ..Leases::default()
    };
    for r in rows {
        // The one row of a lease that took nothing carries only the count.
        if matches!(r.get(1), Some(None)) && rows.len() == 1 {
            break;
        }
        let job = Leased {
            id: decode("id", cell_int(r, 1))?,
            kind: decode("kind", cell_text(r, 2))?,
            payload: match r.get(3) {
                Some(Some(Value::Json(j))) => j.clone(),
                _ => return Err(DbError::Decode("the queue returned no payload".into())),
            },
            run_as_user: cell_int(r, 4),
            run_as_role: cell_text(r, 5),
            attempts: decode("attempt count", cell_int(r, 6))?,
            max_attempts: decode("attempt limit", cell_int(r, 7))?,
            token: decode("lease token", cell_text(r, 8))?,
            waited: std::time::Duration::from_micros(
                u64::try_from(decode("lease wait", cell_int(r, 10))?).unwrap_or(0),
            ),
            age: std::time::Duration::from_micros(
                u64::try_from(decode("job age", cell_int(r, 15))?).unwrap_or(0),
            ),
        };
        match r.get(9) {
            Some(Some(Value::Bool(false))) => out.jobs.push(job),
            Some(Some(Value::Bool(true))) => out.effects.push(job),
            _ => return Err(DbError::Decode("the job lease returned no set".into())),
        }
    }
    Ok(out)
}

fn release_statement(tenant: TenantId, id: i64, token: &str, how: &Release<'_>) -> Statement {
    let mut values = vec![int(tenant.0), int(id), text(token)];
    let set = match how {
        Release::Complete => COMPLETE,
        Release::Retry { delay_secs, error } => {
            values.extend([int(i64::from(*delay_secs)), text(error)]);
            RETRY
        }
        Release::Bury { error } => {
            values.push(text(error));
            BURY
        }
        Release::Later { delay } => {
            values.push(Value::Float(delay.as_secs_f64()));
            LATER
        }
        Release::Progressed { delay_secs, error } => {
            values.extend([int(i64::from(*delay_secs)), text(error)]);
            PROGRESSED
        }
    };
    statement(format!("{set}{HELD}"), bound(values))
}

/// [`complete`], [`retry`], [`bury`] or [`later`] as a wave item answering how many rows it changed
/// (1 while the lease is `token`'s, else 0; [`released`]), so the release and its `COMMIT` ride one
/// round trip (`zn_sql::Tx::finish`, `zn_sql::Db::write`). The transaction commits either way.
#[must_use]
pub fn release_item(tenant: TenantId, id: i64, token: &str, how: &Release<'_>) -> Fixed {
    Fixed {
        tenant,
        statement: release_statement(tenant, id, token, how),
        rows: false,
        what: "job release",
        audit: None,
    }
}

/// Whether a [`release_item`] found the lease still its token's.
///
/// # Errors
/// `ZN-S322` when the answer is not a row count.
pub fn released(answer: Option<&Answer>) -> Result<bool, DbError> {
    match answer {
        Some(Answer::Count(n)) => Ok(*n == 1),
        _ => Err(DbError::Decode("the job release answered no count".into())),
    }
}

/// [`complete`] as a wave item that fails its transaction unless the lease is still `token`'s:
/// another count than one row raises `ZNV01` through `zn_guard` (`ZN-S330`, the job's id as the
/// offending id), so a `COMMIT` in the same pipeline rolls the job's work back instead of keeping
/// work whose lease another worker may hold. Needs `zn_guard` (`zn_sql::wave::framework_migrations`).
#[must_use]
pub fn complete_held(tenant: TenantId, id: i64, token: &str) -> Fixed {
    release_held(tenant, id, token, &Release::Complete)
}

/// The kind names of a lease's answer: a JSON array of at most [`UNHANDLED_NAMES`] texts.
fn names(cell: Option<&Option<Value>>) -> Result<Vec<String>, DbError> {
    let bad = || DbError::Decode("the job lease answered malformed kind names".into());
    let Some(Some(Value::Json(Json::Array(list)))) = cell else {
        return Err(bad());
    };
    if list.len() > UNHANDLED_NAMES {
        return Err(bad());
    }
    list.iter()
        .map(|k| k.as_str().map(str::to_owned).ok_or_else(bad))
        .collect()
}

// ── how long until the first unhandled burial | barren back-off (#776) ──

/// The last column of [`LEASE`]: milliseconds until the first burial of a job no worker runs, or
/// NULL ([`Leases::bury_in`]).
fn bury_in(first: &Row) -> Result<Option<std::time::Duration>, DbError> {
    match first.get(13) {
        Some(None) => Ok(None),
        Some(Some(Value::Int(ms))) => u64::try_from(*ms)
            .map(|ms| Some(std::time::Duration::from_millis(ms)))
            .map_err(|_| DbError::Decode("the job lease answered a negative burial time".into())),
        _ => Err(DbError::Decode(
            "the job lease answered a malformed burial time".into(),
        )),
    }
}

// ── a suspended tenant's jobs set aside | parked jobs (#753) ──

/// Makes up to `$2` of the tenant's parked jobs `ready` again in place, keeping their `run_at`,
/// attempts, payload and key: one range of `zn_job__parked_kind__ix` ([`parked_kind_index`]),
/// skipping rows another transaction holds. The order is the index's own, on purpose: any order is
/// fine, since `run_at` is kept, and with this one only that index answers without a sort. Ordered by
/// the tenant alone, a constant, Postgres read the whole table for a tenant holding a large part of
/// it (100,000 parked of 477,000 jobs), and ordering by `id` would sort every parked row. Public so
/// the plan gate (`tests/queue_plans.rs`) explains exactly this text.
///
/// **A page written by place** (#1028; [`PURGE`] has the same form). `m` reads the page once, locks it
/// and keeps each row's place (`ctid`); the outer statement then fetches the rows by place. `m`'s
/// conditions hold on the locked rows, so the outer statement names no state: a state there let
/// Postgres read every parked job of the tenant and compare each with the page. The planner guesses
/// how many rows the page holds. Two comparisons with a constant (`"a"`, `"b"`) make it guess one, so
/// it always reads the page first and fetches each row by its place. Without them Postgres can read
/// the whole table to join it with the page, or, with old statistics, turn the join round, and then
/// it costs page x tenant.
///
/// A row that another transaction changed and committed after the statement's snapshot is locked but
/// not written, because its new place is later than the snapshot. It still counts in the page's limit, so
/// a page that made fewer than `$2` jobs ready does not prove that none is left: one such row makes a
/// page short however many parked jobs follow it. The caller then drops the tenant, and the rest of its
/// parked jobs wait for the next full pass (zn-jobs' `Unparker`).
pub const UNPARK: &str = "WITH m AS MATERIALIZED (SELECT ctid AS \"at\", 1 AS \"a\", 1 AS \"b\" \
     FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 AND \"state\" = 'parked' \
     ORDER BY \"tenant_id\", \"kind\" \
     LIMIT $2::int8 FOR UPDATE SKIP LOCKED) \
     UPDATE \"zn_job\" AS g SET \"state\" = 'ready' FROM m \
     WHERE g.\"tenant_id\" = $1::int8 AND g.ctid = m.\"at\" AND m.\"a\" = 1 AND m.\"b\" = 1";

/// One page of [`UNPARK`] for `tenant`, at most `page` jobs (kept within 1 to [`BURY_MAX`], as the
/// burial page it is given: `ZN_JOBS_BURY_PAGE`), as a wave item answering how many it made ready
/// ([`unparked_of`]), so the page and its `COMMIT` ride one round trip.
#[must_use]
pub fn unpark_item(tenant: TenantId, page: u32) -> Fixed {
    Fixed {
        tenant,
        statement: statement(
            UNPARK.to_owned(),
            bound(vec![int(tenant.0), int(bury_page(page))]),
        ),
        rows: false,
        what: "job unpark",
        audit: None,
    }
}

/// How many jobs an [`unpark_item`] made ready.
///
/// # Errors
/// `ZN-S322` when the answer is not a row count.
pub fn unparked_of(answer: Option<&Answer>) -> Result<u64, DbError> {
    match answer {
        Some(Answer::Count(n)) => Ok(*n),
        _ => Err(DbError::Decode("the job unpark answered no count".into())),
    }
}

// ── a release waits for the tenant's running tick | #994 ──

/// The tenant's tick lock (the key of [`TICK`]) taken after waiting for it.
const TICK_WAIT: &str = "SELECT pg_advisory_xact_lock(hashtextextended($2::int8::text, $1::int8))";

/// Waits for the tenant's running tick, if there is one, and keeps the next ones out until the
/// transaction ends (they give up at once and the next poll ticks again). The wait is bounded by the
/// transaction's `lock_timeout` (`55P03`); a tick holds the lock for its two round trips. Its own
/// statement, before the one that depends on what that tick wrote: under `READ COMMITTED` the next
/// statement's snapshot is taken after the wait.
///
/// # Errors
/// As [`enqueue`].
pub async fn tick_wait(tx: &Tx) -> Result<(), DbError> {
    let tenant = tx.tenant();
    tx.count(tenant, Ok(tick::tick_wait_statement(tenant)))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job_row(buried: i64, id: i64, effect: bool) -> Row {
        vec![
            Some(Value::Int(buried)),
            Some(Value::Int(id)),
            Some(Value::Text("work".into())),
            Some(Value::Json(serde_json::json!({ "n": id }))),
            None,
            Some(Value::Text("test:worker".into())),
            Some(Value::Int(1)),
            Some(Value::Int(5)),
            Some(Value::Text(format!("token-{id}"))),
            Some(Value::Bool(effect)),
            Some(Value::Int(1_500 * id)),
            Some(Value::Int(0)),
            Some(Value::Json(serde_json::json!([]))),
            None,
            Some(Value::Int(0)),
            Some(Value::Int(3_600_000_000 * id)),
        ]
    }

    fn nothing(buried: i64) -> Row {
        let mut row = vec![None; 16];
        row[0] = Some(Value::Int(buried));
        row[11] = Some(Value::Int(0));
        row[12] = Some(Value::Json(serde_json::json!([])));
        row[14] = Some(Value::Int(0));
        row
    }

    #[test]
    fn a_lease_answer_splits_plain_and_effect_jobs_in_order() {
        let rows = [
            job_row(2, 7, false),
            job_row(2, 9, false),
            job_row(2, 8, true),
        ];
        let got = leases(&rows).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got.expired, 2);
        let ids = |l: &[Leased]| l.iter().map(|j| j.id).collect::<Vec<_>>();
        assert_eq!(ids(&got.jobs), [7, 9]);
        assert_eq!(ids(&got.effects), [8]);
        let first = &got.jobs[0];
        assert_eq!(first.token, "token-7");
        assert_eq!(first.run_as_user, None);
        assert_eq!(first.run_as_role.as_deref(), Some("test:worker"));
        assert_eq!((first.attempts, first.max_attempts), (1, 5));
        assert_eq!(first.payload, serde_json::json!({ "n": 7 }));
        assert_eq!(first.waited, std::time::Duration::from_micros(10_500));
        assert_eq!(first.age, std::time::Duration::from_hours(7));
    }

    #[test]
    fn a_lease_that_took_nothing_answers_only_its_burial_count() {
        let got = leases(&[nothing(3)]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            got,
            Leases {
                expired: 3,
                ..Leases::default()
            }
        );
        assert_eq!(leases(&[nothing(0)]).ok(), Some(Leases::default()));
    }

    #[test]
    fn a_malformed_lease_answer_is_a_decode_error() {
        let bad = |rows: &[Row]| leases(rows).err().map(|e| e.code());
        assert_eq!(bad(&[]), Some("ZN-S322"), "no row at all");
        assert_eq!(bad(&[nothing(-1)]), Some("ZN-S322"), "a negative count");
        let mut no_count = job_row(0, 1, false);
        no_count[0] = None;
        assert_eq!(bad(&[no_count]), Some("ZN-S322"));
        let mut no_set = job_row(0, 1, false);
        no_set[9] = None;
        assert_eq!(bad(&[no_set]), Some("ZN-S322"));
        let mut no_payload = job_row(0, 1, false);
        no_payload[3] = None;
        assert_eq!(bad(&[no_payload]), Some("ZN-S322"));
        let mut no_token = job_row(0, 1, false);
        no_token[8] = None;
        assert_eq!(bad(&[no_token]), Some("ZN-S322"));
        let mut no_wait = job_row(0, 1, false);
        no_wait[10] = None;
        assert_eq!(bad(&[no_wait]), Some("ZN-S322"));
        // A row without a job among leased ones is not the lease's shape.
        assert_eq!(bad(&[job_row(0, 1, false), nothing(0)]), Some("ZN-S322"));
        assert_eq!(leases_of(None).err().map(|e| e.code()), Some("ZN-S322"));
        assert_eq!(
            leases_of(Some(&Answer::Count(1))).err().map(|e| e.code()),
            Some("ZN-S322")
        );
        assert_eq!(
            leases_of(Some(&Answer::Rows(vec![nothing(1)])))
                .ok()
                .map(|l| l.expired),
            Some(1)
        );
    }

    #[test]
    fn a_set_without_kinds_asks_for_no_rows() {
        let kinds = ["work".to_owned()];
        let ask = Ask {
            limit: 3,
            kinds: &kinds,
            effect_limit: 4,
            effect_kinds: &[],
            lease: std::time::Duration::from_millis(1500),
            bury: BURY_MAX,
            unhandled: None,
            park: false,
        };
        let st = lease_statement(TenantId(9), &ask);
        assert_eq!(st.sql, LEASE);
        assert_eq!(
            st.params,
            bound(vec![
                int(9),
                int(3),
                Value::Float(1.5),
                Value::Json(serde_json::json!(["work"])),
                int(0),
                Value::Json(serde_json::json!([])),
                int(i64::from(BURY_MAX)),
            ])
            .into_iter()
            .chain([
                Some(Value::Json(serde_json::json!([]))),
                None,
                Some(int(i64::from(KIND_WALK))),
                Some(Value::Bool(false)),
            ])
            .collect::<Vec<_>>()
        );
        let item = lease_item(TenantId(9), &ask);
        assert!(item.rows);
        assert_eq!(item.statement, st);
    }

    #[test]
    fn each_release_binds_its_own_values_and_answers_a_count() {
        let st = |how: &Release<'_>| release_statement(TenantId(2), 5, "tok", how);
        let head = [int(2), int(5), text("tok")];
        let with = |more: Vec<Value>| bound(head.iter().cloned().chain(more).collect());
        let complete = st(&Release::Complete);
        assert_eq!(complete.sql, format!("{COMPLETE}{HELD}"));
        assert_eq!(complete.params, with(vec![]));
        let retry = st(&Release::Retry {
            delay_secs: 30,
            error: "ZN-J703: no",
        });
        assert_eq!(retry.sql, format!("{RETRY}{HELD}"));
        assert_eq!(retry.params, with(vec![int(30), text("ZN-J703: no")]));
        let bury = st(&Release::Bury { error: "gone" });
        assert_eq!(bury.sql, format!("{BURY}{HELD}"));
        assert_eq!(bury.params, with(vec![text("gone")]));
        let later = st(&Release::Later {
            delay: std::time::Duration::from_secs(2),
        });
        assert_eq!(later.sql, format!("{LATER}{HELD}"));
        assert_eq!(later.params, with(vec![Value::Float(2.0)]));
        let progressed = st(&Release::Progressed {
            delay_secs: 4,
            error: "ZN-J703: page 3",
        });
        assert_eq!(progressed.sql, format!("{PROGRESSED}{HELD}"));
        assert!(
            progressed
                .sql
                .contains("\"attempts\" = greatest(\"attempts\" - 1, 0)")
        );
        assert_eq!(
            progressed.params,
            with(vec![int(4), text("ZN-J703: page 3")])
        );
        let item = release_item(TenantId(2), 5, "tok", &Release::Complete);
        assert!(!item.rows);
        assert_eq!(item.statement, complete);
        assert_eq!(released(Some(&Answer::Count(1))).ok(), Some(true));
        assert_eq!(released(Some(&Answer::Count(0))).ok(), Some(false));
        assert_eq!(released(None).err().map(|e| e.code()), Some("ZN-S322"));
        assert_eq!(
            released(Some(&Answer::Done)).err().map(|e| e.code()),
            Some("ZN-S322")
        );
    }

    #[test]
    fn a_held_completion_guards_its_count_with_the_job_id() {
        let item = complete_held(TenantId(2), 5, "tok");
        assert!(item.rows);
        assert_eq!(
            item.statement.params,
            bound(vec![int(2), int(5), text("tok")])
        );
        let sql = &item.statement.sql;
        assert!(sql.starts_with(&format!("WITH u AS ({COMPLETE}{HELD} RETURNING 1) ")));
        assert!(sql.ends_with(
            "SELECT zn_guard(CASE WHEN count(*) = 1 THEN '{}'::int8[] ELSE ARRAY[$2::int8] END, \
             'ZNV01', 0, 0) FROM u"
        ));
    }

    #[test]
    fn debug_output_never_holds_a_payload_or_a_lease_token() {
        let canary = "canary-secret-text";
        let leased = Leased {
            id: 7,
            kind: "work".into(),
            payload: serde_json::json!({ "note": canary }),
            run_as_user: Some(1),
            run_as_role: None,
            attempts: 1,
            max_attempts: 5,
            token: canary.into(),
            waited: std::time::Duration::ZERO,
            age: std::time::Duration::ZERO,
        };
        let enqueue = Enqueue {
            kind: "work".into(),
            payload: serde_json::json!({ "note": canary }),
            run_as_user: Some(1),
            run_as_role: None,
            max_attempts: 5,
            delay_secs: 0,
            idempotency_key: Some("once".into()),
        };
        for text in [
            format!("{leased:?}"),
            format!("{leased:#?}"),
            format!("{enqueue:?}"),
            format!("{enqueue:#?}"),
        ] {
            assert!(!text.contains(canary), "{text}");
        }
        assert!(format!("{leased:?}").contains("work"));
        assert!(format!("{enqueue:?}").contains("once"));
    }

    #[test]
    fn the_burial_page_binds_within_its_range() {
        assert_eq!(bury_page(1), 1);
        assert_eq!(bury_page(BURY_MAX), i64::from(BURY_MAX));
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn a_burial_page_out_of_range_is_kept_within_it() {
        assert_eq!(bury_page(0), 1);
        assert_eq!(bury_page(BURY_MAX + 1), i64::from(BURY_MAX));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "a burial page of 0 is outside 1 to 10000")]
    fn a_burial_page_of_zero_fails_a_debug_build() {
        let _ = bury_page(0);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "a burial page of 10001 is outside 1 to 10000")]
    fn a_burial_page_over_the_top_fails_a_debug_build() {
        let _ = bury_page(BURY_MAX + 1);
    }

    // ── the burial of jobs no worker ran | lease kinds (#598) ──

    #[test]
    fn a_lease_answer_carries_its_unhandled_count_on_every_row() {
        let mut row = job_row(1, 7, false);
        row[11] = Some(Value::Int(4));
        let got = leases(&[row]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((got.expired, got.unhandled, got.jobs.len()), (1, 4, 1));
        let mut none = nothing(0);
        none[11] = Some(Value::Int(6));
        let got = leases(&[none]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            got,
            Leases {
                unhandled: 6,
                ..Leases::default()
            }
        );
        let bad = |rows: &[Row]| leases(rows).err().map(|e| e.code());
        let mut negative = nothing(0);
        negative[11] = Some(Value::Int(-1));
        assert_eq!(bad(&[negative]), Some("ZN-S322"), "a negative count");
        let mut missing = nothing(0);
        missing[11] = None;
        assert_eq!(bad(&[missing]), Some("ZN-S322"), "no unhandled count");
    }

    #[test]
    fn a_lease_answer_names_the_kinds_it_buried_as_unhandled() {
        let mut row = nothing(0);
        row[11] = Some(Value::Int(3));
        row[12] = Some(Value::Json(serde_json::json!(["gone:a", "gone:b"])));
        let got = leases(&[row]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got.unhandled_kinds, ["gone:a", "gone:b"]);
        let bad = |names: Option<Value>| {
            let mut row = nothing(0);
            row[12] = names;
            leases(&[row]).err().map(|e| e.code())
        };
        let eleven: Vec<String> = (0..=UNHANDLED_NAMES).map(|k| format!("k{k}")).collect();
        for names in [
            None,
            Some(Value::Text("gone:a".into())),
            Some(Value::Json(serde_json::json!({ "kind": "gone:a" }))),
            Some(Value::Json(serde_json::json!(["gone:a", 1]))),
            Some(Value::Json(serde_json::json!(eleven))),
        ] {
            assert_eq!(bad(names.clone()), Some("ZN-S322"), "{names:?}");
        }
        // The statement's own bound is this one.
        assert!(LEASE.contains(&format!("ORDER BY 1 LIMIT {UNHANDLED_NAMES}) AS k")));
    }

    #[test]
    fn the_unhandled_burial_binds_every_known_kind_and_its_grace() {
        let kinds = ["work".to_owned()];
        let effects = ["send".to_owned()];
        // Unsorted, with a duplicate and without the lease's own sets: the statement gets them all,
        // sorted and once each.
        let known = ["zz".to_owned(), "aa".to_owned(), "zz".to_owned()];
        let ask = Ask {
            limit: 1,
            kinds: &kinds,
            effect_limit: 1,
            effect_kinds: &effects,
            lease: std::time::Duration::from_secs(30),
            bury: 10,
            unhandled: Some(Unhandled {
                known: &known,
                grace: std::time::Duration::from_secs(3600),
            }),
            park: true,
        };
        let st = lease_statement(TenantId(9), &ask);
        assert_eq!(st.sql, LEASE);
        assert_eq!(
            st.params[7..],
            [
                Some(Value::Json(serde_json::json!(["aa", "send", "work", "zz"]))),
                Some(Value::Float(3600.0)),
                Some(int(4 + i64::from(KIND_WALK))),
                Some(Value::Bool(true)),
            ]
        );
        assert_eq!(st.params.len(), 11);
    }

    #[test]
    fn the_lease_reads_the_indexes_of_its_branches() {
        // Each condition the partial indexes of `jobs-0004-lease-kinds` need is written in the text,
        // so the planner may prove their filters.
        for part in [
            "z.\"attempts\" >= z.\"max_attempts\"",
            "x.\"attempts\" < x.\"max_attempts\" ORDER BY x.\"lease_until\"",
            "q.\"state\" = 'running' AND q.\"attempts\" < q.\"max_attempts\" ORDER BY q.\"kind\"",
            "'ZN-J820: no worker ran this kind within the grace'",
            "n.\"unhandled\", n.\"kinds\", ",
            "n.\"bury_in\", n.\"parked\", ",
            // The job's age, for a page's give-up horizon (#833 step 4).
            "now() - u.\"created_at\") * 1000000)::int8 FROM n LEFT JOIN",
            // Parking only under `$11`, of kinds not leased now (#753).
            "WHERE $11::bool AND NOT $4::jsonb ? e.\"kind\" AND NOT $6::jsonb ? e.\"kind\"",
            // The running kinds' walk and the expired branch behind it start only when a lease ran
            // out (rv659).
            "w.\"state\" = 'running' ORDER BY w.\"lease_until\" LIMIT 1) < now()",
            // The walk of the ready kinds for the burial time reads `zn_job__kind_ready__ix` in its
            // order and starts only when nothing was leased (#776).
            "AND NOT EXISTS (SELECT 1 FROM c) ORDER BY q.\"kind\", q.\"run_at\" LIMIT 1",
        ] {
            assert!(LEASE.contains(part), "{part}");
        }
        let ops = lease_kind_indexes().unwrap_or_else(|e| panic!("{e}"));
        let sql: Vec<String> = ops.iter().flat_map(crate::ddl::DdlOp::statements).collect();
        assert_eq!(
            sql,
            [
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job__kind_lease__ix\" ON \"zn_job\" \
                 (\"tenant_id\", \"kind\", \"lease_until\") WHERE \"state\" = E'running' AND \
                 \"attempts\" < \"max_attempts\"",
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job__last_attempt__ix\" ON \"zn_job\" \
                 (\"tenant_id\", \"lease_until\") WHERE \"state\" = E'running' AND \
                 \"attempts\" >= \"max_attempts\"",
            ]
        );
    }

    // ── how long until the first unhandled burial | barren back-off (#776) ──

    #[test]
    fn a_lease_answer_carries_its_burial_time_or_none() {
        assert_eq!(leases(&[nothing(0)]).map(|l| l.bury_in).ok(), Some(None));
        let mut row = nothing(0);
        row[13] = Some(Value::Int(2_941_000));
        let got = leases(&[row]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got.bury_in, Some(std::time::Duration::from_secs(2941)));
        let bad = |cell: Option<Value>| {
            let mut row = nothing(0);
            row[13] = cell;
            leases(&[row]).err().map(|e| e.code())
        };
        assert_eq!(
            bad(Some(Value::Int(-1))),
            Some("ZN-S322"),
            "a negative time"
        );
        assert_eq!(
            bad(Some(Value::Text("1".into()))),
            Some("ZN-S322"),
            "a text"
        );
        let short = nothing(0)[..13].to_vec();
        assert_eq!(
            leases(&[short]).err().map(|e| e.code()),
            Some("ZN-S322"),
            "no burial time column"
        );
    }
}

// ── a bulk job's guards (docs/decisions.md 2.3 "Bulk jobs", #833 step 5a) ──

mod held;
pub use held::{ENQUEUE_COLUMNS, lease_held, release_held};
