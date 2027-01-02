//! The cross-tenant listings: the one exception to "every statement is tenant-filtered"
//! (docs/decisions.md 7.1 "Cross-tenant functions", CLAUDE.md rule 8). A small fixed set of reviewed
//! `SECURITY DEFINER` functions ([`crate::ddl::DEFINERS`]) answers with tenant ids and counts only,
//! never row data, so framework work finds the tenants that have work in one statement instead of
//! probing every tenant; the caller then reads and writes each tenant's rows through row-level
//! security as always, and runs the tenant admission check on each tenant it is given first (rule
//! 19): a listed tenant may be held or suspended.
//!
//! - [`Db::due_tenants`] (`zn_due_tenants`): tenants with a job to lease now (ready and due, or
//!   running past its lease) or a schedule due, in three halves, each round robin by tenant with its
//!   own resume marker ([`Resume`]). Ready and leases are loose index scans over the tenant-led
//!   partial indexes `zn_job (tenant_id, run_at) WHERE state = 'ready'` and `zn_job (tenant_id,
//!   lease_until) WHERE state = 'running'`: one descent per tenant, at most `scan` per half, so one
//!   tenant's backlog of a million jobs costs one descent and never hides another tenant. The
//!   schedule half reads the oldest due schedules over `zn_job_schedule (next_at)`, one of the two
//!   indexes not led by `tenant_id`, and takes their tenants round robin after its marker.
//! - [`Db::queue_depth`] (`zn_queue_depth`): capped counts of ready and running jobs and of tenants
//!   with ready jobs; no tenant id.
//! - [`Db::held_tenants`] (`zn_held_tenants`): the ids of the held tenants (`zn_tenant_hold`,
//!   docs/decisions.md 5 "Shipped data"), nothing else, a keyset page in tenant order over the
//!   table's primary key `(tenant_id)`, so the server refreshes its admission view of
//!   every tenant in one statement (decisions 7.1 "Held tenants listed across tenants").
//!   [`held_migrations`] creates it (`sql-0004-held-tenants`, after the install executor's list,
//!   which creates the table).
//! - [`Db::parked_tenants`] (`zn_parked_tenants`): the ids of the tenants holding parked jobs (a
//!   suspended tenant's jobs set aside, #753), nothing else, a keyset page in tenant order over
//!   `zn_job__parked__ix`, so a worker finds the tenants to make due again without a read per tenant
//!   (decisions 7.1 "Parked jobs listed across tenants"). [`parked_migrations`] creates it
//!   (`sql-0016-parked-tenants`, after zn-jobs' list, which creates the index).
//! - [`Db::behind_tenants`] (`zn_behind_tenants`): the ids of the tenants, held or not, that have
//!   not finished the data steps of a release (no finished data half recorded since it was, nor one
//!   of its own target), for an install run about to contract it (#849), nothing else, a keyset
//!   walk of at most 10,000 tenants a call over `zn_tenant`'s primary key (decisions 7.1 "Tenants behind a release listed across
//!   tenants"). [`behind_migrations`] creates it (`sql-0020-behind-tenants`, after the server's
//!   control list and the install executor's, which create the tables it reads).
//! - [`framework_migrations`]: `sql-0001-across`, the indexes and the functions, owned by the across
//!   role (`zn_across` by default: `NOLOGIN`, never `BYPASSRLS`, never a role the application role can
//!   switch to; [`Db::across_role`] reads what the server checks at start, `ZN-H497`, including the
//!   functions' real owner, security and search path).
//!
//! Round trips: each listing is one statement, whatever the number of tenants; a bound out of range
//! is refused before anything is sent (`ZN-S390`), and the bodies clamp their arguments again.

use crate::db::{Counted, Db, Row};
use crate::ddl::{
    AppRole, DEFINERS, DdlOp, Definer, FrameworkMigration, Function, FunctionBody, FunctionError,
    FunctionSpec, Index, IndexFilter, Language, Literal, PartialIndex, ReadGrant, Returns,
    SEARCH_PATH, Security, SqlText, SqlType, TENANT_COLUMN, Volatility,
};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{Statement, TenantId, Value};
use crate::queue::{JOB_TABLE, SCHEDULE_TABLE};

#[cfg(test)]
mod tests;

/// The due listing.
pub const DUE_TENANTS: &str = "zn_due_tenants";
/// The queue depth.
pub const QUEUE_DEPTH: &str = "zn_queue_depth";
/// The across role's `SELECT` policy on each table a listing reads.
pub const ACROSS_POLICY: &str = "across";
/// The across role a deployment creates unless `ZN_ACROSS_ROLE` names another.
pub const DEFAULT_ACROSS_ROLE: &str = "zn_across";
/// The most due tenants each half of [`Db::due_tenants`] returns per call.
pub const MAX_DUE_LIMIT: u32 = 1_000;
/// The most index descents (rows of `zn_job_schedule` for the schedule half) each half of one
/// [`Db::due_tenants`] call reads.
pub const MAX_DUE_SCAN: u32 = 10_000;
/// A due tenant's counts (jobs to lease, due schedules) stop here (the `LIMIT` in
/// [`DUE_TENANTS_BODY`]).
pub const READY_CAP: u32 = 1_000;
/// The largest cap [`Db::queue_depth`] counts to.
pub const MAX_DEPTH_CAP: u32 = 100_000;
/// The columns of `zn_job` the across role may read: every definer reading the table lists exactly
/// these, since each one's op revokes the role's `SELECT` on the table and grants its list again.
pub const JOB_COLUMNS: [&str; 4] = [TENANT_COLUMN, "state", "run_at", "lease_until"];
/// The columns of `zn_job_schedule` the across role may read (as [`JOB_COLUMNS`]).
pub const SCHEDULE_COLUMNS: [&str; 2] = [TENANT_COLUMN, "next_at"];

/// The held tenants' listing.
pub const HELD_TENANTS: &str = "zn_held_tenants";
/// The migration that creates it ([`held_migrations`]).
pub const HELD_MIGRATION: &str = "sql-0004-held-tenants";
/// The install executor's hold table (`zn_install::schema::HOLD_TABLE`; a server test proves the two
/// agree, since the function binds the table when it is created).
pub const HOLD_TABLE: &str = "zn_tenant_hold";
/// The columns of `zn_tenant_hold` the across role may read: the tenant only, never the code or the
/// message (the install error's text, which may name records).
pub const HOLD_COLUMNS: [&str; 1] = [TENANT_COLUMN];
/// The most held tenants one [`Db::held_tenants`] call returns.
pub const MAX_HELD_LIMIT: u32 = 10_000;

/// The body of `zn_held_tenants(after int8, "limit" int4)`: the ids of the held tenants after
/// `after` (from the first when it is null) in tenant order, at most `limit` (clamped to
/// `1..=MAX_HELD_LIMIT` again), and nothing else (CLAUDE.md rule 8: tenant ids and counts only). The
/// order and the bound follow the table's primary key `(tenant_id)`: one index range, never a
/// sequential scan of the table.
pub const HELD_TENANTS_BODY: &str = "SELECT h.tenant_id
FROM zn_tenant_hold AS h
WHERE h.tenant_id > coalesce($1, (-9223372036854775807 - 1))
ORDER BY h.tenant_id
LIMIT least(greatest($2, 1), 10000);";

