//! The operator listener (`ZN_METRICS_ADDR`): `GET /metrics` in the Prometheus text format, on its
//! own address, never on the API listener (docs/decisions.md section 8 "Observability").
//!
//! What it renders: the HTTP families of [`crate::observe::registry`], then values read at scrape
//! time from every `stats()` the process keeps, so they cost nothing per request:
//!
//! - [`Lanes`]: `Db::lanes` and `Db::prepared` of each pool (`pool` = `requests`, `jobs`).
//! - [`Waves`]: `Db::waves` of each pool, by outcome.
//! - [`Slots`]: the fair shares. Fair: `zn_fair::Fair::stats`, through `Worker::slots`.
//!   `Fair::new`: `crates/zn-jobs/src/worker.rs` -> pools `jobs` (`Worker::slots`) and `effects`
//!   (`Worker::effects`).
//! - [`EgressShares`]: `zn_egress::Egress::stats` (its fair shares, the failed-name cache, the
//!   breakers). `Fair::new`: `crates/zn-egress/src/budget.rs` -> pools `egress_*` and `resolver`.
//!   Pushed by [`sources`] once the state holds the server's `Egress` (`AppState::egress`, built
//!   from `ZN_EGRESS_*` at start).
//! - [`Signin`]: `zn_auth::Auth::cache_stats` (the principal cache, with its unknown tokens),
//!   `Auth::hash_stats` (the password-hashing slots: the `Hasher` of
//!   `crates/zn-auth/src/password.rs`, whose `Fair::new` is pool `password_hash`) and
//!   `Auth::lookup_stats` (the allowance of session lookups that find no session, per client
//!   network) and `Auth::breached_stats` (the breached password list's checks, files and age) and
//!   `Auth::password_set_stats` (password sets refused past the actor's allowance).
//!   Pushed by `listen`, which holds the `Auth`.
//! - [`Logic`]: `zn_logic::Runtime::stats`, the logic pool's `zn_runtime::Pool::stats` (its queues
//!   are the `Fair::new` of `crates/zn-runtime/src/pool.rs`; their refusals are `tenant_busy` and
//!   `busy` here; its runtimes built, trial loads and builds refused after a failed one are
//!   `zn_logic_loads_total`; the runtimes it
//!   keeps between calls and their measured memory are `zn_logic_runtimes` and
//!   `zn_logic_runtime_bytes`, the evicted ones a thread has not dropped yet
//!   `zn_logic_runtime_bytes_unfreed`, and the ones it dropped `zn_logic_evictions_total`). The
//!   process's compile slots, `zn_runtime::QuickJs::compile_stats` (the `Fair::new` of
//!   `crates/zn-runtime/src/quickjs/mod.rs`), are pool `logic_compile`. The settle pages tried
//!   again at half their ids, `zn_logic::Runtime::settle_stats`, are `zn_settle_halvings_total`, and
//!   the records passed over for a required field without a value,
//!   `zn_logic::Runtime::empty_stats`, are `zn_logic_empty_inputs_total`.
//! - [`Answers`]: `Db::answers` of each pool, its answer memory (`Fair::new`:
//!   `crates/zn-sql/src/db/memory.rs` -> pools `answers_requests` and `answers_jobs`, in 64 KiB
//!   permits).
//! - [`Tenants`]: the tenant cache, the held tenants with their refreshes (`AppState::hold_stats`,
//!   [`crate::holds`]), the partition headroom per table (`AppState::partition_stats`,
//!   [`crate::partitions`]), the client addresses taken from trusted proxies
//!   (`AppState::proxy_stats`, [`crate::proxy`]), the suspended tenants with their reads
//!   (`AppState::suspended_stats`, [`crate::suspended`]) and the readiness probes with the ping pairs
//!   they sent (`AppState::ready_stats`, the shared verdict [`crate::health::Ready`]).
//! - [`Logs`]: the log queue (dropped and waiting lines).
//! - `zn_obs::process::Process`, `zn_obs::DbCounts` and [`Build`].
//! - [`Undercounted`]: answers written longer than zn-sql counted them
//!   (`crate::records::undercounted`; never expected).
//! - [`Sockets`]: each listener's connections (`crate::listener::Connections::stats`: open, slots,
//!   accepted, waits at the cap, accept errors, header timeouts, idle closes, evictions, write
//!   timeouts, connections dropped past the shutdown grace). Its slots are the
//!   `Fair::new` of `crates/zn-server/src/listener.rs`, reported through these families, not as a
//!   pool. Pushed by `listen`, which binds both listeners.
//! - [`SecretKeys`]: the master key as the start's check found it (`zn_secret::Keys::state` through
//!   `AppState::keys`): `zn_secret_key{state}` is 1 for `absent`, `wrong` or `ready`, 0 for the
//!   others. The opens and refusals of stored secrets are egress's (`EgressStats::secrets`, rendered
//!   by [`EgressShares`] as `zn_secret_opens_total` and `zn_secret_refusals_total{reason}`).
//! - [`Jobs`]: the job worker's own registry (`zn_jobs::Worker::registry`): per job kind the
//!   outcomes, retries, run time, wait from due to lease and module logic time, the expired leases
//!   and the queue depth its timer last read (`crate::jobs::watch_depth`). The HTTP families of
//!   [`crate::observe`] carry the module logic time per route (`zn_http_request_sandbox_*`).
//! - [`InFlightShares`]: the request slots per tenant (`crate::inflight::InFlight::stats`; the
//!   `Fair::new` of `crates/zn-server/src/inflight.rs` -> pool `requests_in_flight`, its `key`
//!   refusals the `503 ZN-H441` answers).
//!
//! - [`FilesShares`]: the filestore (`zn_files::Files::stats` through `AppState::files`): its upload
//!   slots by tenant and by user, spool and blocking file steps (`Fair::new`:
//!   `crates/zn-files/src/lib.rs` -> pools `files_uploads`, `files_uploads_user`, `files_spool` and
//!   `files_steps`), uploads by outcome, bytes received, store writes and their time.
//! - [`WriteAllowance`]: the write allowances per principal (`crate::writes::Writes::stats`
//!   through `AppState::writes`, with `zn_auth::allowance::Allowance::stats`): takes by channel,
//!   lane and outcome, rows charged and unbilled, buckets and ledgers held by class, evictions by
//!   class and debt (docs/decisions.md 8 "Writes per principal"); no tenant label.
//! - [`AuditWrites`]: `Db::audit_writes` of every pool summed, the audit records committed by kind
//!   (`zn_audit_writes_total{kind}`, every kind of `zn_sql::audit::KINDS` always present;
//!   docs/decisions.md 7.7 "Metrics"). Counted in zn-sql's wave once a record's `COMMIT` succeeded,
//!   so no writer can forget it and a rolled-back record never counts.
//! - [`AggregateSlots`]: `Db::aggregates` of the request pool, its aggregate share (`Fair::new`:
//!   `crates/zn-sql/src/db/aggregate.rs` -> pool `aggregates_requests`, one slot per group or exact
//!   count; docs/decisions.md 8 "Aggregate share"). The refusals per route are
//!   `zn_aggregate_reads_total` of [`crate::observe`].
//! - [`Sequences`]: the sequence draws (`AppState::sequence_meter`, a
//!   `crate::records::SequenceMeter`): the numbers the draw statement gave per kind and the
//!   numbered writes refused per reason (docs/decisions.md 7.17 part 7, #557).
//! - [`CascadeRefusals`]: `Db::cascade_refusals` of every pool summed, the delete jobs a phase
//!   move, a start or the sweep refused because their queue job was dead before their point of no
//!   return (`zn_cascade_refused_total{reason="dead"}`; docs/decisions.md 2.2, #833 step 5b), and
//!   the queue jobs made ready again or left dead (`zn_cascade_requeued_total{reason}`: `refused`
//!   for those jobs', `cleanup` for a refused or finished job's dead one the sweep revived,
//!   `abandoned` for one past `ZN_CASCADE_REVIVALS`, #934). Counted in zn-sql once the
//!   `COMMIT` succeeded, so no caller can forget it.
//! - [`CascadeJobs`]: what the delete job's handler did (`AppState::cascade_jobs`, a
//!   `crate::cascade::job::Counters`): its pages per step, generations, joiners, escapees, the
//!   fences' waits, adoptions, pages of a release without the job's foreign keys, phase waits per
//!   reason and refused jobs cleared (`zn_cascade_*`; docs/decisions.md 2.2 "The delete job, part
//!   1", #833 step 5b). Pages are counted as they run, a page rolled back included.
//!
//! `tools/check_repo.py` fails when a `pub fn <name>(&self) -> <...>Stats` outside tests is not
//! read here (its type named, its `Stats` type and `.<name>(` in code, not in comments), or a file
//! with a `Fair::new` outside tests is not named here, so no pool or cache goes unmeasured.
//!
//! A scrape sends no statement. Each one passes, in this order: the bearer token
//! (`ZN_METRICS_TOKEN_FILE`; a missing and a wrong token get the same `401 ZN-V905`, compared in
//! constant time), the rate (`ZN_METRICS_PER_SECOND`, above it `429 ZN-V905` with `Retry-After`),
//! then one scrape at a time (waiting at most `ZN_METRICS_TIMEOUT_MS`, then `503 ZN-V905`).
//! Refused scrapes count against a budget of their own (the same size), so a flood of bad tokens
//! gets `429` itself but never takes the real scraper's share.
//!
//! The token is a secret (rule 11): only its SHA-256 is kept, `Debug` prints `[redacted]`, and no
//! error or log line carries it.

use std::fmt;
use std::io::Read as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use zn_obs::{Collect, Family, Source};
use zn_sql::db::{AggregateStats, AnswerStats, CascadeStats};
use zn_sql::{AuditWriteStats, Db, LaneStat, LaneStats, WaveStats};

use crate::cascade::job::CascadeJobStats;
use crate::config::ConfigError;
use crate::health::ReadyStats;
use crate::holds::HoldStats;
use crate::partitions::PartitionStats;
use crate::proxy::ProxyStats;
use crate::relaxed::RelaxedStats;
use crate::state::AppState;
use crate::suspended::SuspendedStats;
use crate::tenant::{HostStats, TenantCache};

/// The code of every refused scrape.
pub const REFUSED: &str = "ZN-V905";

/// Most bytes of the token file.
pub const TOKEN_FILE_MAX: u64 = 4096;

/// Fewest characters of the token.
pub const TOKEN_MIN: usize = 16;

/// The bearer token scrapes must present: its SHA-256 only.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    digest: String,
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token([redacted])")
    }
}

const TOKEN_VAR: &str = "ZN_METRICS_TOKEN_FILE";

fn token_error(reason: impl Into<String>) -> ConfigError {
    ConfigError {
        var: TOKEN_VAR,
        reason: reason.into(),
    }
}

impl Token {
    /// The token in the file at `path` (at most [`TOKEN_FILE_MAX`] bytes, surrounding white space
    /// trimmed).
    ///
    /// # Errors
    /// `ZN-H430` naming `ZN_METRICS_TOKEN_FILE`: the file cannot be read, is not a regular file nor a
    /// link to one (a FIFO, a device or a folder is refused before any open), is owned by neither
    /// the server's user nor root, gives others any access or its group write access (the checked
    /// open of `ZN_KEY_FILE`, `zn_secret::checked`), is larger, is not text, or holds no valid
    /// token ([`Token::parse`]). The message names the path, never the content.
    pub fn read(path: &Path) -> Result<Self, ConfigError> {
        // The one checked open of a secret file, as `ZN_KEY_FILE`'s: a FIFO, a device or a folder
        // is refused before any open, so none can hang the start.
        let zn_secret::checked::Opened { file, .. } = zn_secret::checked::open(path)
            .map_err(|refusal| token_error(format!("{} {refusal}", path.display())))?;
        let mut bytes = Vec::new();
        file.take(TOKEN_FILE_MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| token_error(format!("cannot read {}: {}", path.display(), e.kind())))?;
        if bytes.len() as u64 > TOKEN_FILE_MAX {
            return Err(token_error(format!(
                "{} is larger than {TOKEN_FILE_MAX} bytes",
                path.display()
            )));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| token_error(format!("{} is not UTF-8 text", path.display())))?;
        Self::parse(&text)
    }

