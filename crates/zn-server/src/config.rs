//! Server configuration from environment variables. Every setting has a safe default except the three
//! database URLs and the module path; `Debug` never prints a URL (they may hold passwords).

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

mod egress;

use zn_auth::AuthConfig;
use zn_engine::compile::INLINE_COMPANIES;
use zn_runtime::PoolConfig;
use zn_sql::control::SERVER_APPLICATION;
use zn_sql::ddl::AppRole;
use zn_sql::query::MAX_ANSWER_CELLS;
use zn_sql::render::MAX_LIMIT;
use zn_sql::{DbConfig, Ident, Waits};

use crate::proxy::TrustedProxies;
use crate::records::{
    CURSOR_MAX_BYTES, GROUP_SCAN_ROWS, GROUP_TERMS, Idempotency, KEYSET_SPLIT_BRANCHES,
    MAX_GROUP_SCAN_ROWS, MAX_KEYSET_SPLIT_BRANCHES, MAX_TERMS_SETTING, ORDER_TERMS, PAGE_MAX,
    RELATED_PAGE_MAX, Reads, key,
};
use crate::tenant::{
    DEFAULT_PER_MINUTE, HostBounds, HostRate, MAX_KNOWN, MAX_NETWORKS, MAX_PER_MINUTE, MAX_UNKNOWN,
    MIN_KNOWN, MIN_NETWORKS, MIN_UNKNOWN,
};

/// `ZN-H430`: a setting is missing or malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub var: &'static str,
    pub reason: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ZN-H430: {}: {}", self.var, self.reason)
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    /// `ZN_LISTEN`: address and port, `127.0.0.1:8080` by default.
    pub listen: SocketAddr,
    /// `ZN_DATABASE_URL`: the application role (no superuser, no `BYPASSRLS`) that serves requests.
    pub database_url: String,
    /// `ZN_ADMIN_DATABASE_URL`: the owner, for framework migrations and module installs (DDL) only:
    /// `zn migrate` and the other `zn` database commands, and a start with `ZN_MIGRATE_ON_START=on`,
    /// which takes it out ([`Config::split_owner`]) and drops it before serving. Optional otherwise:
    /// a server that does not migrate never uses it (docs/decisions.md section 5 "Migrations run
    /// outside server startup").
    pub admin_database_url: Option<OwnerUrl>,
    /// `ZN_CONTROL_DATABASE_URL`: the control role, for host lookups, tenants and readiness.
    pub control_database_url: String,
    /// `ZN_CONTROL_ROLE`: the role the control tables are granted to, `zn_control` by default; never
    /// the application role.
    pub control_role: AppRole,
    /// `ZN_APP_ROLE`: the role framework migrations grant table access to, `zn_app` by default.
    pub app_role: AppRole,
    /// `ZN_MODULE_PATH`: folders holding built module folders, `:`-separated (the layout `zn-build`
    /// reads). Startup installs or upgrades what they hold through the install executor.
    pub module_path: Vec<PathBuf>,
    /// `ZN_DB_READERS` (2) and `ZN_DB_WRITERS` (4): connections of the request pool.
    pub readers: usize,
    pub writers: usize,
    /// `ZN_DB_SCANNERS` (4): leased connections of the request pool for range reads (searches,
    /// lists, counts, groups); 0 runs them on the readers.
    pub scanners: usize,
    /// `ZN_DB_WAIT_MS` (1000): most time a request waits for a writer or scanner (then `503
    /// ZN-H452`).
    pub db_wait: Duration,
    /// `ZN_DB_PER_TENANT`: most writers (and scanners) one tenant holds at once; by default one
    /// less than the smaller of the two lanes, at least 1.
    pub per_tenant: usize,
    /// `ZN_DB_POINT_STATEMENT_TIMEOUT_MS` (2000): `statement_timeout` of the point readers.
    pub point_statement: Duration,
    /// `ZN_DB_RANGE_STATEMENT_TIMEOUT_MS` (8000): `statement_timeout` of the range scanners.
    pub range_statement: Duration,
    /// `ZN_DB_STATEMENT_TIMEOUT_MS` (5000): `statement_timeout` of the request writers.
    pub write_statement: Duration,
    /// `ZN_DB_LOCK_TIMEOUT_MS` (2000): `lock_timeout` of the request writers (then `409 ZN-H454`).
    pub write_lock: Duration,
    /// `ZN_DB_IDLE_IN_TRANSACTION_MS` (15000): `idle_in_transaction_session_timeout` of the writers.
    pub write_idle: Duration,
    /// `ZN_DB_TRANSACTION_TIMEOUT_MS` (12000): `transaction_timeout` of the writers, the backstop
    /// for a leaked transaction (at least `ZN_REQUEST_TIMEOUT_MS`).
    pub write_transaction: Duration,
    /// `ZN_REQUEST_TIMEOUT_MS`: 10 s by default; a request still running then gets `ZN-H419`.
    pub request_timeout: Duration,
    /// `ZN_BODY_LIMIT_BYTES`: 1 MiB by default; a larger body gets `ZN-H413`.
    pub body_limit: usize,
    /// `ZN_TENANT_CACHE_SECONDS`: how long a resolved host is trusted, 30 s by default.
    pub tenant_cache: Duration,
    /// `ZN_LOG`: `error`, `warn`, `info` (default), `debug` or `trace`.
    pub log: String,
    /// `ZN_JOBS`: `on` (default) runs the job worker and schedules in this process, `off` leaves
    /// them to another process.
    pub jobs: bool,
    /// `ZN_JOBS_WRITERS`: connections of the job worker's own pool, 2 by default; jobs run
    /// concurrently up to this many across tenants, and never take the request pool's connections.
    pub jobs_writers: usize,
    /// `ZN_JOBS_GRACE`: seconds jobs still running at shutdown may take to finish, 10 by default;
    /// those still running then are cut and released at once (`ready` again).
    pub jobs_grace: Duration,
    /// `ZN_JOBS_PER_TENANT`: jobs one tenant runs at once, from 1 to the job pool's share per
    /// tenant (one less than `ZN_JOBS_WRITERS`, the whole pool with one writer), which is the default.
    pub jobs_per_tenant: u32,
    /// `ZN_JOBS_SPREAD_MAX_MS`: the most a tenant's schedule firing is moved past its cron time, 1 h by
    /// default (a sixth of the cron's interval below that: 10 minutes for hourly), at most a day; 0
    /// fires at the exact cron time.
    pub jobs_spread: Duration,
    /// `ZN_JOBS_DUE_SCAN_MAX` (10,000, 1,000 to 10,000): the most due schedule rows one due listing
    /// reads; the worker refuses to start (`ZN-J720`) when its worst case does not fit.
    pub jobs_due_scan_max: u32,
    /// `ZN_JOBS_DUE_PAGE` (100, 1 to 1,000): tenants one poll of the due listing asks for.
    pub jobs_due_page: u32,
    /// `ZN_JOBS_VISIT_MS` (10,000, 1 to 300,000): the bound of one tenant's tick and
    /// of its burial and lease (`ZN-J709`), and of the due listing (`ZN-J718`).
    pub jobs_visit: Duration,
    /// `ZN_JOBS_EFFECTS` (64, 1 to [`zn_jobs::MAX_EFFECTS`] 4,096): effect jobs (mail, webhooks)
    /// performing at once; a perform holds no connection.
    pub jobs_effects: u32,
    /// `ZN_JOBS_EFFECTS_PER_TENANT` (a quarter of `ZN_JOBS_EFFECTS`, at least 1; 1 to
    /// `ZN_JOBS_EFFECTS`): effect jobs one tenant performs at once.
    pub jobs_effects_per_tenant: u32,
    /// `ZN_JOBS_METRIC_KINDS`, `ZN_JOBS_DEPTH_MS` and `ZN_JOBS_DEPTH_CAP` ([`JobMetrics`]).
    pub jobs_metrics: JobMetrics,
    /// `ZN_ANSWER_CELLS` (250,000, 1,000 to [`MAX_ANSWER_CELLS_SETTING`] 2,500,000: ten times the
    /// default; answers now stream within `ZN_ANSWER_BYTES`, so it may rise once measured):
    /// most values one read answer holds; pages are
    /// cut to it and continue with a cursor (docs/decisions.md section 3 "No data caps").
    pub answer_cells: u64,
    /// `ZN_LOCK_CAP` (10,000, 1 to [`MAX_LOCK_CAP_SETTING`] 1,000,000): most rows one write locks
    /// in one statement (a wave's `Lock`, `zn_sql::DbConfig::lock_cap`); a write over more rows
    /// hands the work to a job that walks them in pages (docs/decisions.md section 8 "Waves"). A
    /// write set's run of updates or deletes is cut at it too, one locking read and one write per
    /// cut (`Tx::lock_cap`, docs/decisions.md 2.3 "Writes in runs"). A delete's walk locks the rows
    /// below it first only up to it, and is read unlocked past it (docs/decisions.md 2.2 "Rows
    /// attached during a walk").
    pub lock_cap: u32,
    /// `ZN_PAGE_MAX` (10,000, 1 to 10,000): most rows or groups of one page, a larger `limit` gets
    /// a full page and `next`; `ZN_RELATED_PAGE_MAX` (1,000, 0 to 10,000): most related rows per list
    /// in one answer, a longer list continues through `more`; `ZN_COMPANIES_INLINE` (1,000, 0 to
    /// 100,000): above this many companies a user's `$ctx companies` is read from their company
    /// links in SQL instead of bound as one array; `ZN_CURSOR_MAX_BYTES` (65,536, 1,024 to
    /// 1,048,576): most bytes of one `after` cursor, refused before it is decoded;
    /// `ZN_ORDER_TERMS` (32, 1 to 256): most terms of one request's `order`, and `ZN_GROUP_TERMS`
    /// (8, 1 to 256): most `group_by` fields and most `measures` of one group request, both refused
    /// above it (`400 ZN-H412`, docs/decisions.md section 3 "Sort terms"); `ZN_KEYSET_SPLIT_BRANCHES`
    /// (9, 1 to 61): most branches one search page is read as, its arms times each arm's keyset
    /// split, 1 the nested form and no arms (docs/decisions.md section 3 "Keyset pages split by
    /// runs", section 5 "Indexes for declared paths", *One branch per rule*).
    pub reads: Reads,
    /// `ZN_ACROSS_ROLE`: the `NOLOGIN` role that owns the cross-tenant listing functions, `zn_across`
    /// by default; never the application or control role, and checked at start (`ZN-H497`).
    pub across_role: AppRole,
    /// `ZN_ANSWER_BYTES` and `ZN_ANSWER_MEMORY` ([`Answers`]).
    pub answers: Answers,
    /// Sign-in and sessions (`zn_auth::AuthConfig`, defaults elsewhere): `ZN_AUTH_CACHE_BYTES`
    /// (256 MiB, 1 MiB to 64 GiB) and `ZN_AUTH_CACHE_TENANT_BYTES` (32 MiB or the whole cache if
    /// smaller, 64 KiB to `ZN_AUTH_CACHE_BYTES`), the principal cache's budgets in all and per
    /// tenant; `ZN_AUTH_CACHE_TENANT_ENTRIES` (12,500, 1 to the cache's 100,000 entries), the
    /// sessions of one tenant held in it; `ZN_AUTH_HASH_PER_TENANT` (half the hashing slots, at
    /// least 1, up to all of them),
    /// the hashes one tenant computes at once; `ZN_AUTH_TOUCH_PERCENT` (10, 1 to 50), the share of
    /// the idle window after which a session's `last_seen` is written again. `/auth/me` lists
    /// `ZN_COMPANIES_INLINE` companies. Unknown session tokens (docs/decisions.md 7.1 "Unknown
    /// tokens"): `ZN_AUTH_UNKNOWN_TTL_MS` (3,000, 0 to 5,000; zero keeps none), how long a token
    /// the database did not know is refused from memory; `ZN_AUTH_UNKNOWN_BYTES` (16 MiB, 64 KiB
    /// to 1 GiB) and `ZN_AUTH_UNKNOWN_TENANT_ENTRIES` (16,384 or the whole budget if smaller, 1 to
    /// what the budget holds), their budget in all and their count per tenant;
    /// `ZN_AUTH_UNKNOWN_PER_MINUTE` (60, 1 to 60,000), the session lookups finding no session one
    /// client network may send per minute (an IPv4 /24 and an IPv6 /48 16 times that, an IPv6 /56
    /// 4 times), then `429 ZN-A533`; `ZN_AUTH_UNKNOWN_NETWORKS` (100,000, 4 to 1,000,000), the
    /// networks with a bucket. Live session tokens skip that allowance: `ZN_AUTH_LIVE_TTL_MS`
    /// (28,800,000, the idle timeout; 0 to 604,800,000, seven days; zero marks none), how long a
    /// token a read found live skips it; `ZN_AUTH_LIVE_BYTES` (16 MiB, 64 KiB to 1 GiB) and
    /// `ZN_AUTH_LIVE_TENANT_ENTRIES` (16,384 or what the budget holds if smaller), their budget
    /// in all and their count per tenant. The breached-password list (docs/decisions.md 7.9):
    /// `ZN_BREACHED_FILE` (no default: unset refuses the start with `ZN-A623`; a path, or `off` to
    /// run without the check on purpose); `ZN_BREACHED_TIMEOUT_MS` (2,000, 100 to 60,000), the
    /// longest one check takes before a password set answers `ZN-A626`; `ZN_BREACHED_MAX_BYTES`
    /// (64 GiB, 1 KiB to 1 TiB) and `ZN_BREACHED_MAX_SHARDS` (65,536, 1 to 1,048,576), the file
    /// and header sizes read.
    pub auth: AuthConfig,
    /// Module logic (`zn_runtime::PoolConfig`, defaults elsewhere): `ZN_LOGIC_QUEUE_PER_TENANT`
    /// (256, 1 to the thread queue of 1,024), the calls of one tenant waiting per engine thread
    /// (one more is `ZN-L610`); `ZN_LOGIC_DEADLINE_MS` (10,000, 1 to 3,600,000), the longest a
    /// call takes from submission to answer, queue included (then `ZN-L609`);
    /// `ZN_LOGIC_LOAD_BACKOFF_MS` (30,000, 1 to 3,600,000), the cap of the window a module's
    /// failed load, or a tenant's failed build of its runtime, is the answer for before a call
    /// tries it again (1 s, doubling per failure);
    /// `ZN_LOGIC_INPUT_BYTES` (33,554,432, 65,536 to 67,108,864; `ZN-L613`), the largest batch a
    /// call may carry, which every load counts while it reads (then `ZN-L612`).
    /// The kept runtimes (docs/decisions.md 2.1 "Runtime cache by memory"): `ZN_LOGIC_MEMORY`
    /// (4 GiB, 64 MiB to 1 TiB), the bytes all kept runtimes may hold together as measured;
    /// `ZN_LOGIC_THREADS` (one per core, 1 to 1,024 and at most what the budget holds at 64 MiB
    /// a running runtime), the engine threads; `ZN_LOGIC_MEMORY_PER_TENANT` (an eighth of the
    /// budget, at least 64 MiB; 64 MiB to the budget), one tenant's share, past which its own
    /// least recently used runtimes go first; `ZN_LOGIC_IDLE_MS` (600,000, 1,000 to
    /// 86,400,000), how long an unused runtime is kept.
    pub logic: PoolConfig,
    /// Compiling module logic, for the whole process (docs/decisions.md 2.1 "Compiling has
    /// bounds"): `ZN_LOGIC_COMPILE_MS` (30,000, 1,000 to 3,600,000), the longest a start or an
    /// install waits for one module's compile (then `ZN-L601`); `ZN_LOGIC_COMPILE_SLOTS` (8, 1 to
    /// 1,024), the compiles running at once (one more is `ZN-L608`), each holding up to 256 MiB
    /// outside `ZN_LOGIC_MEMORY`; `ZN_LOGIC_COMPILE_BYTES` (4,194,304, 65,536 to 16,777,216), the
    /// largest bundle compiled (a larger one is `ZN-L606`).
    pub compile: zn_runtime::CompileLimits,
    /// `Idempotency-Key` (docs/decisions.md 3 "Request keys"): `ZN_IDEMPOTENCY_TTL_S` (86,400, 60
    /// to 604,800: how long a key replays), `ZN_IDEMPOTENCY_KEY_MAX` (128, 16 to 255 bytes),
    /// `ZN_IDEMPOTENCY_ANSWER_BYTES` (65,536, 1,024 to 1,048,576: most bytes of a stored answer)
    /// `ZN_IDEMPOTENCY_SWEEP_BATCH` (1,000, 100 to 10,000: expired keys deleted per sweep job)
    /// and `ZN_IDEMPOTENCY_CLAIM_WAIT_MS` (500, 10 to 5,000: how long a claim waits for the same
    /// key in flight before `409 ZN-H472`).
    pub idempotency: Idempotency,
    /// The logs, the request line, the trace context and the operator listener ([`ObserveConfig`]).
    pub observe: ObserveConfig,
    /// The install executor's recompute pages at start, in `zn migrate` and `zn tenant create`
    /// ([`InstallPages`]).
    pub install: InstallPages,
    /// `ZN_UNKNOWN_HOSTS_PER_MINUTE` (60, 1 to 60,000): lookups of hosts that turn out unknown one
    /// client network may send per minute, all at once or spread (an IPv4 /24 and an IPv6 /48 16
    /// times that, an IPv6 /56 4 times); beyond it a host the cache does not hold answers `429
    /// ZN-H428` without a lookup (docs/decisions.md 7.1 "Host lookups").
    pub unknown_hosts: HostRate,
    /// The host cache's bounds ([`HostBounds`]): `ZN_TENANT_CACHE_KNOWN` (100,000, 1,000 to
    /// 10,000,000), `ZN_TENANT_CACHE_UNKNOWN` (10,000, 1,000 to 1,000,000) and
    /// `ZN_UNKNOWN_HOSTS_NETWORKS` (65,536, 1,024 to 4,194,304).
    pub host_bounds: HostBounds,
    /// `ZN_TENANT_CACHE_WARM_MS` (5,000, 0 to 600,000; 0: no warm-up): how long the start may read
    /// the hosts of active tenants into the host cache before the listener binds; the hosts read by
    /// then stay, the others are looked up on first use (docs/decisions.md 7.1 "Host lookups").
    pub tenant_cache_warm: Duration,
    /// The listeners' connections and the request slots per tenant ([`Listeners`]).
    pub listeners: Listeners,
    /// `ZN_MIGRATE_ON_START` (`off`; `on` or `off`, else `ZN-H498`): `on` runs the framework
    /// migrations and the module install at start with the owner URL (required, `ZN-H500`), refused
    /// when another instance is connected (`ZN-H496`), for a single-machine self-host; `off` reads
    /// the installed schema version and serves only a schema this release can run against, waiting
    /// not ready (`ZN-H495`) until `zn migrate` ran (docs/decisions.md section 5 "Migrations run
    /// outside server startup").
    pub migrate_on_start: bool,
    /// `ZN_SCHEMA_CHECK_MAX_MS` (30,000, 1,000 to 600,000, else `ZN-H501`): the longest pause between
    /// two checks of the installed schema while a start waits for `zn migrate` (1 s first, doubling,
    /// jittered).
    pub schema_check_max: Duration,
    /// `ZN_HOLDS_REFRESH_MS` (5,000, 1,000 to 600,000, else `ZN-H504`): how often the held tenants
    /// are read again while serving (jittered by a fifth; each read within it, one statement), so
    /// a hold an install run makes or removes reaches every channel within about this long
    /// (docs/decisions.md 7.1 "Held tenants listed across tenants").
    pub holds_refresh: Duration,
    /// `ZN_TENANT_REFRESH_MS` (2,000, 100 to 600,000, else `ZN-H506`): how often the host change
    /// log is read while serving (jittered by a fifth; each read within it, one statement while at
    /// most 1,000 hosts changed), so a suspended tenant, one made active again or a removed host
    /// reaches every request within about this long instead of `ZN_TENANT_CACHE_SECONDS`
    /// (docs/decisions.md 7.1 "Host changes"). Not read with a zero TTL (nothing is cached).
    pub tenant_refresh: Duration,
    /// `ZN_PARTITIONS_AHEAD` (3, 1 to 24, else `ZN-M150`): how many months after the current one
    /// every install run and `zn maintain` make partitions for (docs/decisions.md 7.7).
    pub partitions_ahead: zn_sql::partition::Ahead,
    /// `ZN_PARTITION_CHECK_MS` (60,000, 1,000 to 3,600,000, else `ZN-M159`): how often the server
    /// reads the partition headroom (jittered by a fifth; one catalog statement; docs/decisions.md
    /// 7.7 "Headroom").
    pub partition_check: zn_sql::partition::CheckEvery,
    /// `ZN_PARTITION_STATEMENT_MS` (60,000, 1,000 to 3,600,000, else `ZN-M156`): the statement
    /// timeout of the partition step of every install run and `zn maintain`, but for concurrent
    /// index builds (docs/decisions.md 7.7 "As built").
    pub partition_statement: zn_sql::partition::StatementLimit,
    /// Stored secrets (`zn_secret::Settings`; docs/decisions.md 7.6): `ZN_KEY_FILE` (unset: no
    /// secret can be stored or used, `ZN-G840`, but the server starts), `ZN_KEY_VERSION` (1, 1 to
    /// 2,147,483,647), `ZN_SECRET_MAX_BYTES` (8,192, 1 to 65,536), `ZN_SECRET_ORIGINS` (16, 1 to
    /// 256), `ZN_SECRET_USES` (64, 1 to 1,024), `ZN_SECRET_NAME_BYTES` (128, 1 to 255); out of
    /// range is `ZN-H430` with `ZN-G856`.
    pub secrets: zn_secret::Settings,
    /// `ZN_TRUSTED_PROXIES` (empty: nobody), a comma-separated list of addresses and networks
    /// (`10.0.0.0/8`, `2001:db8::/32`, at most 1,024; `/0` refused): a request from one of them takes
    /// its client address from `X-Forwarded-For`, the rightmost entry that is not a trusted proxy,
    /// for the sign-in and host lookup allowances (docs/decisions.md 8 "Trusted proxies").
    pub trusted_proxies: TrustedProxies,
    /// `ZN_SUSPENDED_REFRESH_MS` (2,000, 100 to 600,000, else `ZN-H511`): how often the suspended
    /// tenants are read again while serving (jittered by a fifth; each read within it, one statement
    /// while fewer than 10,000 are suspended), so a tenant suspended or made active again is refused
    /// or admitted on every channel within about this long (docs/decisions.md 7.1 "Suspended tenants
    /// listed while serving"). Each read has its own deadline, `ZN_SUSPENDED_READ_MS`.
    pub suspended_refresh: Duration,
    /// `ZN_READY_CACHE_MS` (1,000, 100 to 60,000, else `ZN-H513`): how long one readiness verdict
    /// (the request pool's and the control connection's ping) serves every probe, so a probe flood
    /// sends at most one ping pair per interval, and a pair that has not answered within it is a
    /// failed verdict (docs/decisions.md 8 "Readiness is cheap").
    pub ready_cache: Duration,
    /// `ZN_SUSPENDED_READ_MS` (5,000, 100 to 600,000, else `ZN-H514`): the deadline of one read of
    /// the suspended tenants, every page of it, at start and in each refresh (the control
    /// connection's statement timeout is 5 s); a tenant suspended in another process is refused
    /// within the refresh pause (up to 1.2 times `ZN_SUSPENDED_REFRESH_MS`) plus this. It must be
    /// below 10.8 times `ZN_SUSPENDED_REFRESH_MS` (also `ZN-H514`), so one read that times out never
    /// makes the view stale on its own (docs/decisions.md 7.1 "Suspended tenants listed while
    /// serving").
    pub suspended_read: Duration,
    /// `ZN_READY_PING_MS` (`ZN_DB_POINT_STATEMENT_TIMEOUT_MS` plus 1,000, 100 to 600,000, else
    /// `ZN-H515`): how long one readiness ping pair may take before it is a failed verdict. The
    /// request pool's ping rides a reader connection behind the point reads, which may each run
    /// up to their statement timeout, so a shorter deadline would fail every instance's probe
    /// together under shared load (review 2026-12-19; docs/decisions.md 8 "Readiness is cheap").
    /// The orchestrator's probe timeout must be above it.
    pub ready_ping: Duration,
    /// The relaxed-column view: `ZN_RELAX_WAIT_MS` and `ZN_RELAXED_REFRESH_MS` ([`RelaxedView`];
    /// docs/decisions.md section 3 "A field made optional during a rolling deploy").
    pub relaxed: RelaxedView,
    /// `ZN_AUDIT_ROLE`: the `NOLOGIN` role that owns the writer definers (`zn_sql::ddl::WRITERS`),
    /// `zn_audit` by default; never the application, control or across role, and checked at start
    /// (`ZN-H665`, `ZN-H666`; docs/decisions.md 7.7 "Writer definers").
    pub audit_role: AppRole,
    /// The filestore's `ZN_FILES_*` settings ([`zn_files::Settings::from_vars`]; docs/decisions.md
    /// 7.8 "Limits"); `ZN_FILES_STORE` unset is no filestore, every files route `503 ZN-F230`.
    pub files: zn_files::Settings,
    /// The audit log's limits ([`AuditSettings`]; docs/decisions.md 7.7 "Limits").
    pub audit: AuditSettings,
    /// Whether `ZN_BREACHED_FILE` was set (`off` or a path; an empty value is refused with
    /// `ZN-A623`). Unset, [`Config::auth`] holds `Off` for the commands that read these settings
    /// without serving sign-ins, and [`crate::serve`] refuses the start with `ZN-A623`
    /// ([`Config::breached_choice`]; docs/decisions.md 7.9 "As built, PR 1").
    pub breached_chosen: bool,
    /// `ZN_JOBS_BURY_PAGE` (1,000, 1 to [`zn_sql::queue::BURY_MAX`] 10,000): the most jobs whose lease
    /// ran out on their last attempt one lease buries; later leases bury the rest.
    pub jobs_bury_page: u32,
    /// The framework sweep (docs/decisions.md 2.3 "The session sweep"): `ZN_JOBS_KEEP_DONE_H` (168)
    /// and `ZN_JOBS_KEEP_DEAD_H` (720), hours a `done` or `dead` job is kept and its enqueue
    /// idempotency key stays taken (24 to 8,760), and `ZN_JOBS_SWEEP_PAGE` (1,000, 100 to 10,000:
    /// rows one sweep job deletes per part; a full page enqueues a follow-up job).
    pub jobs_sweep: zn_jobs::SweepConfig,
    /// `ZN_JOBS_PAYLOAD_BYTES` (65,536, 1,024 to 1,048,576): the largest payload of a job, as compact
    /// JSON; a larger one is not enqueued (`ZN-J712`).
    pub jobs_payload_bytes: usize,
    /// `ZN_BLOCKING_THREADS` (512, 16 to 65,536; [`blocking_threads`]): the most threads of the
    /// runtime's blocking pool (password hashing, file steps, sandbox builds, name lookups). With a
    /// filestore, `ZN_FILES_STORE_STEPS` must be at most half of it, so file work stuck on a stalled
    /// disk never takes the threads the rest needs (docs/decisions.md 7.8 "Limits").
    pub blocking_threads: usize,
    /// `ZN_JOBS_UNHANDLED_GRACE_H` (1, 1 to 720 hours): how long a job of a kind the worker has no
    /// handler for may stay due before a lease buries it (`ZN-J820`, docs/decisions.md 2.3
    /// "Leases"); longer than two releases with different kinds ever serve side by side.
    pub jobs_unhandled_grace: Duration,
    /// Writes per principal (docs/decisions.md 8 "Writes per principal"; [`writes`]):
    /// `ZN_WRITES_PER_MINUTE` (1,200, 1 to 1,000,000: a user's interactive writes a minute),
    /// `ZN_WRITE_JOB_PER_MINUTE` (6,000, 101 to 1,000,000 and at least a page's cost: tokens a
    /// minute of the job pages a principal started), `ZN_WRITE_ROWS_PER_TOKEN` (100, 1 to
    /// 1,000,000), `ZN_WRITE_PRINCIPALS` (100,000, 4 to 1,000,000: buckets and ledgers held in all),
    /// `ZN_WRITE_TENANT_STAFF` and `ZN_WRITE_TENANT_PORTAL` (10,000 each, 4 to
    /// `ZN_WRITE_PRINCIPALS`: buckets of one tenant's users and keys, and of its portal accounts).
    pub writes: crate::writes::WriteSettings,
    /// `ZN_CASCADE_INLINE` (10,000, or `ZN_LOCK_CAP` when lower; 1 to `ZN_LOCK_CAP`): the rows a
    /// delete's walk reads and notes per page (`zn_logic::effects::Effects::deleting`); a walk
    /// reaching more reads further pages, never fewer rows (docs/decisions.md 2.2).
    pub cascade_inline: u32,
    /// `ZN_JOBS_BARREN_MAX_MS` (60,000, 1 to 3,600,000): the longest skip of a listed tenant whose
    /// visits find nothing the worker runs, doubled from one poll on each such visit
    /// (docs/decisions.md 2.3 "Leases", #718); longer for one whose due jobs are all of kinds
    /// outside the worker's own, up to their first burial (#776).
    pub jobs_barren_max: Duration,
    /// `ZN_RECOMPUTE_PAGE` (1,000, 1 to 10,000, else `ZN-H508`): the due ids one settle page
    /// recomputes or checks (`zn_logic::Effects::recompute_page`); more due rows take more pages,
    /// never a refusal (docs/decisions.md 2.2 "Settle pages").
    pub recompute_page: u32,
    /// `ZN_JOBS_RELIST_MAX` (10, 0 to 1,000; 0: none): extra due listings per poll after a full
    /// page of skipped tenants, up to one wrap of the walk (docs/decisions.md 2.3 "Leases", #733).
    pub jobs_relist_max: u32,
    /// `ZN_JOBS_UNPARK_PAGES` (100, 1 to 10,000, else `ZN-J747`): the unpark pages one round
    /// sends for tenants no longer suspended; `ZN_JOBS_UNPARK_PASS_S` (60, 1 to 86,400, else
    /// `ZN-J748`): the time between two full passes over the tenants holding parked jobs
    /// (docs/decisions.md 2.3 "Parked jobs of a suspended tenant", #753).
    pub jobs_unpark: zn_jobs::UnparkConfig,
    /// The request pool's aggregate share (docs/decisions.md 8 "Aggregate share", #606; out of range
    /// `ZN-H733` inside `ZN-H430`): `ZN_AGGREGATE_IN_FLIGHT` (half the range lane, `ZN_DB_SCANNERS`
    /// or `ZN_DB_READERS` without scanners, at least 1; 1 to that lane's size), the groups and
    /// exact counts the process runs at once; `ZN_AGGREGATE_PER_TENANT` (half of that, at least 1;
    /// 1 to `ZN_AGGREGATE_IN_FLIGHT`), those one tenant runs at once; `ZN_AGGREGATE_WAIT_MS`
    /// (1,000, 0 to 5,000; 0 refuses at once), how long one waits for a slot before `503
    /// ZN-H731`, refused unless it and `ZN_DB_RANGE_STATEMENT_TIMEOUT_MS` stay below
    /// `ZN_REQUEST_TIMEOUT_MS` (`zn_sql::DbConfig::aggregates`).
    pub aggregates: zn_sql::db::AggregateShare,
    /// The pace of bulk jobs (docs/decisions.md 2.3 "Bulk jobs", #898): `ZN_BULK_RUN_S` (30, 1 to
    /// 290, else `ZN-H516`), how long one run goes before it gives its slot back; `ZN_BULK_PAUSE_MS`
    /// (50, 0 to 60,000, else `ZN-H517`), the pause between its pages.
    pub bulk_pace: zn_jobs::Pace,
    /// `ZN_JOBS_RELIED_GIVE_UP_H` (24, 1 to 720 hours, else `ZN-H519`): how long after its enqueue a
    /// job page refused by a delete job's reliance (`ZN-H446`, a schedule page) keeps waiting for
    /// the job before it is buried (docs/decisions.md 2.2, part 3b; #833).
    pub jobs_relied_give_up: Duration,
    /// `ZN_CASCADE_LIVE_JOBS` (16, 1 to 1,000, else `ZN-H529`): the live delete jobs one tenant may
    /// hold; a start past it writes nothing (`ZN-H528`, [`zn_sql::cascade::Start::live`];
    /// docs/decisions.md 2.2, #833 step 5b).
    pub cascade_live_jobs: u32,
    /// `ZN_CASCADE_REVIVALS` (3, 0 to 10, else `ZN-H530`): how many times the hourly sweep makes an
    /// ended delete job's dead queue job ready again, each after a backoff that doubles, before it
    /// leaves it dead for an operator ([`zn_sql::cascade::Revive::cap`]; docs/decisions.md 2.2,
    /// #934).
    pub cascade_revivals: u32,
    /// The outbound HTTP client's limits, `ZN_EGRESS_*` (every field of [`zn_egress::Settings`]
    /// with its default and range, docs/structure.md section 7; out of range `ZN-H430` naming the
    /// variable, with `ZN-G819`). The server builds its one `zn_egress::Egress` from them at start.
    pub egress: zn_egress::Settings,
}