/// The body of `zn_due_tenants(ready_after int8, lease_after int8, schedule_after int8, "limit" int4,
/// scan int4)`: three halves, each round robin by tenant with its own resume marker. `limit` and
/// `scan` are clamped to `1..=MAX_DUE_LIMIT` and `1..=MAX_DUE_SCAN` again (defence in depth; the
/// caller refuses them first) and bound each half on its own.
///
/// - Ready (`ready_walk`): a loose index scan over `zn_job (tenant_id, run_at) WHERE state =
///   'ready'`, one descent per tenant holding ready jobs, after `ready_after` (from the start when it
///   is null) and round once to it, while fewer than `scan` descents and `limit` due tenants were
///   made; each step reads only the tenant's earliest ready job, so the backlog behind it is never
///   read.
/// - Leases (`lease_walk`): the same walk over `zn_job (tenant_id, lease_until) WHERE state =
///   'running'` after `lease_after`; a tenant's first `lease_until` before `now()` makes it due.
/// - Schedules: the oldest `scan` due schedules over `zn_job_schedule (next_at)` (one of the two
///   indexes not led by `tenant_id`, docs/decisions.md 7.1), grouped by tenant and taken round robin
///   after `schedule_after`: the tenants after it first, then from the start, `limit` of them.
///
/// Due tenants get their counts (each read in index order and capped); then one marker row per half
/// (null counts, `resume` 1 ready, 2 leases, 3 schedules) holds the last tenant it walked, the
/// caller's next `*_after`. Every read of `zn_job` is ordered like the partial index it walks, so
/// the planner never trades it for a sequential scan stopped by `LIMIT`. The parts of the final
/// `UNION ALL` may come in any order: a marker is told by its `resume` column, never by position.
///
/// Each walk step is `(the next tenant) UNION ALL (wrap to the first) LIMIT 1`, which relies on the
/// `Append` running its branches in the order written and stopping at the first row: a plain
/// `Append` does, and the recursive term reads the work table, which keeps it out of parallel plans
/// (where a `Parallel Append` could answer from either branch); the round-robin tests fail if the
/// wrap ever wins over the next tenant. A null marker starts at `-9223372036854775808` (`i64::MIN`),
/// which is never a tenant id (ids are positive: cell `k` draws from `[k*2^40 + 1, (k+1)*2^40]`,
/// decisions 3 "Cells and id ranges"); `($1 IS NULL OR j.tenant_id > $1)` would cost the index range
/// in a generic plan.
pub const DUE_TENANTS_BODY: &str =
    "WITH RECURSIVE ready_walk (n, tenant_id, first_at, due, wrapped) AS (
  SELECT 1, f.tenant_id, f.run_at, CASE WHEN f.run_at <= now() THEN 1 ELSE 0 END, f.wrapped
  FROM ((SELECT j.tenant_id, j.run_at, false AS wrapped FROM zn_job AS j
         WHERE j.state = 'ready' AND j.tenant_id > coalesce($1, (-9223372036854775807 - 1))
         ORDER BY j.tenant_id, j.run_at LIMIT 1)
        UNION ALL
        (SELECT j.tenant_id, j.run_at, true FROM zn_job AS j
         WHERE j.state = 'ready' AND $1 IS NOT NULL
         ORDER BY j.tenant_id, j.run_at LIMIT 1)
        LIMIT 1) AS f
  UNION ALL
  SELECT w.n + 1, f.tenant_id, f.run_at, w.due + CASE WHEN f.run_at <= now() THEN 1 ELSE 0 END,
         f.wrapped
  FROM ready_walk AS w
  CROSS JOIN LATERAL ((SELECT j.tenant_id, j.run_at, w.wrapped AS wrapped FROM zn_job AS j
                       WHERE j.state = 'ready' AND j.tenant_id > w.tenant_id
                       ORDER BY j.tenant_id, j.run_at LIMIT 1)
                      UNION ALL
                      (SELECT j.tenant_id, j.run_at, true FROM zn_job AS j
                       WHERE j.state = 'ready' AND NOT w.wrapped AND $1 IS NOT NULL
                       ORDER BY j.tenant_id, j.run_at LIMIT 1)
                      LIMIT 1) AS f
  WHERE w.n < least(greatest($5, 1), 10000) AND w.due < least(greatest($4, 1), 1000)
    AND NOT coalesce(f.wrapped AND f.tenant_id > $1, false)
),
lease_walk (n, tenant_id, first_at, due, wrapped) AS (
  SELECT 1, f.tenant_id, f.lease_until, CASE WHEN f.lease_until < now() THEN 1 ELSE 0 END,
         f.wrapped
  FROM ((SELECT j.tenant_id, j.lease_until, false AS wrapped FROM zn_job AS j
         WHERE j.state = 'running' AND j.tenant_id > coalesce($2, (-9223372036854775807 - 1))
         ORDER BY j.tenant_id, j.lease_until LIMIT 1)
        UNION ALL
        (SELECT j.tenant_id, j.lease_until, true FROM zn_job AS j
         WHERE j.state = 'running' AND $2 IS NOT NULL
         ORDER BY j.tenant_id, j.lease_until LIMIT 1)
        LIMIT 1) AS f
  UNION ALL
  SELECT w.n + 1, f.tenant_id, f.lease_until,
         w.due + CASE WHEN f.lease_until < now() THEN 1 ELSE 0 END, f.wrapped
  FROM lease_walk AS w
  CROSS JOIN LATERAL ((SELECT j.tenant_id, j.lease_until, w.wrapped AS wrapped FROM zn_job AS j
                       WHERE j.state = 'running' AND j.tenant_id > w.tenant_id
                       ORDER BY j.tenant_id, j.lease_until LIMIT 1)
                      UNION ALL
                      (SELECT j.tenant_id, j.lease_until, true FROM zn_job AS j
                       WHERE j.state = 'running' AND NOT w.wrapped AND $2 IS NOT NULL
                       ORDER BY j.tenant_id, j.lease_until LIMIT 1)
                      LIMIT 1) AS f
  WHERE w.n < least(greatest($5, 1), 10000) AND w.due < least(greatest($4, 1), 1000)
    AND NOT coalesce(f.wrapped AND f.tenant_id > $2, false)
),
ready AS (
  SELECT w.tenant_id,
         (SELECT count(*) FROM (SELECT 1 FROM zn_job AS j
                                WHERE j.state = 'ready' AND j.tenant_id = w.tenant_id
                                AND j.run_at <= now() ORDER BY j.tenant_id, j.run_at
                                LIMIT 1000) AS c) AS n
  FROM ready_walk AS w WHERE w.first_at <= now()
),
leases AS (
  SELECT w.tenant_id,
         (SELECT count(*) FROM (SELECT 1 FROM zn_job AS j
                                WHERE j.state = 'running' AND j.tenant_id = w.tenant_id
                                AND j.lease_until < now() ORDER BY j.tenant_id, j.lease_until
                                LIMIT 1000) AS c) AS n
  FROM lease_walk AS w WHERE w.first_at < now()
),
schedules AS (
  SELECT s.tenant_id, least(count(*), 1000) AS n,
         coalesce(s.tenant_id <= $3, false) AS wrapped
  FROM (SELECT d.tenant_id FROM zn_job_schedule AS d
        WHERE d.next_at <= now() ORDER BY d.next_at
        LIMIT least(greatest($5, 1), 10000)) AS s
  GROUP BY s.tenant_id
  ORDER BY 3, 1 LIMIT least(greatest($4, 1), 1000)
),
jobs AS (
  SELECT coalesce(r.tenant_id, l.tenant_id) AS tenant_id,
         least(coalesce(r.n, 0) + coalesce(l.n, 0), 1000) AS n
  FROM ready AS r FULL JOIN leases AS l ON l.tenant_id = r.tenant_id
)
SELECT coalesce(j.tenant_id, s.tenant_id), coalesce(j.n, 0)::int4, coalesce(s.n, 0)::int4,
       NULL::int4
FROM jobs AS j FULL JOIN schedules AS s ON s.tenant_id = j.tenant_id
UNION ALL
(SELECT w.tenant_id, NULL::int4, NULL::int4, 1 FROM ready_walk AS w ORDER BY w.n DESC LIMIT 1)
UNION ALL
(SELECT w.tenant_id, NULL::int4, NULL::int4, 2 FROM lease_walk AS w ORDER BY w.n DESC LIMIT 1)
UNION ALL
(SELECT s.tenant_id, NULL::int4, NULL::int4, 3 FROM schedules AS s
 ORDER BY s.wrapped DESC, s.tenant_id DESC LIMIT 1);";

/// The body of `zn_queue_depth(cap int4)`, `cap` clamped to `1..=MAX_DEPTH_CAP` again: each count
/// stops at `cap + 1` (more than the cap), read in the order of its partial index; the tenants are
/// walked over the ready index, one descent each.
pub const QUEUE_DEPTH_BODY: &str = "WITH RECURSIVE walk (n, tenant_id) AS (
  (SELECT 1, j.tenant_id FROM zn_job AS j WHERE j.state = 'ready'
   ORDER BY j.tenant_id, j.run_at LIMIT 1)
  UNION ALL
  SELECT w.n + 1, f.tenant_id
  FROM walk AS w
  CROSS JOIN LATERAL (SELECT j.tenant_id FROM zn_job AS j
                      WHERE j.state = 'ready' AND j.tenant_id > w.tenant_id
                      ORDER BY j.tenant_id, j.run_at LIMIT 1) AS f
  WHERE w.n <= least(greatest($1, 1), 100000)
)
SELECT (SELECT count(*) FROM (SELECT 1 FROM zn_job AS j WHERE j.state = 'ready'
                              ORDER BY j.tenant_id, j.run_at
                              LIMIT least(greatest($1, 1), 100000) + 1) AS r),
       (SELECT count(*) FROM (SELECT 1 FROM zn_job AS j WHERE j.state = 'running'
                              ORDER BY j.tenant_id, j.lease_until
                              LIMIT least(greatest($1, 1), 100000) + 1) AS r),
       (SELECT count(*) FROM walk);";