    /// The token `text` holds, surrounding white space trimmed.
    ///
    /// # Errors
    /// `ZN-H430` when it has fewer than [`TOKEN_MIN`] characters or one that is not visible ASCII.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let token = text.trim();
        if token.len() < TOKEN_MIN || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(token_error(format!(
                "the token must be at least {TOKEN_MIN} visible ASCII characters with no space"
            )));
        }
        Ok(Self {
            digest: zn_auth::token::sha256_hex(token),
        })
    }

    /// Whether `presented` is the token, in time independent of where they differ.
    #[must_use]
    pub fn matches(&self, presented: &str) -> bool {
        let other = zn_auth::token::sha256_hex(presented);
        // The repository's one constant-time compare (docs/decisions.md 7.9).
        zn_auth::token::ct_eq(self.digest.as_bytes(), other.as_bytes())
    }
}

/// The token of an `Authorization: Bearer <token>` header.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// How scrapes are served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most authorised scrapes in one window, and apart from them most refused ones
    /// (`ZN_METRICS_PER_SECOND`, 10).
    pub per_window: u32,
    /// The rate window (one second from the settings; tests set a longer one so no assertion
    /// depends on the wall clock).
    pub window: Duration,
    /// Most time a scrape waits behind another (`ZN_METRICS_TIMEOUT_MS`, 5,000 ms).
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_window: 10,
            window: Duration::from_secs(1),
            timeout: Duration::from_secs(5),
        }
    }
}

/// A fixed rate window: its start and the scrapes it admitted.
#[derive(Debug)]
struct Window(Mutex<(Instant, u32)>);

impl Window {
    fn new() -> Self {
        Self(Mutex::new((Instant::now(), 0)))
    }

    /// Whether one more fits in the window of `limits` that holds `now`.
    fn admit(&self, limits: &Limits, now: Instant) -> bool {
        let mut w = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if now.duration_since(w.0) >= limits.window {
            *w = (now, 0);
        }
        if w.1 >= limits.per_window {
            return false;
        }
        w.1 += 1;
        true
    }
}

/// The operator listener's state.
pub struct Metrics {
    sources: Vec<Box<dyn Source>>,
    token: Option<Token>,
    limits: Limits,
    /// Authorised scrapes.
    window: Window,
    /// Refused scrapes (no or a wrong token), apart so they never take the scraper's share.
    refused: Window,
    one: tokio::sync::Mutex<()>,
}

impl fmt::Debug for Metrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Metrics")
            .field("sources", &self.sources.len())
            .field("token", &self.token)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl Metrics {
    /// Scrapes of `sources` (and the HTTP families), behind `token` when one is set.
    #[must_use]
    pub fn new(sources: Vec<Box<dyn Source>>, token: Option<Token>, limits: Limits) -> Self {
        Self {
            sources,
            token,
            limits,
            window: Window::new(),
            refused: Window::new(),
            one: tokio::sync::Mutex::new(()),
        }
    }

    /// Whether one more authorised scrape fits in the window that holds `now`.
    fn admit(&self, now: Instant) -> bool {
        self.window.admit(&self.limits, now)
    }

    /// Whether one more refused scrape fits in its own window that holds `now`.
    fn admit_refused(&self, now: Instant) -> bool {
        self.refused.admit(&self.limits, now)
    }

    /// The `Retry-After` of a `429`: the window in whole seconds, at least 1.
    fn retry_after(&self) -> HeaderValue {
        let w = self.limits.window;
        let secs = w.as_secs() + u64::from(w.subsec_nanos() > 0);
        HeaderValue::from(secs.max(1))
    }

    /// Renders every family now.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(64 * 1024);
        let mut sources: Vec<&dyn Source> = self.sources.iter().map(AsRef::as_ref).collect();
        sources.push(&Scrapes);
        zn_obs::text::render(crate::observe::registry(), &sources, &mut out);
        out
    }
}

/// The operator router: `GET /metrics`, anything else `404 ZN-H418`.
pub fn router(metrics: Arc<Metrics>) -> Router {
    Router::new()
        .route("/metrics", get(scrape))
        .fallback(crate::harden::no_route)
        .with_state(metrics)
}

/// How a scrape ended (the label `outcome` of `zn_metrics_scrapes_total`).
const OUTCOMES: [&str; 4] = ["ok", "limited", "refused", "busy"];

static OUTCOME_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The last scrape's render time, in nanoseconds.
static LAST_RENDER: AtomicU64 = AtomicU64::new(0);

fn count(outcome: usize) {
    OUTCOME_COUNTS[outcome].fetch_add(1, Ordering::Relaxed);
}

fn refuse(status: StatusCode, message: &str) -> Response {
    crate::error::ApiError::new(status, REFUSED, message).into_response()
}

fn limited(m: &Metrics) -> Response {
    let mut r = refuse(
        StatusCode::TOO_MANY_REQUESTS,
        "too many scrapes in this window",
    );
    r.headers_mut().insert(RETRY_AFTER, m.retry_after());
    r
}

async fn scrape(State(m): State<Arc<Metrics>>, headers: HeaderMap) -> Response {
    if let Some(token) = &m.token
        && !bearer(&headers).is_some_and(|p| token.matches(p))
    {
        count(2);
        if !m.admit_refused(Instant::now()) {
            return limited(&m);
        }
        let mut r = refuse(StatusCode::UNAUTHORIZED, "a valid bearer token is required");
        r.headers_mut().insert(
            axum::http::header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer"),
        );
        return r;
    }
    if !m.admit(Instant::now()) {
        count(1);
        return limited(&m);
    }
    let Ok(_one) = tokio::time::timeout(m.limits.timeout, m.one.lock()).await else {
        count(3);
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "another scrape took too long",
        );
    };
    let started = Instant::now();
    let text = m.render();
    LAST_RENDER.store(
        u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    count(0);
    let mut r = text.into_response();
    r.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static(zn_obs::text::CONTENT_TYPE),
    );
    r
}

const SCRAPES: Family = Family {
    name: "zn_metrics_scrapes_total",
    help: "Scrapes of the operator listener, by outcome (limited: 429 for an authorised scrape; \
           refused: no or a wrong token, 401, or 429 past the refused scrapes' own budget; busy: 503).",
};
const SCRAPE_SECONDS: Family = Family {
    name: "zn_obs_scrape_seconds",
    help: "Time the previous scrape took to render.",
};

/// The listener's own counts.
struct Scrapes;

impl Source for Scrapes {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        for (i, outcome) in OUTCOMES.iter().enumerate() {
            let n = OUTCOME_COUNTS[i].load(Ordering::Relaxed);
            out.counter(SCRAPES, &[("outcome", outcome)], n as f64);
        }
        let nanos = LAST_RENDER.load(Ordering::Relaxed);
        out.gauge(SCRAPE_SECONDS, &[], nanos as f64 / 1e9);
    }
}

const LANE_SIZE: Family = Family {
    name: "zn_db_lane_size",
    help: "Connections of a lane (0: range reads share the readers).",
};
const LANE_IN_USE: Family = Family {
    name: "zn_db_lane_in_use",
    help: "Connections leased now (writers, scanners) or statements in flight (readers).",
};
const LANE_OPEN: Family = Family {
    name: "zn_db_lane_open",
    help: "Connections of a lane open now.",
};
const LANE_WAITS: Family = Family {
    name: "zn_db_lane_waits_total",
    help: "Leases that waited for a connection or for the tenant's share.",
};
const LANE_WAIT_SECONDS: Family = Family {
    name: "zn_db_lane_wait_seconds_total",
    help: "Time spent in those waits.",
};
const LANE_BUSY: Family = Family {
    name: "zn_db_lane_busy_total",
    help: "Leases refused after the wait (ZN-S327).",
};
const STATEMENT_TIMEOUTS: Family = Family {
    name: "zn_db_statement_timeouts_total",
    help: "Statements ended by statement_timeout (57014).",
};
const LOCK_TIMEOUTS: Family = Family {
    name: "zn_db_lock_timeouts_total",
    help: "Lock waits ended by lock_timeout (55P03).",
};
const REOPENS: Family = Family {
    name: "zn_db_reopens_total",
    help: "Connections opened after the pool started (a lost or closed one replaced).",
};
const PREPARED: Family = Family {
    name: "zn_db_prepared_entries",
    help: "Statements the reader connections keep prepared, summed.",
};

/// A pool's lanes (`Db::lanes`, `Db::prepared`).
pub struct Lanes {
    pub pool: &'static str,
    pub db: Db,
}

impl Source for Lanes {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let lanes: LaneStats = self.db.lanes();
        for (lane, s) in [
            ("point", lanes.point),
            ("range", lanes.range),
            ("write", lanes.write),
        ] {
            lane_samples(out, &[("pool", self.pool), ("lane", lane)], &s);
        }
        out.gauge(PREPARED, &[("pool", self.pool)], self.db.prepared() as f64);
    }
}

#[allow(clippy::cast_precision_loss)]
fn lane_samples(out: &mut Collect<'_>, labels: &[(&'static str, &'static str)], s: &LaneStat) {
    out.gauge(LANE_SIZE, labels, s.size as f64);
    out.gauge(LANE_IN_USE, labels, s.in_use as f64);
    out.gauge(LANE_OPEN, labels, s.open as f64);
    out.counter(LANE_WAITS, labels, s.waits as f64);
    out.counter(LANE_WAIT_SECONDS, labels, s.wait_total.as_secs_f64());
    out.counter(LANE_BUSY, labels, s.busy as f64);
    out.counter(STATEMENT_TIMEOUTS, labels, s.statement_timeouts as f64);
    out.counter(LOCK_TIMEOUTS, labels, s.lock_timeouts as f64);
    out.counter(REOPENS, labels, s.reopens as f64);
    out.counter(CUT_DROPS, labels, s.cut_drops as f64);
    out.counter(WALK_REDOS, labels, s.walk_redos as f64);
    out.counter(WALK_REFUSALS, labels, s.walk_refusals as f64);
    out.counter(DEADLOCKS, labels, s.deadlocks as f64);
}

const WAVES: Family = Family {
    name: "zn_db_waves_total",
    help: "Waves sent, by how they ended (committed; verdict: a guard or lock cap, ZN-S330/S334; \
           unknown: the connection was lost after the COMMIT was sent, ZN-S329; failed: any other \
           failure; open: the transaction went on in a later wave).",
};
const WAVE_STATEMENTS: Family = Family {
    name: "zn_db_wave_statements_total",
    help: "Statements sent in waves, BEGIN and the end counted as one each.",
};
const WAVE_PREPARES: Family = Family {
    name: "zn_db_wave_prepares_total",
    help: "Statements writer connections prepared for an opening wave run on a generic plan (the job \
           lease): one per connection, and one more after a stale one.",
};

/// A pool's waves (`Db::waves`): every wave counted once under one outcome.
pub struct Waves {
    pub pool: &'static str,
    pub db: Db,
}

