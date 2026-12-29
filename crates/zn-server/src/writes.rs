//! Writes per principal (docs/decisions.md section 8 "Writes per principal"; CLAUDE.md rules 9 and 17
//! to 20): one call, [`take`], bills every channel's writes to the principal's allowance
//! ([`zn_auth::allowance::Allowance`]), so no one user, key or script takes its tenant's writers.
//!
//! - **Admission.** [`take`] needs one whole token of the actor's lane and takes `cost` (1 for a
//!   request, a tool call or a page), never refunded; past it `429 ZN-H443` with `Retry-After` (at
//!   least 1 s), before the handler reads anything, so the answer is the same whatever the target
//!   and a request key is claimed only after the token ([`layer`]).
//! - **Rows.** A [`Bill`] owns a [`Meter`]: the write path reserves the rows each statement targets
//!   before sending it ([`Meter::reserve`]: an insert's drafts, an update's or delete's ids, link
//!   pairs) and replaces the reserve with the rows the answer reports ([`Meter::answer`]). A
//!   statement whose answer never came (a request cut after its `COMMIT` was sent) or that failed
//!   stays charged at its reserve; rows answered and then rolled back are charged. When the bill
//!   drops it charges `floor(rows / ZN_WRITE_ROWS_PER_TOKEN)` more, never refusing: the bucket goes
//!   down to minus one burst, and the rows past that floor are counted as unbilled.
//! - **Type gate.** `Writer::new` takes a `&Meter`, and a meter comes only from a bill (no
//!   `Default`, no public constructor), so nothing writes records unbilled; [`Bill::exempt`] stands
//!   only in the files [`EXEMPT_FILES`] lists (a tool's in-process requests for an operator and the
//!   bootstrap's, a schedule's own role runs, framework work), which a test checks along with every
//!   other way to build a meter.
//! - **Lanes.** Requests take the interactive lane (`ZN_WRITES_PER_MINUTE`); a job page takes its
//!   starter's job lane ([`page`], `ZN_WRITE_JOB_PER_MINUTE`), reserving its whole known cost first
//!   (one token and `ZN_LOCK_CAP` rows) and giving back what it did not spend, so background work
//!   never spends a person's interactive tokens and never goes into debt.
//! - **Routes.** Every route has a class ([`ROUTE_CLASSES`], checked complete against
//!   [`crate::observe::ROUTES`]): `write` routes take a token and meter their rows, `per_call`
//!   routes (uploads) take a token, `own` routes are bounded by allowances of their own (sign-in,
//!   password sets) and `read` routes take nothing.
//!
//! Every path adds no statement (rule 17): the buckets are in memory. Rows a delete cascades or
//! empties (`set_null`) are changed by Postgres and answered by no statement, so the delete
//! reserves them from its walk, which read each one already, with its roots (#743); a refused
//! delete stays charged for them at its reserve. Not charged: the rows the logic's recomputes
//! write for a change, and link rows a foreign key removes with their record.
//!
//! ponytail: per process, like every allowance: N instances allow N times the rate, and
//! tenant-affine routing keeps it near global (docs/decisions.md section 12 "Load balancer").

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::{FromRequestParts, MatchedPath, Request, State};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use zn_auth::Principal;
use zn_auth::allowance::Allowance;
pub use zn_auth::allowance::{Actor, AllowanceSettings, AllowanceStats, Lane};
use zn_sql::query::TenantId;

use crate::error::{ApiError, code};
use crate::state::AppState;

/// `ZN_WRITE_ROWS_PER_TOKEN`'s default: rows a token pays for.
pub const ROWS_PER_TOKEN: u32 = 100;

/// The writes settings (`ZN_WRITES_PER_MINUTE`, `ZN_WRITE_JOB_PER_MINUTE`, `ZN_WRITE_ROWS_PER_TOKEN`,
/// `ZN_WRITE_PRINCIPALS`, `ZN_WRITE_TENANT_STAFF`, `ZN_WRITE_TENANT_PORTAL`; docs/structure.md 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteSettings {
    pub allowance: AllowanceSettings,
    /// Rows one token pays for.
    pub rows_per_unit: u32,
    /// The most rows one job page writes (`ZN_LOCK_CAP`): what a page reserves.
    pub lock_cap: u32,
}