const DUE: &str = "SELECT \"tenant_id\", \"ready\", \"schedules\", \"resume\" \
     FROM \"zn_due_tenants\"($1::int8, $2::int8, $3::int8, $4::int4, $5::int4)";
const DEPTH: &str = "SELECT \"ready\", \"running\", \"tenants\" FROM \"zn_queue_depth\"($1::int4)";
const HELD: &str = "SELECT \"tenant_id\" FROM \"zn_held_tenants\"($1::int8, $2::int4)";

/// What the server checks about the across role at start (`ZN-H497`), read on the application pool
/// as one statement (`$1` the role, `$2` the reviewed definers' identity signatures, `name(type,
/// ...)`, as a JSON array, `$3` the fixed `search_path` setting, `$4` whether a newer release
/// migrated, so a `SECURITY DEFINER` function it owns in the current schema with the fixed search
/// path, outside `$2`, is one that release reviewed and added: tolerated, never reported as 13 or
/// 14, and named in 15). The reviewed functions are found by
/// identity (`to_regprocedure` in the current schema), never by name alone, so an overload of a
/// reviewed name is another function. Columns: 0 can log in, 1 superuser, 2 `BYPASSRLS`, 3 the first
/// role it is a member of, 4 the connected (application) role is a member of it, 5 it is the connected
/// role, 6 the first schema it may create in, 7 `CREATEROLE`, 8 `CREATEDB`, 9 `REPLICATION`, 10 it may
/// create in the database, 11 its first direct member other than the database owner or a superuser,
/// 12 the first reviewed signature not in place (missing, not owned by it, not `SECURITY DEFINER` or
/// another search path), 13 the first other `SECURITY DEFINER` function outside the system schemas
/// (`schema.name(types)`), leaving out the writers (docs/decisions.md 7.7 "Writer definers"): a
/// definer owned by the audit role (`$5`) that is one of [`crate::ddl::WRITERS`] (their identity
/// signatures as a JSON array, `$6`, found as `$2`'s are) or, with `$4`, any definer it owns in the
/// current schema with the fixed search path, which the audit role's own check judges and names
/// (`ZN-H666`; a missing audit role leaves nothing out), 14 the first other function or relation (table, view, sequence, ...) it owns,
/// 15 every definer tolerated for a newer release, by name, as a JSON array (null unless `$4`, and
/// when there is none), 16 the connection's current schema, where the planner creates module tables
/// (a delete job's edge gate names it, never the search path: [`crate::cascade::Reach`]).
const ACROSS_ROLE: &str = "SELECT r.rolcanlogin, r.rolsuper, r.rolbypassrls, \
     (SELECT min(m.rolname)::text FROM pg_roles AS m \
      WHERE m.oid <> r.oid AND pg_has_role(r.oid, m.oid, 'MEMBER')), \
     pg_has_role(current_user, r.oid, 'MEMBER'), r.rolname = current_user, \
     (SELECT min(n.nspname)::text FROM pg_namespace AS n \
      WHERE n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' \
      AND has_schema_privilege(r.oid, n.oid, 'CREATE')), \
     r.rolcreaterole, r.rolcreatedb, r.rolreplication, \
     has_database_privilege(r.oid, current_database(), 'CREATE'), \
     (SELECT min(m.rolname)::text FROM pg_auth_members AS a JOIN pg_roles AS m ON m.oid = a.member \
      WHERE a.roleid = r.oid AND NOT m.rolsuper \
      AND m.oid <> (SELECT d.datdba FROM pg_database AS d WHERE d.datname = current_database())), \
     (SELECT min(x.sig) FROM jsonb_array_elements_text($2::jsonb) AS x (sig) \
      WHERE NOT EXISTS (SELECT 1 FROM pg_proc AS p \
      WHERE p.oid = to_regprocedure(format('%I.%s', current_schema(), x.sig)) AND p.prosecdef \
      AND p.proowner = r.oid AND p.proconfig = ARRAY[$3::text])), \
     (SELECT min(n.nspname || '.' || p.proname || '(' || oidvectortypes(p.proargtypes) || ')') \
      FROM pg_proc AS p JOIN pg_namespace AS n ON n.oid = p.pronamespace \
      WHERE p.prosecdef AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' \
      AND NOT (p.proowner = r.oid AND p.oid = ANY (v.oids)) \
      AND NOT ($4::bool AND p.proowner = r.oid AND n.nspname = current_schema() \
      AND p.proconfig = ARRAY[$3::text]) \
      AND NOT (p.proowner = w.audit AND p.oid = ANY (w.oids)) \
      AND NOT ($4::bool AND p.proowner = w.audit AND n.nspname = current_schema() \
      AND p.proconfig = ARRAY[$3::text])), \
     (SELECT min(o.name) FROM \
      (SELECT n.nspname || '.' || p.proname || '(' || oidvectortypes(p.proargtypes) || ')' AS name \
       FROM pg_proc AS p JOIN pg_namespace AS n ON n.oid = p.pronamespace \
       WHERE p.proowner = r.oid AND NOT p.oid = ANY (v.oids) \
       AND NOT ($4::bool AND p.prosecdef AND n.nspname = current_schema() \
       AND p.proconfig = ARRAY[$3::text]) \
       UNION ALL \
       SELECT n.nspname || '.' || c.relname FROM pg_class AS c \
       JOIN pg_namespace AS n ON n.oid = c.relnamespace WHERE c.relowner = r.oid) AS o), \
     (SELECT jsonb_agg(f.name ORDER BY f.name) FROM (SELECT n.nspname || '.' || p.proname || '(' \
      || oidvectortypes(p.proargtypes) || ')' AS name \
      FROM pg_proc AS p JOIN pg_namespace AS n ON n.oid = p.pronamespace \
      WHERE $4::bool AND p.proowner = r.oid AND p.prosecdef AND NOT p.oid = ANY (v.oids) \
      AND n.nspname = current_schema() AND p.proconfig = ARRAY[$3::text]) AS f), \
     current_schema()::text \
     FROM pg_roles AS r \
     CROSS JOIN LATERAL (SELECT coalesce(array_agg(f.oid) FILTER (WHERE f.oid IS NOT NULL), \
      '{}'::oid[]) AS oids FROM (SELECT to_regprocedure(format('%I.%s', current_schema(), y.sig))::oid \
      AS oid FROM jsonb_array_elements_text($2::jsonb) AS y (sig)) AS f) AS v \
     CROSS JOIN LATERAL (SELECT coalesce((SELECT a.oid FROM pg_roles AS a WHERE a.rolname = $5::text), \
      0::oid) AS audit, coalesce(array_agg(f.oid) FILTER (WHERE f.oid IS NOT NULL), '{}'::oid[]) AS oids \
      FROM (SELECT to_regprocedure(format('%I.%s', current_schema(), y.sig))::oid AS oid \
      FROM jsonb_array_elements_text($6::jsonb) AS y (sig)) AS f) AS w \
     WHERE r.rolname = $1::text";

/// A tenant with work: jobs to lease now (ready and due, or running past their lease) and due
/// schedules, each at most [`READY_CAP`]. Either may be 0, never both. Both are lower bounds: each
/// stops at the cap, and `schedules` counts only the tenant's rows among the oldest `scan` due
/// schedules the call read, so a tenant may hold more. The caller still runs the tenant admission
/// check before working for it (CLAUDE.md rule 19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueTenant {
    pub tenant: TenantId,
    pub ready: u32,
    pub schedules: u32,
}

/// One page of [`Db::due_tenants`]: at most `limit` due tenants from each half (ready jobs,
/// expired leases, due schedules), so up to 3 x `limit` tenants (fewer where the halves list the
/// same tenant; size the work for that), and where each half stopped.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Due {
    pub tenants: Vec<DueTenant>,
    /// Pass it as the next call's `after`, so each half goes on round robin.
    pub resume: Resume,
}

/// Where each half of [`Db::due_tenants`] stopped (or starts): the last tenant it walked, `None`
/// to start at the first tenant (and, in an answer, when the half found no tenant).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Resume {
    /// The walk over tenants holding a ready job.
    pub ready: Option<TenantId>,
    /// The walk over tenants holding a running job.
    pub leases: Option<TenantId>,
    /// The tenants with due schedules.
    pub schedules: Option<TenantId>,
}

/// [`Db::queue_depth`]: capped counts, no tenant id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueDepth {
    /// Jobs in state `ready`, due or not.
    pub ready: Counted,
    pub running: Counted,
    /// Tenants holding a ready job.
    pub tenants: Counted,
}