impl Source for Waves {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let w: WaveStats = self.db.waves();
        for (outcome, n) in wave_outcomes(&w) {
            out.counter(
                WAVES,
                &[("pool", self.pool), ("outcome", outcome)],
                n as f64,
            );
        }
        out.counter(WAVE_STATEMENTS, &[("pool", self.pool)], w.statements as f64);
        out.counter(WAVE_PREPARES, &[("pool", self.pool)], w.prepared as f64);
    }
}

/// The waves of `w` split into disjoint outcomes that sum to `w.waves`. A verdict is a known
/// rollback, so it is never also unknown; `failed` is every other failure.
fn wave_outcomes(w: &WaveStats) -> [(&'static str, u64); 5] {
    let failed = w
        .failed
        .saturating_sub(w.verdicts)
        .saturating_sub(w.unknown);
    let open = w.waves.saturating_sub(w.committed).saturating_sub(w.failed);
    [
        ("committed", w.committed),
        ("verdict", w.verdicts),
        ("unknown", w.unknown),
        ("failed", failed),
        ("open", open),
    ]
}

const FAIR_IN_USE: Family = Family {
    name: "zn_fair_in_use",
    help: "Permits of a fair share held now.",
};
const FAIR_TOTAL: Family = Family {
    name: "zn_fair_permits",
    help: "Permits of a fair share.",
};
const FAIR_WAITERS: Family = Family {
    name: "zn_fair_waiters",
    help: "Callers waiting for a permit now.",
};
const FAIR_KEYS: Family = Family {
    name: "zn_fair_keys",
    help: "Keys holding permits or waiting for some now: tenants, or users of a tenant in the pool files_uploads_user.",
};
const FAIR_REFUSED: Family = Family {
    name: "zn_fair_refused_total",
    help: "Refusals because every permit was in use (bound total) or the key (a tenant, or a user in the pool files_uploads_user) held its share (key).",
};

/// The job worker's fair shares (the `zn_fair::Fair`s of crates/zn-jobs/src/worker.rs): its job
/// slots (`Worker::slots`, pool `jobs`) and its effect slots (`Worker::effects`, pool `effects`).
pub struct Slots {
    pub worker: zn_jobs::Worker,
}

impl Source for Slots {
    fn collect(&self, out: &mut Collect<'_>) {
        fair_samples(out, "jobs", &self.worker.slots());
        fair_samples(out, "effects", &self.worker.effects());
    }
}

// Exact below 2^53.
#[allow(clippy::cast_precision_loss)]
fn fair_samples(out: &mut Collect<'_>, pool: &'static str, s: &zn_fair::FairStats) {
    let labels = [("pool", pool)];
    out.gauge(FAIR_TOTAL, &labels, f64::from(s.total));
    out.gauge(FAIR_IN_USE, &labels, f64::from(s.in_use));
    out.gauge(FAIR_WAITERS, &labels, s.waiters as f64);
    out.gauge(FAIR_KEYS, &labels, s.keys as f64);
    for (bound, n) in [("total", s.busy_total), ("key", s.busy_key)] {
        out.counter(FAIR_REFUSED, &[("pool", pool), ("bound", bound)], n as f64);
    }
}

const FAILED_NAMES: Family = Family {
    name: "zn_egress_failed_names",
    help: "Names in the failed-lookup cache now.",
};
const FAILED_NAME_LOOKUPS: Family = Family {
    name: "zn_egress_failed_name_lookups_total",
    help: "Lookups the failed-name cache answered (hit) or could not answer (miss).",
};
const FAILED_NAME_EVICTIONS: Family = Family {
    name: "zn_egress_failed_name_evictions_total",
    help: "Failed-name entries dropped to make room.",
};
const BREAKERS: Family = Family {
    name: "zn_egress_breakers",
    help: "Origin circuit breakers by state now (failing, open, half_open).",
};
const BREAKER_TRIPS: Family = Family {
    name: "zn_egress_breaker_trips_total",
    help: "Times a breaker opened.",
};
const BREAKER_REFUSALS: Family = Family {
    name: "zn_egress_breaker_refusals_total",
    help: "Calls refused by an open or half-open breaker (ZN-G825).",
};

/// The egress client's shares, failed-name cache and breakers (`zn_egress::Egress::stats`).
pub struct EgressShares(pub zn_egress::Egress);

impl Source for EgressShares {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let s: zn_egress::EgressStats = self.0.stats();
        for (pool, fair) in [
            ("resolver", &s.resolver),
            ("egress_requests", &s.requests),
            ("egress_origins", &s.origins),
            ("egress_tenant_origins", &s.tenant_origins),
            ("egress_tenants_at_origin", &s.tenants_at_origin),
            ("egress_body_kib", &s.body_kib),
        ] {
            fair_samples(out, pool, fair);
        }
        let f = &s.failed_names;
        out.gauge(FAILED_NAMES, &[], f.entries as f64);
        out.counter(FAILED_NAME_LOOKUPS, &[("result", "hit")], f.hits as f64);
        out.counter(FAILED_NAME_LOOKUPS, &[("result", "miss")], f.misses as f64);
        out.counter(FAILED_NAME_EVICTIONS, &[], f.evictions as f64);
        let b = &s.breaker;
        let failing = b.entries.saturating_sub(b.open + b.half_open);
        for (state, n) in [
            ("failing", failing),
            ("open", b.open),
            ("half_open", b.half_open),
        ] {
            out.gauge(BREAKERS, &[("state", state)], n as f64);
        }
        out.counter(BREAKER_TRIPS, &[], b.trips as f64);
        out.counter(BREAKER_REFUSALS, &[], b.refusals as f64);
        secret_samples(out, &s.secrets);
    }
}

const CACHE_HELD: Family = Family {
    name: "zn_auth_cache_held",
    help: "What the principal cache holds now, by unit (entries, bytes, shards: tenants with entries).",
};
const CACHE_EVENTS: Family = Family {
    name: "zn_auth_cache_total",
    help: "Principal cache lookups and puts, by event (hit, miss, stored; discarded: the tenant forgot \
           something meanwhile; refused: no room or above a budget; evicted; refresh: a joined read a \
           miss ran; touch: a touch alone a miss ran, keeping the principal; shared: a miss answered by \
           another request's refresh of the same token).",
};

const UNKNOWN_HELD: Family = Family {
    name: "zn_auth_unknown_held",
    help: "Session tokens found unknown moments ago and refused from memory, held now, by unit \
           (entries, bytes).",
};
const UNKNOWN_EVENTS: Family = Family {
    name: "zn_auth_unknown_total",
    help: "Unknown session tokens, by event (hit: a request refused from memory; stored; discarded: \
           the tenant forgot something or issued a token meanwhile; refused: no room; evicted).",
};
const LIVE_HELD: Family = Family {
    name: "zn_auth_live_held",
    help: "Session tokens a read found live, which skip their client network's lookup allowance, \
           held now, by unit (entries, bytes).",
};
const LIVE_EVENTS: Family = Family {
    name: "zn_auth_live_total",
    help: "Live session tokens, by event (hit: a lookup that skipped the allowance; stored; \
           discarded: the tenant forgot something meanwhile; refused: no room; evicted).",
};
const LOOKUPS_HELD: Family = Family {
    name: "zn_auth_lookup_networks",
    help: "Client networks with a bucket of session lookups that find no session, now.",
};
const LOOKUPS_EVENTS: Family = Family {
    name: "zn_auth_lookup_total",
    help: "Session lookups counted against their client network's allowance, by outcome (spent: \
           found no session; refused: 429 ZN-A533 before any lookup; evicted: a bucket dropped \
           from the full map).",
};

const PASSWORD_SET_REFUSALS: Family = Family {
    name: "zn_auth_password_set_refusals_total",
    help: "Password sets refused past the signed-in user's allowance (429 ZN-A504, \
           ZN_AUTH_PASSWORD_SETS_PER_MINUTE).",
};

const BREACHED_CHECKS: Family = Family {
    name: "zn_auth_breached_total",
    help: "Breached password list checks (password sets and sign-ins), by outcome (clean; \
           breached; error: no verified list yet or a read failed; timeout: past \
           ZN_BREACHED_TIMEOUT_MS).",
};
const BREACHED_FILES: Family = Family {
    name: "zn_auth_breached_files_total",
    help: "Breached password list files checked in full, by outcome (verified: in use since; \
           rejected: refused, the list in use kept answering).",
};
const BREACHED_SECONDS: Family = Family {
    name: "zn_auth_breached_lookup_seconds_total",
    help: "Time spent in finished breached password list lookups (with the checks' count, the mean \
           lookup).",
};
const BREACHED_AGE: Family = Family {
    name: "zn_auth_breached_age_seconds",
    help: "Seconds since the breached password list in use was built; absent while none is \
           verified or the check is off.",
};

const SIGN_IN_UNCOUNTED: Family = Family {
    name: "zn_auth_sign_in_uncounted_total",
    help: "Failed sign-ins of an existing login whose failure count could not be read or written, \
           answered as a wrong password, by reason (contention: ZN-A515; database: ZN-A512).",
};

/// The sign-in service's principal cache, password-hashing slots, lookup allowance, breached
/// password list (`Auth::breached_stats`, docs/decisions.md 7.9) and failed sign-ins it could not
/// count (`Auth::sign_in_stats`, decisions 7.1).
pub struct Signin<S: zn_auth::PrincipalSource>(pub zn_auth::Auth<S>);

impl<S: zn_auth::PrincipalSource> Source for Signin<S> {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let c: zn_auth::CacheStats = self.0.cache_stats();
        for (unit, n) in [
            ("entries", c.entries),
            ("bytes", c.bytes),
            ("shards", c.shards),
        ] {
            out.gauge(CACHE_HELD, &[("unit", unit)], n as f64);
        }
        for (event, n) in [
            ("hit", c.hits),
            ("miss", c.misses),
            ("stored", c.stored),
            ("discarded", c.discarded),
            ("refused", c.refused),
            ("evicted", c.evicted),
            ("refresh", c.refreshes),
            ("touch", c.touches),
            ("shared", c.shared),
        ] {
            out.counter(CACHE_EVENTS, &[("event", event)], n as f64);
        }
        fair_samples(out, "password_hash", &self.0.hash_stats());
        mark_samples(out, UNKNOWN_HELD, UNKNOWN_EVENTS, &c.unknown);
        mark_samples(out, LIVE_HELD, LIVE_EVENTS, &c.live);
        let l: zn_auth::LookupStats = self.0.lookup_stats();
        out.gauge(LOOKUPS_HELD, &[], l.networks as f64);
        for (outcome, n) in [
            ("spent", l.spent),
            ("refused", l.refused),
            ("evicted", l.evicted),
        ] {
            out.counter(LOOKUPS_EVENTS, &[("outcome", outcome)], n as f64);
        }
        let b: zn_auth::BreachedStats = self.0.breached_stats();
        for (outcome, n) in [
            ("clean", b.clean),
            ("breached", b.breached),
            ("error", b.error),
            ("timeout", b.timeout),
        ] {
            out.counter(BREACHED_CHECKS, &[("outcome", outcome)], n as f64);
        }
        for (outcome, n) in [("verified", b.verified), ("rejected", b.rejected)] {
            out.counter(BREACHED_FILES, &[("outcome", outcome)], n as f64);
        }
        out.counter(BREACHED_SECONDS, &[], b.micros as f64 / 1e6);
        if let Some(age) = b.age_seconds {
            out.gauge(BREACHED_AGE, &[], age as f64);
        }
        let u: zn_auth::SignInStats = self.0.sign_in_stats();
        for (reason, n) in [
            ("contention", u.uncounted_contention),
            ("database", u.uncounted_database),
        ] {
            out.counter(SIGN_IN_UNCOUNTED, &[("reason", reason)], n as f64);
        }
        let sets: zn_auth::PasswordSetStats = self.0.password_set_stats();
        out.counter(PASSWORD_SET_REFUSALS, &[], sets.refused as f64);
    }
}