/// The recompute page settings (docs/decisions.md section 5 "Recompute pages").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallPages {
    /// `ZN_INSTALL_PAGE_ROWS` (2,000, 1 to 10,000; [`zn_install::PageRows`]): rows per page; `zn
    /// migrate --page-rows` overrides it; out of range is `ZN-M110`.
    pub rows: zn_install::PageRows,
    /// `ZN_INSTALL_PAGE_LOCK_MS` (500 or a quarter of `ZN_DB_LOCK_TIMEOUT_MS` if shorter, 1 to
    /// 60,000 and below `ZN_DB_LOCK_TIMEOUT_MS`; [`zn_install::PageLock`]): how long a page waits
    /// for a row another transaction holds; out of range is `ZN-M112`. Below the request writers'
    /// lock wait, so a user's edit of a row the page holds while it waits gets the row before it
    /// would answer `409`, while the page's compute and write stay under about 1.5 s (pages near
    /// 10,000 rows weaken this).
    pub lock: zn_install::PageLock,
    /// `ZN_INSTALL_COMPUTE_MS` (1,000, 1 to 30,000; [`zn_install::ComputeDeadline`]): how long one
    /// page's compute call may run; `zn migrate --compute-ms` overrides it; out of range is
    /// `ZN-M131`. A page past it is halved and tried again, a page of one row past it holds its
    /// tenant (`ZN-M130`).
    pub compute: zn_install::ComputeDeadline,
    /// `ZN_INSTALL_PAGE_BUDGET_MS` (500 or a quarter of `ZN_DB_LOCK_TIMEOUT_MS` if shorter, 1 to
    /// 60,000; [`zn_install::PageBudget`]): how long a page may hold its rows, from its locking
    /// read to its commit, before the next page is halved; `zn migrate --page-budget-ms`
    /// overrides it; out of range is `ZN-M145`.
    pub budget: zn_install::PageBudget,
    /// `ZN_MIGRATION_LOCK_WAIT_MS` (600,000, 1,000 to 86,400,000; [`zn_sql::control::LockWait`]):
    /// how long a start, `zn migrate` or `zn tenant create` waits for the framework migration
    /// lock another process holds; `zn migrate --lock-wait-ms` overrides it; out of range is
    /// `ZN-S396`; past it the run stops with `ZN-S395` (docs/decisions.md section 5 "Never
    /// waiting without a timeout").
    pub lock_wait: zn_sql::control::LockWait,
    /// `ZN_INSTALL_CONCURRENT_LOCK_MS` (600,000, 1,000 to 86,400,000;
    /// [`zn_sql::control::ConcurrentLock`]): how long a DDL step that cannot run in a transaction (a
    /// concurrent index build or drop, a concurrent detach, its `FINALIZE`) waits for its locks,
    /// in a start that migrates, `zn migrate`, `zn tenant create` and `zn maintain`; out of range is
    /// `ZN-S397` (docs/decisions.md section 5 "Concurrent steps wait longer").
    pub concurrent_lock: zn_sql::control::ConcurrentLock,
    /// `ZN_INSTALL_CASCADE_WAIT_MS` (900,000, 0 to 86,400,000; [`zn_install::CascadeWait`]): how
    /// long a start that migrates, `zn migrate` or `zn tenant create` waits for delete jobs too big
    /// for one request before `ZN-M096`; 0 refuses at once; `zn migrate --cascade-wait-ms`
    /// overrides it; out of range is `ZN-M102` (docs/decisions.md section 5 "The install waits for
    /// delete jobs").
    pub cascade_wait: zn_install::CascadeWait,
}

/// The answer budget of the request pool (docs/decisions.md section 3 "Bytes and memory in
/// flight"): protection settings for one answer and for the answers in flight, never caps on data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answers {
    /// `ZN_ANSWER_BYTES` (16 MiB, 64 KiB to 1 GiB): most bytes one read answer keeps (as the JSON
    /// written, keys and cursors included, and as wire bytes); a page whose rows pass it ends
    /// early with `next`, and a single record over it keeps fewer related rows and leaves its
    /// largest values out (`null`, listed in the `deferred` side table)
    /// (`zn_sql::DbConfig::answer_bytes`).
    pub bytes: u64,
    /// `ZN_ANSWER_MEMORY` (256 MiB, at least six times `ZN_ANSWER_BYTES`, at most 256 GiB): the
    /// answer memory every read of one pool shares, a tenant at most half; a read that gets none
    /// within a second answers `503 ZN-H452` (`zn_sql::DbConfig::answer_memory`). The request, job
    /// and install pools each hold this much, so a serving process holds at most twice it (the
    /// install pool lives only during start).
    pub memory: u64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .field("database_url", &"<set>")
            .field(
                "admin_database_url",
                &self.admin_database_url.as_ref().map(|_| "<set>"),
            )
            .field("control_database_url", &"<set>")
            .field("app_role", &self.app_role)
            .field("control_role", &self.control_role)
            .field("module_path", &self.module_path)
            .field("readers", &self.readers)
            .field("writers", &self.writers)
            .field("scanners", &self.scanners)
            .field("db_wait", &self.db_wait)
            .field("per_tenant", &self.per_tenant)
            .field("point_statement", &self.point_statement)
            .field("range_statement", &self.range_statement)
            .field("write_statement", &self.write_statement)
            .field("write_lock", &self.write_lock)
            .field("write_idle", &self.write_idle)
            .field("write_transaction", &self.write_transaction)
            .field("request_timeout", &self.request_timeout)
            .field("body_limit", &self.body_limit)
            .field("tenant_cache", &self.tenant_cache)
            .field("log", &self.log)
            .field("jobs", &self.jobs)
            .field("jobs_writers", &self.jobs_writers)
            .field("jobs_grace", &self.jobs_grace)
            .field("jobs_per_tenant", &self.jobs_per_tenant)
            .field("jobs_spread", &self.jobs_spread)
            .field("jobs_due_scan_max", &self.jobs_due_scan_max)
            .field("jobs_due_page", &self.jobs_due_page)
            .field("jobs_visit", &self.jobs_visit)
            .field("jobs_effects", &self.jobs_effects)
            .field("jobs_effects_per_tenant", &self.jobs_effects_per_tenant)
            .field("jobs_metrics", &self.jobs_metrics)
            .field("answer_cells", &self.answer_cells)
            .field("lock_cap", &self.lock_cap)
            .field("reads", &self.reads)
            .field("across_role", &self.across_role)
            .field("answers", &self.answers)
            .field("auth", &self.auth)
            .field("logic", &self.logic)
            .field("compile", &self.compile)
            .field("idempotency", &self.idempotency)
            .field("observe", &self.observe)
            .field("install", &self.install)
            .field("unknown_hosts", &self.unknown_hosts)
            .field("host_bounds", &self.host_bounds)
            .field("tenant_cache_warm", &self.tenant_cache_warm)
            .field("listeners", &self.listeners)
            .field("migrate_on_start", &self.migrate_on_start)
            .field("schema_check_max", &self.schema_check_max)
            .field("holds_refresh", &self.holds_refresh)
            .field("tenant_refresh", &self.tenant_refresh)
            .field("partitions_ahead", &self.partitions_ahead)
            .field("partition_check", &self.partition_check)
            .field("partition_statement", &self.partition_statement)
            .field("secrets", &self.secrets)
            .field("trusted_proxies", &self.trusted_proxies)
            .field("suspended_refresh", &self.suspended_refresh)
            .field("ready_cache", &self.ready_cache)
            .field("suspended_read", &self.suspended_read)
            .field("ready_ping", &self.ready_ping)
            .field("relaxed", &self.relaxed)
            .field("audit_role", &self.audit_role)
            .field("files", &self.files)
            .field("audit", &self.audit)
            .field("breached_chosen", &self.breached_chosen)
            .field("jobs_bury_page", &self.jobs_bury_page)
            .field("jobs_sweep", &self.jobs_sweep)
            .field("jobs_payload_bytes", &self.jobs_payload_bytes)
            .field("blocking_threads", &self.blocking_threads)
            .field("jobs_unhandled_grace", &self.jobs_unhandled_grace)
            .field("writes", &self.writes)
            .field("cascade_inline", &self.cascade_inline)
            .field("jobs_barren_max", &self.jobs_barren_max)
            .field("recompute_page", &self.recompute_page)
            .field("jobs_relist_max", &self.jobs_relist_max)
            .field("jobs_unpark", &self.jobs_unpark)
            .field("aggregates", &self.aggregates)
            .field("bulk_pace", &self.bulk_pace)
            .field("jobs_relied_give_up", &self.jobs_relied_give_up)
            .field("cascade_live_jobs", &self.cascade_live_jobs)
            .field("cascade_revivals", &self.cascade_revivals)
            .field("egress", &self.egress)
            .finish()
    }
}

fn err(var: &'static str, reason: impl Into<String>) -> ConfigError {
    ConfigError {
        var,
        reason: reason.into(),
    }
}

/// A number from `var`, `default` when unset; must lie in `min..=max`.
fn number(
    get: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ConfigError> {
    let Some(text) = get(var) else {
        return Ok(default);
    };
    match text.trim().parse::<u64>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(err(
            var,
            format!("expected a whole number from {min} to {max}"),
        )),
    }
}

fn usize_of(n: u64, var: &'static str) -> Result<usize, ConfigError> {
    usize::try_from(n).map_err(|_| err(var, "too large for this platform"))
}

impl Config {
    /// Reads the process environment.
    ///
    /// # Errors
    /// `ZN-H430` naming the first bad variable.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    /// Reads settings through `get` (the environment, or a map in tests).
    ///
    /// # Errors
    /// `ZN-H430` naming the first bad variable.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let listen = listen_addr(&get)?;
        let (app_role, control_role, across_role, audit_role) = roles(&get)?;
        let log = log_level(&get)?;
        let jobs = jobs_switch(&get)?;
        let (readers, writers, scanners) = db_lanes(&get)?;
        // No scanner: the writers lease ranges alone.
        let leased = writers.min(if scanners == 0 { writers } else { scanners });
        let millis = |var: &'static str, default: u64| {
            number(&get, var, default, 1, MAX_TIMEOUT_MS).map(Duration::from_millis)
        };
        let jobs_writers = jobs_writers(&get)?;
        let reads = read_settings(&get)?;
        let (jobs_effects, jobs_effects_per_tenant) = jobs_effects(&get)?;
        let config = Self {
            scanners,
            db_wait: millis("ZN_DB_WAIT_MS", 1000)?,
            per_tenant: db_per_tenant(&get, leased)?,
            point_statement: millis("ZN_DB_POINT_STATEMENT_TIMEOUT_MS", 2000)?,
            range_statement: millis("ZN_DB_RANGE_STATEMENT_TIMEOUT_MS", 8000)?,
            write_statement: millis("ZN_DB_STATEMENT_TIMEOUT_MS", 5000)?,
            write_lock: millis("ZN_DB_LOCK_TIMEOUT_MS", 2000)?,
            write_idle: millis("ZN_DB_IDLE_IN_TRANSACTION_MS", 15_000)?,
            write_transaction: millis("ZN_DB_TRANSACTION_TIMEOUT_MS", 12_000)?,
            jobs,
            jobs_writers,
            jobs_grace: Duration::from_secs(number(&get, "ZN_JOBS_GRACE", 10, 0, 600)?),
            jobs_per_tenant: jobs_per_tenant(&get, jobs_writers)?,
            jobs_spread: jobs_spread(&get)?,
            jobs_due_scan_max: jobs_due_scan_max(&get)?,
            jobs_due_page: jobs_due_page(&get)?,
            jobs_visit: jobs_visit(&get)?,
            jobs_effects,
            jobs_effects_per_tenant,
            jobs_metrics: jobs_metrics(&get)?,
            answer_cells: answer_cells(&get)?,
            lock_cap: lock_cap(&get)?,
            idempotency: idempotency(&get)?,
            across_role,
            listen,
            database_url: required(&get, "ZN_DATABASE_URL")?,
            admin_database_url: owner_url(&get)?,
            control_database_url: required(&get, "ZN_CONTROL_DATABASE_URL")?,
            app_role,
            control_role,
            module_path: module_paths(&required(&get, "ZN_MODULE_PATH")?),
            // After the required connection settings, so a bare environment names those first.
            auth: auth_settings(&get, &reads)?,
            logic: logic_settings(&get)?,
            compile: compile_settings(&get)?,
            reads,
            readers,
            writers,
            request_timeout: request_timeout(&get)?,
            body_limit: body_limit(&get)?,
            tenant_cache: tenant_cache(&get)?,
            log,
            answers: answer_budget(&get)?,
            observe: observe(&get, listen)?,
            install: install_pages(&get)?,
            unknown_hosts: unknown_hosts(&get)?,
            host_bounds: host_bounds(&get)?,
            tenant_cache_warm: tenant_cache_warm(&get)?,
            listeners: listeners(&get)?,
            migrate_on_start: migrate_on_start(&get)?,
            schema_check_max: schema_check_max(&get)?,
            holds_refresh: holds_refresh(&get)?,
            tenant_refresh: tenant_refresh(&get)?,
            partitions_ahead: partitions_ahead(&get)?,
            partition_check: partition_check(&get)?,
            partition_statement: partition_statement(&get)?,
            secrets: secrets(&get)?,
            trusted_proxies: trusted_proxies(&get)?,
            suspended_refresh: suspended_refresh(&get)?,
            ready_cache: ready_cache(&get)?,
            suspended_read: suspended_read(&get)?,
            ready_ping: ready_ping(&get)?,
            relaxed: relaxed_view(&get)?,
            audit_role,
            files: files(&get)?,
            audit: audit_settings(&get)?,
            breached_chosen: get("ZN_BREACHED_FILE").is_some(),
            jobs_bury_page: jobs_bury_page(&get)?,
            jobs_sweep: jobs_sweep(&get)?,
            jobs_payload_bytes: jobs_payload_bytes(&get)?,
            blocking_threads: blocking_threads(&get)?,
            jobs_unhandled_grace: jobs_unhandled_grace(&get)?,
            writes: writes(&get, lock_cap(&get)?)?,
            cascade_inline: cascade_inline(&get, lock_cap(&get)?)?,
            jobs_barren_max: jobs_barren_max(&get)?,
            recompute_page: recompute_page(&get)?,
            jobs_relist_max: jobs_relist_max(&get)?,
            jobs_unpark: jobs_unpark(&get)?,
            aggregates: aggregate_share(&get, if scanners == 0 { readers } else { scanners })?,
            bulk_pace: bulk_pace(&get)?,
            jobs_relied_give_up: jobs_relied_give_up(&get)?,
            cascade_live_jobs: cascade_live_jobs(&get)?,
            cascade_revivals: cascade_revivals(&get)?,
            egress: egress::egress(&get)?,
        };
        config.cross_checked()
    }

    /// The request pool these settings describe (`DbConfig::requests` with the `ZN_DB_*` values).
    #[must_use]
    pub fn request_pool(&self) -> DbConfig {
        let mut db = DbConfig::requests(self.database_url.clone());
        db.readers = self.readers;
        db.writers = self.writers;
        db.scanners = self.scanners;
        db.point.statement = self.point_statement;
        db.range.statement = self.range_statement;
        db.write.statement = self.write_statement;
        db.write.lock = self.write_lock;
        db.write.idle_in_transaction = self.write_idle;
        db.write.transaction = Some(self.write_transaction);
        db.waits = Waits {
            connection: self.db_wait,
            per_tenant: self.per_tenant,
        };
        db.answer_cells = self.answer_cells;
        db.lock_cap = self.lock_cap;
        db.answer_bytes = self.answers.bytes;
        db.answer_memory = self.answers.memory;
        db.application_name = Some(SERVER_APPLICATION);
        db.aggregates = zn_sql::db::AggregateSetting::Share(self.aggregates);
        db
    }

    /// The job worker's own pool: one reader and `ZN_JOBS_WRITERS` job writers.
    #[must_use]
    pub fn job_pool(&self) -> DbConfig {
        let mut db = DbConfig::jobs(self.database_url.clone(), self.jobs_writers);
        db.lock_cap = self.lock_cap;
        db.answer_bytes = self.answers.bytes;
        db.answer_memory = self.answers.memory;
        db.application_name = Some(SERVER_APPLICATION);
        db
    }

    /// The install executor's data pool at startup, with the same answer budget as the others.
    #[must_use]
    pub fn install_pool(&self) -> DbConfig {
        let mut db = DbConfig::install(self.database_url.clone());
        db.answer_bytes = self.answers.bytes;
        db.answer_memory = self.answers.memory;
        db
    }

    /// The install executor's options these settings give (docs/decisions.md section 5 "Recompute
    /// pages"): the recompute page rows, lock wait, compute deadline and budget, and the request
    /// writers' lock wait the page statements stay under; every other option at its default. The
    /// server's start and `zn tenant create` run with exactly these, and `zn migrate` starts from
    /// them.
    #[must_use]
    pub fn install_options(&self) -> zn_install::Options {
        zn_install::Options {
            page_rows: self.install.rows,
            page_lock: self.install.lock,
            compute: self.install.compute,
            page_budget: self.install.budget,
            lock_wait: self.install.lock_wait,
            concurrent_lock: self.install.concurrent_lock,
            writers_lock: self.write_lock,
            partitions_ahead: self.partitions_ahead,
            partition_statement: self.partition_statement,
            relax_wait: self.relaxed.wait,
            cascade_wait: self.install.cascade_wait,
            ..zn_install::Options::default()
        }
    }

    /// These settings without the owner URL, and the URL: a start takes it out first, so the
    /// configuration it serves with never holds it (docs/decisions.md section 5 "Migrations run
    /// outside server startup").
    #[must_use]
    pub fn split_owner(mut self) -> (Self, Option<OwnerUrl>) {
        let owner = self.admin_database_url.take();
        (self, owner)
    }
}

/// Largest value of a `ZN_DB_*_MS` setting: one hour.
const MAX_TIMEOUT_MS: u64 = 3_600_000;

/// Largest `ZN_JOBS_SPREAD_MAX_MS`: a day (`zn_jobs::MAX_SPREAD`).
const MAX_SPREAD_MS: u64 = 86_400_000;
/// Largest `ZN_ANSWER_CELLS`: ten times the default. Answers stream within `ZN_ANSWER_BYTES` and
/// `ZN_ANSWER_MEMORY` now (C5b); the ceiling stays until the decoded size per value is measured.
pub const MAX_ANSWER_CELLS_SETTING: u64 = 2_500_000;

/// A page size already checked to lie within `u32` (at most `MAX_LIMIT`).
fn page(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(MAX_LIMIT)
}

/// `ZN_JOBS`: `on` (the default) or `off`.
fn jobs_switch(get: &impl Fn(&str) -> Option<String>) -> Result<bool, ConfigError> {
    match get("ZN_JOBS").as_deref().map(str::trim) {
        None | Some("on") => Ok(true),
        Some("off") => Ok(false),
        Some(_) => Err(err("ZN_JOBS", "expected on or off")),
    }
}

/// `ZN_PAGE_MAX`, `ZN_RELATED_PAGE_MAX`, `ZN_COMPANIES_INLINE`, `ZN_CURSOR_MAX_BYTES`,
/// `ZN_ORDER_TERMS`, `ZN_GROUP_TERMS`, the `ZN_FILTER_*` limits, `ZN_KEYSET_SPLIT_BRANCHES` and
/// `ZN_GROUP_SCAN_ROWS` (out of its range `ZN-H733` inside `ZN-H430`, as the aggregate reads').
fn read_settings(get: &impl Fn(&str) -> Option<String>) -> Result<Reads, ConfigError> {
    Ok(Reads {
        page_max: page(number(
            get,
            "ZN_PAGE_MAX",
            u64::from(PAGE_MAX),
            1,
            u64::from(MAX_LIMIT),
        )?),
        related_max: page(number(
            get,
            "ZN_RELATED_PAGE_MAX",
            u64::from(RELATED_PAGE_MAX),
            0,
            u64::from(MAX_LIMIT),
        )?),
        companies_inline: usize_of(
            number(
                get,
                "ZN_COMPANIES_INLINE",
                u64::try_from(INLINE_COMPANIES).unwrap_or(1000),
                0,
                100_000,
            )?,
            "ZN_COMPANIES_INLINE",
        )?,
        cursor_max_bytes: usize_of(
            number(
                get,
                "ZN_CURSOR_MAX_BYTES",
                u64::try_from(CURSOR_MAX_BYTES).unwrap_or(65_536),
                1024,
                1 << 20,
            )?,
            "ZN_CURSOR_MAX_BYTES",
        )?,
        order_terms: terms(get, "ZN_ORDER_TERMS", ORDER_TERMS)?,
        group_terms: terms(get, "ZN_GROUP_TERMS", GROUP_TERMS)?,
        filter: filter_limits(get)?,
        keyset_split_branches: usize_of(
            number(
                get,
                "ZN_KEYSET_SPLIT_BRANCHES",
                u64::try_from(KEYSET_SPLIT_BRANCHES).unwrap_or(9),
                1,
                u64::try_from(MAX_KEYSET_SPLIT_BRANCHES).unwrap_or(61),
            )?,
            "ZN_KEYSET_SPLIT_BRANCHES",
        )?,
        group_scan_rows: u32::try_from(
            number(
                get,
                "ZN_GROUP_SCAN_ROWS",
                u64::from(GROUP_SCAN_ROWS),
                0,
                u64::from(MAX_GROUP_SCAN_ROWS),
            )
            .map_err(|e| err(e.var, format!("ZN-H733: {}", e.reason)))?,
        )
        .unwrap_or(MAX_GROUP_SCAN_ROWS),
    })
}

/// `ZN_ANSWER_CELLS`.
fn answer_cells(get: &impl Fn(&str) -> Option<String>) -> Result<u64, ConfigError> {
    number(
        get,
        "ZN_ANSWER_CELLS",
        MAX_ANSWER_CELLS,
        1_000,
        MAX_ANSWER_CELLS_SETTING,
    )
}

/// `ZN_JOBS_PER_TENANT`: from 1 to the job pool's share per tenant (one less than `writers`, the
/// whole pool with one writer), which is the default.
fn jobs_per_tenant(
    get: &impl Fn(&str) -> Option<String>,
    writers: usize,
) -> Result<u32, ConfigError> {
    let share = u64::try_from(Waits::share(writers)).unwrap_or(1);
    let n = number(get, "ZN_JOBS_PER_TENANT", share, 1, share)?;
    u32::try_from(n).map_err(|_| err("ZN_JOBS_PER_TENANT", "too large"))
}

/// `ZN_JOBS_DUE_SCAN_MAX`: 1,000 to the listing's maximum, which is the default.
fn jobs_due_scan_max(get: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let max = u64::from(zn_sql::across::MAX_DUE_SCAN);
    let n = number(get, "ZN_JOBS_DUE_SCAN_MAX", max, 1_000, max)?;
    u32::try_from(n).map_err(|_| err("ZN_JOBS_DUE_SCAN_MAX", "too large"))
}

/// `ZN_JOBS_DUE_PAGE`: 1 to the listing's maximum page, [`zn_jobs::DUE_PAGE`] by default.
fn jobs_due_page(get: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let max = u64::from(zn_sql::across::MAX_DUE_LIMIT);
    let n = number(
        get,
        "ZN_JOBS_DUE_PAGE",
        u64::from(zn_jobs::DUE_PAGE),
        1,
        max,
    )?;
    u32::try_from(n).map_err(|_| err("ZN_JOBS_DUE_PAGE", "too large"))
}

/// Largest `ZN_JOBS_VISIT_MS`: [`zn_jobs::MAX_VISIT`], five minutes.
const MAX_VISIT_MS: u64 = 300_000;

/// `ZN_JOBS_SPREAD_MAX_MS`: 0 to a day, an hour by default.
fn jobs_spread(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_JOBS_SPREAD_MAX_MS", 3_600_000, 0, MAX_SPREAD_MS).map(Duration::from_millis)
}

/// `ZN_APP_ROLE`, `ZN_CONTROL_ROLE`, `ZN_ACROSS_ROLE` and `ZN_AUDIT_ROLE` ([`audit_role`]), four
/// different roles.
fn roles(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<(AppRole, AppRole, AppRole, AppRole), ConfigError> {
    let role = |var: &'static str, default: &str| {
        let name = get(var).unwrap_or_else(|| default.to_owned());
        Ident::new(&name)
            .map_err(|e| err(var, e.to_string()))
            .and_then(|i| AppRole::new(i).map_err(|e| err(var, e.to_string())))
    };
    let app_role = role("ZN_APP_ROLE", "zn_app")?;
    let control_role = role("ZN_CONTROL_ROLE", "zn_control")?;
    if control_role == app_role {
        return Err(err(
            "ZN_CONTROL_ROLE",
            "must differ from ZN_APP_ROLE: requests must never reach the tenant list",
        ));
    }
    let across_role = role("ZN_ACROSS_ROLE", zn_sql::across::DEFAULT_ACROSS_ROLE)?;
    if across_role == app_role || across_role == control_role {
        return Err(err(
            "ZN_ACROSS_ROLE",
            "must differ from ZN_APP_ROLE and ZN_CONTROL_ROLE: it alone reads across tenants",
        ));
    }
    let audit_role = audit_role(get, [&app_role, &control_role, &across_role])?;
    Ok((app_role, control_role, across_role, audit_role))
}

/// Largest `ZN_LOCK_CAP`: a hundred times the default. Each locked row is marked in its tuple, not
/// held in memory, but one statement locking more stops other writers for longer than a request.
pub const MAX_LOCK_CAP_SETTING: u64 = 1_000_000;

/// `ZN_LOCK_CAP`.
fn lock_cap(get: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let n = number(
        get,
        "ZN_LOCK_CAP",
        u64::from(zn_sql::db::LOCK_CAP),
        1,
        MAX_LOCK_CAP_SETTING,
    )?;
    u32::try_from(n).map_err(|_| err("ZN_LOCK_CAP", "too large"))
}

/// `ZN_ANSWER_BYTES` and `ZN_ANSWER_MEMORY`: the memory at least twice what the largest answer
/// holds (`zn_sql::db::charge`), so a tenant's half holds one.
fn answer_budget(get: &impl Fn(&str) -> Option<String>) -> Result<Answers, ConfigError> {
    let bytes = number(
        get,
        "ZN_ANSWER_BYTES",
        zn_sql::db::MAX_ANSWER_BYTES,
        zn_sql::db::MIN_ANSWER_BYTES,
        zn_sql::db::ANSWER_BYTES_LIMIT,
    )?;
    let least = zn_sql::db::charge(bytes, bytes, 0).saturating_mul(2);
    let memory = number(
        get,
        "ZN_ANSWER_MEMORY",
        zn_sql::db::ANSWER_MEMORY.max(least),
        least,
        zn_sql::db::ANSWER_MEMORY_LIMIT,
    )?;
    Ok(Answers { bytes, memory })
}

/// A count of bytes or items as a setting's bound.
fn wide(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// `ZN_AUTH_CACHE_BYTES`, `ZN_AUTH_CACHE_TENANT_BYTES`, `ZN_AUTH_CACHE_TENANT_ENTRIES`,
/// `ZN_AUTH_HASH_PER_TENANT` and `ZN_AUTH_TOUCH_PERCENT` over the defaults of [`AuthConfig`]; `/auth/me` lists as many companies
/// as `$ctx companies` binds inline.
fn auth_settings(
    get: &impl Fn(&str) -> Option<String>,
    reads: &Reads,
) -> Result<AuthConfig, ConfigError> {
    let d = AuthConfig::default();
    let bytes = usize_of(
        number(
            get,
            "ZN_AUTH_CACHE_BYTES",
            wide(d.principal_cache_bytes),
            1 << 20,
            1 << 36,
        )?,
        "ZN_AUTH_CACHE_BYTES",
    )?;
    let tenant_bytes = usize_of(
        number(
            get,
            "ZN_AUTH_CACHE_TENANT_BYTES",
            wide(d.principal_cache_tenant_bytes.min(bytes)),
            1 << 16,
            wide(bytes),
        )?,
        "ZN_AUTH_CACHE_TENANT_BYTES",
    )?;
    let tenant_entries = usize_of(
        number(
            get,
            "ZN_AUTH_CACHE_TENANT_ENTRIES",
            wide(d.principal_cache_tenant_capacity),
            1,
            wide(d.principal_cache_capacity),
        )?,
        "ZN_AUTH_CACHE_TENANT_ENTRIES",
    )?;
    let hash_per_tenant = usize_of(
        number(
            get,
            "ZN_AUTH_HASH_PER_TENANT",
            wide(d.hash_per_tenant),
            1,
            wide(d.hash_concurrency),
        )?,
        "ZN_AUTH_HASH_PER_TENANT",
    )?;
    let touch_percent = u32::try_from(number(get, "ZN_AUTH_TOUCH_PERCENT", 10, 1, 50)?)
        .map_err(|_| err("ZN_AUTH_TOUCH_PERCENT", "too large"))?;
    let unknown = unknown_tokens(get, &d)?;
    let breached = breached_list(get, &d)?;
    let (password_sets_per_actor, password_set_actors) = password_sets(get, &d)?;
    Ok(AuthConfig {
        principal_cache_bytes: bytes,
        principal_cache_tenant_bytes: tenant_bytes,
        principal_cache_tenant_capacity: tenant_entries,
        hash_per_tenant,
        touch_percent,
        me_companies: reads.companies_inline,
        unknown_cache_ttl: unknown.unknown.ttl,
        unknown_cache_bytes: unknown.unknown.bytes,
        unknown_cache_tenant_capacity: unknown.unknown.tenant_entries,
        unknown_per_network: unknown.per_network,
        unknown_networks: unknown.networks,
        live_cache_ttl: unknown.live.ttl,
        live_cache_bytes: unknown.live.bytes,
        live_cache_tenant_capacity: unknown.live.tenant_entries,
        breached: breached.file,
        breached_timeout: breached.timeout,
        breached_max_bytes: breached.max_bytes,
        breached_max_shards: breached.max_shards,
        // A password change's audit record (docs/decisions.md 7.7), as every other writer's.
        audit_body: zn_sql::audit::BodyLimit::from_vars(get)
            .map_err(|e| err(zn_sql::audit::BodyLimit::VAR, e.to_string()))?,
        password_sets_per_actor,
        password_set_actors,
        ..d
    })
}

/// `ZN_LOGIC_QUEUE_PER_TENANT`, `ZN_LOGIC_DEADLINE_MS`, `ZN_LOGIC_LOAD_BACKOFF_MS`,
/// `ZN_LOGIC_INPUT_BYTES` (`ZN-L613` inside `ZN-H430`) and the kept
/// runtimes' `ZN_LOGIC_MEMORY`, `ZN_LOGIC_THREADS`, `ZN_LOGIC_MEMORY_PER_TENANT` and
/// `ZN_LOGIC_IDLE_MS` over the defaults of [`PoolConfig`].
fn logic_settings(get: &impl Fn(&str) -> Option<String>) -> Result<PoolConfig, ConfigError> {
    let d = runtime_cache(get)?;
    let queue_per_tenant = usize_of(
        number(
            get,
            "ZN_LOGIC_QUEUE_PER_TENANT",
            wide(d.queue_per_tenant),
            1,
            wide(d.queue),
        )?,
        "ZN_LOGIC_QUEUE_PER_TENANT",
    )?;
    let deadline = number(get, "ZN_LOGIC_DEADLINE_MS", 10_000, 1, MAX_TIMEOUT_MS)?;
    let most = u64::try_from(zn_runtime::MAX_LOAD_BACKOFF.as_millis()).unwrap_or(u64::MAX);
    let backoff = u64::try_from(d.load_backoff.as_millis()).unwrap_or(most);
    let load_backoff = number(get, "ZN_LOGIC_LOAD_BACKOFF_MS", backoff, 1, most)?;
    let input = zn_logic::InputBytes::from_vars(get)
        .map_err(|e| err(zn_logic::InputBytes::VAR, e.to_string()))?;
    Ok(PoolConfig {
        queue_per_tenant,
        call_deadline: Duration::from_millis(deadline),
        load_backoff: Duration::from_millis(load_backoff),
        limits: zn_runtime::Limits {
            input_bytes: input.get(),
            ..d.limits
        },
        ..d
    })
}

/// `ZN_JOBS_EFFECTS` (1 to [`zn_jobs::MAX_EFFECTS`], [`zn_jobs::DEFAULT_EFFECTS`] by default) and
/// `ZN_JOBS_EFFECTS_PER_TENANT` (1 to the effects, [`zn_jobs::effects_share`] of them by default).
fn jobs_effects(get: &impl Fn(&str) -> Option<String>) -> Result<(u32, u32), ConfigError> {
    let effects = number(
        get,
        "ZN_JOBS_EFFECTS",
        u64::from(zn_jobs::DEFAULT_EFFECTS),
        1,
        u64::from(zn_jobs::MAX_EFFECTS),
    )?;
    let effects = u32::try_from(effects).map_err(|_| err("ZN_JOBS_EFFECTS", "too large"))?;
    let share = number(
        get,
        "ZN_JOBS_EFFECTS_PER_TENANT",
        u64::from(zn_jobs::effects_share(effects)),
        1,
        u64::from(effects),
    )?;
    let share = u32::try_from(share).map_err(|_| err("ZN_JOBS_EFFECTS_PER_TENANT", "too large"))?;
    Ok((effects, share))
}

/// `ZN_JOBS_VISIT_MS`: 1 to [`MAX_VISIT_MS`], 10 s by default.
fn jobs_visit(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_JOBS_VISIT_MS", 10_000, 1, MAX_VISIT_MS).map(Duration::from_millis)
}

/// The `ZN_IDEMPOTENCY_*` settings.
fn idempotency(get: &impl Fn(&str) -> Option<String>) -> Result<Idempotency, ConfigError> {
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let ttl = number(get, "ZN_IDEMPOTENCY_TTL_S", key::TTL.as_secs(), 60, 604_800)?;
    let key_max = number(
        get,
        "ZN_IDEMPOTENCY_KEY_MAX",
        wide(key::KEY_MAX),
        wide(key::KEY_MAX_MIN),
        wide(key::KEY_MAX_MAX),
    )?;
    let answer = number(
        get,
        "ZN_IDEMPOTENCY_ANSWER_BYTES",
        wide(key::ANSWER_BYTES),
        1024,
        1 << 20,
    )?;
    let batch = number(
        get,
        "ZN_IDEMPOTENCY_SWEEP_BATCH",
        u64::from(key::SWEEP_BATCH),
        100,
        10_000,
    )?;
    let wait = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let claim_wait = number(
        get,
        "ZN_IDEMPOTENCY_CLAIM_WAIT_MS",
        wait(key::CLAIM_WAIT),
        wait(key::CLAIM_WAIT_MIN),
        wait(key::CLAIM_WAIT_MAX),
    )?;
    Ok(Idempotency {
        ttl: Duration::from_secs(ttl),
        key_max: usize_of(key_max, "ZN_IDEMPOTENCY_KEY_MAX")?,
        answer_bytes: usize_of(answer, "ZN_IDEMPOTENCY_ANSWER_BYTES")?,
        sweep_batch: u32::try_from(batch)
            .map_err(|_| err("ZN_IDEMPOTENCY_SWEEP_BATCH", "too large"))?,
        claim_wait: Duration::from_millis(claim_wait),
    })
}

/// How the server observes itself (docs/decisions.md section 8 "Observability").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObserveConfig {
    /// `ZN_LOG_FORMAT`: `text` (the default) or `json`, one object per line.
    pub format: crate::logging::Format,
    /// `ZN_LOG_REQUESTS`: `all` (the default), `slow`, `errors` (status 400 and above, cut, or slow)
    /// or `off`.
    pub requests: crate::observe::Requests,
    /// `ZN_LOG_SLOW_MS` (500, 1 to 600,000): a request slower than this is logged at `warn`.
    pub slow: Duration,
    /// `ZN_LOG_QUEUE` (8,192, 1 to 1,048,576) lines and `ZN_LOG_QUEUE_BYTES` (4 MiB, 65,536 to
    /// 1 GiB) bytes the log queue holds before it drops lines (`ZN-V904`).
    pub queue_lines: usize,
    pub queue_bytes: usize,
    /// `ZN_METRICS_ADDR`: the operator listener (`GET /metrics`); unset, none. Never `ZN_LISTEN`.
    pub metrics: Option<SocketAddr>,
    /// `ZN_METRICS_TOKEN_FILE`: the file holding the bearer token scrapes present; required when
    /// the operator listener is not on a loopback address. The path only: the token is read at
    /// start (`metrics::Token`) and never kept in the settings.
    pub metrics_token_file: Option<PathBuf>,
    /// `ZN_METRICS_PER_SECOND` (10, 1 to 1,000) and `ZN_METRICS_TIMEOUT_MS` (5,000, 100 to 60,000).
    pub metrics_limits: crate::metrics::Limits,
    /// `ZN_TRACE_TRUST_PARENT` (`false`): join the caller's `traceparent`.
    pub trust_parent: bool,
}