/// The across role as the application pool sees it ([`Db::across_role`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcrossRole {
    /// No role of that name exists.
    Missing,
    /// It may own the cross-tenant functions.
    Fit,
    /// Fit, and it owns these `SECURITY DEFINER` functions (`schema.name(types)`, every one, by
    /// name, at least one) outside this binary's reviewed list, with the fixed search path: a newer
    /// release migrated and added them (asked for with `newer`), so this release serves beside them
    /// (docs/decisions.md 5 "Release N works against schema N-1 and N").
    Newer(Vec<String>),
    /// The first thing that makes it unfit.
    Unfit(Unfit),
}

/// Why a role may not own the cross-tenant functions: through it someone could read across tenants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfit {
    /// It is the connected (application) role itself.
    IsApp,
    /// The connected role is a member of it, so it could `SET ROLE` to it.
    AppMember,
    /// It can log in.
    Login,
    Superuser,
    BypassRls,
    /// It is a member of this role, through which it could gain more.
    MemberOf(String),
    /// It may create objects in this schema.
    CreatesIn(String),
    CreateRole,
    CreateDb,
    Replication,
    /// It may create schemas in the database.
    CreatesInDatabase,
    /// This role, neither the database owner nor a superuser, is its member and could act as it.
    Member(String),
    /// This reviewed function (`name(types)`) is missing, owned by another role, not `SECURITY
    /// DEFINER` or runs with another search path.
    NotInPlace(String),
    /// This `SECURITY DEFINER` function (`schema.name(types)`) is not one of the reviewed ones.
    OtherDefiner(String),
    /// It owns this function (`schema.name(types)`, an overload of a reviewed name too) or relation
    /// (`schema.name`), which is not one of the reviewed functions.
    Owns(String),
}

impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IsApp => f.write_str("it is the application role"),
            Self::AppMember => {
                f.write_str("the application role is a member of it and could SET ROLE to it")
            }
            Self::Login => f.write_str("it can log in (it must be NOLOGIN)"),
            Self::Superuser => f.write_str("it is a superuser"),
            Self::BypassRls => f.write_str("it has BYPASSRLS"),
            Self::MemberOf(role) => write!(f, "it is a member of {role:?}"),
            Self::CreatesIn(schema) => write!(f, "it may create objects in schema {schema:?}"),
            Self::CreateRole => f.write_str("it has CREATEROLE"),
            Self::CreateDb => f.write_str("it has CREATEDB"),
            Self::Replication => f.write_str("it has REPLICATION"),
            Self::CreatesInDatabase => f.write_str("it may create schemas in the database"),
            Self::Member(role) => write!(
                f,
                "{role:?} is its member (only the database owner or a superuser may be)"
            ),
            Self::NotInPlace(function) => write!(
                f,
                "function {function:?} is missing, not owned by it, not SECURITY DEFINER or not \
                 running with search_path {SEARCH_PATH} (run the framework migrations)"
            ),
            Self::OtherDefiner(function) => write!(
                f,
                "{function:?} is a SECURITY DEFINER function outside the reviewed list \
                 (docs/decisions.md 7.1)"
            ),
            Self::Owns(object) => write!(
                f,
                "it owns {object:?}, which is not a reviewed function (docs/decisions.md 7.1)"
            ),
        }
    }
}

/// `ZN-S390` unless `asked` is within `1..=max`.
fn bound(what: &'static str, asked: u32, max: u32) -> Result<(), DbError> {
    if (1..=max).contains(&asked) {
        Ok(())
    } else {
        Err(DbError::Listing {
            what,
            asked,
            min: 1,
            max,
        })
    }
}

fn count(cell: Option<&Option<Value>>) -> Result<u32, DbError> {
    match cell {
        Some(Some(Value::Int(n))) => u32::try_from(*n)
            .map_err(|_| DbError::Decode("a listing count is out of range".to_owned())),
        _ => Err(DbError::Decode("a listing count is missing".to_owned())),
    }
}

/// The rows of `zn_due_tenants`: due tenants, and one marker row (null counts, `resume` 1 to 3) per
/// half that walked a tenant, naming where that half stopped.
fn due_rows(rows: Vec<Row>) -> Result<Due, DbError> {
    let mut due = Due::default();
    for row in rows {
        match row.as_slice() {
            [Some(Value::Int(tenant)), None, None, Some(Value::Int(half))] => {
                let at = Some(TenantId(*tenant));
                match half {
                    1 => due.resume.ready = at,
                    2 => due.resume.leases = at,
                    3 => due.resume.schedules = at,
                    _ => {
                        return Err(DbError::Decode(
                            "a due tenant marker names no half".to_owned(),
                        ));
                    }
                }
            }
            [Some(Value::Int(tenant)), ready, schedules, None] => due.tenants.push(DueTenant {
                tenant: TenantId(*tenant),
                ready: count(Some(ready))?,
                schedules: count(Some(schedules))?,
            }),
            _ => {
                return Err(DbError::Decode(
                    "a due tenant row has another shape".to_owned(),
                ));
            }
        }
    }
    Ok(due)
}

fn capped(cell: Option<&Option<Value>>, cap: u32) -> Result<Counted, DbError> {
    let n = count(cell)?;
    Ok(Counted {
        n: i64::from(n.min(cap)),
        capped: n > cap,
    })
}

fn depth_rows(rows: &[Row], cap: u32) -> Result<QueueDepth, DbError> {
    let row = rows
        .first()
        .ok_or_else(|| DbError::Decode("the queue depth has no row".to_owned()))?;
    Ok(QueueDepth {
        ready: capped(row.first(), cap)?,
        running: capped(row.get(1), cap)?,
        tenants: capped(row.get(2), cap)?,
    })
}

fn flag(cell: Option<&Option<Value>>) -> Result<bool, DbError> {
    match cell {
        Some(Some(Value::Bool(b))) => Ok(*b),
        _ => Err(DbError::Decode("an across role flag is missing".to_owned())),
    }
}

fn name(cell: Option<&Option<Value>>) -> Option<String> {
    match cell {
        Some(Some(Value::Text(name))) => Some(name.clone()),
        _ => None,
    }
}

/// A JSON array of names; `None` for null or an empty array.
fn names(cell: Option<&Option<Value>>) -> Result<Option<Vec<String>>, DbError> {
    let names = match cell {
        Some(Some(Value::Json(serde_json::Value::Array(items)))) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>(),
        Some(None) => Some(Vec::new()),
        _ => None,
    };
    let names = names.ok_or_else(|| {
        DbError::Decode("the tolerated definers are not a list of names".to_owned())
    })?;
    Ok((!names.is_empty()).then_some(names))
}

/// The columns of [`ACROSS_ROLE`].
const ROLE_COLUMNS: usize = 17;

/// The role row's first problem, in the order the server reports them.
fn role_row(rows: &[Row]) -> Result<AcrossRole, DbError> {
    let Some(row) = rows.first() else {
        return Ok(AcrossRole::Missing);
    };
    if row.len() != ROLE_COLUMNS {
        return Err(DbError::Decode(
            "the across role row has another shape".to_owned(),
        ));
    }
    let flags = [
        (5, Unfit::IsApp),
        (4, Unfit::AppMember),
        (0, Unfit::Login),
        (1, Unfit::Superuser),
        (2, Unfit::BypassRls),
        (7, Unfit::CreateRole),
        (8, Unfit::CreateDb),
        (9, Unfit::Replication),
    ];
    for (at, unfit) in flags {
        if flag(row.get(at))? {
            return Ok(AcrossRole::Unfit(unfit));
        }
    }
    let unfit = if let Some(role) = name(row.get(3)) {
        Unfit::MemberOf(role)
    } else if let Some(role) = name(row.get(11)) {
        Unfit::Member(role)
    } else if flag(row.get(10))? {
        Unfit::CreatesInDatabase
    } else if let Some(schema) = name(row.get(6)) {
        Unfit::CreatesIn(schema)
    } else if let Some(function) = name(row.get(12)) {
        Unfit::NotInPlace(function)
    } else if let Some(function) = name(row.get(13)) {
        Unfit::OtherDefiner(function)
    } else if let Some(object) = name(row.get(14)) {
        Unfit::Owns(object)
    } else if let Some(functions) = names(row.get(15))? {
        return Ok(AcrossRole::Newer(functions));
    } else {
        return Ok(AcrossRole::Fit);
    };
    Ok(AcrossRole::Unfit(unfit))
}