const LOGIC_QUEUED: Family = Family {
    name: "zn_logic_queued",
    help: "Module logic calls waiting in the pool's queues now.",
};
const LOGIC_CALLS: Family = Family {
    name: "zn_logic_calls_total",
    help: "Module logic calls by outcome (ran; abandoned: the caller had gone; expired: the deadline \
           passed in the queue; late: past it at submission; tenant_busy: the tenant's queue share \
           was full; busy: the queue was full).",
};
const LOGIC_LOADS: Family = Family {
    name: "zn_logic_loads_total",
    help: "Module logic loads by kind (build: a tenant's runtime built on an engine thread; trial: \
           an install's trial load, one per module version; trial_shared: an install that reused \
           a trial of the same bytecode, run or running; expired: a load a caller stopped waiting \
           for at its deadline; build_refused: a call refused without a build because its \
           tenant's last build of the module failed within its window).",
};

const LOGIC_RUNTIMES: Family = Family {
    name: "zn_logic_runtimes",
    help: "Module logic runtimes kept between calls now, on every engine thread.",
};
const LOGIC_RUNTIME_BYTES: Family = Family {
    name: "zn_logic_runtime_bytes",
    help: "Bytes the kept module logic runtimes held when last measured, together (within \
           ZN_LOGIC_MEMORY).",
};
const LOGIC_RUNTIME_UNFREED: Family = Family {
    name: "zn_logic_runtime_bytes_unfreed",
    help: "Bytes of module logic runtimes evicted from the budget that their engine thread has not \
           dropped yet (it is running a call); real memory may pass ZN_LOGIC_MEMORY by these.",
};
const LOGIC_EVICTIONS: Family = Family {
    name: "zn_logic_evictions_total",
    help: "Module logic runtimes dropped, by reason (memory: the pool's budget needed the room; \
           share: their tenant's share did; idle: unused for ZN_LOGIC_IDLE_MS; version: their \
           module was reinstalled or removed; limit: they hit a limit; panic: their thread \
           recovered from a panic).",
};

const SETTLE_HALVINGS: Family = Family {
    name: "zn_settle_halvings_total",
    help: "Settle pages tried again at half their ids after a size limit or a logic call's \
           deadline while the request's or job's own was still ahead, by lane (request; job: a \
           job's write).",
};

const EMPTY_INPUTS: Family = Family {
    name: "zn_logic_empty_inputs_total",
    help: "Records a write left as they were because a required field their logic reads holds no \
           value, by kind (compute: per record and stored compute field; constraint: per record and \
           constraint).",
};

/// The module logic pool (`zn_logic::Runtime::stats`, nothing when no module has logic) and the
/// settle pages it halved (`zn_logic::Runtime::settle_stats`), with the records its writes passed
/// over (`zn_logic::Runtime::empty_stats`).
pub struct Logic(pub AppState);

impl Source for Logic {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        if let Some(slots) = zn_runtime::QuickJs::compile_stats() {
            fair_samples(out, "logic_compile", &slots);
        }
        let settle: zn_logic::SettleStats = self.0.runtime().settle_stats();
        for (lane, n) in [("request", settle.request), ("job", settle.job)] {
            out.counter(SETTLE_HALVINGS, &[("lane", lane)], n as f64);
        }
        let empty: zn_logic::EmptyStats = self.0.runtime().empty_stats();
        for (kind, n) in [
            ("compute", empty.computes),
            ("constraint", empty.constraints),
        ] {
            out.counter(EMPTY_INPUTS, &[("kind", kind)], n as f64);
        }
        let Some(p) = self.0.runtime().stats() else {
            return;
        };
        let p: zn_runtime::PoolStats = p;
        out.gauge(LOGIC_QUEUED, &[], p.queued as f64);
        for (outcome, n) in [
            ("ran", p.ran),
            ("abandoned", p.abandoned),
            ("expired", p.expired),
            ("late", p.late),
            ("tenant_busy", p.tenant_busy),
            ("busy", p.busy),
        ] {
            out.counter(LOGIC_CALLS, &[("outcome", outcome)], n as f64);
        }
        for (kind, n) in [
            ("build", p.builds),
            ("trial", p.trials),
            ("trial_shared", p.trials_shared),
            ("expired", p.loads_expired),
            ("build_refused", p.builds_refused),
        ] {
            out.counter(LOGIC_LOADS, &[("kind", kind)], n as f64);
        }
        out.gauge(LOGIC_RUNTIMES, &[], p.runtimes as f64);
        out.gauge(LOGIC_RUNTIME_BYTES, &[], p.runtime_bytes as f64);
        out.gauge(LOGIC_RUNTIME_UNFREED, &[], p.runtime_bytes_unfreed as f64);
        for (reason, n) in [
            ("memory", p.evicted_memory),
            ("share", p.evicted_share),
            ("idle", p.evicted_idle),
            ("version", p.evicted_version),
            ("limit", p.evicted_limit),
            ("panic", p.evicted_panic),
        ] {
            out.counter(LOGIC_EVICTIONS, &[("reason", reason)], n as f64);
        }
    }
}

const TENANTS_KNOWN: Family = Family {
    name: "zn_tenants_known",
    help: "Hosts in the tenant cache, known and unknown.",
};
const TENANTS_UNKNOWN: Family = Family {
    name: "zn_tenants_unknown",
    help: "Hosts in the tenant cache that serve no tenant (kept at most 5 s).",
};
const HOST_LOOKUPS: Family = Family {
    name: "zn_tenants_host_lookups_total",
    help: "Host lookups on the control connection by result (found, missing, failed) and lookups refused before they were sent (limited, ZN-H428).",
};
const HOST_EVICTIONS: Family = Family {
    name: "zn_tenants_host_evictions_total",
    help: "Entries of the host cache evicted to make room, by kind (known, unknown hosts; networks: lookup buckets).",
};
const HOST_NETWORKS: Family = Family {
    name: "zn_tenants_host_networks",
    help: "Client networks with a bucket of lookups of unknown hosts.",
};
const HOST_REFRESHES: Family = Family {
    name: "zn_tenants_host_refreshes_total",
    help: "Host lookups that refreshed a known host past the cache's TTL without spending the network's allowance (also counted by result).",
};
const HOST_CHANGE_READS: Family = Family {
    name: "zn_tenants_host_change_reads_total",
    help: "Reads of the host change log every ZN_TENANT_REFRESH_MS, by result (failed: the cache kept until its TTL, ZN-H507).",
};
const HOST_CHANGE_FAILING: Family = Family {
    name: "zn_tenants_host_change_failing",
    help: "Failed reads of the host change log since the last success (cached hosts then resolve until their TTL).",
};
const HOST_CHANGED: Family = Family {
    name: "zn_tenants_host_changed_total",
    help: "Cached hosts expired because the host change log named them (a tenant suspended or made active again, a host added, removed or moved).",
};
const HOST_CHANGES_PRUNED: Family = Family {
    name: "zn_tenants_host_changes_pruned_total",
    help: "Rows of the host change log past their retention (twice the longest cache TTL) deleted by its reads.",
};
const TENANTS_HELD: Family = Family {
    name: "zn_tenants_held",
    help: "Tenants held because the last install run could not move their data (refreshed every ZN_HOLDS_REFRESH_MS).",
};
const HOLDS_REFRESHES: Family = Family {
    name: "zn_holds_refreshes_total",
    help: "Refreshes of the held tenants, by result (failed: the last view kept, ZN-H505).",
};
const HOLDS_FAILING: Family = Family {
    name: "zn_holds_refresh_failing",
    help: "Failed refreshes of the held tenants since the last success (not ready once the view is also older than 12 intervals).",
};
const HOLDS_AGE: Family = Family {
    name: "zn_holds_age_seconds",
    help: "Time since the held tenants were last read (by the start or a refresh).",
};
const CLIENT_FORWARDED: Family = Family {
    name: "zn_client_address_forwarded_total",
    help: "Requests whose client address came from a trusted proxy's X-Forwarded-For, by result (ok; malformed: an entry that is not an address; too_long: the walk stopped after 64 trusted hops).",
};

/// The tenant cache, and the held tenants with their refreshes.
pub struct Tenants(pub AppState);

impl Source for Tenants {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let cache: &TenantCache = self.0.tenants();
        let h: HostStats = cache.stats();
        out.gauge(TENANTS_KNOWN, &[], (h.known + h.unknown) as f64);
        out.gauge(TENANTS_UNKNOWN, &[], h.unknown as f64);
        out.counter(HOST_REFRESHES, &[], h.refreshed as f64);
        for (result, n) in [
            ("found", h.found),
            ("missing", h.missing),
            ("failed", h.failed),
            ("limited", h.limited),
        ] {
            out.counter(HOST_LOOKUPS, &[("result", result)], n as f64);
        }
        for (kind, n) in [
            ("known", h.evicted_known),
            ("unknown", h.evicted_unknown),
            ("networks", h.evicted_networks),
        ] {
            out.counter(HOST_EVICTIONS, &[("kind", kind)], n as f64);
        }
        out.gauge(HOST_NETWORKS, &[], h.networks as f64);
        out.counter(
            HOST_CHANGE_READS,
            &[("result", "ok")],
            h.change_reads as f64,
        );
        out.counter(
            HOST_CHANGE_READS,
            &[("result", "failed")],
            h.change_failures as f64,
        );
        out.gauge(HOST_CHANGE_FAILING, &[], h.change_failing as f64);
        out.counter(HOST_CHANGED, &[], h.changed as f64);
        out.counter(HOST_CHANGES_PRUNED, &[], h.change_pruned as f64);
        let held: HoldStats = self.0.hold_stats();
        out.gauge(TENANTS_HELD, &[], held.held as f64);
        out.counter(HOLDS_REFRESHES, &[("result", "ok")], held.refreshes as f64);
        out.counter(
            HOLDS_REFRESHES,
            &[("result", "failed")],
            held.failures as f64,
        );
        out.gauge(HOLDS_FAILING, &[], f64::from(held.failing));
        out.gauge(HOLDS_AGE, &[], held.age.as_secs_f64());
        let partitions: PartitionStats = self.0.partition_stats();
        for t in &partitions.tables {
            out.gauge(PARTITION_HEADROOM, &[("table", t.table)], t.seconds as f64);
        }
        out.counter(
            PARTITION_READS,
            &[("result", "ok")],
            partitions.reads as f64,
        );
        out.counter(
            PARTITION_READS,
            &[("result", "failed")],
            partitions.failures as f64,
        );
        let proxied: ProxyStats = self.0.proxy_stats();
        out.counter(
            CLIENT_FORWARDED,
            &[("result", "ok")],
            proxied.forwarded as f64,
        );
        out.counter(
            CLIENT_FORWARDED,
            &[("result", "malformed")],
            proxied.malformed as f64,
        );
        out.counter(
            CLIENT_FORWARDED,
            &[("result", "too_long")],
            proxied.too_long as f64,
        );
        let suspended: SuspendedStats = self.0.suspended_stats();
        out.gauge(TENANTS_SUSPENDED, &[], suspended.suspended as f64);
        out.counter(
            SUSPENDED_REFRESHES,
            &[("result", "ok")],
            suspended.refreshes as f64,
        );
        out.counter(
            SUSPENDED_REFRESHES,
            &[("result", "failed")],
            suspended.failures as f64,
        );
        out.gauge(SUSPENDED_FAILING, &[], f64::from(suspended.failing));
        out.gauge(SUSPENDED_AGE, &[], suspended.age.as_secs_f64());
        let ready: ReadyStats = self.0.ready_stats();
        out.counter(READY_PROBES, &[], ready.probes as f64);
        out.counter(READY_PINGS, &[], ready.pings as f64);
        relaxed(out, self.0.relaxed_stats());
    }
}