impl Default for WriteSettings {
    fn default() -> Self {
        Self {
            allowance: AllowanceSettings::default(),
            rows_per_unit: ROWS_PER_TOKEN,
            lock_cap: zn_sql::db::LOCK_CAP,
        }
    }
}

impl WriteSettings {
    /// The tokens a job page reserves: one, and its most rows at `rows_per_unit` (101 by default).
    #[must_use]
    pub fn page_cost(&self) -> u32 {
        1 + self.lock_cap.div_ceil(self.rows_per_unit.max(1))
    }
}

/// Where a write comes from: the label `channel` of `zn_write_allowance_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// A request over HTTP.
    Api,
    /// An in-process request with a user's session (`crate::local::Local::with_auth`); a tool's
    /// requests for an operator and the bootstrap's are exempt and not counted.
    Local,
    /// A job page.
    Job,
}

impl Channel {
    /// The label values, in index order.
    pub const LABELS: [&'static str; 3] = ["api", "local", "job"];

    fn index(self) -> usize {
        match self {
            Self::Api => 0,
            Self::Local => 1,
            Self::Job => 2,
        }
    }
}

/// The label values of `lane`, in index order.
pub const LANES: [&str; 2] = ["interactive", "job"];

fn lane_index(lane: Lane) -> usize {
    match lane {
        Lane::Interactive => 0,
        Lane::Job => 1,
    }
}

/// The label values of `outcome`, in index order.
pub const OUTCOMES: [&str; 2] = ["taken", "refused"];

/// What the writes allowance did since start and holds now (rule 20; `zn_write_allowance_*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WriteStats {
    /// Takes by channel, lane and outcome ([`Channel::LABELS`], [`LANES`], [`OUTCOMES`]).
    pub takes: [[[u64; 2]; 2]; 3],
    /// Rows charged by bills that settled.
    pub rows: u64,
    /// Rows past a bucket's floor, charged to nobody.
    pub unbilled_rows: u64,
    /// The buckets, ledgers and evictions of the allowance.
    pub allowance: AllowanceStats,
}

/// The process's write allowances: shared by every request and job. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Writes {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    allowance: Allowance,
    settings: WriteSettings,
    clock: WriteClock,
    takes: [[[AtomicU64; 2]; 2]; 3],
    rows: AtomicU64,
    unbilled_rows: AtomicU64,
}

/// A take refused: how long until the lane holds the tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused {
    pub wait: Duration,
}

impl Refused {
    /// The wait rounded up to whole seconds, at least one: the `Retry-After` it answers.
    #[must_use]
    pub fn retry_after(&self) -> Duration {
        let whole = self.wait.as_secs() + u64::from(self.wait.subsec_nanos() > 0);
        Duration::from_secs(whole.max(1))
    }
}

impl From<Refused> for ApiError {
    /// `429 ZN-H443` with `Retry-After`; the same answer whatever the target.
    fn from(r: Refused) -> Self {
        let mut e = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            code::WRITE_ALLOWANCE,
            "you have written as much as you may for now; retry shortly",
        )
        .fix("retry after the time Retry-After gives, with the same Idempotency-Key if the write had one");
        e.retry_after = Some(r.retry_after());
        e
    }
}

impl Writes {
    /// The allowances of `settings`, on the monotonic clock.
    #[must_use]
    pub fn new(settings: WriteSettings) -> Self {
        Self::on(settings, WriteClock::Wall)
    }

    fn on(settings: WriteSettings, clock: WriteClock) -> Self {
        Self {
            inner: Arc::new(Inner {
                allowance: Allowance::new(settings.allowance),
                settings,
                clock,
                takes: Default::default(),
                rows: AtomicU64::new(0),
                unbilled_rows: AtomicU64::new(0),
            }),
        }
    }

    /// The settings in force.
    #[must_use]
    pub fn settings(&self) -> WriteSettings {
        self.inner.settings
    }