impl Db {
    /// Tenants with work, one page of each half's round-robin walk after its marker in `after`
    /// (`None` starts at the first tenant): at most `limit` due tenants and `scan` steps per half
    /// (see [`DUE_TENANTS_BODY`]), so up to 3 x `limit` tenants and 3 marker rows; callers size
    /// their work for that. One statement
    /// on a point reader (its statement timeout applies), whatever the number of tenants; needs no
    /// tenant setting. The caller runs the tenant admission check on each tenant before working for
    /// it (CLAUDE.md rule 19).
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_DUE_LIMIT`] or `scan` outside
    /// `1..=`[`MAX_DUE_SCAN`]; `ZN-S320`, `ZN-S321` (`42883` before `sql-0001-across` is applied);
    /// `ZN-S322` for an answer of another shape.
    pub async fn due_tenants(&self, after: Resume, limit: u32, scan: u32) -> Result<Due, DbError> {
        bound("limit", limit, MAX_DUE_LIMIT)?;
        bound("scan", scan, MAX_DUE_SCAN)?;
        let st = Statement {
            sql: DUE.to_owned(),
            params: vec![
                after.ready.map(|t| Value::Int(t.0)),
                after.leases.map(|t| Value::Int(t.0)),
                after.schedules.map(|t| Value::Int(t.0)),
                Some(Value::Int(i64::from(limit))),
                Some(Value::Int(i64::from(scan))),
            ],
        };
        due_rows(self.run_read(&st).await?)
    }

    /// Capped counts of the queue (ready jobs, running jobs, tenants holding a ready job), each up to
    /// `cap`. One statement on a reader; needs no tenant setting.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `cap` is outside `1..=`[`MAX_DEPTH_CAP`]; `ZN-S320`,
    /// `ZN-S321`, `ZN-S322`.
    pub async fn queue_depth(&self, cap: u32) -> Result<QueueDepth, DbError> {
        bound("cap", cap, MAX_DEPTH_CAP)?;
        let st = Statement {
            sql: DEPTH.to_owned(),
            params: vec![Some(Value::Int(i64::from(cap)))],
        };
        depth_rows(&self.run_read(&st).await?, cap)
    }

    /// The across role `role` as this pool's role sees it, for the start check (`ZN-H497`): missing,
    /// fit, or the first thing that makes it unfit, including the reviewed functions' real owner,
    /// security and search path (each found by its identity signature), any other `SECURITY DEFINER`
    /// function, and anything else the role owns. With `newer` (a newer release migrated, read by
    /// the control role's schema check), a definer the role owns in the current schema with the
    /// fixed search path outside this binary's list is that release's and tolerated
    /// ([`AcrossRole::Newer`]). The audit role `audit`'s writers are left out of the other
    /// definers, judged by [`Db::audit_role`] instead. One statement on a reader.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`, `ZN-S322`.
    pub async fn across_role(
        &self,
        role: &Ident,
        audit: &Ident,
        newer: bool,
    ) -> Result<AcrossRole, DbError> {
        self.across_check(role, audit, newer).await.map(|c| c.role)
    }
}

fn id(function: &str, name: &str) -> Result<Ident, FunctionError> {
    Ident::new(name).map_err(|e| FunctionError::name(function, &e))
}

fn ids(function: &str, names: &[&str]) -> Result<Vec<Ident>, FunctionError> {
    names.iter().map(|n| id(function, n)).collect()
}

fn read(function: &str, table: &str, columns: &[&str]) -> Result<ReadGrant, FunctionError> {
    Ok(ReadGrant {
        table: id(function, table)?,
        columns: ids(function, columns)?,
        policy: id(function, ACROSS_POLICY)?,
    })
}

fn table(function: &str, columns: &[(&str, SqlType)]) -> Result<Returns, FunctionError> {
    columns
        .iter()
        .map(|(name, ty)| Ok((id(function, name)?, *ty)))
        .collect::<Result<_, _>>()
        .map(Returns::Table)
}

fn definer(
    name: &str,
    args: &[(&str, SqlType)],
    returns: &[(&str, SqlType)],
    body: &'static str,
    reads: Vec<ReadGrant>,
    roles: (&AppRole, &AppRole),
) -> Result<DdlOp, FunctionError> {
    let (app_role, across_role) = roles;
    let args = args
        .iter()
        .map(|(arg, ty)| Ok((id(name, arg)?, *ty)))
        .collect::<Result<_, FunctionError>>()?;
    Function::new(FunctionSpec {
        name: id(name, name)?,
        args,
        returns: table(name, returns)?,
        body: FunctionBody::Fixed(body),
        language: Language::SqlAtomic,
        volatility: Volatility::Stable,
        security: Security::Definer {
            owner: across_role.clone(),
            reads,
        },
        execute: vec![app_role.clone()],
        public: false,
        parallel_safe: false,
        strict: false,
    })
    .map(DdlOp::Function)
}

/// The two listing functions, executable by `app_role` only and owned by `across_role`.
///
/// # Errors
/// Never in practice: every name and body is a constant the tests prove valid.
pub fn functions(app_role: &AppRole, across_role: &AppRole) -> Result<Vec<DdlOp>, FunctionError> {
    let roles = (app_role, across_role);
    let due = definer(
        DUE_TENANTS,
        &[
            ("ready_after", SqlType::Int8),
            ("lease_after", SqlType::Int8),
            ("schedule_after", SqlType::Int8),
            ("limit", SqlType::Int4),
            ("scan", SqlType::Int4),
        ],
        &[
            (TENANT_COLUMN, SqlType::Int8),
            ("ready", SqlType::Int4),
            ("schedules", SqlType::Int4),
            ("resume", SqlType::Int4),
        ],
        DUE_TENANTS_BODY,
        vec![
            read(DUE_TENANTS, JOB_TABLE, &JOB_COLUMNS)?,
            read(DUE_TENANTS, SCHEDULE_TABLE, &SCHEDULE_COLUMNS)?,
        ],
        roles,
    )?;
    let depth = definer(
        QUEUE_DEPTH,
        &[("cap", SqlType::Int4)],
        &[
            ("ready", SqlType::Int8),
            ("running", SqlType::Int8),
            ("tenants", SqlType::Int8),
        ],
        QUEUE_DEPTH_BODY,
        vec![read(QUEUE_DEPTH, JOB_TABLE, &JOB_COLUMNS)?],
        roles,
    )?;
    Ok(vec![due, depth])
}

/// `zn_job (tenant_id, <column>) WHERE state = '<state>'`, named `zn_job__<state>__ix`.
fn by_state(state: &str, column: &str) -> Result<DdlOp, FunctionError> {
    let f = "sql-0001-across";
    let value =
        SqlText::new(state)
            .map(Literal::Text)
            .ok_or_else(|| FunctionError::Unrenderable {
                function: f.to_owned(),
                why: "a state holds NUL".to_owned(),
            })?;
    Ok(DdlOp::CreatePartialIndex(PartialIndex {
        index: Index {
            name: id(f, &format!("{JOB_TABLE}__{state}__ix"))?,
            table: id(f, JOB_TABLE)?,
            columns: ids(f, &[TENANT_COLUMN, column])?,
            unique: false,
            desc_nulls_last: Vec::new(),
        },
        filter: IndexFilter::Equals {
            column: id(f, "state")?,
            value,
        },
    }))
}

/// zn-sql's framework migrations: `sql-0001-across`, the indexes the listings walk (the ready jobs
/// and the running jobs per tenant, tenant-led and partial; `zn_job_schedule (next_at)`, not led by
/// `tenant_id`: docs/decisions.md 7.1) and the two functions. The indexes are built concurrently, so the entry
/// is applied op by op.
///
/// # Errors
/// Never in practice: every name and body is a constant the tests prove valid.
pub fn framework_migrations(
    app_role: &AppRole,
    across_role: &AppRole,
) -> Result<Vec<FrameworkMigration>, FunctionError> {
    let f = "sql-0001-across";
    let mut ops = vec![
        by_state("ready", "run_at")?,
        by_state("running", "lease_until")?,
        DdlOp::CreateIndex(Index {
            name: id(f, &format!("{SCHEDULE_TABLE}__next_at__ix"))?,
            table: id(f, SCHEDULE_TABLE)?,
            columns: ids(f, &["next_at"])?,
            unique: false,
            desc_nulls_last: Vec::new(),
        }),
    ];
    ops.extend(functions(app_role, across_role)?);
    Ok(vec![FrameworkMigration {
        id: "sql-0001-across",
        ops,
    }])
}

// ── held tenants listed across tenants (decisions 7.1 "Held tenants listed across tenants") ──

/// The rows of `zn_held_tenants`: one tenant id each.
fn held_rows(rows: &[Row]) -> Result<Vec<TenantId>, DbError> {
    rows.iter()
        .map(|row| match row.as_slice() {
            [Some(Value::Int(tenant))] => Ok(TenantId(*tenant)),
            _ => Err(DbError::Decode(
                "a held tenant row has another shape".to_owned(),
            )),
        })
        .collect()
}