impl Default for ObserveConfig {
    fn default() -> Self {
        Self {
            format: crate::logging::Format::Text,
            requests: crate::observe::Requests::All,
            slow: Duration::from_millis(500),
            queue_lines: 8192,
            queue_bytes: 4 << 20,
            metrics: None,
            metrics_token_file: None,
            metrics_limits: crate::metrics::Limits::default(),
            trust_parent: false,
        }
    }
}

impl ObserveConfig {
    /// The request observation these settings describe.
    #[must_use]
    pub fn settings(&self) -> crate::observe::Settings {
        crate::observe::Settings {
            requests: self.requests,
            slow: self.slow,
            trust_parent: self.trust_parent,
        }
    }
}

/// The `ZN_LOG_*`, `ZN_METRICS_*` and `ZN_TRACE_*` settings; `listen` is the API address.
fn observe(
    get: &impl Fn(&str) -> Option<String>,
    listen: SocketAddr,
) -> Result<ObserveConfig, ConfigError> {
    use crate::logging::Format;
    use crate::observe::Requests;
    let format = match get("ZN_LOG_FORMAT").as_deref().map(str::trim) {
        None | Some("text") => Format::Text,
        Some("json") => Format::Json,
        Some(_) => return Err(err("ZN_LOG_FORMAT", "expected text or json")),
    };
    let requests = match get("ZN_LOG_REQUESTS").as_deref().map(str::trim) {
        None | Some("all") => Requests::All,
        Some("slow") => Requests::Slow,
        Some("errors") => Requests::Errors,
        Some("off") => Requests::Off,
        Some(_) => {
            return Err(err("ZN_LOG_REQUESTS", "expected all, slow, errors or off"));
        }
    };
    let trust_parent = match get("ZN_TRACE_TRUST_PARENT").as_deref().map(str::trim) {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err(err("ZN_TRACE_TRUST_PARENT", "expected true or false")),
    };
    let lines = zn_obs::queue::MAX_LINES as u64;
    let (min_bytes, max_bytes) = (
        zn_obs::queue::MIN_BYTES as u64,
        zn_obs::queue::MAX_BYTES as u64,
    );
    let metrics = match get("ZN_METRICS_ADDR").filter(|v| !v.trim().is_empty()) {
        None => None,
        Some(text) => {
            let addr: SocketAddr = text.trim().parse().map_err(|_| {
                err(
                    "ZN_METRICS_ADDR",
                    "expected an address and port, e.g. 127.0.0.1:9464",
                )
            })?;
            let overlaps = addr.ip() == listen.ip()
                || addr.ip().is_unspecified()
                || listen.ip().is_unspecified();
            if addr.port() == listen.port() && overlaps {
                return Err(err(
                    "ZN_METRICS_ADDR",
                    "must differ from ZN_LISTEN: metrics are served on their own listener",
                ));
            }
            Some(addr)
        }
    };
    let metrics_token_file = get("ZN_METRICS_TOKEN_FILE")
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from);
    if let Some(addr) = metrics
        && !addr.ip().is_loopback()
        && metrics_token_file.is_none()
    {
        return Err(err(
            "ZN_METRICS_TOKEN_FILE",
            "is required when ZN_METRICS_ADDR is not a loopback address",
        ));
    }
    let per_second = number(get, "ZN_METRICS_PER_SECOND", 10, 1, 1000)?;
    Ok(ObserveConfig {
        format,
        requests,
        slow: Duration::from_millis(number(get, "ZN_LOG_SLOW_MS", 500, 1, 600_000)?),
        queue_lines: usize_of(number(get, "ZN_LOG_QUEUE", 8192, 1, lines)?, "ZN_LOG_QUEUE")?,
        queue_bytes: usize_of(
            number(get, "ZN_LOG_QUEUE_BYTES", 4 << 20, min_bytes, max_bytes)?,
            "ZN_LOG_QUEUE_BYTES",
        )?,
        metrics,
        metrics_token_file,
        metrics_limits: crate::metrics::Limits {
            per_window: u32::try_from(per_second).unwrap_or(1000),
            window: Duration::from_secs(1),
            timeout: Duration::from_millis(number(
                get,
                "ZN_METRICS_TIMEOUT_MS",
                5000,
                100,
                60_000,
            )?),
        },
        trust_parent,
    })
}

/// `ZN_LOG`: `error`, `warn`, `info` (the default), `debug` or `trace`.
fn log_level(get: &impl Fn(&str) -> Option<String>) -> Result<String, ConfigError> {
    let log = get("ZN_LOG").unwrap_or_else(|| "info".to_owned());
    if !matches!(log.as_str(), "error" | "warn" | "info" | "debug" | "trace") {
        return Err(err("ZN_LOG", "expected error, warn, info, debug or trace"));
    }
    Ok(log)
}

/// `ZN_INSTALL_PAGE_ROWS`, `ZN_INSTALL_PAGE_LOCK_MS`, `ZN_INSTALL_COMPUTE_MS`,
/// `ZN_INSTALL_PAGE_BUDGET_MS`, `ZN_MIGRATION_LOCK_WAIT_MS`, `ZN_INSTALL_CONCURRENT_LOCK_MS` and
/// `ZN_INSTALL_CASCADE_WAIT_MS` ([`InstallPages`]); their `ZN-M110`, `ZN-M112`, `ZN-M131`,
/// `ZN-M145`, `ZN-S396`, `ZN-S397` and `ZN-M102` inside `ZN-H430`. The page budget follows `ZN_DB_LOCK_TIMEOUT_MS` when unset. The page lock wait must stay below `ZN_DB_LOCK_TIMEOUT_MS`, read
/// here as the request writers read it.
fn install_pages(get: &impl Fn(&str) -> Option<String>) -> Result<InstallPages, ConfigError> {
    use zn_install::{ComputeDeadline, PageBudget, PageLock, PageRows};
    let rows = PageRows::from_vars(get).map_err(|e| err(PageRows::VAR, e.to_string()))?;
    let compute =
        ComputeDeadline::from_vars(get).map_err(|e| err(ComputeDeadline::VAR, e.to_string()))?;
    let write_lock = number(get, "ZN_DB_LOCK_TIMEOUT_MS", 2000, 1, MAX_TIMEOUT_MS)?;
    let budget = PageBudget::from_vars(get, Duration::from_millis(write_lock))
        .map_err(|e| err(PageBudget::VAR, e.to_string()))?;
    let lock_wait = zn_sql::control::LockWait::from_vars(get)
        .map_err(|e| err(zn_sql::control::LockWait::VAR, e.to_string()))?;
    let concurrent_lock = zn_sql::control::ConcurrentLock::from_vars(get)
        .map_err(|e| err(zn_sql::control::ConcurrentLock::VAR, e.to_string()))?;
    let cascade_wait = zn_install::CascadeWait::from_vars(get)
        .map_err(|e| err(zn_install::CascadeWait::VAR, e.to_string()))?;
    let Some(text) = get(PageLock::VAR) else {
        let lock = PageLock::under(Duration::from_millis(write_lock));
        return Ok(InstallPages {
            rows,
            lock,
            compute,
            budget,
            lock_wait,
            concurrent_lock,
            cascade_wait,
        });
    };
    let lock = PageLock::parse(&text).map_err(|e| err(PageLock::VAR, e.to_string()))?;
    if lock.get() >= Duration::from_millis(write_lock) {
        return Err(err(
            PageLock::VAR,
            format!("must be below ZN_DB_LOCK_TIMEOUT_MS ({write_lock} ms)"),
        ));
    }
    Ok(InstallPages {
        rows,
        lock,
        compute,
        budget,
        lock_wait,
        concurrent_lock,
        cascade_wait,
    })
}

/// `ZN_TENANT_CACHE_SECONDS` ([`Config::tenant_cache`]), at most [`MAX_TENANT_CACHE_SECONDS`].
fn tenant_cache(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(
        get,
        "ZN_TENANT_CACHE_SECONDS",
        30,
        0,
        MAX_TENANT_CACHE_SECONDS,
    )
    .map(Duration::from_secs)
}

/// `ZN_UNKNOWN_HOSTS_PER_MINUTE` ([`Config::unknown_hosts`]).
fn unknown_hosts(get: &impl Fn(&str) -> Option<String>) -> Result<HostRate, ConfigError> {
    let n = number(
        get,
        "ZN_UNKNOWN_HOSTS_PER_MINUTE",
        u64::from(DEFAULT_PER_MINUTE),
        1,
        u64::from(MAX_PER_MINUTE),
    )?;
    let n = u32::try_from(n).map_err(|_| err("ZN_UNKNOWN_HOSTS_PER_MINUTE", "too large"))?;
    Ok(HostRate::per_minute(n))
}

/// `ZN_TENANT_CACHE_WARM_MS` ([`Config::tenant_cache_warm`]).
fn tenant_cache_warm(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_TENANT_CACHE_WARM_MS", 5_000, 0, 600_000).map(Duration::from_millis)
}

/// `ZN_TENANT_CACHE_KNOWN`, `ZN_TENANT_CACHE_UNKNOWN`, `ZN_UNKNOWN_HOSTS_NETWORKS`
/// ([`Config::host_bounds`]).
fn host_bounds(get: &impl Fn(&str) -> Option<String>) -> Result<HostBounds, ConfigError> {
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let bound = |var: &'static str, default: usize, min: usize, max: usize| {
        usize_of(number(get, var, wide(default), wide(min), wide(max))?, var)
    };
    let d = HostBounds::DEFAULT;
    Ok(HostBounds {
        known: bound("ZN_TENANT_CACHE_KNOWN", d.known, MIN_KNOWN, MAX_KNOWN)?,
        unknown: bound(
            "ZN_TENANT_CACHE_UNKNOWN",
            d.unknown,
            MIN_UNKNOWN,
            MAX_UNKNOWN,
        )?,
        networks: bound(
            "ZN_UNKNOWN_HOSTS_NETWORKS",
            d.networks,
            MIN_NETWORKS,
            MAX_NETWORKS,
        )?,
    })
}

/// The unknown- and live-token settings of [`Config::auth`].
struct UnknownTokens {
    unknown: Marks,
    per_network: zn_auth::Rate,
    networks: usize,
    live: Marks,
}

/// One kind of token mark: its TTL, its byte budget and its count per tenant.
struct Marks {
    ttl: Duration,
    bytes: usize,
    tenant_entries: usize,
}

/// The names of one kind's settings and their defaults.
struct MarkVars {
    ttl: &'static str,
    ttl_default: Duration,
    ttl_max: Duration,
    bytes: &'static str,
    bytes_default: usize,
    entries: &'static str,
    entries_default: usize,
}

/// A TTL in milliseconds (0 to `max`), a byte budget (64 KiB to 1 GiB) and a count per tenant (1
/// to what the budget holds, by default the smaller of `entries_default` and that).
fn marks(get: &impl Fn(&str) -> Option<String>, v: &MarkVars) -> Result<Marks, ConfigError> {
    let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let ttl = number(get, v.ttl, millis(v.ttl_default), 0, millis(v.ttl_max))?;
    let bytes = usize_of(
        number(get, v.bytes, wide(v.bytes_default), 1 << 16, 1 << 30)?,
        v.bytes,
    )?;
    let held = bytes / zn_auth::UNKNOWN_ENTRY_BYTES;
    let tenant_entries = usize_of(
        number(
            get,
            v.entries,
            wide(v.entries_default.min(held)),
            1,
            wide(held),
        )?,
        v.entries,
    )?;
    Ok(Marks {
        ttl: Duration::from_millis(ttl),
        bytes,
        tenant_entries,
    })
}

/// `ZN_AUTH_UNKNOWN_TTL_MS`, `ZN_AUTH_UNKNOWN_BYTES`, `ZN_AUTH_UNKNOWN_TENANT_ENTRIES`,
/// `ZN_AUTH_UNKNOWN_PER_MINUTE`, `ZN_AUTH_UNKNOWN_NETWORKS`, `ZN_AUTH_LIVE_TTL_MS`,
/// `ZN_AUTH_LIVE_BYTES` and `ZN_AUTH_LIVE_TENANT_ENTRIES` over the defaults `d` ([`Config::auth`]).
fn unknown_tokens(
    get: &impl Fn(&str) -> Option<String>,
    d: &AuthConfig,
) -> Result<UnknownTokens, ConfigError> {
    let unknown = marks(
        get,
        &MarkVars {
            ttl: "ZN_AUTH_UNKNOWN_TTL_MS",
            ttl_default: d.unknown_cache_ttl,
            ttl_max: zn_auth::UNKNOWN_CACHE_TTL_MAX,
            bytes: "ZN_AUTH_UNKNOWN_BYTES",
            bytes_default: d.unknown_cache_bytes,
            entries: "ZN_AUTH_UNKNOWN_TENANT_ENTRIES",
            entries_default: d.unknown_cache_tenant_capacity,
        },
    )?;
    let live = marks(
        get,
        &MarkVars {
            ttl: "ZN_AUTH_LIVE_TTL_MS",
            ttl_default: d.live_cache_ttl,
            ttl_max: zn_auth::LIVE_CACHE_TTL_MAX,
            bytes: "ZN_AUTH_LIVE_BYTES",
            bytes_default: d.live_cache_bytes,
            entries: "ZN_AUTH_LIVE_TENANT_ENTRIES",
            entries_default: d.live_cache_tenant_capacity,
        },
    )?;
    let per_minute = u32::try_from(number(
        get,
        "ZN_AUTH_UNKNOWN_PER_MINUTE",
        u64::from(d.unknown_per_network.burst),
        1,
        60_000,
    )?)
    .map_err(|_| err("ZN_AUTH_UNKNOWN_PER_MINUTE", "too large"))?;
    let networks = usize_of(
        number(
            get,
            "ZN_AUTH_UNKNOWN_NETWORKS",
            wide(d.unknown_networks),
            4,
            1_000_000,
        )?,
        "ZN_AUTH_UNKNOWN_NETWORKS",
    )?;
    Ok(UnknownTokens {
        unknown,
        per_network: zn_auth::Rate {
            burst: per_minute,
            per: Duration::from_mins(1),
        },
        networks,
        live,
    })
}

/// The bounds of both listeners and the request slots (docs/decisions.md 8 "Listener limits"): protection
/// settings, never caps on data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listeners {
    /// `ZN_HEADER_READ_TIMEOUT_MS` (10,000, 100 to 600,000): how long a request head may take to
    /// arrive, from a connection's start or from the first byte of a kept-alive connection's next
    /// head; then the connection is closed without an answer. Both listeners.
    pub header_read: Duration,
    /// `ZN_IDLE_TIMEOUT_MS` (75,000, 100 to 3,600,000): how long a kept-alive connection may wait
    /// for its next request to begin. Both listeners; keep it above the idle timeout of a proxy in
    /// front.
    pub idle: Duration,
    /// `ZN_MAX_CONNECTIONS` (4,096, 1 to 1,000,000): connections the API listener keeps open at
    /// once; beyond them new ones wait in the listen backlog. Also the request slots in all (an
    /// HTTP/1.1 connection carries one request at a time). Keep the open-file limit above it plus
    /// the database connections.
    pub connections: u32,
    /// `ZN_METRICS_MAX_CONNECTIONS` (16, 1 to 1,024): connections the operator listener keeps open.
    pub metrics_connections: u32,
    /// `ZN_IN_FLIGHT_PER_TENANT` (a quarter of `ZN_MAX_CONNECTIONS`, at least 1; 1 to
    /// `ZN_MAX_CONNECTIONS`): record requests of one tenant in flight at once; one more answers
    /// `503 ZN-H441` (`crate::inflight`).
    pub in_flight_per_tenant: u32,
    /// `ZN_WRITE_TIMEOUT_MS` (30,000, 100 to 3,600,000): how long a blocked write to a client may
    /// take to move `ZN_WRITE_MIN_BYTES` before the connection is closed. Both listeners.
    pub write: Duration,
    /// `ZN_WRITE_MIN_BYTES` (16,384, 1 to 16,777,216): the bytes a client must take within each
    /// `ZN_WRITE_TIMEOUT_MS` once a write to it blocks, so a reader that takes a byte now and then
    /// is closed like one that stopped. Both listeners.
    pub write_min_bytes: u64,
    /// `ZN_MAX_HEAD_BYTES` (65,536, 8,192 to 1,048,576): the largest request head; a larger one is
    /// answered `431`. Both listeners.
    pub head_bytes: u32,
    /// `ZN_MAX_HEADERS` (100, 1 to 1,000): the most header fields of a request head; more are
    /// answered `431`. Both listeners.
    pub headers: u32,
    /// `ZN_SHUTDOWN_GRACE_MS` (15,000, 0 to 600,000): how long the API listener's connections may
    /// take to finish their request in flight after the shutdown signal; the ones left are dropped.
    /// Blocking work still running then has what is left of it, at least 1 s
    /// ([`crate::stop::Ended::close`]). The job worker has its own bound: `ZN_JOBS_GRACE`, then the time
    /// to record and give back its jobs.
    pub grace: Duration,
}

impl Default for Listeners {
    fn default() -> Self {
        let api = crate::listener::Limits::api();
        Self {
            header_read: api.header_read,
            idle: api.idle,
            connections: api.connections,
            metrics_connections: crate::listener::OPERATOR_CONNECTIONS,
            in_flight_per_tenant: crate::inflight::InFlightLimits::quarter(api.connections)
                .per_tenant,
            write: api.write,
            write_min_bytes: api.write_min_bytes,
            head_bytes: api.head_bytes,
            headers: api.headers,
            grace: api.grace,
        }
    }
}

impl Listeners {
    /// The API listener's limits.
    #[must_use]
    pub fn api(&self) -> crate::listener::Limits {
        crate::listener::Limits {
            header_read: self.header_read,
            idle: self.idle,
            connections: self.connections,
            write: self.write,
            write_min_bytes: self.write_min_bytes,
            head_bytes: self.head_bytes,
            headers: self.headers,
            grace: self.grace,
        }
    }

    /// The operator listener's limits.
    #[must_use]
    pub fn operator(&self) -> crate::listener::Limits {
        crate::listener::Limits {
            connections: self.metrics_connections,
            ..self.api()
        }
    }

    /// The request slots.
    #[must_use]
    pub fn in_flight(&self) -> crate::inflight::InFlightLimits {
        crate::inflight::InFlightLimits {
            total: self.connections,
            per_tenant: self.in_flight_per_tenant,
        }
    }
}

/// `ZN_HEADER_READ_TIMEOUT_MS`, `ZN_IDLE_TIMEOUT_MS`, `ZN_MAX_CONNECTIONS`,
/// `ZN_METRICS_MAX_CONNECTIONS`, `ZN_IN_FLIGHT_PER_TENANT`, `ZN_WRITE_TIMEOUT_MS`,
/// `ZN_WRITE_MIN_BYTES`, `ZN_MAX_HEAD_BYTES`, `ZN_MAX_HEADERS` and `ZN_SHUTDOWN_GRACE_MS`
/// ([`Config::listeners`]).
fn listeners(get: &impl Fn(&str) -> Option<String>) -> Result<Listeners, ConfigError> {
    let d = Listeners::default();
    let millis = |var: &'static str, default: Duration, max: u64| {
        number(get, var, wide_ms(default), 100, max).map(Duration::from_millis)
    };
    let grace = number(get, "ZN_SHUTDOWN_GRACE_MS", wide_ms(d.grace), 0, 600_000)
        .map(Duration::from_millis)?;
    let count = |var: &'static str, default: u32, min: u32, max: u32| {
        number(get, var, u64::from(default), u64::from(min), u64::from(max))
            .and_then(|n| u32::try_from(n).map_err(|_| err(var, "too large")))
    };
    let connections = count("ZN_MAX_CONNECTIONS", d.connections, 1, 1_000_000)?;
    let share = crate::inflight::InFlightLimits::quarter(connections).per_tenant;
    Ok(Listeners {
        header_read: millis("ZN_HEADER_READ_TIMEOUT_MS", d.header_read, 600_000)?,
        idle: millis("ZN_IDLE_TIMEOUT_MS", d.idle, MAX_TIMEOUT_MS)?,
        connections,
        metrics_connections: count("ZN_METRICS_MAX_CONNECTIONS", d.metrics_connections, 1, 1024)?,
        in_flight_per_tenant: count("ZN_IN_FLIGHT_PER_TENANT", share, 1, connections)?,
        write: millis("ZN_WRITE_TIMEOUT_MS", d.write, MAX_TIMEOUT_MS)?,
        write_min_bytes: number(get, "ZN_WRITE_MIN_BYTES", d.write_min_bytes, 1, 1 << 24)?,
        head_bytes: count(
            "ZN_MAX_HEAD_BYTES",
            d.head_bytes,
            crate::listener::MIN_HEAD_BYTES,
            1 << 20,
        )?,
        headers: count("ZN_MAX_HEADERS", d.headers, 1, 1000)?,
        grace,
    })
}

/// `d` in whole milliseconds (the defaults are far below `u64::MAX` of them).
fn wide_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

// ── Runtime cache by memory | RT-1 ──

/// The most `ZN_LOGIC_MEMORY` may be: 1 TiB.
const MAX_LOGIC_MEMORY: u64 = 1 << 40;
/// The most `ZN_LOGIC_THREADS` may be, whatever the budget holds.
const MAX_LOGIC_THREADS: u64 = 1024;
/// `ZN_LOGIC_IDLE_MS`: 1 s to one day.
const LOGIC_IDLE_MS: (u64, u64) = (1_000, 86_400_000);

/// `ZN_LOGIC_MEMORY`, `ZN_LOGIC_THREADS`, `ZN_LOGIC_MEMORY_PER_TENANT` and `ZN_LOGIC_IDLE_MS`
/// over the defaults of [`PoolConfig`] (docs/decisions.md 2.1 "Runtime cache by memory"). The
/// threads are at most what the budget holds with one runtime at its limit running on each, and
/// the tenant share between one runtime's limit and the budget, so the result passes
/// [`PoolConfig::validate`].
fn runtime_cache(get: &impl Fn(&str) -> Option<String>) -> Result<PoolConfig, ConfigError> {
    let d = PoolConfig::default();
    let one = wide(d.limits.memory_bytes);
    let memory = usize_of(
        number(
            get,
            "ZN_LOGIC_MEMORY",
            wide(d.memory_budget),
            one,
            MAX_LOGIC_MEMORY,
        )?,
        "ZN_LOGIC_MEMORY",
    )?;
    let most = wide(PoolConfig::most_threads(memory, &d.limits)).min(MAX_LOGIC_THREADS);
    let cores = PoolConfig::threads_for(PoolConfig::cores(), memory, &d.limits);
    let threads = usize_of(
        number(get, "ZN_LOGIC_THREADS", wide(cores).min(most), 1, most)?,
        "ZN_LOGIC_THREADS",
    )?;
    let tenant_memory = usize_of(
        number(
            get,
            "ZN_LOGIC_MEMORY_PER_TENANT",
            wide(PoolConfig::tenant_share(memory, &d.limits)),
            one,
            wide(memory),
        )?,
        "ZN_LOGIC_MEMORY_PER_TENANT",
    )?;
    let idle = number(
        get,
        "ZN_LOGIC_IDLE_MS",
        u64::try_from(d.idle.as_millis()).unwrap_or(LOGIC_IDLE_MS.1),
        LOGIC_IDLE_MS.0,
        LOGIC_IDLE_MS.1,
    )?;
    Ok(PoolConfig {
        threads,
        memory_budget: memory,
        tenant_memory,
        idle: Duration::from_millis(idle),
        ..d
    })
}

/// `ZN_ORDER_TERMS` or `ZN_GROUP_TERMS`: 1 to [`MAX_TERMS_SETTING`], `default` when unset.
fn terms(
    get: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    default: usize,
) -> Result<usize, ConfigError> {
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    usize_of(
        number(get, var, wide(default), 1, wide(MAX_TERMS_SETTING))?,
        var,
    )
}

/// `ZN_MIGRATE_ON_START`: `off` (the default; empty counts as unset) or `on`, else `ZN-H498`.
fn migrate_on_start(get: &impl Fn(&str) -> Option<String>) -> Result<bool, ConfigError> {
    match get("ZN_MIGRATE_ON_START").as_deref().map(str::trim) {
        None | Some("" | "off") => Ok(false),
        Some("on") => Ok(true),
        Some(_) => Err(err("ZN_MIGRATE_ON_START", "ZN-H498: expected on or off")),
    }
}

/// `ZN_ADMIN_DATABASE_URL`: optional, required with `ZN_MIGRATE_ON_START=on` (`ZN-H500`).
fn owner_url(get: &impl Fn(&str) -> Option<String>) -> Result<Option<OwnerUrl>, ConfigError> {
    match get("ZN_ADMIN_DATABASE_URL").filter(|v| !v.trim().is_empty()) {
        Some(url) => Ok(Some(OwnerUrl(url))),
        None if migrate_on_start(get)? => Err(err(
            "ZN_ADMIN_DATABASE_URL",
            "ZN-H500: is required with ZN_MIGRATE_ON_START=on (the start migrates as the owner)",
        )),
        None => Ok(None),
    }
}

/// `ZN_SCHEMA_CHECK_MAX_MS`: 1,000 to 600,000, 30,000 when unset, else `ZN-H501`.
fn schema_check_max(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_SCHEMA_CHECK_MAX_MS", 30_000, 1_000, 600_000)
        .map(Duration::from_millis)
        .map_err(|e| err(e.var, format!("ZN-H501: {}", e.reason)))
}

/// The database owner's connection string (`ZN_ADMIN_DATABASE_URL`): never printed, by `Debug`
/// either (it may hold a password; CLAUDE.md rule 11).
#[derive(Clone, PartialEq, Eq)]
pub struct OwnerUrl(String);

impl OwnerUrl {
    /// The connection string, for the one call that connects with it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for OwnerUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OwnerUrl(<set>)")
    }
}

/// `ZN_REQUEST_TIMEOUT_MS`: 100 to 600,000, 10,000 when unset.
fn request_timeout(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_REQUEST_TIMEOUT_MS", 10_000, 100, 600_000).map(Duration::from_millis)
}

/// `ZN_HOLDS_REFRESH_MS`: 1,000 to 600,000, 5,000 when unset, else `ZN-H504`.
fn holds_refresh(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_HOLDS_REFRESH_MS", 5_000, 1_000, 600_000)
        .map(Duration::from_millis)
        .map_err(|e| err(e.var, format!("ZN-H504: {}", e.reason)))
}

/// `ZN_TENANT_REFRESH_MS`: 100 to 600,000, 2,000 when unset, else `ZN-H506`.
fn tenant_refresh(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_TENANT_REFRESH_MS", 2_000, 100, 600_000)
        .map(Duration::from_millis)
        .map_err(|e| err(e.var, format!("ZN-H506: {}", e.reason)))
}

/// The longest `ZN_TENANT_CACHE_SECONDS`. The host change log keeps its rows twice as long
/// (`zn_sql::control::changes::CHANGES_KEPT_SECONDS`, a test ties them), so a process that could not
/// read the log for longer has refreshed every host it cached before a change through its TTL.
pub const MAX_TENANT_CACHE_SECONDS: u64 = 3_600;

/// The stored secrets' settings ([`zn_secret::Settings::from_vars`]); a setting out of range is
/// `ZN-H430` naming it, with `ZN-G856` and the reason.
fn secrets(get: &impl Fn(&str) -> Option<String>) -> Result<zn_secret::Settings, ConfigError> {
    zn_secret::Settings::from_vars(get).map_err(|e| match e {
        zn_secret::SecretError::Setting { var, reason } => err(var, format!("ZN-G856: {reason}")),
        other => err("ZN_KEY_FILE", other.to_string()),
    })
}

/// `ZN_FILTER_NODES` (200, 1 to 10,000), `ZN_FILTER_VALUES` (5,000, 1 to 30,000) and
/// `ZN_FILTER_LIST_VALUES` (1,000, 1 to `ZN_FILTER_VALUES`): the caller filter limits.
fn filter_limits(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<zn_engine::compile::FilterLimits, ConfigError> {
    use zn_engine::compile::{FilterLimits, MAX_FILTER_NODES_SETTING, MAX_FILTER_VALUES_SETTING};
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let d = FilterLimits::DEFAULT;
    let read = |var: &'static str, default: usize, max: usize| {
        usize_of(number(get, var, wide(default), 1, wide(max))?, var)
    };
    let nodes = read("ZN_FILTER_NODES", d.nodes, MAX_FILTER_NODES_SETTING)?;
    let values = read("ZN_FILTER_VALUES", d.values, MAX_FILTER_VALUES_SETTING)?;
    let list_values = read(
        "ZN_FILTER_LIST_VALUES",
        d.list_values.min(values),
        MAX_FILTER_VALUES_SETTING,
    )?;
    if list_values > values {
        return Err(err(
            "ZN_FILTER_LIST_VALUES",
            format!("must be at most ZN_FILTER_VALUES ({values})"),
        ));
    }
    Ok(FilterLimits {
        nodes,
        list_values,
        values,
    })
}

/// `ZN_TRUSTED_PROXIES` ([`Config::trusted_proxies`]): nobody when unset or blank.
fn trusted_proxies(get: &impl Fn(&str) -> Option<String>) -> Result<TrustedProxies, ConfigError> {
    get("ZN_TRUSTED_PROXIES").map_or_else(
        || Ok(TrustedProxies::default()),
        |v| TrustedProxies::parse(&v).map_err(|e| err("ZN_TRUSTED_PROXIES", e)),
    )
}