    /// Takes `cost` tokens of `actor`'s `lane` in `tenant` for work of `channel`: a [`Bill`] that
    /// charges the rows its meter counts when it drops.
    ///
    /// # Errors
    /// [`Refused`] with the wait when the lane holds fewer than `cost` tokens (at least one); nothing
    /// is taken.
    pub fn take(
        &self,
        tenant: TenantId,
        actor: Actor,
        lane: Lane,
        cost: u32,
        channel: Channel,
    ) -> Result<Bill, Refused> {
        self.take_at(tenant, actor, lane, cost, channel, self.inner.clock.now())
    }

    fn take_at(
        &self,
        tenant: TenantId,
        actor: Actor,
        lane: Lane,
        cost: u32,
        channel: Channel,
        now: Instant,
    ) -> Result<Bill, Refused> {
        let taken = self.inner.allowance.take(tenant, actor, lane, cost, now);
        let outcome = usize::from(taken.is_err());
        self.inner.takes[channel.index()][lane_index(lane)][outcome]
            .fetch_add(1, Ordering::Relaxed);
        taken.map_err(|wait| Refused { wait })?;
        // The admission token is spent; a page's reserve beyond it pays for rows.
        let prepaid = i64::from(cost.max(1) - 1);
        Ok(Bill {
            meter: MeterRef(Arc::new(Meter::new())),
            owed: Some(Owed {
                writes: self.clone(),
                tenant,
                actor,
                lane,
                prepaid,
            }),
        })
    }

    /// The bill of one job page of `actor` (its starter) in `tenant`: the job lane, reserving the
    /// page's whole known cost ([`WriteSettings::page_cost`]); what the page did not spend goes
    /// back when the bill drops.
    ///
    /// # Errors
    /// [`Refused`] with the wait when the job lane holds less: the worker puts the job back for that
    /// long without spending an attempt.
    pub fn page(&self, tenant: TenantId, actor: Actor) -> Result<Bill, Refused> {
        let cost = self.inner.settings.page_cost();
        self.take(tenant, actor, Lane::Job, cost, Channel::Job)
    }

    /// The tokens `actor`'s `lane` in `tenant` holds now; reads only.
    #[must_use]
    pub fn tokens(&self, tenant: TenantId, actor: Actor, lane: Lane) -> f64 {
        self.inner
            .allowance
            .tokens(tenant, actor, lane, self.inner.clock.now())
    }

    /// What the allowance did since start and holds now.
    #[must_use]
    pub fn stats(&self) -> WriteStats {
        let mut takes = [[[0; 2]; 2]; 3];
        for (c, lanes) in self.inner.takes.iter().enumerate() {
            for (l, outcomes) in lanes.iter().enumerate() {
                for (o, n) in outcomes.iter().enumerate() {
                    takes[c][l][o] = n.load(Ordering::Relaxed);
                }
            }
        }
        WriteStats {
            takes,
            rows: self.inner.rows.load(Ordering::Relaxed),
            unbilled_rows: self.inner.unbilled_rows.load(Ordering::Relaxed),
            allowance: self.inner.allowance.stats(),
        }
    }

    /// Charges a settled bill's `rows`, less what it `prepaid`.
    fn settle(&self, owed: &Owed, rows: u64, now: Instant) {
        let per = u64::from(self.inner.settings.rows_per_unit.max(1));
        let tokens = i64::try_from(rows / per).unwrap_or(i64::MAX);
        let unbilled = self.inner.allowance.settle(
            owed.tenant,
            owed.actor,
            owed.lane,
            tokens.saturating_sub(owed.prepaid),
            now,
        );
        self.inner.rows.fetch_add(rows, Ordering::Relaxed);
        if unbilled > 0.0 {
            // Whole tokens of whole rows: exact far beyond any charge.
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let rows = (unbilled * per as f64).round() as u64;
            self.inner.unbilled_rows.fetch_add(rows, Ordering::Relaxed);
        }
    }
}

/// [`Writes::take`] on `state`'s allowances.
///
/// # Errors
/// [`Refused`], as [`Writes::take`].
pub fn take(
    state: &AppState,
    tenant: TenantId,
    actor: Actor,
    lane: Lane,
    cost: u32,
    channel: Channel,
) -> Result<Bill, Refused> {
    state.writes().take(tenant, actor, lane, cost, channel)
}