impl Db {
    /// The ids of the held tenants after `after` (`None`: from the first) in tenant order, at most
    /// `limit`: a page; fewer than `limit` means the last.
    /// One statement on a point reader (its statement timeout applies), whatever the number of
    /// tenants; needs no tenant setting. Released holds are listed too: a released tenant stays
    /// refused until an install run moves it (docs/decisions.md 5 "Releasing a hold").
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_HELD_LIMIT`]; `ZN-S320`,
    /// `ZN-S321` (`42883` before `sql-0004-held-tenants` is applied); `ZN-S322` for an answer of
    /// another shape.
    pub async fn held_tenants(
        &self,
        after: Option<TenantId>,
        limit: u32,
    ) -> Result<Vec<TenantId>, DbError> {
        bound("limit", limit, MAX_HELD_LIMIT)?;
        let st = Statement {
            sql: HELD.to_owned(),
            params: vec![
                after.map(|t| Value::Int(t.0)),
                Some(Value::Int(i64::from(limit))),
            ],
        };
        held_rows(&self.run_read(&st).await?)
    }

    /// The held tenants `keep` accepts, in tenant order, listed through [`Db::held_tenants`] by
    /// keyset pages of `page`: the one pager every reader of the holds uses (the server's view, the
    /// install run). With `through`, only tenants up to it, and paging stops at the first page that
    /// reaches past it, so a caller asking about a few low tenant ids reads no further. One
    /// statement while a page is not full; a full page asks once more. `keep` lets a caller hold
    /// only what it asked about, so its memory follows its question, never the number of holds.
    ///
    /// # Errors
    /// As [`Db::held_tenants`].
    pub async fn held_pages(
        &self,
        through: Option<TenantId>,
        page: u32,
        keep: impl FnMut(TenantId) -> bool,
    ) -> Result<Vec<TenantId>, DbError> {
        self.tenant_pages(&Listing::Held, through, page, keep).await
    }

    /// The pager behind [`Db::held_pages`] and [`Db::cascade_pages`]: `listing`'s tenants `keep`
    /// accepts, by keyset pages of `page`, up to `through` when given.
    async fn tenant_pages(
        &self,
        listing: &Listing<'_>,
        through: Option<TenantId>,
        page: u32,
        mut keep: impl FnMut(TenantId) -> bool,
    ) -> Result<Vec<TenantId>, DbError> {
        let mut found = Vec::new();
        let mut after = None;
        loop {
            let rows = match listing {
                Listing::Held => self.held_tenants(after, page).await?,
                Listing::Cascade(models) => self.cascade_tenants(models, after, page).await?,
            };
            let full = rows.len() >= page as usize;
            after = rows.last().copied();
            let past = matches!((through, after), (Some(t), Some(a)) if a.0 >= t.0);
            found.extend(
                rows.into_iter()
                    .filter(|t| through.is_none_or(|limit| t.0 <= limit.0))
                    .filter(|t| keep(*t)),
            );
            if !full || past {
                return Ok(found);
            }
        }
    }
}

/// `zn_held_tenants`, executable by `app_role` only and owned by `across_role`, reading the tenant
/// column of `zn_tenant_hold` only ([`HOLD_COLUMNS`]).
///
/// # Errors
/// Never in practice: every name and the body are constants the tests prove valid.
pub fn held_function(app_role: &AppRole, across_role: &AppRole) -> Result<DdlOp, FunctionError> {
    definer(
        HELD_TENANTS,
        &[("after", SqlType::Int8), ("limit", SqlType::Int4)],
        &[(TENANT_COLUMN, SqlType::Int8)],
        HELD_TENANTS_BODY,
        vec![read(HELD_TENANTS, HOLD_TABLE, &HOLD_COLUMNS)?],
        (app_role, across_role),
    )
}

/// `sql-0004-held-tenants`: the held tenants' listing ([`held_function`]). It binds
/// `zn_tenant_hold` when it is created, so it applies after the install executor's list, which
/// creates the table; it needs no index of its own (the table's primary key is `(tenant_id)`).
///
/// # Errors
/// Never in practice (see [`held_function`]).
pub fn held_migrations(
    app_role: &AppRole,
    across_role: &AppRole,
) -> Result<Vec<FrameworkMigration>, FunctionError> {
    Ok(vec![FrameworkMigration {
        id: HELD_MIGRATION,
        ops: vec![held_function(app_role, across_role)?],
    }])
}

// ── delete jobs listed across tenants (decisions 7.1 "Delete jobs listed across tenants") ──

/// The listing of tenants with a live delete job.
pub const CASCADE_TENANTS: &str = "zn_cascade_tenants";
/// The columns of `zn_cascade` the across role may read: the tenant, the root model's table and the
/// state, never the job's cursor, starter or code.
pub const CASCADE_COLUMNS: [&str; 3] = [TENANT_COLUMN, "model", "state"];
/// The most tenants one [`Db::cascade_tenants`] call returns.
pub const MAX_CASCADE_LIMIT: u32 = 10_000;
/// The most model tables one [`Db::cascade_tenants`] call names.
pub const MAX_CASCADE_MODELS: u32 = 1_000;

/// The body of `zn_cascade_tenants(models text[], after int8, "limit" int4)`: the ids of the tenants
/// after `after` (from the first when it is null), in tenant order, with a live delete job
/// (`walking`, `fencing`, `checking`, `deleting` or `blocked`) whose root model's table is one of
/// `models`, at most `limit` (clamped to `1..=MAX_CASCADE_LIMIT` again), and nothing else (CLAUDE.md
/// rule 8). A loose index scan over the partial index `zn_cascade__live__ix (tenant_id, model)`:
/// one descent per listed tenant, whatever its number of jobs, with `model = ANY(models)` an index
/// condition on the second column; done and refused jobs are outside the index. The state list
/// is the index's own predicate, so the planner proves the index applies.
pub const CASCADE_TENANTS_BODY: &str = "WITH RECURSIVE walk (tenant_id) AS (
  (SELECT c.tenant_id FROM zn_cascade AS c
   WHERE c.tenant_id > coalesce($2, (-9223372036854775807 - 1)) AND c.model = ANY ($1)
     AND c.state IN ('walking', 'fencing', 'checking', 'deleting', 'blocked')
   ORDER BY c.tenant_id LIMIT 1)
  UNION ALL
  SELECT (SELECT c.tenant_id FROM zn_cascade AS c
          WHERE c.tenant_id > w.tenant_id AND c.model = ANY ($1)
            AND c.state IN ('walking', 'fencing', 'checking', 'deleting', 'blocked')
          ORDER BY c.tenant_id LIMIT 1)
  FROM walk AS w WHERE w.tenant_id IS NOT NULL
)
SELECT w.tenant_id FROM walk AS w WHERE w.tenant_id IS NOT NULL
LIMIT least(greatest($3, 1), 10000);";

const CASCADE: &str = "SELECT \"tenant_id\" FROM \"zn_cascade_tenants\"(\
     ARRAY(SELECT jsonb_array_elements_text($1::jsonb)), $2::int8, $3::int4)";

/// A listing of tenant ids the shared pager walks.
enum Listing<'m> {
    Held,
    Cascade(&'m [String]),
}

impl Db {
    /// The ids of the tenants after `after` (`None`: from the first) in tenant order with a live
    /// delete job whose root model's table is one of `models`, at most `limit`: a page; fewer than
    /// `limit` means the last. One statement on a point reader, whatever the number of tenants or
    /// jobs; needs no tenant setting.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_CASCADE_LIMIT`] or `models`
    /// names more than [`MAX_CASCADE_MODELS`] tables (none lists nothing, at no cost); `ZN-S320`,
    /// `ZN-S321` (`42883` before `sql-0012-cascade-tenants` is applied); `ZN-S322` for an answer of
    /// another shape.
    pub async fn cascade_tenants(
        &self,
        models: &[String],
        after: Option<TenantId>,
        limit: u32,
    ) -> Result<Vec<TenantId>, DbError> {
        bound("limit", limit, MAX_CASCADE_LIMIT)?;
        let named = u32::try_from(models.len()).unwrap_or(u32::MAX);
        if named > MAX_CASCADE_MODELS {
            return Err(DbError::Listing {
                what: "models",
                asked: named,
                min: 0,
                max: MAX_CASCADE_MODELS,
            });
        }
        if models.is_empty() {
            return Ok(Vec::new());
        }
        let st = Statement {
            sql: CASCADE.to_owned(),
            params: vec![
                Some(Value::Json(serde_json::Value::from(models.to_vec()))),
                after.map(|t| Value::Int(t.0)),
                Some(Value::Int(i64::from(limit))),
            ],
        };
        held_rows(&self.run_read(&st).await?)
    }

    /// The tenants with a live delete job of `models` that `keep` accepts, each once, in tenant
    /// order, by keyset pages of `page` through [`Db::cascade_tenants`] (the pager of
    /// [`Db::held_pages`]). Any number of tables: they are listed in slices of
    /// [`MAX_CASCADE_MODELS`], each paged alone, and the tenants merged (rule 18: a release with
    /// more tables is never refused for its size).
    ///
    /// # Errors
    /// As [`Db::cascade_tenants`], but never for the number of tables.
    pub async fn cascade_pages(
        &self,
        models: &[String],
        page: u32,
        mut keep: impl FnMut(TenantId) -> bool,
    ) -> Result<Vec<TenantId>, DbError> {
        let slice = usize::try_from(MAX_CASCADE_MODELS).unwrap_or(usize::MAX);
        let mut found = std::collections::BTreeSet::new();
        for models in models.chunks(slice) {
            let listed = self
                .tenant_pages(&Listing::Cascade(models), None, page, |_| true)
                .await?;
            found.extend(listed.into_iter().map(|t| t.0));
        }
        Ok(found
            .into_iter()
            .map(TenantId)
            .filter(|t| keep(*t))
            .collect())
    }
}