const TENANTS_SUSPENDED: Family = Family {
    name: "zn_tenants_suspended",
    help: "Tenants suspended, refused on every channel (refreshed every ZN_SUSPENDED_REFRESH_MS).",
};
const SUSPENDED_REFRESHES: Family = Family {
    name: "zn_suspended_refreshes_total",
    help: "Reads of the suspended tenants (the start's and the refreshes'), by result (failed: the last view kept, ZN-H512).",
};
const SUSPENDED_FAILING: Family = Family {
    name: "zn_suspended_refresh_failing",
    help: "Failed refreshes of the suspended tenants since the last success (not ready once the view is also older than 12 intervals).",
};
const SUSPENDED_AGE: Family = Family {
    name: "zn_suspended_age_seconds",
    help: "Time since the suspended tenants were last read (by the start or a refresh).",
};
const READY_PROBES: Family = Family {
    name: "zn_ready_probes_total",
    help: "Readiness probes answered.",
};
const READY_PINGS: Family = Family {
    name: "zn_ready_pings_total",
    help: "Ping pairs (request pool and control connection) readiness probes sent: at most one per ZN_READY_CACHE_MS, whatever the probes.",
};

const PARTITION_HEADROOM: Family = Family {
    name: "zn_partition_headroom_seconds",
    help: "Time from the last read to the end of the newest partition of each partitioned framework table (readiness is degraded without a partition for next month; zn maintain makes them).",
};
const PARTITION_READS: Family = Family {
    name: "zn_partition_headroom_reads_total",
    help: "Reads of the partition headroom, by result (failed: the last view kept, ZN-M155).",
};

const LOG_DROPPED: Family = Family {
    name: "zn_obs_log_dropped_total",
    help: "Log lines dropped because the log queue was full (ZN-V904).",
};
const LOG_QUEUED: Family = Family {
    name: "zn_obs_log_queued",
    help: "Log lines waiting to be written.",
};

/// The log queue.
#[derive(Debug, Clone, Copy, Default)]
pub struct Logs;

impl Source for Logs {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        out.counter(LOG_DROPPED, &[], crate::logging::dropped() as f64);
        out.gauge(LOG_QUEUED, &[], crate::logging::queued() as f64);
    }
}

const BUILD: Family = Family {
    name: "zn_build_info",
    help: "The running build (always 1), by version.",
};

/// The build's version.
#[derive(Debug, Clone, Copy, Default)]
pub struct Build;

impl Source for Build {
    fn collect(&self, out: &mut Collect<'_>) {
        out.gauge(BUILD, &[("version", env!("CARGO_PKG_VERSION"))], 1.0);
    }
}

/// Every source of a running server but the sign-in service (`listen` pushes [`Signin`]): the
/// request pool of `state`, the job worker's pool, slots and job families when it runs, module logic, the
/// tenants, the logs, the process, the database counters and the build.
#[must_use]
pub fn sources(state: &AppState, worker: Option<&zn_jobs::Worker>) -> Vec<Box<dyn Source>> {
    let mut out: Vec<Box<dyn Source>> = vec![
        Box::new(Lanes {
            pool: "requests",
            db: state.db().clone(),
        }),
        Box::new(Waves {
            pool: "requests",
            db: state.db().clone(),
        }),
        Box::new(Tenants(state.clone())),
        Box::new(Logic(state.clone())),
        Box::new(Logs),
        Box::new(zn_obs::process::Process),
        Box::new(zn_obs::DbCounts),
        Box::new(Build),
        Box::new(Answers {
            pool: "answers_requests",
            db: state.db().clone(),
        }),
    ];
    if let Some(w) = worker {
        out.push(Box::new(Lanes {
            pool: "jobs",
            db: w.db().clone(),
        }));
        out.push(Box::new(Waves {
            pool: "jobs",
            db: w.db().clone(),
        }));
        out.push(Box::new(Slots { worker: w.clone() }));
        out.push(Box::new(Jobs { worker: w.clone() }));
        out.push(Box::new(Answers {
            pool: "answers_jobs",
            db: w.db().clone(),
        }));
    }
    out.push(Box::new(Undercounted));
    out.push(Box::new(InFlightShares(state.clone())));
    out.push(Box::new(SecretKeys(state.clone())));
    out.push(Box::new(KeyedWrites(state.clone())));
    out.push(Box::new(WriteRuns(state.clone())));
    out.push(Box::new(FilesShares(state.clone())));
    out.push(Box::new(WriteAllowance(state.clone())));
    let mut dbs = vec![state.db().clone()];
    dbs.extend(worker.map(|w| w.db().clone()));
    out.push(Box::new(AuditWrites { dbs: dbs.clone() }));
    out.push(Box::new(AggregateSlots {
        db: state.db().clone(),
    }));
    out.push(Box::new(Sequences(state.clone())));
    out.push(Box::new(CascadeRefusals { dbs }));
    out.push(Box::new(CascadeJobs(state.clone())));
    if let Some(egress) = state.egress() {
        out.push(Box::new(EgressShares(egress.clone())));
    }
    out
}

const CUT_DROPS: Family = Family {
    name: "zn_db_cut_drops_total",
    help: "Scanners dropped in the middle of an answer (a page the answer budget cut, or a read \
           stopped on this side), each replaced by a reopen.",
};

/// A pool's answer memory (`Db::answers`): a fair share in 64 KiB permits, a tenant at most half.
pub struct Answers {
    /// The fair-share pool label: `answers_requests`, `answers_jobs`.
    pub pool: &'static str,
    pub db: Db,
}

impl Source for Answers {
    fn collect(&self, out: &mut Collect<'_>) {
        let s: AnswerStats = self.db.answers();
        fair_samples(out, self.pool, &s);
    }
}

const UNDERCOUNTED: Family = Family {
    name: "zn_answer_undercounted_total",
    help: "Answers written longer than zn-sql counted them for the byte budget and the answer \
           memory (never expected; each one is also logged).",
};

/// Answers written longer than counted (`crate::records::undercounted`, checked by
/// `records/json.rs` `Out::body` on every answer).
pub struct Undercounted;

impl Source for Undercounted {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        out.counter(UNDERCOUNTED, &[], crate::records::undercounted() as f64);
    }
}

/// One kind of token mark's samples (`zn_auth::CacheStats::unknown` or `live`).
// Exact below 2^53.
#[allow(clippy::cast_precision_loss)]
fn mark_samples(out: &mut Collect<'_>, held: Family, events: Family, m: &zn_auth::MarkStats) {
    for (unit, n) in [("entries", m.entries), ("bytes", m.bytes)] {
        out.gauge(held, &[("unit", unit)], n as f64);
    }
    for (event, n) in [
        ("hit", m.hits),
        ("stored", m.stored),
        ("discarded", m.discarded),
        ("refused", m.refused),
        ("evicted", m.evicted),
    ] {
        out.counter(events, &[("event", event)], n as f64);
    }
}

const CONNECTIONS_OPEN: Family = Family {
    name: "zn_http_connections",
    help: "Connections a listener holds open now.",
};
const CONNECTION_SLOTS: Family = Family {
    name: "zn_http_connection_slots",
    help: "Connections a listener keeps open at most (ZN_MAX_CONNECTIONS, ZN_METRICS_MAX_CONNECTIONS).",
};
const CONNECTION_EVENTS: Family = Family {
    name: "zn_http_connections_total",
    help: "Connection events by kind (accepted; full: accepted while every slot was taken, so \
           it waited for room; failed: an accept error; header_timeout: closed, a request head took \
           longer than ZN_HEADER_READ_TIMEOUT_MS; idle: a kept-alive connection closed after \
           ZN_IDLE_TIMEOUT_MS; evicted: an idle connection asked to close to make room at the cap; \
           write_timeout: closed, the client took fewer than ZN_WRITE_MIN_BYTES of a blocked write \
           within ZN_WRITE_TIMEOUT_MS; dropped: \
           still open past ZN_SHUTDOWN_GRACE_MS).",
};

/// One listener's connections (`crate::listener::Connections::stats`); `listener` is `api` or
/// `operator`.
pub struct Sockets {
    pub listener: &'static str,
    pub connections: crate::listener::Connections,
}

impl Source for Sockets {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let s: crate::listener::ListenerStats = self.connections.stats();
        let labels = [("listener", self.listener)];
        out.gauge(CONNECTIONS_OPEN, &labels, f64::from(s.open));
        out.gauge(CONNECTION_SLOTS, &labels, f64::from(s.slots));
        for (event, n) in [
            ("accepted", s.accepted),
            ("full", s.full),
            ("failed", s.failed),
            ("header_timeout", s.header_timeouts),
            ("idle", s.idle_closes),
            ("evicted", s.evicted),
            ("write_timeout", s.write_timeouts),
            ("dropped", s.dropped),
        ] {
            out.counter(
                CONNECTION_EVENTS,
                &[("listener", self.listener), ("event", event)],
                n as f64,
            );
        }
    }
}

/// The request slots per tenant (`crate::inflight::InFlight::stats`), pool `requests_in_flight`;
/// nothing until the server's start sets them.
pub struct InFlightShares(pub AppState);

impl Source for InFlightShares {
    fn collect(&self, out: &mut Collect<'_>) {
        if let Some(slots) = self.0.in_flight() {
            let s: zn_fair::FairStats = slots.stats();
            fair_samples(out, "requests_in_flight", &s);
        }
    }
}

// ── stored secrets | decisions 7.6 slice 2 ──

const SECRET_OPENS: Family = Family {
    name: "zn_secret_opens_total",
    help: "Stored secrets opened onto an outbound request (one per hop).",
};
const SECRET_REFUSALS: Family = Family {
    name: "zn_secret_refusals_total",
    help: "Outbound requests refused for a stored secret, by reason (off_origin ZN-G870, off_redirect \
           ZN-G871, uses ZN-G872, key ZN-G873, sealed ZN-G874, value ZN-G876); nothing was sent.",
};
const SECRET_KEY: Family = Family {
    name: "zn_secret_key",
    help: "The master key as the start's check found it: 1 for its state (absent: no ZN_KEY_FILE; \
           wrong: it does not open its check value, ZN-G846; ready), 0 for the others.",
};

/// The opens and refusals of stored secrets in `s` (`EgressStats::secrets`).
// Exact below 2^53.
#[allow(clippy::cast_precision_loss)]
fn secret_samples(out: &mut Collect<'_>, s: &zn_egress::SecretStats) {
    out.counter(SECRET_OPENS, &[], s.opened as f64);
    for (reason, n) in [
        ("off_origin", s.off_origin),
        ("off_redirect", s.off_redirect),
        ("uses", s.uses),
        ("key", s.key),
        ("sealed", s.sealed),
        ("value", s.value),
    ] {
        out.counter(SECRET_REFUSALS, &[("reason", reason)], n as f64);
    }
}

/// The master key's state (`zn_secret::Keys::state`), read at scrape time.
pub struct SecretKeys(pub AppState);

impl Source for SecretKeys {
    fn collect(&self, out: &mut Collect<'_>) {
        let now = self.0.keys().state();
        for state in ["absent", "wrong", "ready"] {
            let on = if state == now { 1.0 } else { 0.0 };
            out.gauge(SECRET_KEY, &[("state", state)], on);
        }
    }
}

// ── Keyed writes per route | review 2026-12-19 ──