/// [`Writes::page`] on `state`'s allowances.
///
/// # Errors
/// [`Refused`], as [`Writes::page`].
pub fn page(state: &AppState, tenant: TenantId, actor: Actor) -> Result<Bill, Refused> {
    state.writes().page(tenant, actor)
}

/// The rows one bill's work wrote: answered rows and the reserves of statements not answered.
/// Atomics, so the [`MeterRef`] a handler holds counts without a lock.
///
/// Only a [`Bill`] makes one (no `Default`, no public constructor), so `Writer::new`, which takes a
/// `&Meter`, never writes outside a bill; a test scans the sources for any other way to build one.
#[derive(Debug)]
pub struct Meter {
    answered: AtomicU64,
    reserved: AtomicU64,
}

/// Rows reserved for one statement, until its answer replaces them ([`Meter::answer`]).
#[derive(Debug, Clone, Copy)]
#[must_use = "replace the reserve with the answer's rows, or leave it charged"]
pub struct Reserved(u64);

impl Meter {
    /// An empty meter: only [`Bill`]'s constructors call it.
    fn new() -> Self {
        Self {
            answered: AtomicU64::new(0),
            reserved: AtomicU64::new(0),
        }
    }

    /// Reserves `rows` for a statement about to be sent.
    pub fn reserve(&self, rows: usize) -> Reserved {
        let rows = u64::try_from(rows).unwrap_or(u64::MAX);
        self.reserved.fetch_add(rows, Ordering::Relaxed);
        Reserved(rows)
    }

    /// Replaces `reserved` with the `rows` the statement's answer reports.
    pub fn answer(&self, reserved: Reserved, rows: u64) {
        // Never below zero: the reserve was added before.
        let _ = self
            .reserved
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |r| {
                Some(r.saturating_sub(reserved.0))
            });
        self.answered.fetch_add(rows, Ordering::Relaxed);
    }

    /// Answered rows and those still reserved.
    #[must_use]
    pub fn rows(&self) -> u64 {
        self.answered
            .load(Ordering::Relaxed)
            .saturating_add(self.reserved.load(Ordering::Relaxed))
    }
}

/// A handle on a bill's [`Meter`]: a handler extracts it from the request ([`FromRequestParts`],
/// before the body) and hands it to `Writer::new`. Dropping it never settles; the bill does.
#[derive(Debug, Clone)]
pub struct MeterRef(Arc<Meter>);

impl Deref for MeterRef {
    type Target = Meter;

    fn deref(&self) -> &Meter {
        &self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for MeterRef {
    type Rejection = ApiError;

    /// The meter [`layer`] put on a write route; none is a route the layer does not cover, a
    /// framework bug (`500`), never a write without its bill.
    fn from_request_parts(
        parts: &mut Parts,
        _: &S,
    ) -> impl Future<Output = Result<Self, ApiError>> + Send {
        std::future::ready(
            parts
                .extensions
                .get::<MeterRef>()
                .cloned()
                .ok_or_else(|| ApiError::internal("a write route without its bill")),
        )
    }
}

/// Why a bill is not charged ([`Bill::exempt`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exempt {
    /// A tool's in-process request for an operator, or the tenant bootstrap's (`crate::local`; no
    /// HTTP request carries either mark).
    Operator,
    /// A module schedule's page run as its own role, by no person.
    RoleRun,
    /// Framework work on framework tables.
    Framework,
}

/// The source files that may hold an exempt bill (test modules aside); a test fails on any other.
pub const EXEMPT_FILES: &[&str] = &["src/writes.rs", "src/jobs.rs"];

struct Owed {
    writes: Writes,
    tenant: TenantId,
    actor: Actor,
    lane: Lane,
    /// Tokens taken beyond admission, for rows (a job page's reserve).
    prepaid: i64,
}

impl std::fmt::Debug for Owed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Owed")
            .field("tenant", &self.tenant)
            .field("lane", &self.lane)
            .finish_non_exhaustive()
    }
}

/// The bill of one request, tool call or page: owns its meter and settles in `Drop`, after a cut,
/// a cancellation or a panic too, so whatever the work wrote is charged.
#[derive(Debug)]
pub struct Bill {
    meter: MeterRef,
    owed: Option<Owed>,
}