/// `zn_cascade_tenants`, executable by `app_role` only and owned by `across_role`, reading the
/// tenant, model and state columns of `zn_cascade` only ([`CASCADE_COLUMNS`]).
///
/// # Errors
/// Never in practice: every name and the body are constants the tests prove valid.
pub fn cascade_function(app_role: &AppRole, across_role: &AppRole) -> Result<DdlOp, FunctionError> {
    definer(
        CASCADE_TENANTS,
        &[
            ("models", SqlType::TextArray),
            ("after", SqlType::Int8),
            ("limit", SqlType::Int4),
        ],
        &[(TENANT_COLUMN, SqlType::Int8)],
        CASCADE_TENANTS_BODY,
        vec![read(
            CASCADE_TENANTS,
            crate::cascade::JOB_TABLE,
            &CASCADE_COLUMNS,
        )?],
        (app_role, across_role),
    )
}

// ── parked jobs listed across tenants (decisions 7.1 "Parked jobs listed across tenants", #753) ──

/// The listing of tenants holding parked jobs.
pub const PARKED_TENANTS: &str = "zn_parked_tenants";
/// The migration that creates it ([`parked_migrations`]).
pub const PARKED_MIGRATION: &str = "sql-0016-parked-tenants";
/// The most tenants one [`Db::parked_tenants`] call returns.
pub const MAX_PARKED_LIMIT: u32 = 10_000;

/// The body of `zn_parked_tenants(after int8, "limit" int4)`: the ids of the tenants after `after`
/// (from the first when it is null), in tenant order, holding a parked job, at most `limit` (clamped
/// to `1..=MAX_PARKED_LIMIT` again), and nothing else (CLAUDE.md rule 8). A loose index scan over the
/// partial index `zn_job__parked__ix (tenant_id) WHERE state = 'parked'`: one descent per listed
/// tenant, whatever its number of parked jobs; no other row of the queue is in the index, so with
/// nothing parked it is one empty probe.
pub const PARKED_TENANTS_BODY: &str = "WITH RECURSIVE walk (tenant_id) AS (
  (SELECT j.tenant_id FROM zn_job AS j
   WHERE j.state = 'parked' AND j.tenant_id > coalesce($1, (-9223372036854775807 - 1))
   ORDER BY j.tenant_id LIMIT 1)
  UNION ALL
  SELECT (SELECT j.tenant_id FROM zn_job AS j
          WHERE j.state = 'parked' AND j.tenant_id > w.tenant_id
          ORDER BY j.tenant_id LIMIT 1)
  FROM walk AS w WHERE w.tenant_id IS NOT NULL
)
SELECT w.tenant_id FROM walk AS w WHERE w.tenant_id IS NOT NULL
LIMIT least(greatest($2, 1), 10000);";

const PARKED: &str = "SELECT \"tenant_id\" FROM \"zn_parked_tenants\"($1::int8, $2::int4)";

impl Db {
    /// The ids of the tenants after `after` (`None`: from the first) in tenant order holding a parked
    /// job, at most `limit`: a page; fewer than `limit` means the last. One statement on a point
    /// reader, whatever the number of tenants or jobs; needs no tenant setting.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_PARKED_LIMIT`]; `ZN-S320`,
    /// `ZN-S321` (`42883` before `sql-0016-parked-tenants` is applied); `ZN-S322` for an answer of
    /// another shape.
    pub async fn parked_tenants(
        &self,
        after: Option<TenantId>,
        limit: u32,
    ) -> Result<Vec<TenantId>, DbError> {
        bound("limit", limit, MAX_PARKED_LIMIT)?;
        let st = Statement {
            sql: PARKED.to_owned(),
            params: vec![
                after.map(|t| Value::Int(t.0)),
                Some(Value::Int(i64::from(limit))),
            ],
        };
        held_rows(&self.run_read(&st).await?)
    }
}

/// `zn_parked_tenants`, executable by `app_role` only and owned by `across_role`, reading the
/// queue's columns the across role may read ([`JOB_COLUMNS`]; the body reads the tenant and the
/// state only).
///
/// # Errors
/// Never in practice: every name and the body are constants the tests prove valid.
pub fn parked_function(app_role: &AppRole, across_role: &AppRole) -> Result<DdlOp, FunctionError> {
    definer(
        PARKED_TENANTS,
        &[("after", SqlType::Int8), ("limit", SqlType::Int4)],
        &[(TENANT_COLUMN, SqlType::Int8)],
        PARKED_TENANTS_BODY,
        vec![read(PARKED_TENANTS, JOB_TABLE, &JOB_COLUMNS)?],
        (app_role, across_role),
    )
}

/// `sql-0016-parked-tenants`: the listing of tenants holding parked jobs ([`parked_function`]). It
/// binds `zn_job` when created and walks `zn_job__parked__ix` (`jobs-0010-parked`), so it applies
/// after zn-jobs' list. Risk R0: a new function.
///
/// # Errors
/// Never in practice (see [`parked_function`]).
pub fn parked_migrations(
    app_role: &AppRole,
    across_role: &AppRole,
) -> Result<Vec<FrameworkMigration>, FunctionError> {
    Ok(vec![FrameworkMigration {
        id: PARKED_MIGRATION,
        ops: vec![parked_function(app_role, across_role)?],
    }])
}

// ── tenants behind a release listed across tenants (decisions 7.1 "Tenants behind a release
// listed across tenants", #849) ──

/// The listing of tenants behind a release.
pub const BEHIND_TENANTS: &str = "zn_behind_tenants";
/// The migration that creates it ([`behind_migrations`]).
pub const BEHIND_MIGRATION: &str = "sql-0020-behind-tenants";
/// The most tenants one [`Db::behind_tenants`] call walks.
pub const MAX_BEHIND_LIMIT: u32 = 10_000;
/// The columns of `zn_tenant` the across role may read: the id only.
pub const TENANT_COLUMNS: [&str; 1] = ["id"];
/// The columns of `zn_tenant_sync` the across role may read: the tenant, when its data half last
/// finished and the key of the target it finished (a SHA-256, never row data).
pub const SYNC_COLUMNS: [&str; 3] = [TENANT_COLUMN, "synced_at", "sync_sha256"];
/// The columns of `zn_schema_release` the across role may read: the id, when it was recorded and
/// the key of the target it was recorded for, never its plan or state.
pub const RELEASE_COLUMNS: [&str; 3] = ["id", "created_at", "sync_sha256"];