const KEYED: Family = Family {
    name: "zn_idempotency_requests_total",
    help: "Keyed writes by route and outcome (claimed: ran; replayed: answered from a stored answer; \
           mismatched: the key sent again for another request, ZN-H471; in_flight: the key was in \
           flight, ZN-H472). Per tenant on the request log lines, never as a label.",
};
const KEYED_CLAIM_SECONDS: Family = Family {
    name: "zn_idempotency_claim_seconds_total",
    help: "Time spent opening keyed transactions (BEGIN and the claim, its wait included), by route.",
};

/// The request keys' counts per route ([`crate::records::KeyMeter`]).
pub struct KeyedWrites(pub AppState);

impl Source for KeyedWrites {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        // The type is named for check_repo's rule 20 gate, which wants every `Stat` type a
        // reporting method returns read here in code.
        let routes: [(&str, crate::records::KeyStat); 4] = self.0.key_meter().snapshot();
        for (route, s) in routes {
            for (outcome, n) in [
                ("claimed", s.claimed),
                ("replayed", s.replayed),
                ("mismatched", s.mismatched),
                ("in_flight", s.in_flight),
            ] {
                out.counter(KEYED, &[("route", route), ("outcome", outcome)], n as f64);
            }
            out.counter(
                KEYED_CLAIM_SECONDS,
                &[("route", route)],
                s.claim_time.as_secs_f64(),
            );
        }
    }
}

const WRITE_RUNS: Family = Family {
    name: "zn_write_runs_total",
    help: "Runs of a write set (back-to-back updates or deletes of one model) by outcome: together \
           (one locking read and one write), skipped (another transaction held a row), mismatched \
           (a row gone or no longer matching, at the read or the write), unreadable (a value names a \
           record the caller cannot read), savepoints (the transaction set its 64 savepoints); all \
           but together then go op by op (decisions 2.3 \"Writes in runs\").",
};
const WRITE_RUN_OPS_ALONE: Family = Family {
    name: "zn_write_run_ops_alone_total",
    help: "Ops of runs that a static reason sent op by op before anything was sent (a unique or \
           required field, a principal model, links, a logic path or a scope that could answer \
           otherwise together).",
};

const WRITE_RUN_OPS_UNSETTLED: Family = Family {
    name: "zn_write_run_ops_unsettled_total",
    help: "Ops of delete runs sent op by op before anything was sent, because the run's own \
           deletes change a stored value its rule reads (decisions 2.3 \"Writes in runs\").",
};
const WRITE_SETTLES: Family = Family {
    name: "zn_write_settles_total",
    help: "Settles of stored computes in the middle of a write, before a delete whose rules read \
           one that is due, by what they settle: read (the computes the rules read and what feeds \
           them) or every (all that is due, for a rule with a column the write path cannot place).",
};

/// The write path's runs ([`crate::records::RunMeter`]).
pub struct WriteRuns(pub AppState);

impl Source for WriteRuns {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let s: crate::records::RunStat = self.0.run_meter().snapshot();
        for (outcome, n) in [
            ("together", s.together),
            ("skipped", s.skipped),
            ("mismatched", s.mismatched),
            ("unreadable", s.unreadable),
            ("savepoints", s.savepoints),
        ] {
            out.counter(WRITE_RUNS, &[("outcome", outcome)], n as f64);
        }
        out.counter(WRITE_RUN_OPS_ALONE, &[], s.static_ops as f64);
        out.counter(WRITE_RUN_OPS_UNSETTLED, &[], s.unsettled_ops as f64);
        for (of, n) in [("read", s.settles_named), ("every", s.settles_every)] {
            out.counter(WRITE_SETTLES, &[("of", of)], n as f64);
        }
    }
}

/// The job worker's families by kind (`zn_jobs::Worker::registry`: outcomes, retries, run time,
/// queue wait, module logic time, expired leases and the queue depth as last read), rendered from
/// the worker's own registry: their label values are the worker's kinds (docs/decisions.md 8 "Job
/// and sandbox metrics").
pub struct Jobs {
    pub worker: zn_jobs::Worker,
}

impl Source for Jobs {
    fn collect(&self, _: &mut Collect<'_>) {}

    fn registry(&self) -> Option<&zn_obs::Registry> {
        Some(self.worker.registry())
    }
}

// ── the relaxed-column view (docs/decisions.md section 3 "A field made optional during a rolling
// deploy") ──

/// The relaxed columns' view, its reads and the continued pages that read it.
#[allow(clippy::cast_precision_loss)]
fn relaxed(out: &mut Collect<'_>, stats: RelaxedStats) {
    out.gauge(RELAXED_COLUMNS, &[], stats.columns as f64);
    out.counter(
        RELAXED_REFRESHES,
        &[("result", "ok")],
        stats.refreshes as f64,
    );
    out.counter(
        RELAXED_REFRESHES,
        &[("result", "failed")],
        stats.failures as f64,
    );
    out.gauge(RELAXED_FAILING, &[], f64::from(stats.failing));
    out.gauge(RELAXED_AGE, &[], stats.age.as_secs_f64());
    for (statement, n) in [
        ("trusted", stats.trusted),
        ("closed", stats.closed),
        ("refused", stats.refused),
    ] {
        out.counter(RELAXED_PAGES, &[("statement", statement)], n as f64);
    }
    out.counter(RELAXED_SHORT, &[], stats.short_trusts as f64);
}

const RELAXED_COLUMNS: Family = Family {
    name: "zn_relaxed_columns",
    help: "Columns install runs made nullable, as the last read of the relaxed-column view found them.",
};
const RELAXED_REFRESHES: Family = Family {
    name: "zn_relaxed_refreshes_total",
    help: "Reads of the relaxed-column view (the start's and the refreshes'), by result (failed: the last view kept, ZN-H538).",
};
const RELAXED_FAILING: Family = Family {
    name: "zn_relaxed_refresh_failing",
    help: "Failed reads of the relaxed-column view since the last success.",
};
const RELAXED_AGE: Family = Family {
    name: "zn_relaxed_age_seconds",
    help: "Time since the relaxed-column view was last read (by the start or a refresh).",
};
const RELAXED_PAGES: Family = Family {
    name: "zn_relaxed_pages_total",
    help: "Continued pages over a required field, by the statement sent: trusted (the view held), closed (no fresh view, or off a leased scanner), refused (the database's guard refused the trusted one, then the closed one).",
};

const RELAXED_SHORT: Family = Family {
    name: "zn_relaxed_short_trusts_total",
    help: "Reads of the relaxed-column view trusted for less than 3.2 refreshes, the oldest a view gets between them (ZN-H660): continued pages go closed before the next refresh, usually a stored G below this server's.",
};

// ── the filestore | docs/decisions.md 7.8 ──

const FILES_UPLOADS: Family = Family {
    name: "zn_files_uploads_total",
    help: "Uploads committed, by outcome: hit (the tenant held these bytes; 1 round trip, nothing stored) or miss (a new blob stored; 2 round trips).",
};
const FILES_BYTES: Family = Family {
    name: "zn_files_upload_bytes_total",
    help: "Upload body bytes received into the spool.",
};
const FILES_STORE_PUTS: Family = Family {
    name: "zn_files_store_puts_total",
    help: "Blobs written to the store.",
};
const FILES_STORE_SECONDS: Family = Family {
    name: "zn_files_store_seconds_total",
    help: "Time spent writing blobs to the store.",
};

/// The filestore (`zn_files::Files::stats` through `AppState::files`): the upload slots, counted by
/// tenant and by user, the spool in 1 MiB permits and the blocking file steps (the `Fair::new` of
/// `crates/zn-files/src/lib.rs` -> pools `files_uploads`, `files_uploads_user`, `files_spool` and
/// `files_steps`), the uploads by outcome, the bytes received and the store's writes. The pool by user
/// has twice the permits of `files_uploads`, where a full process is counted (`bound="total"`). Nothing
/// without `ZN_FILES_STORE`.
pub struct FilesShares(pub AppState);

impl Source for FilesShares {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let Some(files) = self.0.files() else {
            return;
        };
        let s: zn_files::FilesStats = files.stats();
        fair_samples(out, "files_uploads", &s.uploads);
        fair_samples(out, "files_uploads_user", &s.uploads_user);
        fair_samples(out, "files_spool", &s.spool);
        fair_samples(out, "files_steps", &s.steps);
        out.counter(FILES_UPLOADS, &[("outcome", "hit")], s.hits as f64);
        out.counter(FILES_UPLOADS, &[("outcome", "miss")], s.misses as f64);
        out.counter(FILES_BYTES, &[], s.bytes as f64);
        out.counter(FILES_STORE_PUTS, &[], s.store_puts as f64);
        out.counter(FILES_STORE_SECONDS, &[], s.store_micros as f64 / 1e6);
    }
}

// ── The audit records written | #618 ──

const AUDIT_WRITES: Family = Family {
    name: "zn_audit_writes_total",
    help: "Audit records committed, by kind (counted once their transaction committed).",
};

/// The audit records the pools' transactions committed (`Db::audit_writes`), summed by kind.
pub struct AuditWrites {
    /// Every pool that writes: `requests`, and `jobs` when the worker runs here.
    pub dbs: Vec<Db>,
}

impl Source for AuditWrites {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let mut stats: Vec<AuditWriteStats> = Vec::with_capacity(self.dbs.len());
        for db in &self.dbs {
            stats.push(db.audit_writes());
        }
        for kind in zn_sql::audit::KINDS {
            let n: u64 = stats.iter().map(|s| s.get(kind)).sum();
            out.counter(AUDIT_WRITES, &[("kind", kind.as_str())], n as f64);
        }
    }
}

// ── Writes per principal | docs/decisions.md 8 "Writes per principal" ──

const WRITE_TAKES: Family = Family {
    name: "zn_write_allowance_total",
    help: "Takes of the write allowances per principal by channel (api, local, job), lane \
           (interactive, job) and outcome (taken; refused: 429 ZN-H443, or a job page put back to \
           wait). Per tenant on the request log lines, never as a label.",
};
const WRITE_ROWS: Family = Family {
    name: "zn_write_allowance_rows_total",
    help: "Rows charged to the write allowances: rows the write statements answered, and the \
           reserves of statements whose answer never came.",
};
const WRITE_UNBILLED: Family = Family {
    name: "zn_write_allowance_unbilled_rows_total",
    help: "Rows charged past a bucket's floor of minus one burst, billed to nobody.",
};
const WRITE_PRINCIPALS: Family = Family {
    name: "zn_write_allowance_principals",
    help: "Entries the write allowances hold now, by class (staff: users and keys; portal: portal \
           accounts; ledger: the debt ledgers of evicted buckets), at most ZN_WRITE_PRINCIPALS.",
};
const WRITE_EVICTED: Family = Family {
    name: "zn_write_allowance_evicted_total",
    help: "Buckets evicted to make room, by class and whether they were in debt (their debt moved \
           to their tenant's ledger).",
};

/// The write allowances per principal (`crate::writes::Writes::stats`).
pub struct WriteAllowance(pub AppState);