impl Bill {
    /// A bill that charges nobody, only in the files [`EXEMPT_FILES`] lists.
    #[must_use]
    pub fn exempt(reason: Exempt) -> Self {
        let _ = reason;
        Self {
            meter: MeterRef(Arc::new(Meter::new())),
            owed: None,
        }
    }

    /// The bill's meter, for the write path.
    #[must_use]
    pub fn meter(&self) -> MeterRef {
        self.meter.clone()
    }
}

impl Drop for Bill {
    fn drop(&mut self) {
        if let Some(owed) = self.owed.take() {
            let rows = self.meter.rows();
            let now = owed.writes.inner.clock.now();
            owed.writes.settle(&owed, rows, now);
        }
    }
}

// ── Route classes and the layer ──

/// What a route spends of its caller's allowance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteClass {
    /// A token per request, and its rows.
    Write,
    /// A token per call, no rows (uploads, bounded by their own byte limits too).
    PerCall,
    /// Bounded by an allowance of its own (sign-in, password sets): nothing here.
    Own,
    /// Reads: nothing.
    Read,
}

impl RouteClass {
    /// Strictest first: what a method no route declares spends on a path every method reaches.
    const fn rank(self) -> u8 {
        match self {
            Self::Write => 0,
            Self::PerCall => 1,
            Self::Own => 2,
            Self::Read => 3,
        }
    }
}

/// Every route's class, by `METHOD /path` as [`crate::observe::ROUTES`] names it; a test fails on a
/// route missing here.
pub const ROUTE_CLASSES: &[(&str, RouteClass)] = &[
    ("GET /health/live", RouteClass::Read),
    ("GET /health/ready", RouteClass::Read),
    ("POST /api/v1/models/{model}/search", RouteClass::Read),
    ("POST /api/v1/models/{model}/read", RouteClass::Read),
    ("POST /api/v1/models/{model}/count", RouteClass::Read),
    ("POST /api/v1/models/{model}/group", RouteClass::Read),
    ("POST /api/v1/models/{model}/records", RouteClass::Write),
    ("GET /api/v1/models/{model}/records/{id}", RouteClass::Read),
    (
        "PATCH /api/v1/models/{model}/records/{id}",
        RouteClass::Write,
    ),
    (
        "DELETE /api/v1/models/{model}/records/{id}",
        RouteClass::Write,
    ),
    (
        "POST /api/v1/models/{model}/records/{id}/password",
        RouteClass::Own,
    ),
    (
        "POST /api/v1/models/{model}/actions/{name}",
        RouteClass::Write,
    ),
    (
        "POST /api/v1/models/{model}/records/{id}/related/{field}",
        RouteClass::Read,
    ),
    ("GET /api/v1/auth/me", RouteClass::Read),
    ("POST /api/v1/auth/login", RouteClass::Own),
    ("POST /api/v1/auth/logout", RouteClass::Own),
    ("POST /api/v1/files", RouteClass::PerCall),
    ("POST /api/v1/audit/search", RouteClass::Read),
    ("POST /api/v1/audit/count", RouteClass::Read),
    ("GET /api/v1/jobs/{id}", RouteClass::Read),
];

/// The class of `method path` (`path` as matched, `{param}` and all; a `HEAD` as its `GET`, the
/// handler axum answers it with, as `crate::observe::route_id` does); `None` for a route not
/// classified.
#[must_use]
pub fn class(method: &Method, path: &str) -> Option<RouteClass> {
    let method = if method == Method::HEAD {
        "GET"
    } else {
        method.as_str()
    };
    let declared = || {
        ROUTE_CLASSES
            .iter()
            .filter_map(move |(route, class)| route.split_once(' ').map(|(m, p)| (m, p, *class)))
            .filter(move |(_, p, _)| *p == path)
    };
    // A route that every method reaches (the audit reads answer another method past their gate)
    // takes the strictest class declared for its path, so no method spends less than it should.
    declared()
        .find_map(|(m, _, class)| (m == method).then_some(class))
        .or_else(|| {
            declared()
                .map(|(_, _, class)| class)
                .min_by_key(|c| c.rank())
        })
}