/// The body of `zn_behind_tenants(release int8, after int8, "limit" int4)`: a walk of the tenants
/// after `after` (from the first when it is null) in id order, at most `limit` of them (clamped to
/// `1..=MAX_BEHIND_LIMIT` again), over `zn_tenant`'s primary key; for each, a probe of
/// `zn_tenant_sync`'s primary key `(tenant_id)`, written as a correlated subquery with `LIMIT 1` so
/// the planner keeps it a probe: as `NOT EXISTS` it may make it a hash anti join over the whole
/// table, a page then reading every finished target of the database. The release is read once
/// (`rel`). One row per walked tenant behind release `release` (`walked` null), held or not (the
/// install leaves out only the tenants the holds' rule names itself, so each is named once): whose
/// finished target is missing, or was recorded before the release (`synced_at < created_at`) and
/// is not the release's own target (its `sync_sha256` another key than the release's, or the
/// release's unknown, recorded before the column). A release that is not there leaves every one
/// behind. Then one marker row: the last tenant walked and how many were (`walked`; 0 and a null
/// tenant when none was left), so the caller pages on and stops at a short walk. Tenant ids and
/// counts only (CLAUDE.md rule 8). The walk, not the answer, is bounded: a page reads at most
/// `limit` tenants whatever number of them is behind.
pub const BEHIND_TENANTS_BODY: &str = "WITH page AS MATERIALIZED (
  SELECT t.id FROM zn_tenant AS t
  WHERE t.id > coalesce($2, (-9223372036854775807 - 1))
  ORDER BY t.id
  LIMIT least(greatest($3, 1), 10000)
), rel AS MATERIALIZED (
  SELECT r.created_at, r.sync_sha256 FROM zn_schema_release AS r WHERE r.id = $1
)
SELECT b.tenant_id, b.walked FROM (
  SELECT p.id AS tenant_id, NULL::int4 AS walked FROM page AS p
  WHERE (SELECT s.synced_at >= (SELECT rel.created_at FROM rel)
                OR s.sync_sha256 = (SELECT rel.sync_sha256 FROM rel)
         FROM zn_tenant_sync AS s WHERE s.tenant_id = p.id LIMIT 1) IS NOT TRUE
  UNION ALL
  SELECT max(p.id), count(*)::int4 FROM page AS p
) AS b
ORDER BY b.walked NULLS FIRST, b.tenant_id;";

const BEHIND: &str =
    "SELECT \"tenant_id\", \"walked\" FROM \"zn_behind_tenants\"($1::int8, $2::int8, $3::int4)";

/// One page of [`Db::behind_tenants`]: the tenants behind the release among those walked, in id
/// order, the last tenant walked (`None` when none was left) and how many were walked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BehindPage {
    pub tenants: Vec<TenantId>,
    pub last: Option<TenantId>,
    pub walked: u32,
}

impl Db {
    /// The tenants behind release `release` among the next `limit` tenants after `after` (`None`:
    /// from the first) in id order, held or not: with no finished data half recorded at or after
    /// the release was, nor one of the release's own target (docs/decisions.md 5 "A contract waits
    /// for every tenant of its release").
    /// One statement on a point reader, which reads at most `limit` tenants; needs no tenant
    /// setting. A walk shorter than `limit` was the last.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_BEHIND_LIMIT`]; `ZN-S320`,
    /// `ZN-S321` (`42883` before `sql-0020-behind-tenants` is applied); `ZN-S322` for an answer of
    /// another shape.
    pub async fn behind_tenants(
        &self,
        release: i64,
        after: Option<TenantId>,
        limit: u32,
    ) -> Result<BehindPage, DbError> {
        bound("limit", limit, MAX_BEHIND_LIMIT)?;
        let st = Statement {
            sql: BEHIND.to_owned(),
            params: vec![
                Some(Value::Int(release)),
                after.map(|t| Value::Int(t.0)),
                Some(Value::Int(i64::from(limit))),
            ],
        };
        behind_rows(&self.run_read(&st).await?)
    }

    /// Every tenant behind release `release`, in id order, walked by keyset pages of `page`
    /// tenants through [`Db::behind_tenants`]: one statement per `page` tenants of the database,
    /// and one more when their number is a multiple of it. Never capped (rule 18).
    ///
    /// # Errors
    /// As [`Db::behind_tenants`].
    pub async fn behind_pages(&self, release: i64, page: u32) -> Result<Vec<TenantId>, DbError> {
        let mut found = Vec::new();
        let mut after = None;
        loop {
            let walk = self.behind_tenants(release, after, page).await?;
            found.extend(walk.tenants);
            if walk.walked < page || walk.last.is_none() {
                return Ok(found);
            }
            after = walk.last;
        }
    }
}

/// The rows of `zn_behind_tenants`: the tenants behind (`walked` null), then the marker.
fn behind_rows(rows: &[Row]) -> Result<BehindPage, DbError> {
    let shape = || DbError::Decode("a tenant behind a release has another shape".to_owned());
    let mut tenants = Vec::new();
    let mut marker = None;
    for row in rows {
        match (row.as_slice(), marker) {
            ([Some(Value::Int(tenant)), None], None) => tenants.push(TenantId(*tenant)),
            ([last, Some(Value::Int(walked))], None) => {
                let last = match last {
                    Some(Value::Int(t)) => Some(TenantId(*t)),
                    None => None,
                    Some(_) => return Err(shape()),
                };
                let walked = u32::try_from(*walked).map_err(|_| shape())?;
                marker = Some((last, walked));
            }
            _ => return Err(shape()),
        }
    }
    let (last, walked) = marker.ok_or_else(shape)?;
    Ok(BehindPage {
        tenants,
        last,
        walked,
    })
}

/// `zn_behind_tenants`, executable by `app_role` only and owned by `across_role`, reading the id of
/// `zn_tenant`, the tenant, time and key of `zn_tenant_sync` ([`SYNC_COLUMNS`]) and the id, time
/// and key of `zn_schema_release` ([`RELEASE_COLUMNS`]).
///
/// # Errors
/// Never in practice: every name and the body are constants the tests prove valid.
pub fn behind_function(app_role: &AppRole, across_role: &AppRole) -> Result<DdlOp, FunctionError> {
    definer(
        BEHIND_TENANTS,
        &[
            ("release", SqlType::Int8),
            ("after", SqlType::Int8),
            ("limit", SqlType::Int4),
        ],
        &[(TENANT_COLUMN, SqlType::Int8), ("walked", SqlType::Int4)],
        BEHIND_TENANTS_BODY,
        vec![
            read(
                BEHIND_TENANTS,
                crate::control::TENANT_TABLE,
                &TENANT_COLUMNS,
            )?,
            read(BEHIND_TENANTS, crate::control::SYNC_TABLE, &SYNC_COLUMNS)?,
            read(
                BEHIND_TENANTS,
                crate::control::RELEASE_TABLE,
                &RELEASE_COLUMNS,
            )?,
        ],
        (app_role, across_role),
    )
}

/// `sql-0020-behind-tenants`: the listing of tenants behind a release ([`behind_function`]). It
/// binds `zn_tenant` (the server's control list), `zn_tenant_sync` and
/// `zn_schema_release` with its `sync_sha256` (the install executor's list, through
/// `install-0009-release-sync`) when created, so it applies after both. It
/// needs no index of its own: every table is read by its primary key. Risk R0: a new function.
///
/// # Errors
/// Never in practice (see [`behind_function`]).
pub fn behind_migrations(
    app_role: &AppRole,
    across_role: &AppRole,
) -> Result<Vec<FrameworkMigration>, FunctionError> {
    Ok(vec![FrameworkMigration {
        id: BEHIND_MIGRATION,
        ops: vec![behind_function(app_role, across_role)?],
    }])
}

// ── the planner's schema, read with the across role check (#833 step 5a, design N9) ──

/// The start check's answer ([`Db::across_check`]): the across role, and the schema the planner
/// creates module tables in, read in the same statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcrossCheck {
    pub role: AcrossRole,
    /// The connection's current schema (`current_schema()`).
    pub schema: String,
}

impl Db {
    /// [`Db::across_role`], and the connection's current schema, where the planner creates module
    /// tables (a delete job's edge gate names it, never the search path): the same one statement.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`, `ZN-S322` (also with no current schema).
    pub async fn across_check(
        &self,
        role: &Ident,
        audit: &Ident,
        newer: bool,
    ) -> Result<AcrossCheck, DbError> {
        let names: Vec<String> = DEFINERS.iter().map(Definer::signature).collect();
        let writers: Vec<String> = crate::ddl::WRITERS
            .iter()
            .map(crate::ddl::Writer::signature)
            .collect();
        let st = Statement {
            sql: ACROSS_ROLE.to_owned(),
            params: vec![
                Some(Value::Text(role.as_str().to_owned())),
                Some(Value::Json(serde_json::json!(names))),
                Some(Value::Text(format!("search_path={SEARCH_PATH}"))),
                Some(Value::Bool(newer)),
                Some(Value::Text(audit.as_str().to_owned())),
                Some(Value::Json(serde_json::json!(writers))),
            ],
        };
        let rows = self.run_read(&st).await?;
        Ok(AcrossCheck {
            role: role_row(&rows)?,
            schema: schema_of(&rows)?,
        })
    }
}

/// The last column of the role check: the current schema. With no role row the schema is read as
/// the empty name (the start refuses the missing role first).
fn schema_of(rows: &[Row]) -> Result<String, DbError> {
    match rows.first().map(|r| r.get(ROLE_COLUMNS - 1)) {
        None => Ok(String::new()),
        Some(Some(Some(Value::Text(s)))) => Ok(s.clone()),
        Some(_) => Err(DbError::Decode(
            "the across role row has no current schema".to_owned(),
        )),
    }
}