impl Source for WriteAllowance {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let s: crate::writes::WriteStats = self.0.writes().stats();
        for (c, channel) in crate::writes::Channel::LABELS.iter().enumerate() {
            for (l, lane) in crate::writes::LANES.iter().enumerate() {
                for (o, outcome) in crate::writes::OUTCOMES.iter().enumerate() {
                    out.counter(
                        WRITE_TAKES,
                        &[
                            ("channel", *channel),
                            ("lane", *lane),
                            ("outcome", *outcome),
                        ],
                        s.takes[c][l][o] as f64,
                    );
                }
            }
        }
        out.counter(WRITE_ROWS, &[], s.rows as f64);
        out.counter(WRITE_UNBILLED, &[], s.unbilled_rows as f64);
        let a: zn_auth::allowance::AllowanceStats = s.allowance;
        for (class, n) in [
            ("staff", a.staff),
            ("portal", a.portal),
            ("ledger", a.ledgers),
        ] {
            out.gauge(WRITE_PRINCIPALS, &[("class", class)], n as f64);
        }
        for (class, debt, n) in [
            ("staff", "no", a.staff_evicted_clear),
            ("staff", "yes", a.staff_evicted_debt),
            ("portal", "no", a.portal_evicted_clear),
            ("portal", "yes", a.portal_evicted_debt),
        ] {
            out.counter(WRITE_EVICTED, &[("class", class), ("debt", debt)], n as f64);
        }
    }
}

// ── a delete walk's redo and refusal, by lane | rows attached during a walk (#741) ──

const WALK_REDOS: Family = Family {
    name: "zn_db_walk_redos_total",
    help: "Delete walks run again because rows below the delete changed while its lock ran.",
};
const WALK_REFUSALS: Family = Family {
    name: "zn_db_walk_refusals_total",
    help: "Deletes refused because their walk never settled (ZN-S333, answered ZN-H454).",
};

// ── the aggregate share (#606) ──

/// The request pool's aggregate share (`Db::aggregates`): one slot per group or exact count, a
/// tenant at most its share. Nothing on a pool without one.
pub struct AggregateSlots {
    pub db: Db,
}

impl Source for AggregateSlots {
    fn collect(&self, out: &mut Collect<'_>) {
        let share: Option<AggregateStats> = self.db.aggregates();
        if let Some(s) = share {
            fair_samples(out, "aggregates_requests", &s);
        }
    }
}

// ── transactions lost to a deadlock, by lane | #762 ──

const DEADLOCKS: Family = Family {
    name: "zn_db_deadlocks_total",
    help: "Transactions Postgres rolled back to end a deadlock (40P01, answered ZN-H454 or ZN-H452).",
};

// ── the sequence draws | #557 ──

const SEQUENCE_DRAWS: Family = Family {
    name: "zn_sequence_draws_total",
    help: "Numbers given to records by the sequence draw statement, per kind (decisions 7.17 part \
           7); a schedule page counts its draw before its job commits.",
};
const SEQUENCE_REFUSED: Family = Family {
    name: "zn_sequence_refused_total",
    help: "Numbered writes refused, per reason: explicit (ZN-H810), immutable (ZN-H811), series \
           (ZN-H812), held (ZN-H816), exhausted (ZN-S351).",
};

/// The sequence draws ([`crate::records::SequenceMeter`]): every label value always present.
pub struct Sequences(pub AppState);

impl Source for Sequences {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let s: crate::records::SequenceStat = self.0.sequence_meter().snapshot();
        for (kind, n) in [("gapless", s.gapless), ("fast", s.fast)] {
            out.counter(SEQUENCE_DRAWS, &[("kind", kind)], n as f64);
        }
        for (reason, n) in [
            ("explicit", s.explicit),
            ("immutable", s.immutable),
            ("series", s.series),
            ("held", s.held),
            ("exhausted", s.exhausted),
        ] {
            out.counter(SEQUENCE_REFUSED, &[("reason", reason)], n as f64);
        }
    }
}

// ── delete jobs refused for a dead queue job | #833 step 5b ──

const CASCADE_REFUSED: Family = Family {
    name: "zn_cascade_refused_total",
    help: "Delete jobs refused and committed, per reason: dead (their queue job was buried or gave \
           up before their point of no return; a later phase move refused them and made their \
           queue job ready again for the clean-up).",
};

/// The delete jobs the pools' transactions refused (`Db::cascade_refusals`), summed.
pub struct CascadeRefusals {
    /// Every pool that writes: `requests`, and `jobs` when the worker runs here.
    pub dbs: Vec<Db>,
}

impl Source for CascadeRefusals {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let dead: u64 = self
            .dbs
            .iter()
            .map(|db| {
                let s: CascadeStats = db.cascade_refusals();
                s.dead
            })
            .sum();
        out.counter(CASCADE_REFUSED, &[("reason", "dead")], dead as f64);
        let (requeued, resumed, abandoned) =
            self.dbs.iter().fold((0u64, 0u64, 0u64), |(q, e, a), db| {
                let s: CascadeStats = db.cascade_refusals();
                (q + s.requeued, e + s.resumed, a + s.abandoned)
            });
        for (reason, n) in [
            ("refused", requeued),
            ("cleanup", resumed),
            ("abandoned", abandoned),
        ] {
            out.counter(CASCADE_REQUEUED, &[("reason", reason)], n as f64);
        }
    }
}

const CASCADE_REQUEUED: Family = Family {
    name: "zn_cascade_requeued_total",
    help: "Delete job queue jobs the dead refusal and the hourly sweep handled, committed, per \
           reason: refused (the queue job of a job refused for its dead queue job, made ready or \
           enqueued anew), cleanup (the dead queue job of a refused or finished job made ready \
           again by the sweep, so its clean-up resumes) or abandoned (one past ZN_CASCADE_REVIVALS \
           revivals, left dead for an operator's zn jobs requeue, counted once).",
};

// ── The delete job's handler (docs/decisions.md 2.2 "The delete job, part 1", #833 step 5b) ──

const CASCADE_PAGES: Family = Family {
    name: "zn_cascade_pages_total",
    help: "Delete job pages run, per step: walk, escape (a re-walk's escapee pages), fence (its \
           starts and polls), phase (moves into checking), clean (a refused job's clean-up).",
};

const CASCADE_GENERATIONS: Family = Family {
    name: "zn_cascade_generations_total",
    help: "Delete job walk generations ended.",
};

const CASCADE_JOINERS: Family = Family {
    name: "zn_cascade_joiners_total",
    help: "Rows a delete job's re-walk found new (each fences the job again).",
};

const CASCADE_ESCAPEES: Family = Family {
    name: "zn_cascade_escapees_total",
    help: "Rows a delete job's re-walk let go (moved out of its reach before the fence).",
};

const CASCADE_FENCE_WAIT: Family = Family {
    name: "zn_cascade_fence_wait_seconds_total",
    help: "Seconds from a delete job fence's start to its pass, summed (divide by the generations \
           for a mean).",
};

const CASCADE_ADOPTIONS: Family = Family {
    name: "zn_cascade_adoptions_total",
    help: "Delete jobs this release adopted from a release with other walk edges or foreign keys.",
};

const CASCADE_WRONG_RELEASE: Family = Family {
    name: "zn_cascade_wrong_release_total",
    help: "Delete job pages that waited because Postgres holds other foreign keys than this \
           release expects (a rollout or an upgrade in progress).",
};

const CASCADE_PHASE_WAITS: Family = Family {
    name: "zn_cascade_phase_waits_total",
    help: "Delete job moves into checking that waited, per reason: install (the tenant's phase key \
           was busy: the install's data half held it, or another delete job of the tenant was \
           moving into the phase at that moment) or ahead (another delete job of the tenant held \
           the phase).",
};

const CASCADE_JOBS: Family = Family {
    name: "zn_cascade_jobs_total",
    help: "Delete jobs ended, per outcome: refused_cleared (a refused job's rows cleared and its \
           row deleted after its retention).",
};

/// The delete job handler's counts.
pub struct CascadeJobs(pub AppState);