/// Route middleware behind the auth layer and inside the request slots: a `write` or `per_call`
/// route takes a token of the signed-in user's interactive lane before its handler reads anything
/// (`429 ZN-H443` otherwise), puts the bill's [`MeterRef`] into the request, and settles the bill
/// once the handler answered (or was dropped). A tool's in-process request for an operator or the
/// bootstrap's is exempt; one with a user's session is billed under the channel `local`. A
/// request without a principal goes on unbilled: its handler answers `401`. A route with no class
/// is a framework bug, refused with `500`.
pub async fn layer(State(state): State<AppState>, req: Request, next: Next) -> Response {
    billed(state.writes(), req, next).await
}

/// [`layer`] on `writes`.
async fn billed(writes: &Writes, mut req: Request, next: Next) -> Response {
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned());
    let Some(class) = path.and_then(|p| class(req.method(), &p)) else {
        return ApiError::internal("a route without a write class").into_response();
    };
    if matches!(class, RouteClass::Read | RouteClass::Own) {
        return next.run(req).await;
    }
    let local = matches!(
        req.extensions().get::<zn_obs::Channel>(),
        Some(zn_obs::Channel::Local)
    );
    // Only a tool acting for an operator, or the bootstrap acting as a user not made yet, is
    // exempt; an in-process request with a user's session is billed like any other.
    let operated = req.extensions().get::<crate::caller::Operator>().is_some()
        || req.extensions().get::<Bootstrap>().is_some();
    let bill = if local && operated {
        Bill::exempt(Exempt::Operator)
    } else {
        let Some(principal) = req.extensions().get::<Arc<Principal>>().cloned() else {
            return next.run(req).await;
        };
        let actor = Actor::User(principal.user);
        let channel = if local { Channel::Local } else { Channel::Api };
        match writes.take(principal.tenant, actor, Lane::Interactive, 1, channel) {
            Ok(bill) => bill,
            Err(refused) => return ApiError::from(refused).into_response(),
        }
    };
    req.extensions_mut().insert(bill.meter());
    let answer = next.run(req).await;
    drop(bill);
    answer
}

// ── The clock and the bootstrap mark | docs/decisions.md 8 "Writes per principal" ──

/// What reads the time for the allowances: the monotonic clock, or, in tests only (this module's
/// own and the feature `test-clock`, which only zn-server's dev-dependency on itself enables), a
/// clock a test moves by hand, so no test bounds elapsed wall time.
#[derive(Debug, Clone)]
pub enum WriteClock {
    /// The monotonic clock, as every build without the feature.
    Wall,
    /// A test's clock: the instant it holds, moved only by [`WriteClock::advance`].
    #[cfg(any(test, feature = "test-clock"))]
    Manual(Arc<std::sync::Mutex<Instant>>),
}

impl WriteClock {
    fn now(&self) -> Instant {
        match self {
            Self::Wall => Instant::now(),
            #[cfg(any(test, feature = "test-clock"))]
            Self::Manual(at) => *at.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        }
    }
}

#[cfg(any(test, feature = "test-clock"))]
impl WriteClock {
    /// A hand-moved clock standing at the time of the call.
    #[must_use]
    pub fn manual() -> Self {
        Self::Manual(Arc::new(std::sync::Mutex::new(Instant::now())))
    }

    /// Moves a manual clock `by` forward; the wall clock moves itself.
    pub fn advance(&self, by: Duration) {
        if let Self::Manual(at) = self {
            let mut at = at.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *at += by;
        }
    }
}

#[cfg(any(test, feature = "test-clock"))]
impl Writes {
    /// [`Writes::new`] on `clock`, for tests.
    #[must_use]
    pub fn with_clock(settings: WriteSettings, clock: WriteClock) -> Self {
        Self::on(settings, clock)
    }
}

/// A request extension only [`crate::local::Local::as_principal`] inserts: the bootstrap that acts
/// as the administrator it is creating, before that user exists, is exempt like an operator. No
/// HTTP request carries an extension, and a test keeps its constructor to `src/local.rs`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bootstrap(());

impl Bootstrap {
    /// The mark; only `src/local.rs` calls it.
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self(())
    }
}

#[cfg(test)]
mod tests;