/// `ZN_PARTITIONS_AHEAD` ([`Config::partitions_ahead`]); its `ZN-M150` inside `ZN-H430`.
fn partitions_ahead(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<zn_sql::partition::Ahead, ConfigError> {
    use zn_sql::partition::Ahead;
    Ahead::from_vars(get).map_err(|e| err(Ahead::VAR, e.to_string()))
}

/// `ZN_PARTITION_CHECK_MS` ([`Config::partition_check`]); its `ZN-M159` inside `ZN-H430`.
fn partition_check(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<zn_sql::partition::CheckEvery, ConfigError> {
    use zn_sql::partition::CheckEvery;
    CheckEvery::from_vars(get).map_err(|e| err(CheckEvery::VAR, e.to_string()))
}

/// `ZN_LISTEN` ([`Config::listen`]), `127.0.0.1:8080` when unset.
fn listen_addr(get: &impl Fn(&str) -> Option<String>) -> Result<SocketAddr, ConfigError> {
    get("ZN_LISTEN")
        .unwrap_or_else(|| "127.0.0.1:8080".to_owned())
        .parse()
        .map_err(|_| {
            err(
                "ZN_LISTEN",
                "expected an address and port, e.g. 127.0.0.1:8080",
            )
        })
}

/// `ZN_PARTITION_STATEMENT_MS` ([`Config::partition_statement`]); its `ZN-M156` inside `ZN-H430`.
fn partition_statement(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<zn_sql::partition::StatementLimit, ConfigError> {
    use zn_sql::partition::StatementLimit;
    StatementLimit::from_vars(get).map_err(|e| err(StatementLimit::VAR, e.to_string()))
}

/// `ZN_SUSPENDED_REFRESH_MS`: 100 to 600,000, 2,000 when unset, else `ZN-H511`.
fn suspended_refresh(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_SUSPENDED_REFRESH_MS", 2_000, 100, 600_000)
        .map(Duration::from_millis)
        .map_err(|e| err(e.var, format!("ZN-H511: {}", e.reason)))
}

/// `ZN_READY_CACHE_MS`: 100 to 60,000, 1,000 when unset, else `ZN-H513`.
fn ready_cache(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    number(get, "ZN_READY_CACHE_MS", 1_000, 100, 60_000)
        .map(Duration::from_millis)
        .map_err(|e| err(e.var, format!("ZN-H513: {}", e.reason)))
}

/// `ZN_SUSPENDED_READ_MS`: 100 to 600,000, 5,000 when unset, and below what keeps one failed read
/// from making the view stale ([`read_fits`]), else `ZN-H514`.
fn suspended_read(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    const VAR: &str = "ZN_SUSPENDED_READ_MS";
    let read = number(get, VAR, 5_000, 100, 600_000)
        .map_err(|e| err(e.var, format!("ZN-H514: {}", e.reason)))?;
    let refresh = suspended_refresh(get)?;
    let refresh_ms = u64::try_from(refresh.as_millis()).unwrap_or(u64::MAX);
    if !read_fits(read, refresh_ms) {
        return Err(err(
            VAR,
            format!(
                "ZN-H514: {read} ms is not below 10.8 times ZN_SUSPENDED_REFRESH_MS ({refresh_ms} \
                 ms): the longest pause (1.2 times the refresh) plus one read that times out must \
                 stay within {} refresh intervals, or a single failed read makes the view stale \
                 (readiness down, module jobs stopped); lower it or raise the refresh",
                crate::holds::STALE_INTERVALS
            ),
        ));
    }
    Ok(Duration::from_millis(read))
}

/// Whether a read deadline of `read_ms` fits a refresh of `refresh_ms`: a view is stale when its
/// last read failed and it is older than [`crate::holds::STALE_INTERVALS`] intervals, and one failed
/// read ages it by the longest pause (1.2 intervals, the jitter's fifth) plus the read, so the read
/// must be below `(STALE_INTERVALS - 1.2) x refresh` (10.8 times it, 21,600 ms at the default
/// 2,000), compared in fifths so no rounding moves the bound.
fn read_fits(read_ms: u64, refresh_ms: u64) -> bool {
    let fifths = u64::from(crate::holds::STALE_INTERVALS) * 5 - 6;
    read_ms.saturating_mul(5) < refresh_ms.saturating_mul(fifths)
}

// ── The readiness ping deadline | review 2026-12-19 ──

/// `ZN_READY_PING_MS`: 100 to 600,000; when unset `ZN_DB_POINT_STATEMENT_TIMEOUT_MS` plus 1,000
/// (at most 600,000); else `ZN-H515`.
fn ready_ping(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    let point = number(
        get,
        "ZN_DB_POINT_STATEMENT_TIMEOUT_MS",
        2000,
        1,
        MAX_TIMEOUT_MS,
    )?;
    let default = point.saturating_add(1_000).min(600_000);
    number(get, "ZN_READY_PING_MS", default, 100, 600_000)
        .map(Duration::from_millis)
        .map_err(|e| err(e.var, format!("ZN-H515: {}", e.reason)))
}

/// `ZN_JOBS_METRIC_KINDS` (1 to [`zn_jobs::MAX_METRIC_KINDS`]), `ZN_JOBS_DEPTH_MS` (1,000 to
/// 3,600,000) and `ZN_JOBS_DEPTH_CAP` (1 to `zn_sql::across::MAX_DEPTH_CAP`).
fn jobs_metrics(get: &impl Fn(&str) -> Option<String>) -> Result<JobMetrics, ConfigError> {
    let kinds = number(
        get,
        "ZN_JOBS_METRIC_KINDS",
        u64::from(zn_jobs::DEFAULT_METRIC_KINDS),
        1,
        u64::from(zn_jobs::MAX_METRIC_KINDS),
    )?;
    let every = number(get, "ZN_JOBS_DEPTH_MS", 15_000, 1_000, 3_600_000)?;
    let cap = number(
        get,
        "ZN_JOBS_DEPTH_CAP",
        10_000,
        1,
        u64::from(zn_sql::across::MAX_DEPTH_CAP),
    )?;
    Ok(JobMetrics {
        kinds: u32::try_from(kinds).map_err(|_| err("ZN_JOBS_METRIC_KINDS", "too large"))?,
        depth_every: Duration::from_millis(every),
        depth_cap: u32::try_from(cap).map_err(|_| err("ZN_JOBS_DEPTH_CAP", "too large"))?,
    })
}

/// What the job metrics label and how the queue depth is read (docs/decisions.md 8 "Job and
/// sandbox metrics").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobMetrics {
    /// `ZN_JOBS_METRIC_KINDS` (32, 1 to [`zn_jobs::MAX_METRIC_KINDS`] 64): job kinds labelled by
    /// name; the rest count as `other`.
    pub kinds: u32,
    /// `ZN_JOBS_DEPTH_MS` (15,000, 1,000 to 3,600,000): how often a process running jobs reads the
    /// queue depth across tenants (one statement on a reader, jittered).
    pub depth_every: Duration,
    /// `ZN_JOBS_DEPTH_CAP` (10,000, 1 to `zn_sql::across::MAX_DEPTH_CAP` 100,000): how far each
    /// count of that read goes, which bounds its cost.
    pub depth_cap: u32,
}

// ── the relaxed-column view (docs/decisions.md section 3 "A field made optional during a rolling
// deploy") ──

/// The relaxed-column view's settings: how long a run waits between recording the columns it makes
/// nullable and dropping their `NOT NULL` (G), and how often every server reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelaxedView {
    /// `ZN_RELAX_WAIT_MS` (30,000, 1,000 to 3,600,000, else `ZN-H536`): G, the wait of an install
    /// run (`zn migrate`) after its record of the relaxed columns committed, on the database's
    /// clock (at least the G the last run stored). A server trusts its view on a leased scanner only
    /// while the database starts the page before the view's read plus the lesser of this G and the
    /// stored one, less the range statement timeout and 1 s ([`Config::relax_reading`]). Above
    /// [`Config::relax_needed`] or refused (`ZN-H535`).
    pub wait: Duration,
    /// `ZN_RELAXED_REFRESH_MS` (2,000, 100 to 600,000, else `ZN-H537`): how often the relaxed
    /// columns are read again while serving (jittered by a fifth; each read within it, one statement
    /// while fewer than 10,000 columns are recorded).
    pub refresh: Duration,
}

impl RelaxedView {
    /// F: the oldest a view gets while its refreshes succeed ([`crate::relaxed::oldest`]: 3.2
    /// refreshes).
    #[must_use]
    pub fn oldest(&self) -> Duration {
        crate::relaxed::oldest(self.refresh)
    }
}

impl Config {
    /// The least G that keeps the trusted path the usual one: a view is trusted G less the range
    /// statement timeout (`ZN_DB_RANGE_STATEMENT_TIMEOUT_MS`) and the 1 s margin
    /// ([`crate::relaxed::MARGIN`]) after its read, so that must outlast F
    /// ([`RelaxedView::oldest`]), the oldest a view gets while its refreshes succeed. The
    /// scanner's connection wait no longer counts: the database checks the trust when the page
    /// starts, after every wait.
    #[must_use]
    pub fn relax_needed(&self) -> Duration {
        self.relaxed
            .oldest()
            .saturating_add(self.range_statement)
            .saturating_add(crate::relaxed::MARGIN)
    }

    /// How the relaxed columns are read: within a refresh, under this G and the range statement
    /// timeout ([`crate::relaxed::Reading`]).
    #[must_use]
    pub fn relax_reading(&self) -> crate::relaxed::Reading {
        crate::relaxed::Reading {
            deadline: self.relaxed.refresh,
            wait: self.relaxed.wait,
            statement: self.range_statement,
        }
    }

    /// `ZN-H535` unless G is above [`Config::relax_needed`].
    fn relax_fits(&self) -> Result<(), ConfigError> {
        let needed = self.relax_needed();
        if self.relaxed.wait > needed {
            return Ok(());
        }
        Err(err(
            "ZN_RELAX_WAIT_MS",
            format!(
                "ZN-H535: {} ms is not above {} ms: 3.2 times ZN_RELAXED_REFRESH_MS ({} ms), \
                 ZN_DB_RANGE_STATEMENT_TIMEOUT_MS ({} ms) and 1,000 ms",
                self.relaxed.wait.as_millis(),
                needed.as_millis(),
                self.relaxed.refresh.as_millis(),
                self.range_statement.as_millis()
            ),
        ))
    }

    /// `ZN-H430` naming `ZN_BLOCKING_THREADS` when a filestore's file steps could take more than
    /// half the blocking pool. Every blocking file step, each touch of an upload's spool file included,
    /// holds one of these permits while it has a thread, and steps stuck on a stalled disk keep
    /// theirs, so the steps alone bound the threads file work can hold; an upload slot holds none
    /// between its steps, so uploads do not count.
    fn blocking_fits(&self) -> Result<(), ConfigError> {
        if self.files.store.is_none() {
            return Ok(());
        }
        let files = u64::from(self.files.store_steps);
        let threads = u64::try_from(self.blocking_threads).unwrap_or(u64::MAX);
        if files.saturating_mul(2) <= threads {
            return Ok(());
        }
        Err(err(
            "ZN_BLOCKING_THREADS",
            format!(
                "{threads} is below twice ZN_FILES_STORE_STEPS ({files}): file work must never hold \
                 more than half the blocking pool"
            ),
        ))
    }
}

/// `ZN_RELAX_WAIT_MS` (1,000 to 3,600,000, 30,000 when unset, else `ZN-H536`) and
/// `ZN_RELAXED_REFRESH_MS` (100 to 600,000, 2,000 when unset, else `ZN-H537`).
fn relaxed_view(get: &impl Fn(&str) -> Option<String>) -> Result<RelaxedView, ConfigError> {
    let default = u64::try_from(zn_install::RELAX_WAIT.as_millis()).unwrap_or(30_000);
    let wait = number(get, "ZN_RELAX_WAIT_MS", default, 1_000, 3_600_000)
        .map_err(|e| err(e.var, format!("ZN-H536: {}", e.reason)))?;
    let refresh = number(get, "ZN_RELAXED_REFRESH_MS", 2_000, 100, 600_000)
        .map_err(|e| err(e.var, format!("ZN-H537: {}", e.reason)))?;
    Ok(RelaxedView {
        wait: Duration::from_millis(wait),
        refresh: Duration::from_millis(refresh),
    })
}

/// `ZN_AUDIT_ROLE` (`zn_audit` by default): the owner of the writer definers, never one of `others`
/// (the application, control and across roles), since each of those would then write records or
/// tenants without a writer (docs/decisions.md 7.7 "Writer definers").
fn audit_role(
    get: &impl Fn(&str) -> Option<String>,
    others: [&AppRole; 3],
) -> Result<AppRole, ConfigError> {
    let var = "ZN_AUDIT_ROLE";
    let name = get(var).unwrap_or_else(|| zn_sql::audit_role::DEFAULT_AUDIT_ROLE.to_owned());
    let role = Ident::new(&name)
        .map_err(|e| err(var, e.to_string()))
        .and_then(|i| AppRole::new(i).map_err(|e| err(var, e.to_string())))?;
    if others.contains(&&role) {
        return Err(err(
            var,
            "must differ from ZN_APP_ROLE, ZN_CONTROL_ROLE and ZN_ACROSS_ROLE: it alone owns the \
             writers",
        ));
    }
    Ok(role)
}

// ── The breached-password list | decisions 7.9 ──

/// The breached list's settings.
struct BreachedList {
    file: zn_auth::BreachedFile,
    timeout: Duration,
    max_bytes: u64,
    max_shards: usize,
}

/// `ZN_BREACHED_FILE` (`off` or a path; an empty value is refused with `ZN-A623`, and unset reads
/// as `Off` here, which [`crate::serve`] refuses through [`Config::breached_choice`]),
/// `ZN_BREACHED_TIMEOUT_MS`, `ZN_BREACHED_MAX_BYTES` and `ZN_BREACHED_MAX_SHARDS` over the
/// defaults `d` ([`Config::auth`]). [`AuthConfig::default`]'s `Off` serves tests and embedding
/// only; a deployment chooses (docs/decisions.md 7.9 "As built, PR 1").
fn breached_list(
    get: &impl Fn(&str) -> Option<String>,
    d: &AuthConfig,
) -> Result<BreachedList, ConfigError> {
    let var = "ZN_BREACHED_FILE";
    let file = match get(var).map(|v| v.trim().to_owned()) {
        None => zn_auth::BreachedFile::Off,
        Some(v) if v == "off" => zn_auth::BreachedFile::Off,
        Some(v) if v.is_empty() => {
            return Err(err(var, format!("ZN-A623: expected {BREACHED_CHOICES}")));
        }
        Some(v) => zn_auth::BreachedFile::Path(PathBuf::from(v)),
    };
    let (timeout, max_bytes, max_shards) = breached_bounds(get, d)?;
    Ok(BreachedList {
        file,
        timeout,
        max_bytes,
        max_shards,
    })
}

/// `ZN_BREACHED_TIMEOUT_MS`, `ZN_BREACHED_MAX_BYTES` and `ZN_BREACHED_MAX_SHARDS` over the defaults
/// `d`: the breached list's settings other than its file.
fn breached_bounds(
    get: &impl Fn(&str) -> Option<String>,
    d: &AuthConfig,
) -> Result<(Duration, u64, usize), ConfigError> {
    let timeout = number(
        get,
        "ZN_BREACHED_TIMEOUT_MS",
        wide_ms(d.breached_timeout),
        wide_ms(zn_auth::BREACHED_TIMEOUT_MIN),
        wide_ms(zn_auth::BREACHED_TIMEOUT_MAX),
    )?;
    let max_bytes = number(
        get,
        "ZN_BREACHED_MAX_BYTES",
        d.breached_max_bytes,
        zn_auth::BREACHED_BYTES_MIN,
        zn_auth::BREACHED_BYTES_MAX,
    )?;
    let max_shards = usize_of(
        number(
            get,
            "ZN_BREACHED_MAX_SHARDS",
            wide(d.breached_max_shards),
            1,
            wide(zn_auth::BREACHED_SHARDS_MAX),
        )?,
        "ZN_BREACHED_MAX_SHARDS",
    )?;
    Ok((Duration::from_millis(timeout), max_bytes, max_shards))
}

/// The breached list's file limits (`ZN_BREACHED_MAX_BYTES`, `ZN_BREACHED_MAX_SHARDS`) from `get`,
/// read like the server reads them: `zn passwords check` holds a file to the limits the server
/// would. `ZN_BREACHED_FILE` is not read: the command names its file itself.
///
/// # Errors
/// `ZN-H430` naming the first bad variable of the breached list's settings.
pub fn breached_limits(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<zn_auth::breached::Settings, ConfigError> {
    let (_, max_bytes, max_shards) = breached_bounds(get, &AuthConfig::default())?;
    Ok(zn_auth::breached::Settings {
        max_bytes,
        max_shards,
    })
}

/// What `ZN_BREACHED_FILE` accepts, in its `ZN-A623` refusals.
const BREACHED_CHOICES: &str = "the path of a breached list file built with zn passwords build, \
     or off to run without the check on purpose";

impl Config {
    /// The start's breached-list choice: [`crate::serve`] calls it before any database work, so a
    /// deployment names a list or says `off` on purpose, while the other commands reading these
    /// settings and the tests do not need it (docs/decisions.md 7.9 "As built, PR 1").
    ///
    /// # Errors
    /// `ZN-A623` inside `ZN-H430` naming `ZN_BREACHED_FILE` when it was not set.
    pub fn breached_choice(&self) -> Result<(), ConfigError> {
        if self.breached_chosen {
            Ok(())
        } else {
            Err(err(
                "ZN_BREACHED_FILE",
                format!("ZN-A623: not set: expected {BREACHED_CHOICES}"),
            ))
        }
    }
}

// ── the filestore | docs/decisions.md 7.8 ──

/// The filestore's settings ([`zn_files::Settings::from_vars`]); a setting out of range is
/// `ZN-H430` naming it, with `ZN-F245` and the reason.
fn files(get: &impl Fn(&str) -> Option<String>) -> Result<zn_files::Settings, ConfigError> {
    zn_files::Settings::from_vars(get).map_err(|e| match e {
        zn_files::FilesError::Setting { var, reason } => err(var, format!("ZN-F245: {reason}")),
        other => err("ZN_FILES_STORE", other.to_string()),
    })
}

/// The audit log's limits (docs/decisions.md 7.7 "Limits", rule 18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AuditSettings {
    /// `ZN_AUDIT_BODY_BYTES` (131,072, 1,024 to 1,048,576, else `ZN-A560`): the largest audit record
    /// an admin action may write; a larger one refuses the action, never truncated.
    pub body: zn_sql::audit::BodyLimit,
    /// `ZN_AUDIT_VERIFY_PAGE` (10,000, 100 to 100,000, else `ZN-A566`): how many records one
    /// statement of `zn audit verify` reads; the walk pages to the end of every chain.
    pub verify_page: zn_sql::audit::VerifyPage,
    /// `ZN_AUDIT_VERIFY_STATEMENT_MS` (60,000, 1,000 to 3,600,000, else `ZN-A567`): the statement
    /// timeout of each page of `zn audit verify`.
    pub verify_statement: zn_sql::audit::VerifyStatement,
}

/// [`AuditSettings`], each through its own parser; its `ZN-A560`, `ZN-A566` or `ZN-A567` inside
/// `ZN-H430`.
fn audit_settings(get: &impl Fn(&str) -> Option<String>) -> Result<AuditSettings, ConfigError> {
    use zn_sql::audit::{BodyLimit, VerifyPage, VerifyStatement};
    let named = |var: &'static str| move |e: zn_sql::audit::AuditError| err(var, e.to_string());
    Ok(AuditSettings {
        body: BodyLimit::from_vars(get).map_err(named(BodyLimit::VAR))?,
        verify_page: VerifyPage::from_vars(get).map_err(named(VerifyPage::VAR))?,
        verify_statement: VerifyStatement::from_vars(get).map_err(named(VerifyStatement::VAR))?,
    })
}

// ── Compiling module logic | docs/decisions.md 2.1 "Compiling has bounds" ──

/// `ZN_LOGIC_COMPILE_MS`, `ZN_LOGIC_COMPILE_SLOTS` and `ZN_LOGIC_COMPILE_BYTES` over
/// [`zn_runtime::CompileLimits::DEFAULT`].
pub(crate) fn compile_settings(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<zn_runtime::CompileLimits, ConfigError> {
    use zn_runtime::CompileLimits as L;
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let time = number(
        get,
        "ZN_LOGIC_COMPILE_MS",
        ms(L::DEFAULT.time),
        ms(L::MIN_TIME),
        ms(L::MAX_TIME),
    )?;
    let slots = number(
        get,
        "ZN_LOGIC_COMPILE_SLOTS",
        u64::from(L::DEFAULT.slots),
        1,
        u64::from(L::MAX_SLOTS),
    )?;
    let bytes = number(
        get,
        "ZN_LOGIC_COMPILE_BYTES",
        wide(L::DEFAULT.bytes),
        wide(L::MIN_BYTES),
        wide(L::MAX_BYTES),
    )?;
    Ok(L {
        time: Duration::from_millis(time),
        slots: u32::try_from(slots).map_err(|_| err("ZN_LOGIC_COMPILE_SLOTS", "too large"))?,
        bytes: usize_of(bytes, "ZN_LOGIC_COMPILE_BYTES")?,
    })
}

/// `ZN_BODY_LIMIT_BYTES` (1 MiB, 1,024 to 64 MiB).
fn body_limit(get: &impl Fn(&str) -> Option<String>) -> Result<usize, ConfigError> {
    usize_of(
        number(get, "ZN_BODY_LIMIT_BYTES", 1 << 20, 1024, 64 << 20)?,
        "ZN_BODY_LIMIT_BYTES",
    )
}

/// `ZN_JOBS_BURY_PAGE`: 1 to [`zn_sql::queue::BURY_MAX`], [`zn_jobs::BURY_PAGE`] by default.
fn jobs_bury_page(get: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let max = u64::from(zn_sql::queue::BURY_MAX);
    let n = number(
        get,
        "ZN_JOBS_BURY_PAGE",
        u64::from(zn_jobs::BURY_PAGE),
        1,
        max,
    )?;
    u32::try_from(n).map_err(|_| err("ZN_JOBS_BURY_PAGE", "too large"))
}

/// `ZN_JOBS_KEEP_DONE_H` and `ZN_JOBS_KEEP_DEAD_H` (hours, [`zn_jobs::MIN_KEEP`] to
/// [`zn_jobs::MAX_KEEP`], a week and thirty days by default) and
/// `ZN_JOBS_SWEEP_PAGE` ([`zn_jobs::MIN_SWEEP_PAGE`] to [`zn_jobs::MAX_SWEEP_PAGE`],
/// [`zn_jobs::SWEEP_PAGE`] by default).
fn jobs_sweep(get: &impl Fn(&str) -> Option<String>) -> Result<zn_jobs::SweepConfig, ConfigError> {
    let hours = |d: Duration| d.as_secs() / 3600;
    let keep = |var: &'static str, default: Duration| {
        number(
            get,
            var,
            hours(default),
            hours(zn_jobs::MIN_KEEP),
            hours(zn_jobs::MAX_KEEP),
        )
        .map(|h| Duration::from_secs(h * 3600))
    };
    let page = number(
        get,
        "ZN_JOBS_SWEEP_PAGE",
        u64::from(zn_jobs::SWEEP_PAGE),
        u64::from(zn_jobs::MIN_SWEEP_PAGE),
        u64::from(zn_jobs::MAX_SWEEP_PAGE),
    )?;
    Ok(zn_jobs::SweepConfig {
        keep_done: keep("ZN_JOBS_KEEP_DONE_H", zn_jobs::KEEP_DONE)?,
        keep_dead: keep("ZN_JOBS_KEEP_DEAD_H", zn_jobs::KEEP_DEAD)?,
        page: u32::try_from(page).map_err(|_| err("ZN_JOBS_SWEEP_PAGE", "too large"))?,
    })
}

/// `ZN_JOBS_WRITERS`: 1 to 64, 2 by default.
fn jobs_writers(get: &impl Fn(&str) -> Option<String>) -> Result<usize, ConfigError> {
    let n = number(get, "ZN_JOBS_WRITERS", 2, 1, 64)?;
    usize_of(n, "ZN_JOBS_WRITERS")
}

/// `ZN_JOBS_PAYLOAD_BYTES`: [`zn_jobs::MIN_PAYLOAD_BYTES`] to [`zn_jobs::MAX_PAYLOAD_BYTES`],
/// [`zn_jobs::PAYLOAD_BYTES`] by default.
fn jobs_payload_bytes(get: &impl Fn(&str) -> Option<String>) -> Result<usize, ConfigError> {
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let n = number(
        get,
        "ZN_JOBS_PAYLOAD_BYTES",
        wide(zn_jobs::PAYLOAD_BYTES),
        wide(zn_jobs::MIN_PAYLOAD_BYTES),
        wide(zn_jobs::MAX_PAYLOAD_BYTES),
    )?;
    usize::try_from(n).map_err(|_| err("ZN_JOBS_PAYLOAD_BYTES", "too large"))
}

/// `ZN_AUTH_PASSWORD_SETS_PER_MINUTE` (30, 1 to 60,000: password sets per signed-in user, refilled
/// over a minute) and `ZN_AUTH_PASSWORD_SET_ACTORS` (10,000, 4 to 1,000,000: users with a bucket;
/// docs/decisions.md 7.9 "Password sets per user").
fn password_sets(
    get: &impl Fn(&str) -> Option<String>,
    d: &AuthConfig,
) -> Result<(zn_auth::Rate, usize), ConfigError> {
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let per_minute = u32::try_from(number(
        get,
        "ZN_AUTH_PASSWORD_SETS_PER_MINUTE",
        u64::from(d.password_sets_per_actor.burst),
        1,
        60_000,
    )?)
    .map_err(|_| err("ZN_AUTH_PASSWORD_SETS_PER_MINUTE", "too large"))?;
    let actors = usize_of(
        number(
            get,
            "ZN_AUTH_PASSWORD_SET_ACTORS",
            wide(d.password_set_actors),
            4,
            1_000_000,
        )?,
        "ZN_AUTH_PASSWORD_SET_ACTORS",
    )?;
    let rate = zn_auth::Rate {
        burst: per_minute,
        per: Duration::from_mins(1),
    };
    Ok((rate, actors))
}

/// `ZN_BLOCKING_THREADS`: 16 to 65,536, 512 by default (the runtime's own default). Both binaries
/// read it before they build their runtime.
///
/// # Errors
/// `ZN-H430` naming the variable when it is out of range.
pub fn blocking_threads(get: &impl Fn(&str) -> Option<String>) -> Result<usize, ConfigError> {
    usize_of(
        number(get, "ZN_BLOCKING_THREADS", 512, 16, 65_536)?,
        "ZN_BLOCKING_THREADS",
    )
}

/// The folders of `ZN_MODULE_PATH`, `:`-separated, empty parts left out.
fn module_paths(value: &str) -> Vec<PathBuf> {
    value
        .split(':')
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

/// `ZN_JOBS_UNHANDLED_GRACE_H`: 1 to [`zn_jobs::MAX_UNHANDLED_GRACE`] hours,
/// [`zn_jobs::UNHANDLED_GRACE`] by default (#598).
fn jobs_unhandled_grace(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    let hours = |d: Duration| d.as_secs() / 3600;
    number(
        get,
        "ZN_JOBS_UNHANDLED_GRACE_H",
        hours(zn_jobs::UNHANDLED_GRACE),
        1,
        hours(zn_jobs::MAX_UNHANDLED_GRACE),
    )
    .map(|h| Duration::from_secs(h * 3600))
}

// ── Writes per principal | docs/decisions.md 8 "Writes per principal" ──

/// The `ZN_WRITE*` settings, a job page's cost (`ZN_LOCK_CAP` rows) within the job lane's burst.
fn writes(
    get: &impl Fn(&str) -> Option<String>,
    lock_cap: u32,
) -> Result<crate::writes::WriteSettings, ConfigError> {
    let d = crate::writes::WriteSettings::default();
    let small = |var: &'static str, n: u64| u32::try_from(n).map_err(|_| err(var, "too large"));
    let count = |var: &'static str, n: u64| usize::try_from(n).map_err(|_| err(var, "too large"));
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let per_minute = number(
        get,
        "ZN_WRITES_PER_MINUTE",
        u64::from(d.allowance.per_minute),
        1,
        1_000_000,
    )?;
    let job_per_minute = number(
        get,
        "ZN_WRITE_JOB_PER_MINUTE",
        u64::from(d.allowance.job_per_minute),
        101,
        1_000_000,
    )?;
    let rows_per_unit = number(
        get,
        "ZN_WRITE_ROWS_PER_TOKEN",
        u64::from(d.rows_per_unit),
        1,
        1_000_000,
    )?;
    let principals = number(
        get,
        "ZN_WRITE_PRINCIPALS",
        wide(d.allowance.principals),
        4,
        1_000_000,
    )?;
    let staff = number(
        get,
        "ZN_WRITE_TENANT_STAFF",
        wide(d.allowance.tenant_staff).min(principals),
        4,
        principals,
    )?;
    let portal = number(
        get,
        "ZN_WRITE_TENANT_PORTAL",
        wide(d.allowance.tenant_portal).min(principals),
        4,
        principals,
    )?;
    let settings = crate::writes::WriteSettings {
        allowance: zn_auth::allowance::AllowanceSettings {
            per_minute: small("ZN_WRITES_PER_MINUTE", per_minute)?,
            job_per_minute: small("ZN_WRITE_JOB_PER_MINUTE", job_per_minute)?,
            principals: count("ZN_WRITE_PRINCIPALS", principals)?,
            tenant_staff: count("ZN_WRITE_TENANT_STAFF", staff)?,
            tenant_portal: count("ZN_WRITE_TENANT_PORTAL", portal)?,
        },
        rows_per_unit: small("ZN_WRITE_ROWS_PER_TOKEN", rows_per_unit)?,
        lock_cap,
    };
    // A page that could never be admitted would wait for ever.
    if settings.page_cost() > settings.allowance.job_per_minute {
        return Err(err(
            "ZN_WRITE_JOB_PER_MINUTE",
            format!(
                "below a job page's cost of {} tokens (one, and ZN_LOCK_CAP rows at \
                 ZN_WRITE_ROWS_PER_TOKEN)",
                settings.page_cost()
            ),
        ));
    }
    Ok(settings)
}

/// `ZN_CASCADE_INLINE`: 1 to `lock_cap` (`ZN_LOCK_CAP`) rows a delete's walk reads per page,
/// [`zn_logic::effects::REACH_PAGE`] by default, or `lock_cap` when that is lower.
fn cascade_inline(
    get: &impl Fn(&str) -> Option<String>,
    lock_cap: u32,
) -> Result<u32, ConfigError> {
    let most = u64::from(lock_cap);
    let default = u64::from(zn_logic::effects::REACH_PAGE).min(most);
    let n = number(get, "ZN_CASCADE_INLINE", default, 1, most)?;
    u32::try_from(n).map_err(|_| err("ZN_CASCADE_INLINE", "too large"))
}

// ── the longest skip of a barren tenant | jobs back-off (#718) ──

/// `ZN_JOBS_BARREN_MAX_MS`: 1 to [`zn_jobs::MAX_BARREN_SKIP`] in milliseconds,
/// [`zn_jobs::BARREN_SKIP`] by default.
fn jobs_barren_max(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    number(
        get,
        "ZN_JOBS_BARREN_MAX_MS",
        millis(zn_jobs::BARREN_SKIP),
        1,
        millis(zn_jobs::MAX_BARREN_SKIP),
    )
    .map(Duration::from_millis)
}

// ── settle pages | docs/decisions.md 2.2 "Settle pages" ──

/// `ZN_RECOMPUTE_PAGE`: 1 to 10,000 due ids per settle page, [`zn_logic::effects::RECOMPUTE_PAGE`]
/// when unset, else `ZN-H508`.
fn recompute_page(get: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let default = u64::from(zn_logic::effects::RECOMPUTE_PAGE);
    number(get, "ZN_RECOMPUTE_PAGE", default, 1, 10_000)
        .and_then(|n| u32::try_from(n).map_err(|_| err("ZN_RECOMPUTE_PAGE", "too large")))
        .map_err(|e| err(e.var, format!("ZN-H508: {}", e.reason)))
}

/// `ZN_DB_READERS` (1 to 64, 2 when unset), `ZN_DB_WRITERS` (1 to 256, 4 when unset) and then
/// `ZN_DB_SCANNERS` (0 to 256, 4 when unset), each read once.
fn db_lanes(get: &impl Fn(&str) -> Option<String>) -> Result<(usize, usize, usize), ConfigError> {
    let readers = usize_of(number(get, "ZN_DB_READERS", 2, 1, 64)?, "ZN_DB_READERS")?;
    let writers = usize_of(number(get, "ZN_DB_WRITERS", 4, 1, 256)?, "ZN_DB_WRITERS")?;
    let scanners = usize_of(number(get, "ZN_DB_SCANNERS", 4, 0, 256)?, "ZN_DB_SCANNERS")?;
    Ok((readers, writers, scanners))
}

// ── a page of skipped tenants lists again at once | relist (#733) ──

/// `ZN_JOBS_RELIST_MAX`: 0 to [`zn_jobs::MAX_RELIST`] extra due listings per poll,
/// [`zn_jobs::RELIST_MAX`] by default.
fn jobs_relist_max(get: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let n = number(
        get,
        "ZN_JOBS_RELIST_MAX",
        u64::from(zn_jobs::RELIST_MAX),
        0,
        u64::from(zn_jobs::MAX_RELIST),
    )?;
    u32::try_from(n).map_err(|_| err("ZN_JOBS_RELIST_MAX", "too large"))
}

/// The value of the required setting `var`: `ZN-H430` when unset or blank (moved out of
/// `Config::from_vars` to keep it short).
fn required(
    get: &impl Fn(&str) -> Option<String>,
    var: &'static str,
) -> Result<String, ConfigError> {
    get(var)
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| err(var, "is required"))
}

// ── a suspended tenant's parked jobs made due again | unpark (#753) ──

/// `ZN_JOBS_UNPARK_PAGES` (1 to [`zn_jobs::MAX_UNPARK_PAGES`], [`zn_jobs::UNPARK_PAGES`] by
/// default, else `ZN-J747`) and `ZN_JOBS_UNPARK_PASS_S` (1 to 86,400 seconds, 60 by default, else
/// `ZN-J748`).
fn jobs_unpark(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<zn_jobs::UnparkConfig, ConfigError> {
    let coded =
        |code: &'static str| move |e: ConfigError| err(e.var, format!("{code}: {}", e.reason));
    let pages = number(
        get,
        "ZN_JOBS_UNPARK_PAGES",
        u64::from(zn_jobs::UNPARK_PAGES),
        1,
        u64::from(zn_jobs::MAX_UNPARK_PAGES),
    )
    .map_err(coded(zn_jobs::code::UNPARK_PAGES))?;
    let pass = number(
        get,
        "ZN_JOBS_UNPARK_PASS_S",
        zn_jobs::UNPARK_PASS.as_secs(),
        1,
        zn_jobs::MAX_UNPARK_PASS.as_secs(),
    )
    .map_err(coded(zn_jobs::code::UNPARK_PASS))?;
    Ok(zn_jobs::UnparkConfig {
        pages: u32::try_from(pages).map_err(|_| err("ZN_JOBS_UNPARK_PAGES", "too large"))?,
        pass: Duration::from_secs(pass),
    })
}

// ── the aggregate share | docs/decisions.md 8 "Aggregate share" (#606) ──

/// `ZN_AGGREGATE_IN_FLIGHT`, `ZN_AGGREGATE_PER_TENANT` and `ZN_AGGREGATE_WAIT_MS`
/// ([`Config::aggregates`]), each out of its range `ZN-H733` inside `ZN-H430`. `lane` is the range
/// lane: the scanners, or the readers when there are none. The wait's sum with the range bound is
/// [`aggregate_fits`]'s, once every setting is read.
fn aggregate_share(
    get: &impl Fn(&str) -> Option<String>,
    lane: usize,
) -> Result<zn_sql::db::AggregateShare, ConfigError> {
    let coded = |e: ConfigError| err(e.var, format!("ZN-H733: {}", e.reason));
    let defaults = zn_sql::db::AggregateShare::for_lane(lane);
    let in_flight = number(
        get,
        "ZN_AGGREGATE_IN_FLIGHT",
        u64::from(defaults.in_flight),
        1,
        wide(lane),
    )
    .map_err(coded)?;
    let per_tenant = number(
        get,
        "ZN_AGGREGATE_PER_TENANT",
        (in_flight / 2).max(1),
        1,
        in_flight,
    )
    .map_err(coded)?;
    let max_wait = u64::try_from(zn_sql::db::MAX_AGGREGATE_WAIT.as_millis()).unwrap_or(u64::MAX);
    let wait = Duration::from_millis(
        number(
            get,
            "ZN_AGGREGATE_WAIT_MS",
            u64::try_from(defaults.wait.as_millis()).unwrap_or(u64::MAX),
            0,
            max_wait,
        )
        .map_err(coded)?,
    );
    let share = |n: u64, var| u32::try_from(n).map_err(|_| err(var, "too large"));
    Ok(zn_sql::db::AggregateShare {
        in_flight: share(in_flight, "ZN_AGGREGATE_IN_FLIGHT")?,
        per_tenant: share(per_tenant, "ZN_AGGREGATE_PER_TENANT")?,
        wait,
    })
}

/// `ZN-H733` inside `ZN-H430` naming `ZN_AGGREGATE_WAIT_MS` unless the aggregate wait and
/// `ZN_DB_RANGE_STATEMENT_TIMEOUT_MS` stay below `ZN_REQUEST_TIMEOUT_MS` (1 + 8 < 10 s by default).
/// The answer memory and scanner waits come on top, so the request deadline stays the backstop
/// that ends a read waiting longer.
fn aggregate_fits(config: &Config) -> Result<(), ConfigError> {
    let wait = config.aggregates.wait;
    if wait.saturating_add(config.range_statement) < config.request_timeout {
        return Ok(());
    }
    Err(err(
        "ZN_AGGREGATE_WAIT_MS",
        format!(
            "ZN-H733: {} ms and ZN_DB_RANGE_STATEMENT_TIMEOUT_MS ({} ms) must stay below \
             ZN_REQUEST_TIMEOUT_MS ({} ms); the request deadline is the backstop for the answer \
             memory and scanner waits that come on top",
            wait.as_millis(),
            config.range_statement.as_millis(),
            config.request_timeout.as_millis()
        ),
    ))
}

// ── the pace of bulk jobs | docs/decisions.md 2.3 "Bulk jobs" (#898) ──

/// `ZN_BULK_RUN_S` ([`zn_jobs::MIN_BULK_RUN`] to [`zn_jobs::MAX_BULK_RUN`] seconds,
/// [`zn_jobs::BULK_RUN`] by default, else `ZN-H516`) and `ZN_BULK_PAUSE_MS` (0 to
/// [`zn_jobs::MAX_BULK_PAUSE`], [`zn_jobs::BULK_PAUSE`] by default, else `ZN-H517`).
fn bulk_pace(get: &impl Fn(&str) -> Option<String>) -> Result<zn_jobs::Pace, ConfigError> {
    let run = number(
        get,
        "ZN_BULK_RUN_S",
        zn_jobs::BULK_RUN.as_secs(),
        zn_jobs::MIN_BULK_RUN.as_secs(),
        zn_jobs::MAX_BULK_RUN.as_secs(),
    )
    .map_err(|e| err(e.var, format!("ZN-H516: {}", e.reason)))?;
    let pause = number(
        get,
        "ZN_BULK_PAUSE_MS",
        u64::try_from(zn_jobs::BULK_PAUSE.as_millis()).unwrap_or(u64::MAX),
        0,
        u64::try_from(zn_jobs::MAX_BULK_PAUSE.as_millis()).unwrap_or(u64::MAX),
    )
    .map_err(|e| err(e.var, format!("ZN-H517: {}", e.reason)))?;
    Ok(zn_jobs::Pace::new(
        Duration::from_secs(run),
        Duration::from_millis(pause),
    ))
}

// ── a job page a delete job's reliance refused | #833 step 4 ──

/// `ZN_JOBS_RELIED_GIVE_UP_H`: 1 to 720 hours ([`crate::jobs::MAX_RELIED_GIVE_UP`]),
/// [`crate::jobs::RELIED_GIVE_UP`] when unset, else `ZN-H519`.
fn jobs_relied_give_up(get: &impl Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    let hours = |d: Duration| d.as_secs() / 3600;
    number(
        get,
        "ZN_JOBS_RELIED_GIVE_UP_H",
        hours(crate::jobs::RELIED_GIVE_UP),
        1,
        hours(crate::jobs::MAX_RELIED_GIVE_UP),
    )
    .map(|h| Duration::from_secs(h * 3600))
    .map_err(|e| err(e.var, format!("ZN-H519: {}", e.reason)))
}

// ── the request lanes' share per tenant, out of `from_vars` (#898: its length) ──

/// `ZN_DB_PER_TENANT`: 1 to 256, by default the fair share ([`Waits::share`]) of the `leased`
/// lanes (the writers, or the scanners when fewer).
fn db_per_tenant(
    get: &impl Fn(&str) -> Option<String>,
    leased: usize,
) -> Result<usize, ConfigError> {
    let share = u64::try_from(Waits::share(leased)).unwrap_or(1);
    usize_of(
        number(get, "ZN_DB_PER_TENANT", share, 1, 256)?,
        "ZN_DB_PER_TENANT",
    )
}

// ── the live delete jobs a tenant may hold | #833 step 5b ──

/// `ZN_CASCADE_LIVE_JOBS`: 1 to [`zn_sql::cascade::MAX_LIVE_JOBS`],
/// [`zn_sql::cascade::LIVE_JOBS`] when unset, else `ZN-H529`.
fn cascade_live_jobs(get: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let n = number(
        get,
        "ZN_CASCADE_LIVE_JOBS",
        u64::from(zn_sql::cascade::LIVE_JOBS),
        1,
        u64::from(zn_sql::cascade::MAX_LIVE_JOBS),
    )
    .map_err(|e| err(e.var, format!("ZN-H529: {}", e.reason)))?;
    u32::try_from(n).map_err(|_| err("ZN_CASCADE_LIVE_JOBS", "ZN-H529: too large"))
}

// ── the revivals of an ended delete job's dead queue job | #934 ──

/// `ZN_CASCADE_REVIVALS`: 0 to [`zn_sql::cascade::MAX_REVIVALS`], [`zn_sql::cascade::REVIVALS`]
/// when unset, else `ZN-H530`.
fn cascade_revivals(get: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    let n = number(
        get,
        "ZN_CASCADE_REVIVALS",
        u64::from(zn_sql::cascade::REVIVALS),
        0,
        u64::from(zn_sql::cascade::MAX_REVIVALS),
    )
    .map_err(|e| err(e.var, format!("ZN-H530: {}", e.reason)))?;
    u32::try_from(n).map_err(|_| err("ZN_CASCADE_REVIVALS", "ZN-H530: too large"))
}

/// `ZN-H530` when the backoff before the last revival (the sweep's period times 2^(cap - 1)) is at
/// least the dead retention (`ZN_JOBS_KEEP_DEAD_H`): the purge would delete the row before that
/// revival could come. A cap of 0 revives nothing and always fits.
fn revivals_fit(config: &Config) -> Result<(), ConfigError> {
    let Some(last) = config.cascade_revivals.checked_sub(1) else {
        return Ok(());
    };
    let backoff = zn_jobs::SWEEP_PERIOD.saturating_mul(1u32 << last);
    let keep = config.jobs_sweep.keep_dead;
    if backoff < keep {
        return Ok(());
    }
    Err(err(
        "ZN_CASCADE_REVIVALS",
        format!(
            "ZN-H530: {} revivals wait {} h before the last one, not less than ZN_JOBS_KEEP_DEAD_H \
             ({} h): the purge would delete the dead row first",
            config.cascade_revivals,
            backoff.as_secs() / 3600,
            keep.as_secs() / 3600
        ),
    ))
}

impl Config {
    /// The checks across settings, once each setting was read within its own range.
    fn cross_checked(self) -> Result<Self, ConfigError> {
        self.relax_fits()?;
        self.blocking_fits()?;
        revivals_fit(&self)?;
        aggregate_fits(&self).map(|()| self)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn with(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let mut vars: HashMap<String, String> = [
            ("ZN_DATABASE_URL", "host=h user=zn_app dbname=url_marker"),
            (
                "ZN_ADMIN_DATABASE_URL",
                "host=h user=owner dbname=url_marker",
            ),
            (
                "ZN_CONTROL_DATABASE_URL",
                "host=h user=zn_control dbname=url_marker",
            ),
            ("ZN_MODULE_PATH", "/srv/modules:/srv/extra"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        for (k, v) in pairs {
            if v.is_empty() {
                vars.remove(*k);
            } else {
                vars.insert((*k).to_owned(), (*v).to_owned());
            }
        }
        Config::from_vars(|k| vars.get(k).cloned())
    }

    #[test]
    fn defaults_apply_and_debug_hides_urls() {
        let c = with(&[]).map_err(|e| e.to_string());
        let Ok(c) = c else {
            panic!("{c:?}");
        };
        assert_eq!(c.listen.to_string(), "127.0.0.1:8080");
        assert_eq!((c.readers, c.writers, c.body_limit), (2, 4, 1 << 20));
        assert_eq!(c.request_timeout, Duration::from_secs(10));
        assert_eq!(c.tenant_cache, Duration::from_secs(30));
        assert_eq!(c.app_role.ident().as_str(), "zn_app");
        assert_eq!(c.control_role.ident().as_str(), "zn_control");
        assert_eq!(c.across_role.ident().as_str(), "zn_across");
        assert_eq!(c.log, "info");
        assert!(c.jobs, "the worker runs unless switched off");
        assert_eq!((c.jobs_writers, c.jobs_grace), (2, Duration::from_secs(10)));
        assert_eq!(
            (c.jobs_per_tenant, c.jobs_spread),
            (1, Duration::from_hours(1))
        );
        assert_eq!(
            u128::from(MAX_SPREAD_MS),
            zn_jobs::MAX_SPREAD.as_millis(),
            "one maximum for the setting and the worker"
        );
        assert_eq!((c.scanners, c.per_tenant), (4, 3));
        let ms = Duration::from_millis;
        assert_eq!(
            [
                c.db_wait,
                c.point_statement,
                c.range_statement,
                c.write_statement,
                c.write_lock,
                c.write_idle,
                c.write_transaction
            ],
            [
                ms(1000),
                ms(2000),
                ms(8000),
                ms(5000),
                ms(2000),
                ms(15_000),
                ms(12_000)
            ]
        );
        // The pools: the request pool is the request defaults, and every pool passes its checks.
        // Named, so a start that migrates sees this instance (ZN-H496).
        assert_eq!(
            c.request_pool(),
            DbConfig {
                application_name: Some(SERVER_APPLICATION),
                aggregates: zn_sql::db::AggregateSetting::Share(
                    zn_sql::db::AggregateShare::for_lane(4)
                ),
                ..DbConfig::requests(c.database_url.clone())
            }
        );
        assert_eq!(c.request_pool().check_requests(c.request_timeout), Ok(()));
        assert_eq!(
            c.job_pool(),
            DbConfig {
                application_name: Some(SERVER_APPLICATION),
                ..DbConfig::jobs(c.database_url.clone(), 2)
            }
        );
        assert_eq!(c.install_pool().application_name, None);
        assert!(!c.migrate_on_start, "off by default");
        assert_eq!(c.schema_check_max, Duration::from_secs(30));
        assert_eq!(c.install_pool().check(), Ok(()));
        assert_eq!(
            c.module_path,
            [PathBuf::from("/srv/modules"), PathBuf::from("/srv/extra")]
        );
        let shown = format!("{c:?}");
        assert!(!shown.contains("url_marker"), "{shown}");
    }

    #[test]
    fn settings_are_read_and_checked() {
        let c = with(&[
            ("ZN_LISTEN", "0.0.0.0:9000"),
            ("ZN_DB_WRITERS", "8"),
            ("ZN_APP_ROLE", "app_role"),
            ("ZN_LOG", "debug"),
            ("ZN_TENANT_CACHE_SECONDS", "0"),
        ])
        .map_err(|e| e.to_string());
        assert_eq!(
            c.map(|c| (c.listen.port(), c.writers, c.log, c.tenant_cache)),
            Ok((9000, 8, "debug".to_owned(), Duration::ZERO))
        );
        let off = with(&[("ZN_JOBS", "off")]).map(|c| c.jobs);
        assert_eq!(off, Ok(false));
        let jobs = with(&[("ZN_JOBS_WRITERS", "3"), ("ZN_JOBS_GRACE", "0")])
            .map(|c| (c.jobs_writers, c.jobs_grace));
        assert_eq!(jobs, Ok((3, Duration::ZERO)));
        let cases = [
            (
                "ZN_DATABASE_URL",
                "",
                "ZN-H430: ZN_DATABASE_URL: is required",
            ),
            (
                "ZN_MODULE_PATH",
                " ",
                "ZN-H430: ZN_MODULE_PATH: is required",
            ),
            (
                "ZN_CONTROL_DATABASE_URL",
                "",
                "ZN-H430: ZN_CONTROL_DATABASE_URL: is required",
            ),
            (
                "ZN_CONTROL_ROLE",
                "zn_app",
                "ZN-H430: ZN_CONTROL_ROLE: must differ",
            ),
            (
                "ZN_CONTROL_ROLE",
                "public",
                "ZN-H430: ZN_CONTROL_ROLE: ZN-S340",
            ),
            ("ZN_LISTEN", "nowhere", "ZN-H430: ZN_LISTEN"),
            ("ZN_DB_READERS", "0", "ZN-H430: ZN_DB_READERS"),
            ("ZN_DB_WRITERS", "x", "ZN-H430: ZN_DB_WRITERS"),
            (
                "ZN_REQUEST_TIMEOUT_MS",
                "5",
                "ZN-H430: ZN_REQUEST_TIMEOUT_MS",
            ),
            ("ZN_APP_ROLE", "public", "ZN-H430: ZN_APP_ROLE: ZN-S340"),
            ("ZN_APP_ROLE", "Bad-Role", "ZN-H430: ZN_APP_ROLE"),
            ("ZN_LOG", "loud", "ZN-H430: ZN_LOG"),
            ("ZN_JOBS", "maybe", "ZN-H430: ZN_JOBS: expected on or off"),
            ("ZN_JOBS_WRITERS", "0", "ZN-H430: ZN_JOBS_WRITERS"),
            ("ZN_JOBS_GRACE", "601", "ZN-H430: ZN_JOBS_GRACE"),
            ("ZN_DB_SCANNERS", "257", "ZN-H430: ZN_DB_SCANNERS"),
            ("ZN_DB_WAIT_MS", "0", "ZN-H430: ZN_DB_WAIT_MS"),
            ("ZN_DB_PER_TENANT", "0", "ZN-H430: ZN_DB_PER_TENANT"),
            (
                "ZN_DB_POINT_STATEMENT_TIMEOUT_MS",
                "0",
                "ZN-H430: ZN_DB_POINT_STATEMENT_TIMEOUT_MS",
            ),
            (
                "ZN_DB_RANGE_STATEMENT_TIMEOUT_MS",
                "3600001",
                "ZN-H430: ZN_DB_RANGE_STATEMENT_TIMEOUT_MS",
            ),
            (
                "ZN_DB_STATEMENT_TIMEOUT_MS",
                "x",
                "ZN-H430: ZN_DB_STATEMENT_TIMEOUT_MS",
            ),
            (
                "ZN_DB_LOCK_TIMEOUT_MS",
                "0",
                "ZN-H430: ZN_DB_LOCK_TIMEOUT_MS",
            ),
            (
                "ZN_DB_IDLE_IN_TRANSACTION_MS",
                "0",
                "ZN-H430: ZN_DB_IDLE_IN_TRANSACTION_MS",
            ),
            (
                "ZN_DB_TRANSACTION_TIMEOUT_MS",
                "0",
                "ZN-H430: ZN_DB_TRANSACTION_TIMEOUT_MS",
            ),
        ];
        for (var, value, expected) in cases {
            let got = with(&[(var, value)]).map(|_| ()).map_err(|e| e.to_string());
            assert!(
                got.as_ref().is_err_and(|e| e.starts_with(expected)),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn database_settings_shape_the_pools() {
        let pool = with(&[
            ("ZN_DB_SCANNERS", "0"),
            ("ZN_DB_WRITERS", "2"),
            ("ZN_DB_WAIT_MS", "250"),
            ("ZN_DB_STATEMENT_TIMEOUT_MS", "4000"),
            ("ZN_DB_LOCK_TIMEOUT_MS", "1"),
            ("ZN_DB_TRANSACTION_TIMEOUT_MS", "3600000"),
        ])
        .map(|c| c.request_pool());
        let pool = pool.map_err(|e| e.to_string());
        assert_eq!(
            pool.as_ref().map(|p| (
                p.scanners,
                p.writers,
                p.waits.per_tenant,
                p.waits.connection
            )),
            Ok((0, 2, 1, Duration::from_millis(250))),
            "the share follows the writers when there are no scanners"
        );
        assert_eq!(
            pool.map(|p| (p.write.statement, p.write.lock, p.write.transaction)),
            Ok((
                Duration::from_secs(4),
                Duration::from_millis(1),
                Some(Duration::from_secs(3600))
            ))
        );
        let share = with(&[("ZN_DB_SCANNERS", "2"), ("ZN_DB_PER_TENANT", "1")]);
        assert_eq!(share.map(|c| c.per_tenant), Ok(1));
        // The share is checked with the pool, at startup: all of a lane is refused there.
        let whole = with(&[("ZN_DB_PER_TENANT", "4")]).map(|c| c.request_pool().check());
        assert!(matches!(whole, Ok(Err(e)) if e.code() == "ZN-S326"));
    }

    #[test]
    fn read_settings_bound_one_answer_never_the_data() {
        let defaults = with(&[]).map(|c| (c.reads, c.request_pool().answer_cells));
        assert_eq!(
            defaults.map_err(|e| e.to_string()),
            Ok((Reads::default(), MAX_ANSWER_CELLS))
        );
        let set = with(&[
            ("ZN_ANSWER_CELLS", "1000"),
            ("ZN_PAGE_MAX", "1"),
            ("ZN_RELATED_PAGE_MAX", "0"),
            ("ZN_COMPANIES_INLINE", "0"),
            ("ZN_CURSOR_MAX_BYTES", "1024"),
            ("ZN_ORDER_TERMS", "1"),
            ("ZN_GROUP_TERMS", "1"),
            ("ZN_GROUP_SCAN_ROWS", "0"),
        ])
        .map(|c| (c.reads, c.request_pool().answer_cells));
        assert_eq!(
            set.map_err(|e| e.to_string()),
            Ok((
                Reads {
                    page_max: 1,
                    related_max: 0,
                    companies_inline: 0,
                    cursor_max_bytes: 1024,
                    order_terms: 1,
                    group_terms: 1,
                    filter: zn_engine::compile::FilterLimits::DEFAULT,
                    keyset_split_branches: crate::records::KEYSET_SPLIT_BRANCHES,
                    group_scan_rows: 0,
                },
                1000
            ))
        );
        let top = with(&[
            ("ZN_ANSWER_CELLS", "2500000"),
            ("ZN_PAGE_MAX", "10000"),
            ("ZN_RELATED_PAGE_MAX", "10000"),
            ("ZN_COMPANIES_INLINE", "100000"),
            ("ZN_CURSOR_MAX_BYTES", "1048576"),
            ("ZN_ORDER_TERMS", "256"),
            ("ZN_GROUP_TERMS", "256"),
            ("ZN_GROUP_SCAN_ROWS", "1000000"),
        ]);
        assert!(top.is_ok(), "{top:?}");
        assert_eq!(
            top.map(|c| c.reads.group_scan_rows).ok(),
            Some(MAX_GROUP_SCAN_ROWS)
        );
        assert_eq!(Reads::default().group_scan_rows, GROUP_SCAN_ROWS);
        // Past the top, or below 0: refused with the aggregate reads' code, never clamped.
        for value in ["1000001", "-1"] {
            assert_eq!(
                with(&[("ZN_GROUP_SCAN_ROWS", value)])
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
                Err(
                    "ZN-H430: ZN_GROUP_SCAN_ROWS: ZN-H733: expected a whole number from 0 to \
                     1000000"
                        .to_owned()
                ),
                "{value}"
            );
        }
        for (var, value) in [
            ("ZN_ANSWER_CELLS", "999"),
            ("ZN_ANSWER_CELLS", "2500001"),
            ("ZN_PAGE_MAX", "0"),
            ("ZN_PAGE_MAX", "10001"),
            ("ZN_RELATED_PAGE_MAX", "10001"),
            ("ZN_COMPANIES_INLINE", "100001"),
            ("ZN_CURSOR_MAX_BYTES", "1023"),
            ("ZN_CURSOR_MAX_BYTES", "1048577"),
            ("ZN_ORDER_TERMS", "0"),
            ("ZN_ORDER_TERMS", "257"),
            ("ZN_GROUP_TERMS", "0"),
            ("ZN_GROUP_TERMS", "257"),
        ] {
            let got = with(&[(var, value)]).map(|_| ()).map_err(|e| e.to_string());
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn the_across_role_is_read_and_differs_from_the_other_roles() {
        let across = with(&[("ZN_ACROSS_ROLE", "ops_across")])
            .map(|c| c.across_role.ident().as_str().to_owned());
        assert_eq!(across, Ok("ops_across".to_owned()));
        for (value, wanted) in [
            ("zn_app", "ZN-H430: ZN_ACROSS_ROLE: must differ"),
            ("zn_control", "ZN-H430: ZN_ACROSS_ROLE: must differ"),
            ("pg_read_all_data", "ZN-H430: ZN_ACROSS_ROLE: ZN-S340"),
        ] {
            let got = with(&[("ZN_ACROSS_ROLE", value)])
                .map(|_| ())
                .map_err(|e| e.to_string());
            assert!(
                got.as_ref().is_err_and(|e| e.starts_with(wanted)),
                "{value}: {got:?}"
            );
        }
    }

    #[test]
    fn job_settings_are_read_and_checked() {
        // The due listing's window: at its maximum and one above.
        let scan = |v: &str| with(&[("ZN_JOBS_DUE_SCAN_MAX", v)]).map(|c| c.jobs_due_scan_max);
        assert_eq!(with(&[]).map(|c| c.jobs_due_scan_max), Ok(10_000));
        assert_eq!(scan("10000"), Ok(10_000));
        assert_eq!(scan("1000"), Ok(1_000));
        for bad in ["10001", "999"] {
            assert!(
                scan(bad)
                    .map_err(|e| e.to_string())
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_DUE_SCAN_MAX")),
                "{bad}"
            );
        }
        // The share per tenant: at the pool's share (writers - 1) and one above.
        let share = |w: &str, p: &str| {
            with(&[("ZN_JOBS_WRITERS", w), ("ZN_JOBS_PER_TENANT", p)]).map(|c| c.jobs_per_tenant)
        };
        assert_eq!(share("4", "3"), Ok(3));
        assert_eq!(share("4", "1"), Ok(1));
        assert_eq!(share("1", "1"), Ok(1), "one writer: the whole pool");
        assert_eq!(
            with(&[("ZN_JOBS_WRITERS", "5")]).map(|c| c.jobs_per_tenant),
            Ok(4),
            "the default follows the writers"
        );
        for (w, p) in [("4", "4"), ("4", "0"), ("1", "2")] {
            let refused = share(w, p).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_PER_TENANT")),
                "{w} {p}: {refused:?}"
            );
        }
        // The spread: at its maximum (a day) and one above; 0 is no spread.
        let spread = |v: &str| with(&[("ZN_JOBS_SPREAD_MAX_MS", v)]).map(|c| c.jobs_spread);
        assert_eq!(spread("86400000"), Ok(Duration::from_hours(24)));
        assert_eq!(spread("0"), Ok(Duration::ZERO));
        assert!(
            spread("86400001")
                .map_err(|e| e.to_string())
                .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_SPREAD_MAX_MS"))
        );
    }

    #[test]
    fn the_due_page_and_the_visit_bound_are_settings_checked_at_their_limits() {
        let page = |v: &str| with(&[("ZN_JOBS_DUE_PAGE", v)]).map(|c| c.jobs_due_page);
        assert_eq!(with(&[]).map(|c| c.jobs_due_page), Ok(100));
        assert_eq!(page("1"), Ok(1));
        assert_eq!(page("1000"), Ok(1000));
        let visit = |v: &str| with(&[("ZN_JOBS_VISIT_MS", v)]).map(|c| c.jobs_visit);
        assert_eq!(with(&[]).map(|c| c.jobs_visit), Ok(Duration::from_secs(10)));
        assert_eq!(visit("1"), Ok(Duration::from_millis(1)));
        assert_eq!(visit("300000"), Ok(Duration::from_secs(300)));
        assert_eq!(u128::from(MAX_VISIT_MS), zn_jobs::MAX_VISIT.as_millis());
        for (var, value) in [
            ("ZN_JOBS_DUE_PAGE", "0"),
            ("ZN_JOBS_DUE_PAGE", "1001"),
            ("ZN_JOBS_VISIT_MS", "0"),
            ("ZN_JOBS_VISIT_MS", "300001"),
        ] {
            let refused = with(&[(var, value)]).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {refused:?}"
            );
        }
    }

    #[test]
    fn the_lock_cap_is_a_setting_for_both_pools_within_its_range() {
        let caps = |vars: &[(&'static str, &'static str)]| {
            with(vars)
                .map(|c| (c.lock_cap, c.request_pool().lock_cap, c.job_pool().lock_cap))
                .map_err(|e| e.to_string())
        };
        assert_eq!(caps(&[]), Ok((10_000, 10_000, 10_000)));
        assert_eq!(MAX_LOCK_CAP_SETTING, u64::from(zn_sql::db::MAX_LOCK_CAP));
        assert_eq!(caps(&[("ZN_LOCK_CAP", "1")]), Ok((1, 1, 1)));
        // A job page of a million rows needs a job lane that holds its cost (`ZN_WRITE*`).
        assert_eq!(
            caps(&[
                ("ZN_LOCK_CAP", "1000000"),
                ("ZN_WRITE_JOB_PER_MINUTE", "1000000")
            ]),
            Ok((1_000_000, 1_000_000, 1_000_000))
        );
        assert!(
            caps(&[("ZN_LOCK_CAP", "1000000")])
                .is_err_and(|e| e.contains("ZN_WRITE_JOB_PER_MINUTE"))
        );
        for refused in ["0", "1000001", "many"] {
            let got = caps(&[("ZN_LOCK_CAP", refused)]);
            assert!(
                got.as_ref().is_err_and(|e| e.contains("ZN_LOCK_CAP")),
                "{refused}: {got:?}"
            );
        }
    }

    #[test]
    fn the_answer_budget_is_a_setting_at_its_limits() {
        let pool = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| {
                    let p = c.request_pool();
                    (p.answer_bytes, p.answer_memory, p.check().is_ok())
                })
                .map_err(|e| e.to_string())
        };
        let mib = 1u64 << 20;
        assert_eq!(pool(&[]), Ok((16 * mib, 256 * mib, true)));
        // The job and install pools take the same budget (rule 18: no pool without one).
        let c = with(&[("ZN_ANSWER_BYTES", "65536"), ("ZN_ANSWER_MEMORY", "393216")])
            .unwrap_or_else(|e| panic!("{e}"));
        for p in [c.job_pool(), c.install_pool()] {
            assert_eq!((p.answer_bytes, p.answer_memory), (65_536, 393_216));
        }
        // The smallest answer, with the least memory for it, and one byte less of either.
        assert_eq!(
            pool(&[("ZN_ANSWER_BYTES", "65536"), ("ZN_ANSWER_MEMORY", "393216")]),
            Ok((65_536, 393_216, true))
        );
        // A larger answer raises the default memory to what it needs.
        assert_eq!(
            pool(&[("ZN_ANSWER_BYTES", "67108864")]),
            Ok((64 * mib, 384 * mib, true))
        );
        assert_eq!(
            pool(&[
                ("ZN_ANSWER_BYTES", "1073741824"),
                ("ZN_ANSWER_MEMORY", "274877906944")
            ]),
            Ok((1 << 30, 256 << 30, true))
        );
        for (pairs, var) in [
            (&[("ZN_ANSWER_BYTES", "65535")][..], "ZN_ANSWER_BYTES"),
            (&[("ZN_ANSWER_BYTES", "1073741825")][..], "ZN_ANSWER_BYTES"),
            (
                &[("ZN_ANSWER_BYTES", "65536"), ("ZN_ANSWER_MEMORY", "393215")][..],
                "ZN_ANSWER_MEMORY",
            ),
            (
                &[("ZN_ANSWER_MEMORY", "274877906945")][..],
                "ZN_ANSWER_MEMORY",
            ),
            (&[("ZN_ANSWER_MEMORY", "100663295")][..], "ZN_ANSWER_MEMORY"),
        ] {
            let got = pool(pairs);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{pairs:?}: {got:?}"
            );
        }
    }

    #[test]
    fn auth_and_logic_settings_are_read_at_their_limits() {
        let read = |vars: &[(&'static str, &'static str)]| {
            with(vars).map_err(|e| e.to_string()).map(|c| {
                (
                    c.auth.principal_cache_bytes,
                    c.auth.principal_cache_tenant_bytes,
                    c.auth.touch_percent,
                    c.auth.me_companies,
                    c.logic.queue_per_tenant,
                    c.logic.call_deadline,
                    c.auth.principal_cache_tenant_capacity,
                )
            })
        };
        let defaults = read(&[]);
        assert_eq!(
            defaults,
            Ok((
                256 << 20,
                32 << 20,
                10,
                1_000,
                256,
                Duration::from_secs(10),
                12_500
            ))
        );
        let c = with(&[]).map_err(|e| e.to_string());
        let Ok(c) = c else {
            panic!("{c:?}");
        };
        assert_eq!(c.auth.validate(), Ok(()));
        assert_eq!(c.logic.validate(), Ok(()));
        assert_eq!(
            c.auth.hash_per_tenant,
            AuthConfig::default().hash_per_tenant
        );
        // At each limit.
        let low = read(&[
            ("ZN_AUTH_CACHE_BYTES", "1048576"),
            ("ZN_AUTH_CACHE_TENANT_BYTES", "65536"),
            ("ZN_AUTH_TOUCH_PERCENT", "1"),
            ("ZN_COMPANIES_INLINE", "0"),
            ("ZN_LOGIC_QUEUE_PER_TENANT", "1"),
            ("ZN_LOGIC_DEADLINE_MS", "1"),
            ("ZN_AUTH_CACHE_TENANT_ENTRIES", "1"),
        ]);
        assert_eq!(
            low,
            Ok((1 << 20, 1 << 16, 1, 0, 1, Duration::from_millis(1), 1))
        );
        // A small cache makes its tenant budget the whole cache by default.
        let small = read(&[("ZN_AUTH_CACHE_BYTES", "1048576")]).map(|r| r.1);
        assert_eq!(small, Ok(1 << 20));
        let high = read(&[
            ("ZN_AUTH_CACHE_BYTES", "68719476736"),
            ("ZN_AUTH_CACHE_TENANT_BYTES", "68719476736"),
            ("ZN_AUTH_TOUCH_PERCENT", "50"),
            ("ZN_LOGIC_QUEUE_PER_TENANT", "1024"),
            ("ZN_LOGIC_DEADLINE_MS", "3600000"),
            ("ZN_AUTH_CACHE_TENANT_ENTRIES", "100000"),
        ]);
        assert_eq!(
            high,
            Ok((
                1 << 36,
                1 << 36,
                50,
                1_000,
                1_024,
                Duration::from_secs(3600),
                100_000
            ))
        );
        let per_tenant = AuthConfig::default().hash_concurrency.to_string();
        let all = with(&[("ZN_AUTH_HASH_PER_TENANT", per_tenant.as_str())]);
        assert!(all.is_ok_and(|c| c.auth.validate().is_ok()));
        // One past each limit.
        let over = (AuthConfig::default().hash_concurrency + 1).to_string();
        for (var, value) in [
            ("ZN_AUTH_CACHE_BYTES", "1048575"),
            ("ZN_AUTH_CACHE_BYTES", "68719476737"),
            ("ZN_AUTH_CACHE_TENANT_BYTES", "65535"),
            ("ZN_AUTH_CACHE_TENANT_BYTES", "268435457"),
            ("ZN_AUTH_HASH_PER_TENANT", "0"),
            ("ZN_AUTH_HASH_PER_TENANT", over.as_str()),
            ("ZN_AUTH_TOUCH_PERCENT", "0"),
            ("ZN_AUTH_TOUCH_PERCENT", "51"),
            ("ZN_LOGIC_QUEUE_PER_TENANT", "0"),
            ("ZN_LOGIC_QUEUE_PER_TENANT", "1025"),
            ("ZN_LOGIC_DEADLINE_MS", "0"),
            ("ZN_LOGIC_DEADLINE_MS", "3600001"),
            ("ZN_AUTH_CACHE_TENANT_ENTRIES", "0"),
            ("ZN_AUTH_CACHE_TENANT_ENTRIES", "100001"),
        ] {
            let got = with(&[(var, value)]).map(|_| ());
            assert!(
                got.as_ref().is_err_and(|e| e.var == var),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn the_effects_and_their_share_are_settings_checked_at_their_limits() {
        let effects = |vars: &[(&'static str, &'static str)]| {
            with(vars)
                .map(|c| (c.jobs_effects, c.jobs_effects_per_tenant))
                .map_err(|e| e.to_string())
        };
        assert_eq!(effects(&[]), Ok((64, 16)));
        assert_eq!(effects(&[("ZN_JOBS_EFFECTS", "1")]), Ok((1, 1)));
        assert_eq!(effects(&[("ZN_JOBS_EFFECTS", "4096")]), Ok((4096, 1024)));
        assert_eq!(
            effects(&[
                ("ZN_JOBS_EFFECTS", "8"),
                ("ZN_JOBS_EFFECTS_PER_TENANT", "8")
            ]),
            Ok((8, 8))
        );
        assert_eq!(effects(&[("ZN_JOBS_EFFECTS_PER_TENANT", "1")]), Ok((64, 1)));
        for (vars, var) in [
            (vec![("ZN_JOBS_EFFECTS", "0")], "ZN_JOBS_EFFECTS"),
            (vec![("ZN_JOBS_EFFECTS", "4097")], "ZN_JOBS_EFFECTS"),
            (
                vec![("ZN_JOBS_EFFECTS_PER_TENANT", "0")],
                "ZN_JOBS_EFFECTS_PER_TENANT",
            ),
            (
                vec![("ZN_JOBS_EFFECTS_PER_TENANT", "65")],
                "ZN_JOBS_EFFECTS_PER_TENANT",
            ),
        ] {
            let refused = effects(&vars);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{vars:?}: {refused:?}"
            );
        }
    }

    #[test]
    fn request_key_settings_are_read_at_and_past_their_limits() {
        let read =
            |vars: &[(&str, &str)]| with(vars).map(|c| c.idempotency).map_err(|e| e.to_string());
        assert_eq!(read(&[]), Ok(Idempotency::default()));
        let edges = [
            (
                "ZN_IDEMPOTENCY_TTL_S",
                "60",
                "604800",
                ["59", "604801", "a day"],
            ),
            ("ZN_IDEMPOTENCY_KEY_MAX", "16", "255", ["15", "256", "-1"]),
            (
                "ZN_IDEMPOTENCY_ANSWER_BYTES",
                "1024",
                "1048576",
                ["1023", "1048577", ""],
            ),
            (
                "ZN_IDEMPOTENCY_SWEEP_BATCH",
                "100",
                "10000",
                ["99", "10001", "x"],
            ),
            (
                "ZN_IDEMPOTENCY_CLAIM_WAIT_MS",
                "10",
                "5000",
                ["9", "5001", "1s"],
            ),
        ];
        for (var, low, high, refused) in edges {
            assert!(read(&[(var, low)]).is_ok(), "{var}={low}");
            assert!(read(&[(var, high)]).is_ok(), "{var}={high}");
            for bad in refused.into_iter().filter(|b| !b.is_empty()) {
                let got = read(&[(var, bad)]);
                assert!(
                    got.as_ref().is_err_and(|e| e.contains(var)),
                    "{var}={bad}: {got:?}"
                );
            }
        }
        let set = read(&[
            ("ZN_IDEMPOTENCY_TTL_S", "60"),
            ("ZN_IDEMPOTENCY_KEY_MAX", "255"),
            ("ZN_IDEMPOTENCY_ANSWER_BYTES", "1024"),
            ("ZN_IDEMPOTENCY_SWEEP_BATCH", "10000"),
            ("ZN_IDEMPOTENCY_CLAIM_WAIT_MS", "10"),
        ]);
        assert_eq!(
            set,
            Ok(Idempotency {
                ttl: Duration::from_secs(60),
                key_max: 255,
                answer_bytes: 1024,
                sweep_batch: 10_000,
                claim_wait: Duration::from_millis(10),
            })
        );
    }

    #[test]
    fn observation_defaults_and_named_values() {
        use crate::logging::Format;
        use crate::observe::Requests;
        assert_eq!(with(&[]).map(|c| c.observe), Ok(ObserveConfig::default()));
        let c = with(&[
            ("ZN_LOG_FORMAT", "json"),
            ("ZN_LOG_REQUESTS", "errors"),
            ("ZN_TRACE_TRUST_PARENT", "true"),
            ("ZN_METRICS_ADDR", "127.0.0.1:9464"),
        ])
        .map(|c| c.observe);
        let Ok(o) = c else {
            panic!("{c:?}");
        };
        assert_eq!(
            (
                o.format,
                o.requests,
                o.trust_parent,
                o.metrics_token_file.clone()
            ),
            (Format::Json, Requests::Errors, true, None)
        );
        assert_eq!(o.settings().requests, Requests::Errors);
        for (value, want) in [
            ("all", Requests::All),
            ("slow", Requests::Slow),
            ("off", Requests::Off),
        ] {
            assert_eq!(
                with(&[("ZN_LOG_REQUESTS", value)]).map(|c| c.observe.requests),
                Ok(want)
            );
        }
        assert_eq!(
            with(&[
                ("ZN_LOG_FORMAT", "text"),
                ("ZN_TRACE_TRUST_PARENT", "false")
            ])
            .map(|c| (c.observe.format, c.observe.trust_parent)),
            Ok((Format::Text, false))
        );
        for (var, value) in [
            ("ZN_LOG_FORMAT", "yaml"),
            ("ZN_LOG_REQUESTS", "some"),
            ("ZN_TRACE_TRUST_PARENT", "yes"),
            ("ZN_METRICS_ADDR", "localhost"),
        ] {
            let refused = with(&[(var, value)]).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {refused:?}"
            );
        }
    }

    #[test]
    fn observation_numbers_at_their_limits() {
        let one = |var: &'static str, value: &'static str| {
            with(&[(var, value)])
                .map(|c| c.observe)
                .map_err(|e| e.to_string())
        };
        let ok = [
            ("ZN_LOG_SLOW_MS", "1"),
            ("ZN_LOG_SLOW_MS", "600000"),
            ("ZN_LOG_QUEUE", "1"),
            ("ZN_LOG_QUEUE", "1048576"),
            ("ZN_LOG_QUEUE_BYTES", "65536"),
            ("ZN_LOG_QUEUE_BYTES", "1073741824"),
            ("ZN_METRICS_PER_SECOND", "1"),
            ("ZN_METRICS_PER_SECOND", "1000"),
            ("ZN_METRICS_TIMEOUT_MS", "100"),
            ("ZN_METRICS_TIMEOUT_MS", "60000"),
        ];
        for (var, value) in ok {
            assert!(one(var, value).is_ok(), "{var}={value}");
        }
        assert_eq!(
            one("ZN_LOG_SLOW_MS", "600000").map(|o| o.slow),
            Ok(Duration::from_secs(600))
        );
        assert_eq!(
            one("ZN_LOG_QUEUE_BYTES", "65536").map(|o| o.queue_bytes),
            Ok(65_536)
        );
        assert_eq!(
            one("ZN_METRICS_PER_SECOND", "1000").map(|o| o.metrics_limits.per_window),
            Ok(1000)
        );
        let refused = [
            ("ZN_LOG_SLOW_MS", "0"),
            ("ZN_LOG_SLOW_MS", "600001"),
            ("ZN_LOG_QUEUE", "0"),
            ("ZN_LOG_QUEUE", "1048577"),
            ("ZN_LOG_QUEUE_BYTES", "65535"),
            ("ZN_LOG_QUEUE_BYTES", "1073741825"),
            ("ZN_METRICS_PER_SECOND", "0"),
            ("ZN_METRICS_PER_SECOND", "1001"),
            ("ZN_METRICS_TIMEOUT_MS", "99"),
            ("ZN_METRICS_TIMEOUT_MS", "60001"),
        ];
        for (var, value) in refused {
            let got = one(var, value);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn the_metrics_listener_is_apart_and_guarded_off_loopback() {
        let addr = |vars: &[(&'static str, &'static str)]| {
            with(vars)
                .map(|c| c.observe.metrics)
                .map_err(|e| e.to_string())
        };
        assert_eq!(addr(&[]), Ok(None));
        assert_eq!(addr(&[("ZN_METRICS_ADDR", " ")]), Ok(None));
        for same in ["127.0.0.1:8080", "0.0.0.0:8080"] {
            let got = addr(&[("ZN_METRICS_ADDR", same)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.contains("ZN_METRICS_ADDR: must differ")),
                "{same}: {got:?}"
            );
        }
        let open = addr(&[("ZN_METRICS_ADDR", "0.0.0.0:9464")]);
        assert!(
            open.as_ref()
                .is_err_and(|e| e.starts_with("ZN-H430: ZN_METRICS_TOKEN_FILE")),
            "{open:?}"
        );
        let guarded = with(&[
            ("ZN_METRICS_ADDR", "0.0.0.0:9464"),
            ("ZN_METRICS_TOKEN_FILE", "/run/secrets/metrics"),
        ])
        .map(|c| c.observe);
        assert_eq!(
            guarded
                .as_ref()
                .map(|o| (o.metrics.is_some(), o.metrics_token_file.clone())),
            Ok((true, Some(PathBuf::from("/run/secrets/metrics"))))
        );
        assert_eq!(
            addr(&[("ZN_METRICS_ADDR", "[::1]:9464")]).map(|a| a.is_some()),
            Ok(true)
        );
    }

    #[test]
    fn install_page_rows_is_read_and_bounded() {
        let rows = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.install.rows.get().get())
                .map_err(|e| e.to_string())
        };
        assert_eq!(rows(&[]), Ok(2000), "the default");
        // Both ends of the range, and one past each.
        assert_eq!(rows(&[("ZN_INSTALL_PAGE_ROWS", "1")]), Ok(1));
        assert_eq!(rows(&[("ZN_INSTALL_PAGE_ROWS", "10000")]), Ok(10_000));
        for bad in ["0", "10001", "x", "-5", "1e3"] {
            let got = rows(&[("ZN_INSTALL_PAGE_ROWS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_INSTALL_PAGE_ROWS: ZN-M110")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn migration_lock_wait_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.install.lock_wait.get().as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(600_000), "the default");
        assert_eq!(ms(&[("ZN_MIGRATION_LOCK_WAIT_MS", "1000")]), Ok(1000));
        assert_eq!(
            ms(&[("ZN_MIGRATION_LOCK_WAIT_MS", "86400000")]),
            Ok(86_400_000)
        );
        for bad in ["0", "999", "86400001", "x", "-5", "1e3"] {
            let got = ms(&[("ZN_MIGRATION_LOCK_WAIT_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_MIGRATION_LOCK_WAIT_MS: ZN-S396")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn install_compute_deadline_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.install.compute.get().as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(1000), "the default");
        assert_eq!(ms(&[("ZN_INSTALL_COMPUTE_MS", "1")]), Ok(1));
        assert_eq!(ms(&[("ZN_INSTALL_COMPUTE_MS", "30000")]), Ok(30_000));
        for bad in ["0", "30001", "x", "1s"] {
            let got = ms(&[("ZN_INSTALL_COMPUTE_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_INSTALL_COMPUTE_MS: ZN-M131")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn install_page_lock_is_read_bounded_and_below_the_writers_lock_wait() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.install.lock.get().as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(500), "the default");
        let derived = |writers| ms(&[("ZN_DB_LOCK_TIMEOUT_MS", writers)]);
        assert_eq!(
            derived("1"),
            Ok(1),
            "never under 1 ms, so start is never refused"
        );
        assert_eq!(
            derived("1000"),
            Ok(250),
            "a quarter of a shorter writers' wait"
        );
        assert_eq!(derived("60000"), Ok(500), "never above the default");
        assert_eq!(ms(&[("ZN_INSTALL_PAGE_LOCK_MS", "1")]), Ok(1));
        assert_eq!(ms(&[("ZN_INSTALL_PAGE_LOCK_MS", "1999")]), Ok(1999));
        let top = [
            ("ZN_INSTALL_PAGE_LOCK_MS", "60000"),
            ("ZN_DB_LOCK_TIMEOUT_MS", "60001"),
        ];
        assert_eq!(
            ms(&top),
            Ok(60_000),
            "the top, below a longer writers' wait"
        );
        for bad in ["0", "60001", "x"] {
            let got = ms(&[("ZN_INSTALL_PAGE_LOCK_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_INSTALL_PAGE_LOCK_MS: ZN-M112")),
                "{bad:?}: {got:?}"
            );
        }
        for (page, writers) in [("2000", "2000"), ("700", "500")] {
            let got = ms(&[
                ("ZN_INSTALL_PAGE_LOCK_MS", page),
                ("ZN_DB_LOCK_TIMEOUT_MS", writers),
            ]);
            assert_eq!(
                got,
                Err(format!(
                    "ZN-H430: ZN_INSTALL_PAGE_LOCK_MS: must be below ZN_DB_LOCK_TIMEOUT_MS \
                     ({writers} ms)"
                )),
                "{page} against {writers}"
            );
        }
    }

    #[test]
    fn unknown_token_settings_are_read_at_their_limits() {
        let read = |vars: &[(&str, &str)]| {
            with(vars).map_err(|e| e.to_string()).map(|c| {
                assert_eq!(c.auth.validate(), Ok(()), "{vars:?}");
                (
                    c.auth.unknown_cache_ttl,
                    c.auth.unknown_cache_bytes,
                    c.auth.unknown_cache_tenant_capacity,
                    c.auth.unknown_per_network.burst,
                )
            })
        };
        assert_eq!(
            read(&[]),
            Ok((Duration::from_secs(3), 16 << 20, 16_384, 60))
        );
        assert_eq!(
            AuthConfig::default().unknown_per_network.per,
            Duration::from_mins(1)
        );
        // At each limit; a small budget makes its tenant count the whole budget by default.
        let least = (1 << 16) / zn_auth::UNKNOWN_ENTRY_BYTES;
        assert_eq!(
            read(&[
                ("ZN_AUTH_UNKNOWN_TTL_MS", "0"),
                ("ZN_AUTH_UNKNOWN_BYTES", "65536"),
                ("ZN_AUTH_UNKNOWN_PER_MINUTE", "1"),
            ]),
            Ok((Duration::ZERO, 1 << 16, least, 1))
        );
        assert_eq!(
            read(&[
                ("ZN_AUTH_UNKNOWN_BYTES", "65536"),
                ("ZN_AUTH_UNKNOWN_TENANT_ENTRIES", "1"),
            ])
            .map(|r| r.2),
            Ok(1)
        );
        let most = ((1 << 30) / zn_auth::UNKNOWN_ENTRY_BYTES).to_string();
        assert_eq!(
            read(&[
                ("ZN_AUTH_UNKNOWN_TTL_MS", "5000"),
                ("ZN_AUTH_UNKNOWN_BYTES", "1073741824"),
                ("ZN_AUTH_UNKNOWN_TENANT_ENTRIES", most.as_str()),
                ("ZN_AUTH_UNKNOWN_PER_MINUTE", "60000"),
            ]),
            Ok((
                Duration::from_secs(5),
                1 << 30,
                (1 << 30) / zn_auth::UNKNOWN_ENTRY_BYTES,
                60_000
            ))
        );
        // One past each limit.
        let over = ((16 << 20) / zn_auth::UNKNOWN_ENTRY_BYTES + 1).to_string();
        for (var, value) in [
            ("ZN_AUTH_UNKNOWN_TTL_MS", "5001"),
            ("ZN_AUTH_UNKNOWN_BYTES", "65535"),
            ("ZN_AUTH_UNKNOWN_BYTES", "1073741825"),
            ("ZN_AUTH_UNKNOWN_TENANT_ENTRIES", "0"),
            ("ZN_AUTH_UNKNOWN_TENANT_ENTRIES", over.as_str()),
            ("ZN_AUTH_UNKNOWN_PER_MINUTE", "0"),
            ("ZN_AUTH_UNKNOWN_PER_MINUTE", "60001"),
            ("ZN_AUTH_UNKNOWN_TTL_MS", "x"),
        ] {
            let got = read(&[(var, value)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn unknown_hosts_per_minute_has_a_default_and_bounds() {
        let rate = |v: &str| {
            with(&[("ZN_UNKNOWN_HOSTS_PER_MINUTE", v)])
                .map(|c| c.unknown_hosts)
                .map_err(|e| e.to_string())
        };
        assert_eq!(
            with(&[])
                .map(|c| c.unknown_hosts)
                .map_err(|e| e.to_string()),
            Ok(HostRate::DEFAULT)
        );
        assert_eq!(HostRate::DEFAULT, HostRate::per_minute(60));
        assert_eq!(rate("1"), Ok(HostRate::per_minute(1)));
        assert_eq!(rate("60000"), Ok(HostRate::per_minute(60_000)));
        for bad in ["0", "60001", "x", "-1"] {
            assert_eq!(
                rate(bad),
                Err(
                    "ZN-H430: ZN_UNKNOWN_HOSTS_PER_MINUTE: expected a whole number from 1 to 60000"
                        .to_owned()
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn live_token_and_network_settings_are_read_at_their_limits() {
        let read = |vars: &[(&str, &str)]| {
            with(vars).map_err(|e| e.to_string()).map(|c| {
                assert_eq!(c.auth.validate(), Ok(()), "{vars:?}");
                (
                    c.auth.live_cache_ttl,
                    c.auth.live_cache_bytes,
                    c.auth.live_cache_tenant_capacity,
                    c.auth.unknown_networks,
                )
            })
        };
        assert_eq!(
            read(&[]),
            Ok((Duration::from_hours(8), 16 << 20, 16_384, 100_000))
        );
        let least = (1 << 16) / zn_auth::UNKNOWN_ENTRY_BYTES;
        assert_eq!(
            read(&[
                ("ZN_AUTH_LIVE_TTL_MS", "0"),
                ("ZN_AUTH_LIVE_BYTES", "65536"),
                ("ZN_AUTH_UNKNOWN_NETWORKS", "4"),
            ]),
            Ok((Duration::ZERO, 1 << 16, least, 4))
        );
        assert_eq!(
            read(&[("ZN_AUTH_LIVE_TENANT_ENTRIES", "1")]).map(|r| r.2),
            Ok(1)
        );
        let most = ((1 << 30) / zn_auth::UNKNOWN_ENTRY_BYTES).to_string();
        assert_eq!(
            read(&[
                ("ZN_AUTH_LIVE_TTL_MS", "604800000"),
                ("ZN_AUTH_LIVE_BYTES", "1073741824"),
                ("ZN_AUTH_LIVE_TENANT_ENTRIES", most.as_str()),
                ("ZN_AUTH_UNKNOWN_NETWORKS", "1000000"),
            ]),
            Ok((
                Duration::from_hours(7 * 24),
                1 << 30,
                (1 << 30) / zn_auth::UNKNOWN_ENTRY_BYTES,
                1_000_000
            ))
        );
        let over = ((16 << 20) / zn_auth::UNKNOWN_ENTRY_BYTES + 1).to_string();
        for (var, value) in [
            ("ZN_AUTH_LIVE_TTL_MS", "604800001"),
            ("ZN_AUTH_LIVE_BYTES", "65535"),
            ("ZN_AUTH_LIVE_BYTES", "1073741825"),
            ("ZN_AUTH_LIVE_TENANT_ENTRIES", "0"),
            ("ZN_AUTH_LIVE_TENANT_ENTRIES", over.as_str()),
            ("ZN_AUTH_UNKNOWN_NETWORKS", "3"),
            ("ZN_AUTH_UNKNOWN_NETWORKS", "1000001"),
        ] {
            let got = read(&[(var, value)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn host_cache_bounds_have_defaults_and_bounds() {
        let bounds = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.host_bounds)
                .map_err(|e| e.to_string())
        };
        assert_eq!(bounds(&[]), Ok(HostBounds::DEFAULT));
        assert_eq!(
            HostBounds::DEFAULT,
            HostBounds {
                known: 100_000,
                unknown: 10_000,
                networks: 65_536
            }
        );
        // Exactly at each limit, both ends.
        let low = [
            ("ZN_TENANT_CACHE_KNOWN", "1000"),
            ("ZN_TENANT_CACHE_UNKNOWN", "1000"),
            ("ZN_UNKNOWN_HOSTS_NETWORKS", "1024"),
        ];
        let high = [
            ("ZN_TENANT_CACHE_KNOWN", "10000000"),
            ("ZN_TENANT_CACHE_UNKNOWN", "1000000"),
            ("ZN_UNKNOWN_HOSTS_NETWORKS", "4194304"),
        ];
        assert_eq!(
            bounds(&low),
            Ok(HostBounds {
                known: 1_000,
                unknown: 1_000,
                networks: 1_024
            })
        );
        assert_eq!(
            bounds(&high),
            Ok(HostBounds {
                known: 10_000_000,
                unknown: 1_000_000,
                networks: 4_194_304
            })
        );
        for (var, range, bad) in [
            (
                "ZN_TENANT_CACHE_KNOWN",
                "1000 to 10000000",
                ["999", "10000001", "x"],
            ),
            (
                "ZN_TENANT_CACHE_UNKNOWN",
                "1000 to 1000000",
                ["999", "1000001", "-1"],
            ),
            (
                "ZN_UNKNOWN_HOSTS_NETWORKS",
                "1024 to 4194304",
                ["1023", "4194305", "1e6"],
            ),
        ] {
            for v in bad {
                assert_eq!(
                    bounds(&[(var, v)]),
                    Err(format!(
                        "ZN-H430: {var}: expected a whole number from {range}"
                    )),
                    "{var}={v:?}"
                );
            }
        }
    }

    #[test]
    fn the_warm_up_time_has_a_default_and_bounds() {
        let warm = |v: &str| {
            with(&[("ZN_TENANT_CACHE_WARM_MS", v)])
                .map(|c| c.tenant_cache_warm)
                .map_err(|e| e.to_string())
        };
        assert_eq!(
            with(&[])
                .map(|c| c.tenant_cache_warm)
                .map_err(|e| e.to_string()),
            Ok(Duration::from_secs(5))
        );
        // Exactly at both ends: 0 turns the warm-up off.
        assert_eq!(warm("0"), Ok(Duration::ZERO));
        assert_eq!(warm("600000"), Ok(Duration::from_secs(600)));
        for bad in ["600001", "-1", "x"] {
            assert_eq!(
                warm(bad),
                Err(
                    "ZN-H430: ZN_TENANT_CACHE_WARM_MS: expected a whole number from 0 to 600000"
                        .to_owned()
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn the_compile_limits_are_settings_checked_at_their_limits() {
        let compile = |vars: &[(&'static str, &'static str)]| {
            with(vars).map(|c| c.compile).map_err(|e| e.var)
        };
        assert_eq!(compile(&[]), Ok(zn_runtime::CompileLimits::DEFAULT));
        let low = [
            ("ZN_LOGIC_COMPILE_MS", "1000"),
            ("ZN_LOGIC_COMPILE_SLOTS", "1"),
            ("ZN_LOGIC_COMPILE_BYTES", "65536"),
        ];
        let at_low = compile(&low).map(|c| (c.time, c.slots, c.bytes));
        assert_eq!(at_low, Ok((Duration::from_secs(1), 1, 65_536)));
        let high = [
            ("ZN_LOGIC_COMPILE_MS", "3600000"),
            ("ZN_LOGIC_COMPILE_SLOTS", "1024"),
            ("ZN_LOGIC_COMPILE_BYTES", "16777216"),
        ];
        let at_high = compile(&high).map(|c| (c.time, c.slots, c.bytes));
        assert_eq!(at_high, Ok((Duration::from_secs(3600), 1024, 16_777_216)));
        assert!(compile(&high).is_ok_and(|c| c.validate().is_ok()));
        assert!(compile(&low).is_ok_and(|c| c.validate().is_ok()));
        for value in ["999", "3600001", "x"] {
            let got = compile(&[("ZN_LOGIC_COMPILE_MS", value)]);
            assert_eq!(got, Err("ZN_LOGIC_COMPILE_MS"), "{value}");
        }
        for value in ["0", "1025", "-1"] {
            let got = compile(&[("ZN_LOGIC_COMPILE_SLOTS", value)]);
            assert_eq!(got, Err("ZN_LOGIC_COMPILE_SLOTS"), "{value}");
        }
        for value in ["65535", "16777217"] {
            let got = compile(&[("ZN_LOGIC_COMPILE_BYTES", value)]);
            assert_eq!(got, Err("ZN_LOGIC_COMPILE_BYTES"), "{value}");
        }
    }

    #[test]
    fn the_load_backoff_is_a_setting_checked_at_its_limits() {
        let backoff = |vars: &[(&'static str, &'static str)]| {
            with(vars).map(|c| c.logic.load_backoff).map_err(|e| e.var)
        };
        assert_eq!(backoff(&[]), Ok(Duration::from_secs(30)));
        let low = [("ZN_LOGIC_LOAD_BACKOFF_MS", "1")];
        assert_eq!(backoff(&low), Ok(Duration::from_millis(1)));
        let high = [("ZN_LOGIC_LOAD_BACKOFF_MS", "3600000")];
        assert_eq!(backoff(&high), Ok(Duration::from_secs(3600)));
        assert!(with(&high).is_ok_and(|c| c.logic.validate().is_ok()));
        for value in ["0", "3600001"] {
            let got = backoff(&[("ZN_LOGIC_LOAD_BACKOFF_MS", value)]);
            assert_eq!(got, Err("ZN_LOGIC_LOAD_BACKOFF_MS"), "{value}");
        }
    }

    #[test]
    fn listener_settings_have_defaults_and_are_checked_at_their_limits() {
        let l = |vars: &[(&'static str, &'static str)]| {
            with(vars).map(|c| c.listeners).map_err(|e| e.to_string())
        };
        assert_eq!(
            l(&[]),
            Ok(Listeners {
                header_read: Duration::from_secs(10),
                idle: Duration::from_secs(75),
                connections: 4096,
                metrics_connections: 16,
                in_flight_per_tenant: 1024,
                write: Duration::from_secs(30),
                write_min_bytes: 16384,
                head_bytes: 65536,
                headers: 100,
                grace: Duration::from_secs(15),
            })
        );
        let at_low = l(&[
            ("ZN_HEADER_READ_TIMEOUT_MS", "100"),
            ("ZN_IDLE_TIMEOUT_MS", "100"),
            ("ZN_MAX_CONNECTIONS", "1"),
            ("ZN_METRICS_MAX_CONNECTIONS", "1"),
            ("ZN_WRITE_TIMEOUT_MS", "100"),
            ("ZN_WRITE_MIN_BYTES", "1"),
            ("ZN_MAX_HEAD_BYTES", "8192"),
            ("ZN_MAX_HEADERS", "1"),
            ("ZN_SHUTDOWN_GRACE_MS", "0"),
        ]);
        assert_eq!(
            at_low,
            Ok(Listeners {
                header_read: Duration::from_millis(100),
                idle: Duration::from_millis(100),
                connections: 1,
                metrics_connections: 1,
                in_flight_per_tenant: 1,
                write: Duration::from_millis(100),
                write_min_bytes: 1,
                head_bytes: 8192,
                headers: 1,
                grace: Duration::ZERO,
            })
        );
        let at_high = l(&[
            ("ZN_HEADER_READ_TIMEOUT_MS", "600000"),
            ("ZN_IDLE_TIMEOUT_MS", "3600000"),
            ("ZN_MAX_CONNECTIONS", "1000000"),
            ("ZN_METRICS_MAX_CONNECTIONS", "1024"),
            ("ZN_IN_FLIGHT_PER_TENANT", "1000000"),
            ("ZN_WRITE_TIMEOUT_MS", "3600000"),
            ("ZN_WRITE_MIN_BYTES", "16777216"),
            ("ZN_MAX_HEAD_BYTES", "1048576"),
            ("ZN_MAX_HEADERS", "1000"),
            ("ZN_SHUTDOWN_GRACE_MS", "600000"),
        ]);
        assert_eq!(
            at_high,
            Ok(Listeners {
                header_read: Duration::from_mins(10),
                idle: Duration::from_hours(1),
                connections: 1_000_000,
                metrics_connections: 1024,
                in_flight_per_tenant: 1_000_000,
                write: Duration::from_hours(1),
                write_min_bytes: 1 << 24,
                head_bytes: 1 << 20,
                headers: 1000,
                grace: Duration::from_mins(10),
            })
        );
        // The share follows the connections by default.
        assert_eq!(
            l(&[("ZN_MAX_CONNECTIONS", "10")]).map(|l| l.in_flight_per_tenant),
            Ok(2)
        );
    }

    #[test]
    fn listener_settings_out_of_range_are_refused_and_build_the_listeners() {
        let l = |vars: &[(&'static str, &'static str)]| {
            with(vars).map(|c| c.listeners).map_err(|e| e.to_string())
        };
        for (var, bad, range) in [
            ("ZN_HEADER_READ_TIMEOUT_MS", "99", "100 to 600000"),
            ("ZN_HEADER_READ_TIMEOUT_MS", "600001", "100 to 600000"),
            ("ZN_IDLE_TIMEOUT_MS", "99", "100 to 3600000"),
            ("ZN_IDLE_TIMEOUT_MS", "3600001", "100 to 3600000"),
            ("ZN_MAX_CONNECTIONS", "0", "1 to 1000000"),
            ("ZN_MAX_CONNECTIONS", "1000001", "1 to 1000000"),
            ("ZN_METRICS_MAX_CONNECTIONS", "0", "1 to 1024"),
            ("ZN_METRICS_MAX_CONNECTIONS", "1025", "1 to 1024"),
            ("ZN_IN_FLIGHT_PER_TENANT", "0", "1 to 4096"),
            ("ZN_IN_FLIGHT_PER_TENANT", "4097", "1 to 4096"),
            ("ZN_IN_FLIGHT_PER_TENANT", "x", "1 to 4096"),
            ("ZN_WRITE_TIMEOUT_MS", "99", "100 to 3600000"),
            ("ZN_WRITE_TIMEOUT_MS", "3600001", "100 to 3600000"),
            ("ZN_WRITE_MIN_BYTES", "0", "1 to 16777216"),
            ("ZN_WRITE_MIN_BYTES", "16777217", "1 to 16777216"),
            ("ZN_MAX_HEAD_BYTES", "8191", "8192 to 1048576"),
            ("ZN_MAX_HEAD_BYTES", "1048577", "8192 to 1048576"),
            ("ZN_MAX_HEADERS", "0", "1 to 1000"),
            ("ZN_MAX_HEADERS", "1001", "1 to 1000"),
            ("ZN_SHUTDOWN_GRACE_MS", "-1", "0 to 600000"),
            ("ZN_SHUTDOWN_GRACE_MS", "600001", "0 to 600000"),
        ] {
            assert_eq!(
                l(&[(var, bad)]),
                Err(format!(
                    "ZN-H430: {var}: expected a whole number from {range}"
                )),
                "{var}={bad}"
            );
        }
        // A share above the connections is refused against them.
        assert_eq!(
            l(&[
                ("ZN_MAX_CONNECTIONS", "8"),
                ("ZN_IN_FLIGHT_PER_TENANT", "9")
            ]),
            Err("ZN-H430: ZN_IN_FLIGHT_PER_TENANT: expected a whole number from 1 to 8".to_owned())
        );
        // What the listeners and the slots are built from.
        let Ok(c) = with(&[
            ("ZN_MAX_CONNECTIONS", "8"),
            ("ZN_METRICS_MAX_CONNECTIONS", "3"),
            ("ZN_IN_FLIGHT_PER_TENANT", "5"),
        ]) else {
            panic!("the settings are valid");
        };
        assert_eq!(c.listeners.api().connections, 8);
        assert_eq!(c.listeners.operator().connections, 3);
        assert_eq!(c.listeners.operator().header_read, c.listeners.header_read);
        assert_eq!(c.listeners.operator().idle, c.listeners.idle);
        assert_eq!(
            c.listeners.operator(),
            crate::listener::Limits {
                connections: 3,
                ..c.listeners.api()
            },
            "every other limit is the API listener's"
        );
        assert_eq!(
            c.listeners.in_flight(),
            crate::inflight::InFlightLimits {
                total: 8,
                per_tenant: 5
            }
        );
        assert!(format!("{c:?}").contains("in_flight_per_tenant: 5"));
    }

    // ── Runtime cache by memory | RT-1 ──

    #[test]
    fn runtime_cache_settings_are_read_at_their_limits() {
        let read = |vars: &[(&'static str, &'static str)]| {
            with(vars).map_err(|e| e.var).map(|c| {
                assert_eq!(c.logic.validate(), Ok(()), "{vars:?}");
                (
                    c.logic.memory_budget,
                    c.logic.threads,
                    c.logic.tenant_memory,
                    c.logic.idle,
                )
            })
        };
        let d = PoolConfig::default();
        assert_eq!(
            read(&[]),
            Ok((4 << 30, d.threads, 512 << 20, Duration::from_secs(600)))
        );
        // The lowest: one runtime's limit, one thread, the share all of it, 1 s.
        let low = read(&[
            ("ZN_LOGIC_MEMORY", "67108864"),
            ("ZN_LOGIC_THREADS", "1"),
            ("ZN_LOGIC_MEMORY_PER_TENANT", "67108864"),
            ("ZN_LOGIC_IDLE_MS", "1000"),
        ]);
        assert_eq!(low, Ok((64 << 20, 1, 64 << 20, Duration::from_secs(1))));
        // A budget of one runtime takes the threads and the share down with it by default.
        let small = read(&[("ZN_LOGIC_MEMORY", "67108864")]);
        assert_eq!(small.map(|r| (r.1, r.2)), Ok((1, 64 << 20)));
        // The highest: 1 TiB, 1,024 threads, the share all of it, one day.
        let high = read(&[
            ("ZN_LOGIC_MEMORY", "1099511627776"),
            ("ZN_LOGIC_THREADS", "1024"),
            ("ZN_LOGIC_MEMORY_PER_TENANT", "1099511627776"),
            ("ZN_LOGIC_IDLE_MS", "86400000"),
        ]);
        assert_eq!(high, Ok((1 << 40, 1024, 1 << 40, Duration::from_hours(24))));
        // Threads at the most a budget holds (two runtimes at their limit), and one past it.
        let two = [("ZN_LOGIC_MEMORY", "134217728"), ("ZN_LOGIC_THREADS", "2")];
        assert_eq!(read(&two).map(|r| r.1), Ok(2));
        let three = [("ZN_LOGIC_MEMORY", "134217728"), ("ZN_LOGIC_THREADS", "3")];
        assert_eq!(read(&three), Err("ZN_LOGIC_THREADS"));
        let past = [
            ("ZN_LOGIC_MEMORY", "1099511627776"),
            ("ZN_LOGIC_THREADS", "1025"),
        ];
        assert_eq!(read(&past), Err("ZN_LOGIC_THREADS"));
        // A larger budget raises the default threads to the cores, past the 64 of 4 GiB.
        let cores = PoolConfig::cores().min(1024);
        let large = read(&[("ZN_LOGIC_MEMORY", "1099511627776")]);
        assert_eq!(large.map(|r| r.1), Ok(cores));
        // One past each limit, refused as ZN-H430 naming the variable.
        for (var, value) in [
            ("ZN_LOGIC_MEMORY", "67108863"),
            ("ZN_LOGIC_MEMORY", "1099511627777"),
            ("ZN_LOGIC_THREADS", "0"),
            ("ZN_LOGIC_THREADS", "65"),
            ("ZN_LOGIC_MEMORY_PER_TENANT", "67108863"),
            ("ZN_LOGIC_MEMORY_PER_TENANT", "4294967297"),
            ("ZN_LOGIC_IDLE_MS", "999"),
            ("ZN_LOGIC_IDLE_MS", "86400001"),
            ("ZN_LOGIC_IDLE_MS", "soon"),
        ] {
            let got = with(&[(var, value)]).map(|_| ());
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.var == var && e.to_string().starts_with("ZN-H430")),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn install_page_budget_is_read_bounded_and_follows_the_writers_lock_wait() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.install.budget.get().as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(500), "the default");
        let derived = |writers| ms(&[("ZN_DB_LOCK_TIMEOUT_MS", writers)]);
        assert_eq!(derived("1"), Ok(1), "never under 1 ms");
        assert_eq!(
            derived("1000"),
            Ok(250),
            "a quarter of a shorter writers' wait"
        );
        assert_eq!(derived("60000"), Ok(500), "never above the default");
        // Both ends of the range, and one past each.
        assert_eq!(ms(&[("ZN_INSTALL_PAGE_BUDGET_MS", "1")]), Ok(1));
        assert_eq!(ms(&[("ZN_INSTALL_PAGE_BUDGET_MS", "60000")]), Ok(60_000));
        for bad in ["0", "60001", "x", "1s"] {
            let got = ms(&[("ZN_INSTALL_PAGE_BUDGET_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_INSTALL_PAGE_BUDGET_MS: ZN-M145")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_install_options_carry_every_install_setting() {
        let options = with(&[
            ("ZN_INSTALL_PAGE_ROWS", "300"),
            ("ZN_INSTALL_PAGE_LOCK_MS", "40"),
            ("ZN_INSTALL_COMPUTE_MS", "700"),
            ("ZN_INSTALL_PAGE_BUDGET_MS", "90"),
            ("ZN_MIGRATION_LOCK_WAIT_MS", "4000"),
            ("ZN_INSTALL_CONCURRENT_LOCK_MS", "120000"),
            ("ZN_DB_LOCK_TIMEOUT_MS", "1500"),
            ("ZN_INSTALL_CASCADE_WAIT_MS", "0"),
        ])
        .map(|c| c.install_options())
        .map_err(|e| e.to_string());
        let expected = (|| {
            Ok::<_, zn_install::InstallError>(zn_install::Options {
                page_rows: zn_install::PageRows::new(300)?,
                page_lock: zn_install::PageLock::new(40)?,
                compute: zn_install::ComputeDeadline::new(700)?,
                page_budget: zn_install::PageBudget::new(90)?,
                lock_wait: zn_sql::control::LockWait::new(4000)
                    .map_err(|e| zn_install::InstallError::Record(e.to_string()))?,
                concurrent_lock: zn_sql::control::ConcurrentLock::new(120_000)
                    .map_err(|e| zn_install::InstallError::Record(e.to_string()))?,
                writers_lock: Duration::from_millis(1500),
                cascade_wait: zn_install::CascadeWait::new(0)?,
                ..zn_install::Options::default()
            })
        })()
        .map_err(|e| e.to_string());
        assert_eq!(options, expected);
        let defaults = with(&[])
            .map(|c| c.install_options())
            .map_err(|e| e.to_string());
        assert_eq!(
            defaults,
            Ok(zn_install::Options::default()),
            "the defaults agree"
        );
    }

    #[test]
    fn the_owner_url_is_optional_unless_the_start_migrates_and_never_shown() {
        let canary = "host=h user=owner password=canary_9f3e dbname=owner_canary";
        let mode = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| (c.migrate_on_start, c.admin_database_url.is_some()))
                .map_err(|e| e.to_string())
        };
        assert_eq!(mode(&[("ZN_ADMIN_DATABASE_URL", "")]), Ok((false, false)));
        assert_eq!(mode(&[("ZN_MIGRATE_ON_START", "off")]), Ok((false, true)));
        assert_eq!(mode(&[("ZN_MIGRATE_ON_START", "")]), Ok((false, true)));
        assert_eq!(mode(&[("ZN_MIGRATE_ON_START", " on ")]), Ok((true, true)));
        for bad in ["yes", "ON", "1", "true"] {
            assert_eq!(
                mode(&[("ZN_MIGRATE_ON_START", bad)]),
                Err("ZN-H430: ZN_MIGRATE_ON_START: ZN-H498: expected on or off".to_owned()),
                "{bad:?}"
            );
        }
        for url in ["", "  "] {
            let got = mode(&[
                ("ZN_MIGRATE_ON_START", "on"),
                ("ZN_ADMIN_DATABASE_URL", url),
            ]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_ADMIN_DATABASE_URL: ZN-H500")),
                "{got:?}"
            );
        }
        let c = with(&[
            ("ZN_MIGRATE_ON_START", "on"),
            ("ZN_ADMIN_DATABASE_URL", canary),
        ]);
        let Ok(c) = c else {
            panic!("{c:?}");
        };
        for shown in [format!("{c:?}"), format!("{:?}", c.admin_database_url)] {
            assert!(
                !shown.contains("canary_9f3e") && !shown.contains("owner_canary"),
                "{shown}"
            );
        }
        let (served, owner) = c.split_owner();
        assert_eq!(owner.as_ref().map(OwnerUrl::as_str), Some(canary));
        assert_eq!(
            served.admin_database_url, None,
            "the served settings hold no owner"
        );
        assert!(format!("{served:?}").contains("admin_database_url: None"));
    }

    #[test]
    fn the_schema_check_pause_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.schema_check_max.as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(30_000));
        assert_eq!(ms(&[("ZN_SCHEMA_CHECK_MAX_MS", "1000")]), Ok(1000));
        assert_eq!(ms(&[("ZN_SCHEMA_CHECK_MAX_MS", "600000")]), Ok(600_000));
        for bad in ["999", "600001", "0", "x", "-1"] {
            let got = ms(&[("ZN_SCHEMA_CHECK_MAX_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_SCHEMA_CHECK_MAX_MS: ZN-H501")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_logic_input_limit_is_read_at_its_bounds() {
        let input = |vars: &[(&'static str, &'static str)]| {
            with(vars)
                .map(|c| c.logic.limits.input_bytes)
                .map_err(|e| e.to_string())
        };
        assert_eq!(input(&[]), Ok(32 << 20), "the default");
        assert_eq!(input(&[("ZN_LOGIC_INPUT_BYTES", "65536")]), Ok(65_536));
        assert_eq!(input(&[("ZN_LOGIC_INPUT_BYTES", "67108864")]), Ok(64 << 20));
        for bad in ["65535", "67108865", "x"] {
            let got = input(&[("ZN_LOGIC_INPUT_BYTES", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_LOGIC_INPUT_BYTES: ZN-L613")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_holds_refresh_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.holds_refresh.as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(5_000));
        assert_eq!(ms(&[("ZN_HOLDS_REFRESH_MS", "1000")]), Ok(1000));
        assert_eq!(ms(&[("ZN_HOLDS_REFRESH_MS", "600000")]), Ok(600_000));
        for bad in ["999", "600001", "0", "x", "-1"] {
            let got = ms(&[("ZN_HOLDS_REFRESH_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_HOLDS_REFRESH_MS: ZN-H504")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_tenant_refresh_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.tenant_refresh.as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(2_000));
        assert_eq!(ms(&[("ZN_TENANT_REFRESH_MS", "100")]), Ok(100));
        assert_eq!(ms(&[("ZN_TENANT_REFRESH_MS", "600000")]), Ok(600_000));
        for bad in ["99", "600001", "0", "x", "-1"] {
            let got = ms(&[("ZN_TENANT_REFRESH_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_TENANT_REFRESH_MS: ZN-H506")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_change_log_keeps_its_rows_twice_the_longest_ttl() {
        let secs = |v: &str| {
            with(&[("ZN_TENANT_CACHE_SECONDS", v)])
                .map(|c| c.tenant_cache.as_secs())
                .map_err(|e| e.to_string())
        };
        let max = MAX_TENANT_CACHE_SECONDS.to_string();
        assert_eq!(secs(&max), Ok(MAX_TENANT_CACHE_SECONDS));
        assert!(secs(&(MAX_TENANT_CACHE_SECONDS + 1).to_string()).is_err());
        // Raising the TTL's maximum without the retention would purge changes a cache still needs.
        assert_eq!(
            u64::from(zn_sql::control::changes::CHANGES_KEPT_SECONDS),
            2 * MAX_TENANT_CACHE_SECONDS
        );
    }

    #[test]
    fn the_partition_settings_are_read_and_bounded() {
        let read = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| {
                    (
                        c.partitions_ahead.get(),
                        c.partition_check.get().as_millis(),
                        c.install_options().partitions_ahead.get(),
                    )
                })
                .map_err(|e| e.to_string())
        };
        assert_eq!(read(&[]), Ok((3, 60_000, 3)));
        assert_eq!(read(&[("ZN_PARTITIONS_AHEAD", "1")]), Ok((1, 60_000, 1)));
        assert_eq!(read(&[("ZN_PARTITIONS_AHEAD", "24")]), Ok((24, 60_000, 24)));
        assert_eq!(read(&[("ZN_PARTITION_CHECK_MS", "1000")]), Ok((3, 1000, 3)));
        assert_eq!(
            read(&[("ZN_PARTITION_CHECK_MS", "3600000")]),
            Ok((3, 3_600_000, 3))
        );
        for bad in ["0", "25", "x"] {
            let got = read(&[("ZN_PARTITIONS_AHEAD", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_PARTITIONS_AHEAD: ZN-M150")),
                "{bad:?}: {got:?}"
            );
        }
        for bad in ["999", "3600001", "x"] {
            let got = read(&[("ZN_PARTITION_CHECK_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_PARTITION_CHECK_MS: ZN-M159")),
                "{bad:?}: {got:?}"
            );
        }
        let statement = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| {
                    (
                        c.partition_statement.millis(),
                        c.install_options().partition_statement.millis(),
                    )
                })
                .map_err(|e| e.to_string())
        };
        assert_eq!(statement(&[]), Ok((60_000, 60_000)));
        for (given, ms) in [("1000", 1000), ("3600000", 3_600_000)] {
            assert_eq!(
                statement(&[("ZN_PARTITION_STATEMENT_MS", given)]),
                Ok((ms, ms))
            );
        }
        for bad in ["999", "3600001", "x"] {
            let got = statement(&[("ZN_PARTITION_STATEMENT_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_PARTITION_STATEMENT_MS: ZN-M156")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_secrets_settings_are_read_and_refused_with_the_secret_code() {
        let got = with(&[]).map(|c| c.secrets).map_err(|e| e.to_string());
        assert_eq!(got, Ok(zn_secret::Settings::default()));
        let set = with(&[
            ("ZN_KEY_FILE", "/run/secrets/znova.key"),
            ("ZN_SECRET_USES", "1024"),
        ])
        .map(|c| (c.secrets.key_file, c.secrets.limits.uses))
        .map_err(|e| e.to_string());
        assert_eq!(
            set,
            Ok((Some(PathBuf::from("/run/secrets/znova.key")), 1024))
        );
        for (var, bad) in [
            ("ZN_SECRET_USES", "1025"),
            ("ZN_SECRET_MAX_BYTES", "0"),
            ("ZN_KEY_VERSION", "x"),
            ("ZN_KEY_FILE", "relative.key"),
        ] {
            let got = with(&[(var, bad)]).map(|_| ()).map_err(|e| e.to_string());
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}: ZN-G856: "))),
                "{var}={bad}: {got:?}"
            );
        }
    }

    #[test]
    fn trusted_proxies_default_to_nobody_and_refuse_every_address() {
        let read = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.trusted_proxies)
                .map_err(|e| e.to_string())
        };
        assert_eq!(read(&[]), Ok(crate::proxy::TrustedProxies::default()));
        assert_eq!(
            read(&[("ZN_TRUSTED_PROXIES", " ")]),
            Ok(crate::proxy::TrustedProxies::default())
        );
        let set = read(&[("ZN_TRUSTED_PROXIES", "10.0.0.0/8, 2001:db8::1")]).expect("a list");
        assert!(set.trusts("10.2.3.4".parse().expect("ip")));
        assert!(set.trusts("2001:db8::1".parse().expect("ip")));
        assert!(!set.trusts("192.0.2.1".parse().expect("ip")));
        for (bad, why) in [
            ("0.0.0.0/0", "wider than a /8"),
            ("10.0.0.0/8,::/0", "wider than a /16"),
            ("lb.internal", "not an address"),
        ] {
            let got = read(&[("ZN_TRUSTED_PROXIES", bad)]);
            assert!(
                got.as_ref().is_err_and(
                    |e| e.starts_with("ZN-H430: ZN_TRUSTED_PROXIES:") && e.contains(why)
                ),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn filter_limits_have_defaults_bounds_and_an_order() {
        use zn_engine::compile::FilterLimits;
        let read = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.reads.filter)
                .map_err(|e| e.to_string())
        };
        assert_eq!(read(&[]), Ok(FilterLimits::DEFAULT));
        assert_eq!(
            read(&[
                ("ZN_FILTER_NODES", "1"),
                ("ZN_FILTER_VALUES", "1"),
                ("ZN_FILTER_LIST_VALUES", "1"),
            ]),
            Ok(FilterLimits {
                nodes: 1,
                list_values: 1,
                values: 1
            })
        );
        assert_eq!(
            read(&[
                ("ZN_FILTER_NODES", "10000"),
                ("ZN_FILTER_VALUES", "30000"),
                ("ZN_FILTER_LIST_VALUES", "30000"),
            ]),
            Ok(FilterLimits {
                nodes: 10_000,
                list_values: 30_000,
                values: 30_000
            })
        );
        // A lower total pulls the default list limit down with it.
        assert_eq!(
            read(&[("ZN_FILTER_VALUES", "500")]).map(|f| f.list_values),
            Ok(500)
        );
        for (pairs, var) in [
            (&[("ZN_FILTER_NODES", "0")][..], "ZN_FILTER_NODES"),
            (&[("ZN_FILTER_NODES", "10001")][..], "ZN_FILTER_NODES"),
            (&[("ZN_FILTER_VALUES", "0")][..], "ZN_FILTER_VALUES"),
            (&[("ZN_FILTER_VALUES", "30001")][..], "ZN_FILTER_VALUES"),
            (
                &[("ZN_FILTER_LIST_VALUES", "0")][..],
                "ZN_FILTER_LIST_VALUES",
            ),
            (
                &[
                    ("ZN_FILTER_VALUES", "100"),
                    ("ZN_FILTER_LIST_VALUES", "101"),
                ][..],
                "ZN_FILTER_LIST_VALUES",
            ),
            // The list is checked against the default total when the total is not set.
            (
                &[("ZN_FILTER_LIST_VALUES", "5001")][..],
                "ZN_FILTER_LIST_VALUES",
            ),
        ] {
            let got = read(pairs);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{pairs:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_suspended_refresh_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.suspended_refresh.as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(2_000));
        // The shortest refresh needs a read deadline below 1,080 ms (the default 5,000 is not).
        assert_eq!(
            ms(&[
                ("ZN_SUSPENDED_REFRESH_MS", "100"),
                ("ZN_SUSPENDED_READ_MS", "1000")
            ]),
            Ok(100)
        );
        assert_eq!(ms(&[("ZN_SUSPENDED_REFRESH_MS", "600000")]), Ok(600_000));
        for bad in ["99", "600001", "0", "x", "-1"] {
            let got = ms(&[("ZN_SUSPENDED_REFRESH_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_SUSPENDED_REFRESH_MS: ZN-H511")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_ready_cache_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.ready_cache.as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(1_000));
        assert_eq!(ms(&[("ZN_READY_CACHE_MS", "100")]), Ok(100));
        assert_eq!(ms(&[("ZN_READY_CACHE_MS", "60000")]), Ok(60_000));
        for bad in ["99", "60001", "0", "x", "-1"] {
            let got = ms(&[("ZN_READY_CACHE_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_READY_CACHE_MS: ZN-H513")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_suspended_read_deadline_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.suspended_read.as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(5_000));
        assert_eq!(ms(&[("ZN_SUSPENDED_READ_MS", "100")]), Ok(100));
        // The longest deadline needs a refresh above 55,556 ms (600,000 / 10.8).
        assert_eq!(
            ms(&[
                ("ZN_SUSPENDED_READ_MS", "600000"),
                ("ZN_SUSPENDED_REFRESH_MS", "600000")
            ]),
            Ok(600_000)
        );
        for bad in ["99", "600001", "0", "x", "-1"] {
            let got = ms(&[("ZN_SUSPENDED_READ_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_SUSPENDED_READ_MS: ZN-H514")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_suspended_read_deadline_stays_below_what_makes_one_failure_stale() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.suspended_read.as_millis())
                .map_err(|e| e.to_string())
        };
        assert!(read_fits(21_599, 2_000) && !read_fits(21_600, 2_000));
        assert!(read_fits(1_079, 100) && !read_fits(1_080, 100));
        assert!(
            !read_fits(u64::MAX, u64::MAX),
            "saturates instead of overflowing"
        );
        // At the shortest refresh: 1,079 ms is the last deadline taken, 1,080 is refused.
        let at = |read: &str| {
            ms(&[
                ("ZN_SUSPENDED_REFRESH_MS", "100"),
                ("ZN_SUSPENDED_READ_MS", read),
            ])
        };
        assert_eq!(at("1079"), Ok(1_079));
        // The default 5,000 ms deadline with a refresh of 416 ms or less is refused.
        let default_read = |refresh: &str| ms(&[("ZN_SUSPENDED_REFRESH_MS", refresh)]);
        assert_eq!(default_read("463"), Ok(5_000));
        for (got, what) in [
            (at("1080"), "the limit"),
            (at("600000"), "far past it"),
            (default_read("462"), "the default deadline past the limit"),
            (default_read("416"), "the refresh the review named"),
        ] {
            assert!(
                got.as_ref().is_err_and(|e| e
                    .starts_with("ZN-H430: ZN_SUSPENDED_READ_MS: ZN-H514: ")
                    && e.contains("is not below")),
                "{what}: {got:?}"
            );
        }
        // A bad refresh is reported as the refresh's own error, not the deadline's.
        let bad = ms(&[("ZN_SUSPENDED_REFRESH_MS", "x")]);
        assert!(
            bad.as_ref().is_err_and(|e| e.contains("ZN-H511")),
            "{bad:?}"
        );
    }

    #[test]
    fn the_concurrent_lock_wait_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.install.concurrent_lock.millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(600_000), "the default");
        assert_eq!(ms(&[("ZN_INSTALL_CONCURRENT_LOCK_MS", "1000")]), Ok(1000));
        assert_eq!(
            ms(&[("ZN_INSTALL_CONCURRENT_LOCK_MS", "86400000")]),
            Ok(86_400_000)
        );
        assert_eq!(
            ms(&[("ZN_INSTALL_CONCURRENT_LOCK_MS", "")]),
            Ok(600_000),
            "empty is unset, as for every setting"
        );
        for bad in ["0", "999", "86400001", "x", "-5", "1e3"] {
            let got = ms(&[("ZN_INSTALL_CONCURRENT_LOCK_MS", bad)]);
            assert!(
                got.as_ref().is_err_and(
                    |e| e.starts_with("ZN-H430: ZN_INSTALL_CONCURRENT_LOCK_MS: ZN-S397")
                ),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_ready_ping_deadline_follows_the_point_timeout_and_is_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.ready_ping.as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(
            ms(&[]),
            Ok(3_000),
            "the default point timeout plus a second"
        );
        assert_eq!(
            ms(&[("ZN_DB_POINT_STATEMENT_TIMEOUT_MS", "5000")]),
            Ok(6_000)
        );
        assert_eq!(
            ms(&[("ZN_DB_POINT_STATEMENT_TIMEOUT_MS", "3600000")]),
            Ok(600_000),
            "the derived default stays within the range"
        );
        assert_eq!(ms(&[("ZN_READY_PING_MS", "100")]), Ok(100));
        assert_eq!(ms(&[("ZN_READY_PING_MS", "600000")]), Ok(600_000));
        for bad in ["99", "600001", "0", "x", "-1"] {
            let got = ms(&[("ZN_READY_PING_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_READY_PING_MS: ZN-H515")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn the_job_metric_settings_are_read_and_bounded() {
        let got = |pairs: &[(&'static str, &'static str)]| {
            with(pairs)
                .map(|c| {
                    let m = c.jobs_metrics;
                    (m.kinds, m.depth_every.as_millis(), m.depth_cap)
                })
                .map_err(|e| e.to_string())
        };
        assert_eq!(got(&[]), Ok((32, 15_000, 10_000)));
        assert_eq!(
            got(&[
                ("ZN_JOBS_METRIC_KINDS", "1"),
                ("ZN_JOBS_DEPTH_MS", "1000"),
                ("ZN_JOBS_DEPTH_CAP", "1")
            ]),
            Ok((1, 1_000, 1))
        );
        assert_eq!(
            got(&[
                ("ZN_JOBS_METRIC_KINDS", "64"),
                ("ZN_JOBS_DEPTH_MS", "3600000"),
                ("ZN_JOBS_DEPTH_CAP", "100000")
            ]),
            Ok((64, 3_600_000, 100_000))
        );
        for (var, bad) in [
            ("ZN_JOBS_METRIC_KINDS", "0"),
            ("ZN_JOBS_METRIC_KINDS", "65"),
            ("ZN_JOBS_DEPTH_MS", "999"),
            ("ZN_JOBS_DEPTH_MS", "3600001"),
            ("ZN_JOBS_DEPTH_CAP", "0"),
            ("ZN_JOBS_DEPTH_CAP", "100001"),
            ("ZN_JOBS_DEPTH_CAP", "x"),
        ] {
            let refused = got(&[(var, bad)]);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={bad}: {refused:?}"
            );
        }
    }

    #[test]
    fn the_keyset_split_budget_is_bounded_by_what_an_index_holds() {
        // Unset: 9. In range: 1 (the nested form alone) and 61 (30 nullable terms split whole).
        let budget = |vars: &[(&str, &str)]| {
            with(vars)
                .map(|c| c.reads.keyset_split_branches)
                .map_err(|e| e.to_string())
        };
        assert_eq!(budget(&[]), Ok(9));
        assert_eq!(budget(&[("ZN_KEYSET_SPLIT_BRANCHES", "1")]), Ok(1));
        assert_eq!(budget(&[("ZN_KEYSET_SPLIT_BRANCHES", "61")]), Ok(61));
        // What each sends, for `terms` nullable terms then `id`, all held by an index.
        let branches = |terms: usize, setting: usize| {
            use zn_sql::query::{Col, Dir, OrderBy, Value};
            let col = |name: &str| Col {
                alias: zn_sql::Ident::new("t0").unwrap_or_else(|e| panic!("{e}")),
                column: zn_sql::Ident::new(name).unwrap_or_else(|e| panic!("{e}")),
            };
            let mut order: Vec<OrderBy> = (0..terms)
                .map(|i| OrderBy {
                    col: col(&format!("c{i}")),
                    dir: Dir::Asc,
                    nulls_first: false,
                })
                .collect();
            order.push(OrderBy {
                col: col("id"),
                dir: Dir::Asc,
                nulls_first: false,
            });
            let after: Vec<Option<Value>> = (0..=terms)
                .map(|i| Some(Value::Int(i64::try_from(i).unwrap_or(0))))
                .collect();
            let mut nullable = vec![true; terms];
            nullable.push(false);
            zn_sql::keyset::split(&order, &after, &nullable, terms + 1, setting)
        };
        let one = branches(30, 1);
        assert_eq!(one.branches, vec![one.nested.clone()], "1: the nested form");
        assert_eq!(
            branches(30, 61).branches.len(),
            61,
            "61: thirty terms whole"
        );
        // Five nullable runs need 11 branches; under 9 the first four are split (8) and one tail
        // holds the fifth and `id`, nested.
        let cut = branches(5, 9);
        assert_eq!(cut.branches.len(), 9);
        assert!(
            matches!(&cut.branches[0], zn_sql::query::Cond::And(parts) if parts.len() == 5),
            "four equalities, then the nested rest: {:?}",
            cut.branches[0]
        );
        for bad in ["0", "62", "nine"] {
            let got = budget(&[("ZN_KEYSET_SPLIT_BRANCHES", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_KEYSET_SPLIT_BRANCHES")),
                "{bad}: {got:?}"
            );
        }
    }

    // ── the relaxed-column view ──

    #[test]
    fn the_relaxed_view_settings_are_read_and_bounded() {
        let view = |vars: &[(&str, &str)]| {
            with(vars)
                .map(|c| (c.relaxed.wait.as_millis(), c.relaxed.refresh.as_millis()))
                .map_err(|e| e.to_string())
        };
        assert_eq!(view(&[]), Ok((30_000, 2_000)));
        assert_eq!(
            view(&[
                ("ZN_RELAX_WAIT_MS", "3600000"),
                ("ZN_RELAXED_REFRESH_MS", "100")
            ]),
            Ok((3_600_000, 100))
        );
        for bad in ["999", "3600001", "x"] {
            let got = view(&[("ZN_RELAX_WAIT_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_RELAX_WAIT_MS: ZN-H536")),
                "{bad}: {got:?}"
            );
        }
        for bad in ["99", "600001", "x"] {
            let got = view(&[("ZN_RELAXED_REFRESH_MS", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_RELAXED_REFRESH_MS: ZN-H537")),
                "{bad}: {got:?}"
            );
        }
        let Ok(config) = with(&[]) else {
            panic!("the defaults are valid");
        };
        assert_eq!(config.install_options().relax_wait.as_millis(), 30_000);
    }

    #[test]
    fn a_start_is_refused_unless_the_relax_wait_is_above_what_the_view_needs() {
        let start = |vars: &[(&str, &str)]| with(vars).map_err(|e| e.to_string());
        // The defaults need 3.2 x 2,000 + 8,000 + 1,000 = 15,400 ms.
        let Ok(config) = start(&[]) else {
            panic!("the defaults are valid");
        };
        assert_eq!(config.relax_needed().as_millis(), 15_400);
        let reading = config.relax_reading();
        assert_eq!(
            (
                reading.deadline.as_millis(),
                reading.wait.as_millis(),
                reading.statement.as_millis()
            ),
            (2_000, 30_000, 8_000)
        );
        assert!(start(&[("ZN_RELAX_WAIT_MS", "15401")]).is_ok());
        let at = start(&[("ZN_RELAX_WAIT_MS", "15400")]);
        assert_eq!(
            at,
            Err(
                "ZN-H430: ZN_RELAX_WAIT_MS: ZN-H535: 15400 ms is not above 15400 ms: 3.2 times \
                 ZN_RELAXED_REFRESH_MS (2000 ms), ZN_DB_RANGE_STATEMENT_TIMEOUT_MS (8000 ms) and \
                 1,000 ms"
                    .to_owned()
            )
        );
        // Each term counts: a longer refresh or statement timeout needs a longer G; the scanner's
        // connection wait does not.
        for longer in [
            ("ZN_RELAXED_REFRESH_MS", "10000"),
            ("ZN_DB_RANGE_STATEMENT_TIMEOUT_MS", "25000"),
        ] {
            let got = start(&[longer]);
            assert!(
                got.as_ref().is_err_and(|e| e.contains("ZN-H535")),
                "{longer:?}: {got:?}"
            );
        }
        assert!(start(&[("ZN_DB_WAIT_MS", "17000")]).is_ok());
    }

    // ── the audit role (docs/decisions.md 7.7 "Writer definers") ──

    #[test]
    fn the_audit_role_is_read_and_differs_from_the_other_roles() {
        let default = with(&[]).map(|c| c.audit_role.ident().as_str().to_owned());
        assert_eq!(default, Ok("zn_audit".to_owned()));
        let named = with(&[("ZN_AUDIT_ROLE", "ops_audit")])
            .map(|c| c.audit_role.ident().as_str().to_owned());
        assert_eq!(named, Ok("ops_audit".to_owned()));
        for (vars, wanted) in [
            (
                vec![("ZN_AUDIT_ROLE", "zn_app")],
                "ZN-H430: ZN_AUDIT_ROLE: must differ",
            ),
            (
                vec![("ZN_AUDIT_ROLE", "zn_control")],
                "ZN-H430: ZN_AUDIT_ROLE: must differ",
            ),
            (
                vec![("ZN_AUDIT_ROLE", "zn_across")],
                "ZN-H430: ZN_AUDIT_ROLE: must differ",
            ),
            (
                vec![("ZN_ACROSS_ROLE", "ops_x"), ("ZN_AUDIT_ROLE", "ops_x")],
                "ZN-H430: ZN_AUDIT_ROLE: must differ",
            ),
            (
                vec![("ZN_AUDIT_ROLE", "pg_read_all_data")],
                "ZN-H430: ZN_AUDIT_ROLE: ZN-S340",
            ),
            (
                vec![("ZN_AUDIT_ROLE", "Not-An-Ident")],
                "ZN-H430: ZN_AUDIT_ROLE:",
            ),
        ] {
            let got = with(&vars).map(|_| ()).map_err(|e| e.to_string());
            assert!(
                got.as_ref().is_err_and(|e| e.starts_with(wanted)),
                "{vars:?}: {got:?}"
            );
        }
    }

    // ── the filestore | docs/decisions.md 7.8 ──

    #[test]
    fn files_settings_are_read_and_refused_with_their_code() {
        let got = with(&[]).map(|c| c.files).map_err(|e| e.to_string());
        assert_eq!(got, Ok(zn_files::Settings::default()));
        let local = with(&[
            ("ZN_FILES_STORE", "local"),
            ("ZN_FILES_DIR", "/srv/files"),
            ("ZN_FILES_SPOOL_DIR", "/srv/spool"),
            ("ZN_FILES_UPLOADS", "64"),
        ])
        .map(|c| (c.files.store.is_some(), c.files.uploads))
        .map_err(|e| e.to_string());
        assert_eq!(local, Ok((true, 64)));
        let refused = with(&[("ZN_FILES_UPLOADS", "0")])
            .map(|_| ())
            .map_err(|e| e.to_string());
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-H430: ZN_FILES_UPLOADS: ZN-F245")),
            "{refused:?}"
        );
    }

    #[test]
    fn breached_list_settings_are_read_at_their_limits() {
        let read = |vars: &[(&str, &str)]| {
            with(vars).map_err(|e| e.to_string()).map(|c| {
                assert_eq!(c.auth.validate(), Ok(()), "{vars:?}");
                (
                    c.auth.breached,
                    c.auth.breached_timeout,
                    c.auth.breached_max_bytes,
                    c.auth.breached_max_shards,
                )
            })
        };
        assert_eq!(
            read(&[]),
            Ok((
                zn_auth::BreachedFile::Off,
                Duration::from_secs(2),
                1 << 36,
                65_536
            )),
            "off, and the other settings at their defaults"
        );
        assert_eq!(
            read(&[
                ("ZN_BREACHED_FILE", " off "),
                ("ZN_BREACHED_TIMEOUT_MS", "100"),
                ("ZN_BREACHED_MAX_BYTES", "1024"),
                ("ZN_BREACHED_MAX_SHARDS", "1"),
            ]),
            Ok((
                zn_auth::BreachedFile::Off,
                Duration::from_millis(100),
                1024,
                1
            ))
        );
        assert_eq!(
            read(&[
                ("ZN_BREACHED_FILE", "/srv/zn/breached.bin"),
                ("ZN_BREACHED_TIMEOUT_MS", "60000"),
                ("ZN_BREACHED_MAX_BYTES", "1099511627776"),
                ("ZN_BREACHED_MAX_SHARDS", "1048576"),
            ]),
            Ok((
                zn_auth::BreachedFile::Path("/srv/zn/breached.bin".into()),
                Duration::from_mins(1),
                1 << 40,
                1 << 20
            ))
        );
        for (var, value) in [
            ("ZN_BREACHED_FILE", "   "),
            ("ZN_BREACHED_TIMEOUT_MS", "99"),
            ("ZN_BREACHED_TIMEOUT_MS", "60001"),
            ("ZN_BREACHED_MAX_BYTES", "1023"),
            ("ZN_BREACHED_MAX_BYTES", "1099511627777"),
            ("ZN_BREACHED_MAX_SHARDS", "0"),
            ("ZN_BREACHED_MAX_SHARDS", "1048577"),
        ] {
            let got = read(&[(var, value)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn the_audit_settings_take_their_range() {
        let c = with(&[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(c.audit.body, zn_sql::audit::BodyLimit::DEFAULT);
        assert_eq!(c.audit.verify_page, zn_sql::audit::VerifyPage::DEFAULT);
        assert_eq!(
            c.audit.verify_statement,
            zn_sql::audit::VerifyStatement::DEFAULT
        );
        let c = with(&[
            ("ZN_AUDIT_BODY_BYTES", "1048576"),
            ("ZN_AUDIT_VERIFY_PAGE", "100"),
            ("ZN_AUDIT_VERIFY_STATEMENT_MS", "1000"),
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(c.audit.body.get(), 1_048_576);
        assert_eq!(c.auth.audit_body, c.audit.body);
        assert_eq!(c.audit.verify_page.get(), 100);
        assert_eq!(c.audit.verify_statement.get().as_millis(), 1_000);
        for (var, value, wanted) in [
            (
                "ZN_AUDIT_BODY_BYTES",
                "1023",
                "ZN-H430: ZN_AUDIT_BODY_BYTES: ZN-A560",
            ),
            (
                "ZN_AUDIT_BODY_BYTES",
                "1048577",
                "ZN-H430: ZN_AUDIT_BODY_BYTES: ZN-A560",
            ),
            (
                "ZN_AUDIT_VERIFY_PAGE",
                "99",
                "ZN-H430: ZN_AUDIT_VERIFY_PAGE: ZN-A566",
            ),
            (
                "ZN_AUDIT_VERIFY_PAGE",
                "100001",
                "ZN-H430: ZN_AUDIT_VERIFY_PAGE: ZN-A566",
            ),
            (
                "ZN_AUDIT_VERIFY_STATEMENT_MS",
                "999",
                "ZN-H430: ZN_AUDIT_VERIFY_STATEMENT_MS: ZN-A567",
            ),
        ] {
            let got = with(&[(var, value)]).map(|_| ()).map_err(|e| e.to_string());
            assert!(
                got.as_ref().is_err_and(|e| e.starts_with(wanted)),
                "{var}={value}: {got:?}"
            );
        }
    }

    #[test]
    fn an_unset_breached_file_refuses_only_the_start() {
        // Unset: the settings read (other commands and tests need no choice), the start refuses.
        let unset = with(&[]).map_err(|e| e.to_string());
        let Ok(unset) = unset else {
            panic!("{unset:?}");
        };
        assert!(!unset.breached_chosen);
        assert_eq!(unset.auth.breached, zn_auth::BreachedFile::Off);
        let refused = unset.breached_choice().map_err(|e| e.to_string());
        assert!(
            refused.as_ref().is_err_and(|e| e
                .starts_with("ZN-H430: ZN_BREACHED_FILE: ZN-A623: not set: ")
                && e.contains("or off")),
            "{refused:?}"
        );
        // Empty is refused where the settings are read: a value that names nothing.
        for value in ["   ", "\t\n"] {
            let got = with(&[("ZN_BREACHED_FILE", value)]).map_err(|e| e.to_string());
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_BREACHED_FILE: ZN-A623: ")
                        && e.contains("or off")),
                "{value:?}: {got:?}"
            );
        }
        // A choice passes both: off and a path.
        for value in ["off", "/srv/zn/breached.bin"] {
            let chosen = with(&[("ZN_BREACHED_FILE", value)]).map_err(|e| e.to_string());
            assert!(
                chosen
                    .as_ref()
                    .is_ok_and(|c| c.breached_chosen && c.breached_choice().is_ok()),
                "{value:?}: {chosen:?}"
            );
        }
    }

    #[test]
    fn off_and_a_path_are_the_breached_file_choices() {
        let file = |value: &str| {
            with(&[("ZN_BREACHED_FILE", value)])
                .map(|c| c.auth.breached)
                .map_err(|e| e.to_string())
        };
        assert_eq!(file("off"), Ok(zn_auth::BreachedFile::Off));
        assert_eq!(file("\toff\n"), Ok(zn_auth::BreachedFile::Off));
        assert_eq!(
            file("/srv/zn/breached.bin"),
            Ok(zn_auth::BreachedFile::Path("/srv/zn/breached.bin".into()))
        );
        assert_eq!(
            file(" relative/list.bin "),
            Ok(zn_auth::BreachedFile::Path("relative/list.bin".into()))
        );
        // Any other word is a path: `OFF` is a file named so, which the start then fails to open.
        assert_eq!(file("OFF"), Ok(zn_auth::BreachedFile::Path("OFF".into())));
    }

    #[test]
    fn breached_limits_read_like_the_server() {
        let limits = |vars: &[(&str, &str)]| {
            let vars: HashMap<String, String> = vars
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            breached_limits(&|k: &str| vars.get(k).cloned())
                .map(|s| (s.max_bytes, s.max_shards))
                .map_err(|e| e.to_string())
        };
        assert_eq!(limits(&[]), Ok((1 << 36, 65_536)));
        assert_eq!(
            limits(&[
                ("ZN_BREACHED_MAX_BYTES", "1024"),
                ("ZN_BREACHED_MAX_SHARDS", "1048576"),
            ]),
            Ok((1024, 1 << 20))
        );
        let refused = limits(&[("ZN_BREACHED_MAX_SHARDS", "0")]);
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.contains("ZN-H430") && e.contains("ZN_BREACHED_MAX_SHARDS")),
            "{refused:?}"
        );
    }
    #[test]
    fn the_burial_page_is_a_setting_checked_at_its_limits() {
        let page = |v: &str| with(&[("ZN_JOBS_BURY_PAGE", v)]).map(|c| c.jobs_bury_page);
        assert_eq!(with(&[]).map(|c| c.jobs_bury_page), Ok(1_000));
        assert_eq!(page("1"), Ok(1));
        assert_eq!(page("10000"), Ok(10_000));
        for value in ["0", "10001"] {
            let refused = page(value).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_BURY_PAGE")),
                "{value}: {refused:?}"
            );
        }
    }

    #[test]
    fn the_sweep_settings_are_checked_at_their_limits() {
        let sweep = |vars: &[(&str, &str)]| with(vars).map(|c| c.jobs_sweep);
        assert_eq!(sweep(&[]), Ok(zn_jobs::SweepConfig::default()));
        let hours = |h: u64| Duration::from_secs(h * 3600);
        for var in ["ZN_JOBS_KEEP_DONE_H", "ZN_JOBS_KEEP_DEAD_H"] {
            let keep = |v: &str| {
                sweep(&[(var, v)]).map(|c| {
                    if var == "ZN_JOBS_KEEP_DONE_H" {
                        c.keep_done
                    } else {
                        c.keep_dead
                    }
                })
            };
            assert_eq!(keep("24"), Ok(hours(24)), "{var}");
            assert_eq!(keep("8760"), Ok(hours(8760)), "{var}");
            for value in ["23", "0", "8761", "1.5"] {
                let refused = keep(value).map_err(|e| e.to_string());
                assert!(
                    refused
                        .as_ref()
                        .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                    "{var}={value}: {refused:?}"
                );
            }
        }
        let page = |v: &str| sweep(&[("ZN_JOBS_SWEEP_PAGE", v)]).map(|c| c.page);
        assert_eq!(page("100"), Ok(100));
        assert_eq!(page("10000"), Ok(10_000));
        for value in ["99", "10001"] {
            let refused = page(value).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_SWEEP_PAGE")),
                "{value}: {refused:?}"
            );
        }
    }

    #[test]
    fn the_job_payload_limit_is_a_setting_checked_at_its_limits() {
        let max = |v: &str| with(&[("ZN_JOBS_PAYLOAD_BYTES", v)]).map(|c| c.jobs_payload_bytes);
        assert_eq!(with(&[]).map(|c| c.jobs_payload_bytes), Ok(65_536));
        assert_eq!(max("1024"), Ok(1_024));
        assert_eq!(max("1048576"), Ok(1_048_576));
        for value in ["1023", "1048577"] {
            let refused = max(value).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_PAYLOAD_BYTES")),
                "{value}: {refused:?}"
            );
        }
    }

    #[test]
    fn the_blocking_pool_is_a_setting_and_file_work_holds_at_most_half_of_it() {
        let threads = |pairs: &[(&str, &str)]| with(pairs).map(|c| c.blocking_threads);
        assert_eq!(threads(&[]), Ok(512));
        assert_eq!(threads(&[("ZN_BLOCKING_THREADS", "16")]), Ok(16));
        assert_eq!(threads(&[("ZN_BLOCKING_THREADS", "65536")]), Ok(65_536));
        for value in ["15", "65537", "x"] {
            let refused = threads(&[("ZN_BLOCKING_THREADS", value)]).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_BLOCKING_THREADS")),
                "{value}: {refused:?}"
            );
        }
        // With a filestore, the steps at most half: the default 64 needs 128, whatever the uploads.
        let store = [
            ("ZN_FILES_STORE", "local"),
            ("ZN_FILES_DIR", "/srv/files"),
            ("ZN_FILES_SPOOL_DIR", "/srv/spool"),
        ];
        let with_store = |n: &str| {
            let mut pairs = store.to_vec();
            pairs.push(("ZN_BLOCKING_THREADS", n));
            threads(&pairs).map_err(|e| e.to_string())
        };
        assert_eq!(with_store("128"), Ok(128), "at the limit");
        let past = with_store("127");
        assert!(
            past.as_ref().is_err_and(|e| e
                .starts_with("ZN-H430: ZN_BLOCKING_THREADS: 127 is below twice")
                && e.contains("(64)")),
            "{past:?}"
        );
        // Fewer steps fit a smaller pool; without a store any pool fits.
        let mut fewer = store.to_vec();
        fewer.extend([
            ("ZN_FILES_STORE_STEPS", "8"),
            ("ZN_FILES_UPLOADS", "4096"),
            ("ZN_BLOCKING_THREADS", "16"),
        ]);
        assert_eq!(threads(&fewer), Ok(16));
        assert_eq!(threads(&[("ZN_BLOCKING_THREADS", "16")]), Ok(16));
        assert_eq!(blocking_threads(&|_: &str| None), Ok(512));
    }

    #[test]
    fn the_password_sets_per_user_are_settings_checked_at_their_limits() {
        let sets = |pairs: &[(&str, &str)]| {
            with(pairs).map(|c| {
                let a = &c.auth;
                (a.password_sets_per_actor.burst, a.password_set_actors)
            })
        };
        assert_eq!(sets(&[]), Ok((30, 10_000)));
        assert_eq!(
            with(&[]).map(|c| c.auth.password_sets_per_actor.per),
            Ok(Duration::from_mins(1))
        );
        let per = "ZN_AUTH_PASSWORD_SETS_PER_MINUTE";
        let actors = "ZN_AUTH_PASSWORD_SET_ACTORS";
        assert_eq!(sets(&[(per, "1")]), Ok((1, 10_000)));
        assert_eq!(sets(&[(per, "60000")]), Ok((60_000, 10_000)));
        assert_eq!(sets(&[(actors, "4")]), Ok((30, 4)));
        assert_eq!(sets(&[(actors, "1000000")]), Ok((30, 1_000_000)));
        for (var, value) in [
            (per, "0"),
            (per, "60001"),
            (actors, "3"),
            (actors, "1000001"),
        ] {
            let refused = sets(&[(var, value)]).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {refused:?}"
            );
        }
    }

    #[test]
    fn the_unhandled_grace_is_a_setting_checked_at_its_limits() {
        let grace =
            |v: &str| with(&[("ZN_JOBS_UNHANDLED_GRACE_H", v)]).map(|c| c.jobs_unhandled_grace);
        assert_eq!(
            with(&[]).map(|c| c.jobs_unhandled_grace),
            Ok(zn_jobs::UNHANDLED_GRACE)
        );
        assert_eq!(grace("1"), Ok(Duration::from_hours(1)));
        assert_eq!(grace("720"), Ok(zn_jobs::MAX_UNHANDLED_GRACE));
        for value in ["0", "721", "1.5"] {
            let refused = grace(value).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_UNHANDLED_GRACE_H")),
                "{value}: {refused:?}"
            );
        }
    }

    #[test]
    fn the_write_allowances_are_settings_checked_at_their_limits() {
        let writes = |pairs: &[(&str, &str)]| with(pairs).map(|c| c.writes);
        assert_eq!(writes(&[]), Ok(crate::writes::WriteSettings::default()));
        let edge = writes(&[
            ("ZN_WRITES_PER_MINUTE", "1"),
            ("ZN_WRITE_JOB_PER_MINUTE", "101"),
            ("ZN_WRITE_ROWS_PER_TOKEN", "100"),
            ("ZN_WRITE_PRINCIPALS", "4"),
            ("ZN_WRITE_TENANT_STAFF", "4"),
            ("ZN_WRITE_TENANT_PORTAL", "4"),
        ]);
        assert_eq!(
            edge.map(|w| (w.allowance, w.rows_per_unit, w.page_cost())),
            Ok((
                zn_auth::allowance::AllowanceSettings {
                    per_minute: 1,
                    job_per_minute: 101,
                    principals: 4,
                    tenant_staff: 4,
                    tenant_portal: 4,
                },
                100,
                101
            ))
        );
        let top = writes(&[
            ("ZN_WRITES_PER_MINUTE", "1000000"),
            ("ZN_WRITE_JOB_PER_MINUTE", "1000000"),
            ("ZN_WRITE_ROWS_PER_TOKEN", "1000000"),
            ("ZN_WRITE_PRINCIPALS", "1000000"),
            ("ZN_WRITE_TENANT_STAFF", "1000000"),
            ("ZN_WRITE_TENANT_PORTAL", "1000000"),
        ]);
        assert!(top.is_ok(), "{top:?}");
        // A smaller bound lowers the caps' defaults to it.
        assert_eq!(
            writes(&[("ZN_WRITE_PRINCIPALS", "50")]).map(|w| w.allowance.tenant_staff),
            Ok(50)
        );
        for (var, value) in [
            ("ZN_WRITES_PER_MINUTE", "0"),
            ("ZN_WRITES_PER_MINUTE", "1000001"),
            ("ZN_WRITE_JOB_PER_MINUTE", "100"),
            ("ZN_WRITE_JOB_PER_MINUTE", "1000001"),
            ("ZN_WRITE_ROWS_PER_TOKEN", "0"),
            ("ZN_WRITE_ROWS_PER_TOKEN", "1000001"),
            ("ZN_WRITE_PRINCIPALS", "3"),
            ("ZN_WRITE_PRINCIPALS", "1000001"),
            ("ZN_WRITE_TENANT_STAFF", "3"),
            ("ZN_WRITE_TENANT_STAFF", "100001"),
            ("ZN_WRITE_TENANT_PORTAL", "3"),
            ("ZN_WRITE_TENANT_PORTAL", "100001"),
        ] {
            let refused = writes(&[(var, value)]).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-H430: {var}"))),
                "{var}={value}: {refused:?}"
            );
        }
        // A job page's cost above the job lane's burst could never run: refused.
        let refused = writes(&[
            ("ZN_WRITE_ROWS_PER_TOKEN", "1"),
            ("ZN_WRITE_JOB_PER_MINUTE", "10000"),
        ])
        .map_err(|e| e.to_string());
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-H430: ZN_WRITE_JOB_PER_MINUTE")),
            "{refused:?}"
        );
    }

    #[test]
    fn the_delete_walk_page_is_a_setting_within_the_lock_cap() {
        let page = |vars: &[(&'static str, &'static str)]| {
            with(vars)
                .map(|c| c.cascade_inline)
                .map_err(|e| e.to_string())
        };
        assert_eq!(page(&[]), Ok(zn_logic::effects::REACH_PAGE));
        assert_eq!(page(&[("ZN_CASCADE_INLINE", "1")]), Ok(1));
        assert_eq!(page(&[("ZN_CASCADE_INLINE", "10000")]), Ok(10_000));
        // Up to the lock cap, which bounds it, and its default follows a lower cap.
        assert_eq!(
            page(&[("ZN_LOCK_CAP", "20000"), ("ZN_CASCADE_INLINE", "20000")]),
            Ok(20_000)
        );
        assert_eq!(page(&[("ZN_LOCK_CAP", "500")]), Ok(500));
        for (vars, refused) in [
            (&[("ZN_CASCADE_INLINE", "0")][..], "0"),
            (&[("ZN_CASCADE_INLINE", "10001")][..], "10001"),
            (
                &[("ZN_LOCK_CAP", "500"), ("ZN_CASCADE_INLINE", "501")][..],
                "501",
            ),
            (&[("ZN_CASCADE_INLINE", "many")][..], "many"),
        ] {
            let got = page(vars);
            assert!(
                got.as_ref().is_err_and(|e| e.contains("ZN_CASCADE_INLINE")),
                "{refused}: {got:?}"
            );
        }
    }

    // ── the longest skip of a barren tenant | jobs back-off (#718) ──

    #[test]
    fn the_longest_barren_skip_is_a_setting_checked_at_its_limits() {
        let max = |v: &str| with(&[("ZN_JOBS_BARREN_MAX_MS", v)]).map(|c| c.jobs_barren_max);
        assert_eq!(
            with(&[]).map(|c| c.jobs_barren_max),
            Ok(zn_jobs::BARREN_SKIP)
        );
        assert_eq!(max("1"), Ok(Duration::from_millis(1)));
        assert_eq!(max("3600000"), Ok(zn_jobs::MAX_BARREN_SKIP));
        for value in ["0", "3600001", "1.5"] {
            let refused = max(value).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_BARREN_MAX_MS")),
                "{value}: {refused:?}"
            );
        }
    }

    // ── settle pages | docs/decisions.md 2.2 "Settle pages" ──

    #[test]
    fn recompute_page_setting_limits() {
        let page = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.recompute_page)
                .map_err(|e| e.to_string())
        };
        assert_eq!(page(&[]), Ok(1_000));
        assert_eq!(page(&[("ZN_RECOMPUTE_PAGE", "1")]), Ok(1));
        assert_eq!(page(&[("ZN_RECOMPUTE_PAGE", "10000")]), Ok(10_000));
        for bad in ["0", "10001", "x", "-1", "1.5"] {
            let got = page(&[("ZN_RECOMPUTE_PAGE", bad)]);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_RECOMPUTE_PAGE: ZN-H508")),
                "{bad:?}: {got:?}"
            );
        }
    }

    #[test]
    fn install_cascade_wait_is_read_and_bounded() {
        let ms = |pairs: &[(&str, &str)]| {
            with(pairs)
                .map(|c| c.install.cascade_wait.get().as_millis())
                .map_err(|e| e.to_string())
        };
        assert_eq!(ms(&[]), Ok(900_000), "the default");
        assert_eq!(
            ms(&[("ZN_INSTALL_CASCADE_WAIT_MS", "0")]),
            Ok(0),
            "refuse at once"
        );
        assert_eq!(
            ms(&[("ZN_INSTALL_CASCADE_WAIT_MS", "86400000")]),
            Ok(86_400_000)
        );
        for bad in ["86400001", "-1", "x", "15m"] {
            let got = ms(&[("ZN_INSTALL_CASCADE_WAIT_MS", bad)]);
            assert!(
                got.as_ref().is_err_and(|e| {
                    e.starts_with("ZN-H430: ZN_INSTALL_CASCADE_WAIT_MS: ZN-M102")
                }),
                "{bad:?}: {got:?}"
            );
        }
    }

    // ── a page of skipped tenants lists again at once | relist (#733) ──

    #[test]
    fn the_relist_cap_is_a_setting_checked_at_its_limits() {
        let max = |v: &str| with(&[("ZN_JOBS_RELIST_MAX", v)]).map(|c| c.jobs_relist_max);
        assert_eq!(
            with(&[]).map(|c| c.jobs_relist_max),
            Ok(zn_jobs::RELIST_MAX)
        );
        assert_eq!(max("0"), Ok(0));
        assert_eq!(max("1000"), Ok(zn_jobs::MAX_RELIST));
        for value in ["1001", "-1", "1.5"] {
            let refused = max(value).map_err(|e| e.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_RELIST_MAX")),
                "{value}: {refused:?}"
            );
        }
    }

    // ── a suspended tenant's parked jobs made due again | unpark (#753) ──

    #[test]
    fn the_unpark_settings_are_checked_at_their_limits_with_their_codes() {
        let unpark = |vars: &[(&str, &str)]| with(vars).map(|c| c.jobs_unpark);
        assert_eq!(unpark(&[]), Ok(zn_jobs::UnparkConfig::default()));
        let pages = |v: &str| unpark(&[("ZN_JOBS_UNPARK_PAGES", v)]).map(|u| u.pages);
        assert_eq!(pages("1"), Ok(1));
        assert_eq!(pages("10000"), Ok(zn_jobs::MAX_UNPARK_PAGES));
        for value in ["0", "10001", "-1", "1.5"] {
            let refused = pages(value).map_err(|e| e.to_string());
            assert!(
                refused.as_ref().is_err_and(|e| e
                    .starts_with("ZN-H430: ZN_JOBS_UNPARK_PAGES: ZN-J747: expected a whole number from 1 to 10000")),
                "{value}: {refused:?}"
            );
        }
        let pass = |v: &str| unpark(&[("ZN_JOBS_UNPARK_PASS_S", v)]).map(|u| u.pass);
        assert_eq!(pass("1"), Ok(Duration::from_secs(1)));
        assert_eq!(pass("86400"), Ok(zn_jobs::MAX_UNPARK_PASS));
        for value in ["0", "86401", "-1", "1.5"] {
            let refused = pass(value).map_err(|e| e.to_string());
            assert!(
                refused.as_ref().is_err_and(|e| e
                    .starts_with("ZN-H430: ZN_JOBS_UNPARK_PASS_S: ZN-J748: expected a whole number from 1 to 86400")),
                "{value}: {refused:?}"
            );
        }
    }

    // ── the aggregate share | docs/decisions.md 8 "Aggregate share" (#606) ──

    #[test]
    fn the_aggregate_share_settings_are_checked_at_their_limits() {
        use zn_sql::db::AggregateShare;
        let share = |vars: &[(&str, &str)]| {
            with(vars)
                .map(|c| {
                    let s = c.aggregates;
                    (s.in_flight, s.per_tenant, s.wait.as_millis())
                })
                .map_err(|e| e.to_string())
        };
        let refused = |vars: &[(&str, &str)], says: &str| {
            let got = share(vars);
            assert!(
                got.as_ref().is_err_and(|e| e.starts_with(says)),
                "{vars:?}: {got:?}"
            );
        };
        // The defaults: half of the 4 scanners, half of that, a second; and in the request pool.
        assert_eq!(share(&[]), Ok((2, 1, 1000)));
        assert_eq!(
            with(&[]).map(|c| c.request_pool().aggregate_share()),
            Ok(Some(AggregateShare::for_lane(4)))
        );
        assert_eq!(with(&[]).map(|c| c.job_pool().aggregate_share()), Ok(None));
        // The lane: the scanners, or the readers without them.
        assert_eq!(share(&[("ZN_DB_SCANNERS", "9")]), Ok((4, 2, 1000)));
        assert_eq!(share(&[("ZN_DB_SCANNERS", "1")]), Ok((1, 1, 1000)));
        assert_eq!(
            share(&[("ZN_DB_SCANNERS", "0"), ("ZN_DB_READERS", "6")]),
            Ok((3, 1, 1000))
        );
        // In flight: 1 to the lane.
        assert_eq!(share(&[("ZN_AGGREGATE_IN_FLIGHT", "1")]), Ok((1, 1, 1000)));
        assert_eq!(share(&[("ZN_AGGREGATE_IN_FLIGHT", "4")]), Ok((4, 2, 1000)));
        for value in ["0", "5", "-1", "1.5"] {
            refused(
                &[("ZN_AGGREGATE_IN_FLIGHT", value)],
                "ZN-H430: ZN_AGGREGATE_IN_FLIGHT: ZN-H733: expected a whole number from 1 to 4",
            );
        }
        refused(
            &[
                ("ZN_DB_SCANNERS", "0"),
                ("ZN_DB_READERS", "2"),
                ("ZN_AGGREGATE_IN_FLIGHT", "3"),
            ],
            "ZN-H430: ZN_AGGREGATE_IN_FLIGHT: ZN-H733: expected a whole number from 1 to 2",
        );
        // Per tenant: 1 to in flight.
        let both = |n: &'static str| {
            [
                ("ZN_AGGREGATE_IN_FLIGHT", "3"),
                ("ZN_AGGREGATE_PER_TENANT", n),
            ]
        };
        assert_eq!(share(&both("1")), Ok((3, 1, 1000)));
        assert_eq!(share(&both("3")), Ok((3, 3, 1000)));
        for value in ["0", "4"] {
            refused(
                &both(value),
                "ZN-H430: ZN_AGGREGATE_PER_TENANT: ZN-H733: expected a whole number from 1 to 3",
            );
        }
        // The wait: 0 to 5,000, 0 refusing at once.
        assert_eq!(share(&[("ZN_AGGREGATE_WAIT_MS", "0")]), Ok((2, 1, 0)));
        let longer = [
            ("ZN_AGGREGATE_WAIT_MS", "5000"),
            ("ZN_DB_RANGE_STATEMENT_TIMEOUT_MS", "4999"),
        ];
        assert_eq!(share(&longer), Ok((2, 1, 5000)));
        refused(
            &[("ZN_AGGREGATE_WAIT_MS", "5001")],
            "ZN-H430: ZN_AGGREGATE_WAIT_MS: ZN-H733: expected a whole number from 0 to 5000",
        );
        // The wait and the range bound below the request deadline: 1 + 8 < 10; at it, refused.
        let sum = |wait: &'static str, range: &'static str, deadline: &'static str| {
            share(&[
                ("ZN_AGGREGATE_WAIT_MS", wait),
                ("ZN_DB_RANGE_STATEMENT_TIMEOUT_MS", range),
                ("ZN_REQUEST_TIMEOUT_MS", deadline),
            ])
        };
        assert_eq!(sum("1999", "8000", "10000"), Ok((2, 1, 1999)));
        let at = sum("2000", "8000", "10000");
        assert!(
            at.as_ref().is_err_and(|e| e.starts_with(
                "ZN-H430: ZN_AGGREGATE_WAIT_MS: ZN-H733: 2000 ms and \
                 ZN_DB_RANGE_STATEMENT_TIMEOUT_MS (8000 ms) must stay below ZN_REQUEST_TIMEOUT_MS \
                 (10000 ms)"
            )),
            "{at:?}"
        );
        assert_eq!(sum("0", "9999", "10000"), Ok((2, 1, 0)));
        assert!(sum("1", "9999", "10000").is_err());
    }

    // ── the pace of bulk jobs | docs/decisions.md 2.3 "Bulk jobs" (#898) ──

    #[test]
    fn the_bulk_pace_is_checked_at_its_limits_with_its_codes() {
        let pace = |vars: &[(&str, &str)]| with(vars).map(|c| c.bulk_pace);
        assert_eq!(pace(&[]), Ok(zn_jobs::Pace::default()));
        let run = |v: &str| pace(&[("ZN_BULK_RUN_S", v)]).map(|p| p.run());
        assert_eq!(run("1"), Ok(zn_jobs::MIN_BULK_RUN));
        assert_eq!(run("290"), Ok(zn_jobs::MAX_BULK_RUN));
        for value in ["0", "291", "-1", "1.5"] {
            let refused = run(value).map_err(|e| e.to_string());
            assert!(
                refused.as_ref().is_err_and(|e| e.starts_with(
                    "ZN-H430: ZN_BULK_RUN_S: ZN-H516: expected a whole number from 1 to 290"
                )),
                "{value}: {refused:?}"
            );
        }
        let pause = |v: &str| pace(&[("ZN_BULK_PAUSE_MS", v)]).map(|p| p.pause());
        assert_eq!(pause("0"), Ok(Duration::ZERO));
        assert_eq!(pause("60000"), Ok(zn_jobs::MAX_BULK_PAUSE));
        for value in ["60001", "-1", "1.5"] {
            let refused = pause(value).map_err(|e| e.to_string());
            assert!(
                refused.as_ref().is_err_and(|e| e.starts_with(
                    "ZN-H430: ZN_BULK_PAUSE_MS: ZN-H517: expected a whole number from 0 to 60000"
                )),
                "{value}: {refused:?}"
            );
        }
    }

    // ── a job page a delete job's reliance refused | #833 step 4 ──

    #[test]
    fn the_relied_give_up_is_a_setting_checked_at_its_limits() {
        let give_up = |v: &str| {
            with(&[("ZN_JOBS_RELIED_GIVE_UP_H", v)])
                .map(|c| c.jobs_relied_give_up)
                .map_err(|e| e.to_string())
        };
        assert_eq!(
            with(&[]).map(|c| c.jobs_relied_give_up),
            Ok(Duration::from_hours(24))
        );
        assert_eq!(give_up("1"), Ok(Duration::from_hours(1)));
        assert_eq!(give_up("720"), Ok(Duration::from_hours(720)));
        for value in ["0", "721", "1.5", "x", "-1"] {
            let refused = give_up(value);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_JOBS_RELIED_GIVE_UP_H: ZN-H519")),
                "{value}: {refused:?}"
            );
        }
    }

    // ── the live delete jobs a tenant may hold | #833 step 5b ──

    #[test]
    fn the_live_delete_jobs_are_a_setting_checked_at_its_limits() {
        let live = |v: &str| {
            with(&[("ZN_CASCADE_LIVE_JOBS", v)])
                .map(|c| c.cascade_live_jobs)
                .map_err(|e| e.to_string())
        };
        assert_eq!(with(&[]).map(|c| c.cascade_live_jobs), Ok(16));
        assert_eq!(live("1"), Ok(1));
        assert_eq!(live("1000"), Ok(1_000));
        for value in ["0", "1001", "1.5", "x", "-1"] {
            let refused = live(value);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_CASCADE_LIVE_JOBS: ZN-H529")),
                "{value}: {refused:?}"
            );
        }
    }

    // ── the revivals of an ended delete job's dead queue job | #934 ──

    #[test]
    fn the_revivals_are_a_setting_checked_at_its_limits() {
        let revivals = |v: &str| {
            with(&[("ZN_CASCADE_REVIVALS", v)])
                .map(|c| c.cascade_revivals)
                .map_err(|e| e.to_string())
        };
        assert_eq!(with(&[]).map(|c| c.cascade_revivals), Ok(3));
        assert_eq!(revivals("0"), Ok(0));
        assert_eq!(revivals("10"), Ok(10));
        for value in ["11", "1.5", "x", "-1"] {
            let refused = revivals(value);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-H430: ZN_CASCADE_REVIVALS: ZN-H530")),
                "{value}: {refused:?}"
            );
        }
    }

    #[test]
    fn the_revivals_must_come_before_the_dead_retention_purges_the_row() {
        let fits = |revivals: &str, keep: &str| {
            with(&[
                ("ZN_CASCADE_REVIVALS", revivals),
                ("ZN_JOBS_KEEP_DEAD_H", keep),
            ])
            .map(|c| c.cascade_revivals)
            .map_err(|e| e.to_string())
        };
        // Six revivals wait 32 h before the last: just under a retention of 33 h fits, at 32 h not.
        assert_eq!(fits("6", "33"), Ok(6));
        let at = fits("6", "32");
        assert!(
            at.as_ref()
                .is_err_and(|e| e.starts_with("ZN-H430: ZN_CASCADE_REVIVALS: ZN-H530: 6 revivals")),
            "{at:?}"
        );
        // At the shortest retention (24 h) five fit (16 h) and six do not; none always fits.
        assert_eq!(fits("5", "24"), Ok(5));
        assert!(fits("6", "24").is_err());
        assert_eq!(fits("0", "24"), Ok(0));
        // The defaults fit: three revivals (4 h) inside 30 days.
        assert_eq!(with(&[]).map(|c| c.cascade_revivals), Ok(3));
    }
}