impl Source for CascadeJobs {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let s: CascadeJobStats = self.0.cascade_jobs().cascade_jobs();
        for (step, n) in [
            ("walk", s.walk),
            ("escape", s.escape),
            ("fence", s.fence),
            ("phase", s.phase),
            ("clean", s.clean),
        ] {
            out.counter(CASCADE_PAGES, &[("step", step)], n as f64);
        }
        out.counter(CASCADE_GENERATIONS, &[], s.generations as f64);
        out.counter(CASCADE_JOINERS, &[], s.joiners as f64);
        out.counter(CASCADE_ESCAPEES, &[], s.escapees as f64);
        out.counter(CASCADE_FENCE_WAIT, &[], s.fence_wait);
        out.counter(CASCADE_ADOPTIONS, &[], s.adoptions as f64);
        out.counter(CASCADE_WRONG_RELEASE, &[], s.wrong_release as f64);
        out.counter(
            CASCADE_PHASE_WAITS,
            &[("reason", "install")],
            s.install_waits as f64,
        );
        out.counter(
            CASCADE_PHASE_WAITS,
            &[("reason", "ahead")],
            s.ahead_waits as f64,
        );
        out.counter(
            CASCADE_JOBS,
            &[("outcome", "refused_cleared")],
            s.refused_cleared as f64,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A token that must never be shown, built at run time.
    fn canary() -> String {
        ["canary", "metrics", "6f1d2e"].join("-")
    }

    #[test]
    fn the_token_is_checked_and_never_shown() {
        let token = Token::parse(&format!("  {}\n", canary()));
        let Ok(token) = token else {
            panic!("a valid token was refused: {token:?}");
        };
        assert!(token.matches(&canary()));
        assert!(!token.matches(&format!("{}x", canary())));
        assert!(!token.matches(""));
        assert_eq!(format!("{token:?}"), "Token([redacted])");
        assert!(!format!("{token:?}").contains(&canary()));
        assert!(!token.digest.contains(&canary()));
        // At the limit and one below; a space or a control character inside.
        assert!(Token::parse(&"a".repeat(TOKEN_MIN)).is_ok());
        for bad in [
            "a".repeat(TOKEN_MIN - 1),
            format!("{} x", canary()),
            format!("{}\u{7}", canary()),
            format!("{}é", canary()),
        ] {
            let refused = Token::parse(&bad);
            let shown = format!(
                "{refused:?} {}",
                refused
                    .as_ref()
                    .err()
                    .map_or_else(String::new, ToString::to_string)
            );
            assert!(refused.is_err(), "{bad:?}");
            assert!(shown.contains("ZN-H430: ZN_METRICS_TOKEN_FILE"), "{shown}");
            assert!(!shown.contains(&canary()), "{shown}");
        }
    }

    #[test]
    fn the_token_file_is_bounded_and_its_content_never_shown() -> Result<(), std::io::Error> {
        let dir = std::env::temp_dir().join(format!("zn-metrics-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let good = dir.join("good");
        std::fs::write(&good, format!("{}\n", canary()))?;
        let mode = |path: &Path, mode: u32| {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        };
        mode(&good, 0o600)?;
        assert!(Token::read(&good).is_ok_and(|t| t.matches(&canary())));
        // Group read is allowed; others reading it or the group writing it is refused.
        mode(&good, 0o640)?;
        assert!(Token::read(&good).is_ok());
        for loose in [0o644, 0o660, 0o604] {
            mode(&good, loose)?;
            let shown = Token::read(&good)
                .err()
                .map_or_else(String::new, |e| e.to_string());
            assert!(
                shown.starts_with("ZN-H430: ZN_METRICS_TOKEN_FILE"),
                "{loose:o}: {shown}"
            );
            assert!(!shown.contains("canary-"), "{shown}");
        }
        let at = dir.join("at");
        std::fs::write(
            &at,
            "b".repeat(usize::try_from(TOKEN_FILE_MAX).unwrap_or(4096)),
        )?;
        mode(&at, 0o600)?;
        assert!(Token::read(&at).is_ok());
        let over = dir.join("over");
        let mut big = canary().repeat(200);
        big.truncate(usize::try_from(TOKEN_FILE_MAX + 1).unwrap_or(4097));
        std::fs::write(&over, &big)?;
        let short = dir.join("short");
        std::fs::write(&short, "canary")?;
        let binary = dir.join("binary");
        std::fs::write(&binary, [0xff, 0xfe, 0x63, 0x61])?;
        // Tight modes, so each is refused for its content, not its mode.
        for path in [&over, &short, &binary] {
            mode(path, 0o600)?;
        }
        for path in [over, short, binary, dir.join("missing")] {
            let refused = Token::read(&path);
            let shown = refused
                .as_ref()
                .err()
                .map_or_else(String::new, ToString::to_string);
            assert!(
                shown.starts_with("ZN-H430: ZN_METRICS_TOKEN_FILE"),
                "{shown}"
            );
            assert!(!shown.contains("canary-"), "{shown}");
        }
        std::fs::remove_dir_all(&dir)
    }

    #[test]
    fn the_bearer_scheme_is_read_in_any_case() {
        let mut h = HeaderMap::new();
        assert_eq!(bearer(&h), None);
        h.insert(AUTHORIZATION, HeaderValue::from_static("Bearer abc"));
        assert_eq!(bearer(&h), Some("abc"));
        h.insert(AUTHORIZATION, HeaderValue::from_static("bearer  abc "));
        assert_eq!(bearer(&h), Some("abc"));
        h.insert(AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(bearer(&h), None);
        h.insert(AUTHORIZATION, HeaderValue::from_static("Bearer"));
        assert_eq!(bearer(&h), None);
    }

    #[test]
    fn the_rate_is_per_window_and_refused_scrapes_have_their_own() {
        let m = Metrics::new(
            Vec::new(),
            None,
            Limits {
                per_window: 2,
                window: Duration::from_secs(1),
                timeout: Duration::from_millis(100),
            },
        );
        let t0 = Instant::now();
        assert!(m.admit(t0) && m.admit(t0));
        assert!(!m.admit(t0 + Duration::from_millis(999)), "one above");
        assert!(m.admit_refused(t0) && m.admit_refused(t0), "a budget apart");
        assert!(!m.admit_refused(t0 + Duration::from_millis(999)));
        assert!(m.admit(t0 + Duration::from_secs(1)), "the next window");
        assert!(m.admit_refused(t0 + Duration::from_secs(1)));
        assert_eq!(m.retry_after(), HeaderValue::from_static("1"));
        for (window, after) in [(1500, "2"), (60_000, "60"), (10, "1")] {
            let m = Metrics::new(
                Vec::new(),
                None,
                Limits {
                    window: Duration::from_millis(window),
                    ..Limits::default()
                },
            );
            assert_eq!(m.retry_after(), HeaderValue::from_static(after), "{window}");
        }
    }

    #[tokio::test]
    async fn a_bad_token_flood_never_limits_the_scraper() {
        use tower::ServiceExt as _;
        let token = canary();
        let router = router(Arc::new(Metrics::new(
            Vec::new(),
            Token::parse(&token).ok(),
            Limits {
                per_window: 2,
                window: Duration::from_secs(60),
                timeout: Duration::from_secs(1),
            },
        )));
        let status = |bearer: String| {
            let router = router.clone();
            async move {
                let req = axum::extract::Request::builder()
                    .uri("/metrics")
                    .header(AUTHORIZATION, bearer)
                    .body(axum::body::Body::empty());
                let Ok(req) = req else {
                    panic!("a request");
                };
                router.oneshot(req).await.map(|r| {
                    let after = r.headers().get(RETRY_AFTER).cloned();
                    (r.status(), after)
                })
            }
        };
        let bad = || format!("Bearer {}x", canary());
        let good = || format!("Bearer {}", canary());
        let unauthorised = Ok((StatusCode::UNAUTHORIZED, None));
        let too_many = Ok((
            StatusCode::TOO_MANY_REQUESTS,
            Some(HeaderValue::from_static("60")),
        ));
        assert_eq!(status(bad()).await, unauthorised);
        assert_eq!(status(bad()).await, unauthorised);
        assert_eq!(status(bad()).await, too_many, "past the refused budget");
        assert_eq!(status(good()).await, Ok((StatusCode::OK, None)));
        assert_eq!(status(good()).await, Ok((StatusCode::OK, None)));
        assert_eq!(status(good()).await, too_many, "past the scraper's budget");
        assert_eq!(status(bad()).await, too_many);
    }

    #[test]
    fn waves_split_into_disjoint_outcomes() {
        let w = WaveStats {
            waves: 20,
            statements: 70,
            committed: 9,
            failed: 7,
            verdicts: 3,
            unknown: 1,
            prepared: 2,
        };
        let outcomes = wave_outcomes(&w);
        assert_eq!(
            outcomes,
            [
                ("committed", 9),
                ("verdict", 3),
                ("unknown", 1),
                ("failed", 3),
                ("open", 4)
            ]
        );
        assert_eq!(outcomes.iter().map(|(_, n)| n).sum::<u64>(), w.waves);
        // Inconsistent snapshots (counters read one by one) never underflow.
        let torn = WaveStats {
            waves: 1,
            committed: 2,
            failed: 1,
            verdicts: 2,
            unknown: 1,
            ..WaveStats::default()
        };
        assert!(wave_outcomes(&torn).iter().all(|(_, n)| *n <= 2));
    }

    #[test]
    fn a_render_holds_every_family_and_no_secret() {
        let token = Token::parse(&canary()).ok();
        let m = Metrics::new(
            vec![Box::new(Logs), Box::new(Build), Box::new(zn_obs::DbCounts)],
            token,
            Limits::default(),
        );
        let text = m.render();
        for family in [
            "zn_http_requests_total",
            "zn_http_in_flight",
            "zn_obs_log_dropped_total",
            "zn_build_info{version=\"",
            "zn_metrics_scrapes_total{outcome=\"limited\"}",
            "zn_obs_scrape_seconds",
            "zn_db_statements_total",
        ] {
            assert!(text.contains(family), "{family}");
        }
        assert!(!text.contains(&canary()));
        assert!(!format!("{m:?}").contains(&canary()));
    }

    #[tokio::test]
    async fn a_scrape_waits_for_another_then_answers_busy() {
        use tower::ServiceExt as _;
        let m = Arc::new(Metrics::new(
            Vec::new(),
            None,
            Limits {
                timeout: Duration::from_millis(100),
                ..Limits::default()
            },
        ));
        let held = m.one.lock().await;
        let get = || {
            axum::extract::Request::builder()
                .uri("/metrics")
                .body(axum::body::Body::empty())
        };
        let Ok(req) = get() else {
            panic!("a request");
        };
        let busy = router(m.clone()).oneshot(req).await;
        assert_eq!(
            busy.as_ref().map(Response::status).ok(),
            Some(StatusCode::SERVICE_UNAVAILABLE)
        );
        drop(held);
        let Ok(req) = get() else {
            panic!("a request");
        };
        let ok = router(m).oneshot(req).await;
        assert_eq!(ok.as_ref().map(Response::status).ok(), Some(StatusCode::OK));
        assert!(OUTCOME_COUNTS[3].load(Ordering::Relaxed) >= 1);
    }

    #[test]
    fn the_egress_shares_render() {
        let Ok(egress) = zn_egress::Egress::new() else {
            panic!("an egress client with the default settings");
        };
        let m = Metrics::new(
            vec![Box::new(EgressShares(egress))],
            None,
            Limits::default(),
        );
        let text = m.render();
        for series in [
            "zn_fair_permits{pool=\"egress_requests\"}",
            "zn_fair_in_use{pool=\"resolver\"}",
            "zn_fair_refused_total{pool=\"egress_body_kib\",bound=\"key\"} 0",
            "zn_egress_failed_name_lookups_total{result=\"miss\"} 0",
            "zn_egress_breakers{state=\"open\"} 0",
            "zn_egress_breaker_refusals_total 0",
            "zn_secret_opens_total 0",
            "zn_secret_refusals_total{reason=\"off_origin\"} 0",
            "zn_secret_refusals_total{reason=\"off_redirect\"} 0",
            "zn_secret_refusals_total{reason=\"uses\"} 0",
            "zn_secret_refusals_total{reason=\"key\"} 0",
            "zn_secret_refusals_total{reason=\"sealed\"} 0",
            "zn_secret_refusals_total{reason=\"value\"} 0",
        ] {
            assert!(text.contains(series), "{series}");
        }
    }

    struct Bound;

    impl zn_egress::Secret for Bound {
        fn name(&self) -> &'static str {
            "billing-api"
        }
        fn allows(&self, origin: &str) -> bool {
            origin == "https://api.example.com:443"
        }
        fn open(&self) -> Result<zn_egress::Opened, zn_egress::Refused> {
            Ok(zn_egress::Opened::new(b"canary-metric-secret".to_vec()))
        }
    }

    #[tokio::test]
    async fn secret_refusals_render_by_reason_and_never_the_value() {
        let Ok(egress) = zn_egress::Egress::new() else {
            panic!("an egress client with the default settings");
        };
        let Ok(header) = zn_egress::HeaderValue::secret(Arc::new(Bound), "Bearer {{secret}}")
        else {
            panic!("a valid template");
        };
        // Another origin: refused before anything is opened or connected.
        let Ok(operator) = zn_egress::Operator::new("http://127.0.0.1:9") else {
            panic!("an operator origin");
        };
        let refused = egress
            .send(
                zn_egress::Request::get(
                    "http://127.0.0.1:9/hook",
                    zn_egress::Destination::Operator(operator),
                    zn_egress::Caller::Tenant(zn_egress::Tenant(1)),
                )
                .header("authorization", header),
            )
            .await;
        assert_eq!(refused.err().map(|e| e.code()), Some("ZN-G870"));
        let m = Metrics::new(
            vec![Box::new(EgressShares(egress))],
            None,
            Limits::default(),
        );
        let text = m.render();
        assert!(
            text.contains("zn_secret_refusals_total{reason=\"off_origin\"} 1"),
            "{text}"
        );
        assert!(text.contains("zn_secret_opens_total 0"), "{text}");
        assert!(!text.contains("canary-metric"), "{text}");
        assert!(!text.contains("billing-api"), "{text}");
    }

    // ── the token file goes through the checked open of secret files ──

    #[test]
    fn the_token_file_is_a_regular_file_never_a_fifo_a_folder_or_a_device()
    -> Result<(), std::io::Error> {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = std::env::temp_dir().join(format!("zn-metrics-kind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let good = dir.join("good");
        std::fs::write(&good, format!("{}\n", canary()))?;
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o600))?;
        // A link to a regular file is followed (secret mounts are links).
        let link = dir.join("link");
        symlink(&good, &link)?;
        assert!(Token::read(&link).is_ok_and(|t| t.matches(&canary())));
        // A FIFO is refused before any open, so the read never waits for a writer: on another
        // thread, the bound only stops a hung test.
        let fifo = dir.join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg("-m")
            .arg("600")
            .arg(&fifo)
            .status()?;
        assert!(made.success(), "mkfifo failed");
        let folder = dir.join("folder");
        std::fs::create_dir(&folder)?;
        let to_folder = dir.join("to-folder");
        symlink(&folder, &to_folder)?;
        let to_fifo = dir.join("to-fifo");
        symlink(&fifo, &to_fifo)?;
        for path in [fifo, to_fifo, folder, to_folder, "/dev/null".into()] {
            let (tx, rx) = std::sync::mpsc::channel();
            let at = path.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Token::read(&at).err().map(|e| e.to_string()));
            });
            let shown = rx
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("{} blocked the read", path.display()));
            let shown = shown.unwrap_or_default();
            assert!(
                shown.starts_with("ZN-H430: ZN_METRICS_TOKEN_FILE")
                    && shown.ends_with("is not a regular file"),
                "{}: {shown}",
                path.display()
            );
        }
        std::fs::remove_dir_all(&dir)
    }
}
