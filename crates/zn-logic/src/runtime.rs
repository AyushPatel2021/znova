//! The logic runtime of a serving process: each installed module's bundle compiled once, and a pool
//! of engine threads that loads it per (tenant, module) on first use (docs/decisions.md 2.1, 2.2).
//!
//! A bundle is compiled at start under the name `<module>/dist/logic.js`. The first call into a
//! module, from any tenant, installs that bytecode in the pool for every tenant: one trial load on
//! the blocking pool, never on the async reactor, which calls into the module at the same time wait
//! for instead of repeating (single flight, RT-3), each at most until its own deadline. A load that
//! failed is answered from memory for a window that starts at 1 s and doubles with each failure
//! in a row up to [`PoolConfig::load_backoff`] (only a bundle that does not load at all,
//! `logic.load`, is remembered for good), so a host fault clears in about a second and a module
//! whose top level never ends soon costs one trial per window. Each tenant's runtime is then
//! built from the bytecode on its engine thread at the tenant's first call; no tenant's runtime is
//! ever shared.
//! Every error's frames are mapped back to the module's sources through `logic.files` before anyone
//! sees them.
//!
//! Every call is submitted with a deadline, [`PoolConfig::call_deadline`] from its submission or the
//! deadline of the request it serves ([`within`]) if that is earlier, and its answer awaited at most
//! until then: a call still queued when its caller gives up (the deadline, or the request dropped)
//! is skipped by its engine thread, never run, and one submitted after the request's deadline is
//! refused at once (`logic.late`, `ZN-L611`) (audit 2.3). A request's calls so share its budget.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use zn_engine::manifest::LOGIC_FILE;
use zn_engine::registry::Registry;
use zn_runtime::{
    Bytecode, Call, LogicCode, LogicEngine, LogicError, ModuleKey, Output, Pool, PoolConfig,
    PoolStats, QuickJs, Reply, Source, SourceMap, Timing,
};

use crate::error::LogicFault;

struct Bundle {
    /// The bundle's SHA-256 from the manifest: a new one reloads the runtimes.
    version: String,
    code: Bytecode,
    map: SourceMap,
    /// Whether the bytecode is installed in the pool; once set, never cleared.
    installed: AtomicBool,
    /// One load at a time: calls that find the bundle not installed queue here, on the async side,
    /// so none parks a blocking thread. The trial itself holds the turn until it ends, also after
    /// the call that started it stopped waiting.
    loading: Arc<tokio::sync::Mutex<()>>,
    /// The last failed load, answered instead of a new trial until its window ends.
    failed: Mutex<Option<Failed>>,
}

/// A failed load, until when it is the answer (`None`: for good), and the window it was given.
struct Failed {
    error: LogicError,
    until: Option<Instant>,
    window: Duration,
}

/// The window of a load's first failure in a row; each failure after doubles it, up to the cap.
const FIRST_BACKOFF: Duration = Duration::from_secs(1);

/// The window after a failure whose previous failure in a row got `previous` (`None`: the first),
/// at most `cap` ([`PoolConfig::load_backoff`]).
fn next_window(previous: Option<Duration>, cap: Duration) -> Duration {
    previous
        .map_or(FIRST_BACKOFF, |p| p.saturating_mul(2))
        .min(cap)
}

impl Bundle {
    /// The failed load still answered now, if any.
    fn remembered(&self) -> Option<LogicError> {
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        failed
            .as_ref()
            .filter(|f| f.until.is_none_or(|until| Instant::now() < until))
            .map(|f| f.error.clone())
    }

    /// Records a load's outcome: installed for good (the backoff starts over), or a failure
    /// answered for the next window up to `cap` (for good when [`kept`]).
    fn record(&self, outcome: &Result<(), LogicError>, cap: Duration) {
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        match outcome {
            Ok(()) => {
                *failed = None;
                self.installed.store(true, Ordering::Release);
            }
            Err(error) => {
                let window = next_window(failed.as_ref().map(|f| f.window), cap);
                let until = (!kept(error.code)).then(|| {
                    let now = Instant::now();
                    now.checked_add(window).unwrap_or(now)
                });
                *failed = Some(Failed {
                    error: error.clone(),
                    until,
                    window,
                });
            }
        }
    }
}

/// Compiled bundles and the engine threads that run them. Share it behind an [`Arc`].
pub struct Runtime {
    /// `None` only for [`Runtime::empty`], which has no bundles either.
    pool: Option<Pool<QuickJs>>,
    bundles: HashMap<String, Bundle>,
    /// Settle pages tried again at half their ids, by lane ([`Runtime::settle_stats`]).
    halvings: Halvings,
    /// Records passed over for a required field without a value ([`Runtime::empty_stats`]).
    passed: Passed,
}

fn fault(module: &str, function: &str, error: LogicError) -> LogicFault {
    LogicFault::Logic {
        module: module.to_owned(),
        function: function.to_owned(),
        error,
    }
}

impl Runtime {
    /// Compiles the bundle of every module of `registry` that has logic, from `bundles` (module name
    /// to the bundle text the install step checked against `logic.sha256`). Blocking: compiling runs
    /// the parser, so call it at start, off the async reactor.
    ///
    /// # Errors
    /// `logic.input` for an invalid pool config; `logic.not_found` when a module with logic has no
    /// bundle text; `logic.load` when one does not compile.
    pub fn new(
        config: PoolConfig,
        registry: &Registry,
        bundles: &HashMap<String, String>,
    ) -> Result<Self, LogicFault> {
        let pool = Pool::new(QuickJs, config).map_err(|e| fault("", "", e))?;
        let mut compiled = HashMap::new();
        for module in registry.modules() {
            let Some(logic) = &module.logic else {
                continue;
            };
            let Some(text) = bundles.get(&module.name) else {
                return Err(fault(
                    &module.name,
                    "",
                    LogicError::new(LogicCode::NotFound, "the module's bundle is not loaded"),
                ));
            };
            let file = format!("{}/{LOGIC_FILE}", module.name);
            let map = SourceMap::new(
                file.clone(),
                text,
                logic.files.iter().map(|f| (f.path.as_str(), f.line)),
            );
            let code = QuickJs
                .compile(&Source::new(file, text.clone()))
                .map_err(|e| fault(&module.name, "", map.error(e)))?;
            compiled.insert(
                module.name.clone(),
                Bundle {
                    version: logic.sha256.clone(),
                    code,
                    map,
                    installed: AtomicBool::new(false),
                    loading: Arc::new(tokio::sync::Mutex::new(())),
                    failed: Mutex::new(None),
                },
            );
        }
        Ok(Self {
            pool: Some(pool),
            bundles: compiled,
            halvings: Halvings::default(),
            passed: Passed::default(),
        })
    }

    /// A runtime with no logic at all: every call answers `logic.not_found`. For an installation
    /// without bundles, and for tests of paths that run no logic.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            pool: None,
            bundles: HashMap::new(),
            halvings: Halvings::default(),
            passed: Passed::default(),
        }
    }

    /// Whether `module` has logic in this process.
    #[must_use]
    pub fn has(&self, module: &str) -> bool {
        self.bundles.contains_key(module)
    }

    /// Runs `call` in `module`'s bundle for `tenant`, loading the tenant's runtime first if needed.
    ///
    /// # Errors
    /// The call's [`LogicError`] (frames mapped to the sources), `logic.not_found` for a module
    /// without logic, `logic.unavailable` when the engine threads are busy or gone,
    /// `logic.tenant_busy` when the tenant's share of its thread's queue is full, `logic.expired`
    /// when no answer came before the deadline.
    pub async fn call(
        self: &Arc<Self>,
        tenant: i64,
        module: &str,
        call: Call,
    ) -> Result<Output, LogicFault> {
        let function = call.function.clone();
        let (Some(bundle), Some(pool)) = (self.bundles.get(module), &self.pool) else {
            return Err(fault(
                module,
                &function,
                LogicError::new(LogicCode::NotFound, "the module has no logic"),
            ));
        };
        let deadline = deadline_for(pool.config().call_deadline);
        // A deadline already past skips the load: the pool answers `logic.late` at submission.
        if !bundle.installed.load(Ordering::Acquire) && Instant::now() < deadline {
            let loaded = tokio::time::timeout_at(deadline.into(), self.load(module, bundle))
                .await
                .unwrap_or_else(|_| {
                    pool.load_expired();
                    Err(LogicError::new(
                        LogicCode::Expired,
                        "the module's load did not end before the call's deadline",
                    ))
                });
            loaded.map_err(|e| fault(module, &function, bundle.map.error(e)))?;
        }
        let key = ModuleKey::new(tenant, module);
        let (tx, rx) = oneshot::channel();
        let taken = Arc::new(OnceLock::new());
        let submitted = Instant::now();
        pool.submit(key, call, deadline, Answer(tx, Arc::clone(&taken)));
        let (result, timing) = answer(rx, deadline).await;
        // The engine thread's queue wait and run time, counted in the caller's unit of work (its
        // request or job), so they reach the metrics per route and per job kind (rule 20); a call
        // that ran out its deadline unanswered too, so the slowest calls are never left out.
        let spent = if let Some(t) = timing {
            Some((t.waited_since(submitted), t.ran))
        } else {
            let expired = matches!(&result, Err(e) if e.code == LogicCode::Expired);
            unanswered(taken.get().copied(), expired, submitted, Instant::now())
        };
        if let Some((waited, ran)) = spent {
            zn_obs::sandbox(waited, ran);
        }
        result.map_err(|e| fault(module, &function, bundle.map.error(e)))
    }

    /// What the logic pool queued, ran and refused, and the runtimes and trial loads it built
    /// (rule 20, read by the server's metrics listener); `None` when no installed module has logic.
    #[must_use]
    pub fn stats(&self) -> Option<PoolStats> {
        self.pool.as_ref().map(Pool::stats)
    }

    /// Installs `module`'s bundle once: one load at a time, a failed load answered from memory
    /// inside its window, otherwise a trial on the blocking pool (it runs the bundle's top-level
    /// code). The blocking task holds the turn and records the outcome itself, so a caller that
    /// stops waiting (its deadline) loses nothing, and the next caller waits for the turn on the
    /// async side instead of starting another install.
    async fn load(self: &Arc<Self>, module: &str, bundle: &Bundle) -> Result<(), LogicError> {
        let turn = Arc::clone(&bundle.loading).lock_owned().await;
        if bundle.installed.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some(error) = bundle.remembered() {
            return Err(error);
        }
        let (this, name) = (Arc::clone(self), module.to_owned());
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            this.install(&name)
        })
        .await
        .map_err(|e| {
            LogicError::new(
                LogicCode::Unavailable,
                format!("loading the module: {}", zn_sql::task::stopped(&e)),
            )
        })?
    }

    /// Installs `module`'s bytecode in the pool for every tenant and records the outcome. Blocking.
    fn install(&self, module: &str) -> Result<(), LogicError> {
        let (Some(bundle), Some(pool)) = (self.bundles.get(module), &self.pool) else {
            return Err(LogicError::new(
                LogicCode::NotFound,
                "the module has no logic",
            ));
        };
        let outcome = pool.install_bytecode(module, &bundle.version, bundle.code.clone());
        bundle.record(&outcome, pool.config().load_backoff);
        outcome
    }
}

/// Whether a load that failed with `code` is remembered for good: only a bundle that does not load
/// at all (it does not compile into a runtime, or its top level throws), which no retry changes in
/// this process. Every other failure may pass later and is remembered for the backoff window only:
/// `logic.timeout` (a loaded host), `logic.unavailable`, and `logic.memory`, since an allocation
/// failure under the runtime's limit cannot be told apart from the host running short.
fn kept(code: LogicCode) -> bool {
    matches!(code, LogicCode::Load)
}

/// A call's answer channel, with the call's timing when an engine thread answered it: its call is
/// skipped once the caller stopped waiting. The second field holds when a thread took the call
/// ([`Reply::taken`]), for a caller whose deadline ended the wait before the answer came.
struct Answer(oneshot::Sender<Timed>, Arc<OnceLock<Instant>>);

/// A call's result and, when an engine thread took it off the queue, how long it waited and ran.
type Timed = (Result<Output, LogicError>, Option<Timing>);

impl Reply for Answer {
    fn send(self: Box<Self>, result: Result<Output, LogicError>) {
        // A failed send means the caller was dropped meanwhile: nobody to answer.
        let _ = self.0.send((result, None));
    }

    fn send_timed(self: Box<Self>, result: Result<Output, LogicError>, timing: Timing) {
        let _ = self.0.send((result, Some(timing)));
    }

    fn closed(&self) -> bool {
        self.0.is_closed()
    }

    fn taken(&self, at: Instant) {
        // Set once: a thread takes a call at most once.
        let _ = self.1.set(at);
    }
}

/// The answer of a submitted call, awaited at most until `deadline`; the receiver is dropped on
/// return, so a call still queued then is skipped by its thread.
async fn answer(rx: oneshot::Receiver<Timed>, deadline: Instant) -> Timed {
    match tokio::time::timeout_at(deadline.into(), rx).await {
        Ok(answer) => answer.unwrap_or_else(|_| {
            (
                Err(LogicError::new(
                    LogicCode::Unavailable,
                    "the engine thread dropped the call",
                )),
                None,
            )
        }),
        Err(_) => (
            Err(LogicError::new(
                LogicCode::Expired,
                "the call did not answer before its deadline",
            )),
            None,
        ),
    }
}

tokio::task_local! {
    /// The deadline of the request the running task serves, set by [`within`].
    static REQUEST_DEADLINE: Instant;
}

/// Runs `work` with `deadline` as the latest any logic call made inside it may answer: each call
/// gets the earlier of its own [`PoolConfig::call_deadline`] and this, and one made after it is
/// refused at once (`ZN-L611`). The server wraps every request in it with the request deadline.
/// Calls in a task spawned from `work` do not inherit it.
pub async fn within<F: Future>(deadline: Instant, work: F) -> F::Output {
    REQUEST_DEADLINE.scope(deadline, work).await
}

/// Whether the deadline of the request or job the running task serves ([`within`]) is still
/// ahead; `true` outside any (the install). A settle page cut at a call's deadline halves only
/// then (docs/decisions.md 2.2 "Settle pages").
pub(crate) fn deadline_ahead() -> bool {
    deadline_ahead_at(Instant::now())
}

/// [`deadline_ahead`] at `now`.
fn deadline_ahead_at(now: Instant) -> bool {
    REQUEST_DEADLINE
        .try_with(|request| now < *request)
        .unwrap_or(true)
}

/// The deadline of a call submitted now: `own` from now, or the request's deadline if earlier.
fn deadline_for(own: Duration) -> Instant {
    let own = Instant::now() + own;
    REQUEST_DEADLINE
        .try_with(|request| (*request).min(own))
        .unwrap_or(own)
}

// ── The input limit loads count against (RT-5) ──

impl Runtime {
    /// The largest input batch a call may carry ([`zn_runtime::Limits::input_bytes`]), which every
    /// load of a batch counts against while it reads ([`crate::load::Loader::input_bytes`]); the
    /// engine's default for a runtime without logic.
    #[must_use]
    pub fn input_bytes(&self) -> u64 {
        let bytes = self.pool.as_ref().map_or_else(
            || zn_runtime::Limits::default().input_bytes,
            |p| p.config().limits.input_bytes,
        );
        u64::try_from(bytes).unwrap_or(u64::MAX)
    }
}

/// The logic input limit as an operator setting (`ZN_LOGIC_INPUT_BYTES`, CLAUDE.md rule 18): the
/// largest batch one call may carry ([`zn_runtime::Limits::input_bytes`]), which every load counts
/// against while it reads (docs/decisions.md section 2.1 "Input budget").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputBytes(usize);

impl InputBytes {
    /// The environment variable.
    pub const VAR: &'static str = "ZN_LOGIC_INPUT_BYTES";
    /// 32 MiB, the engine's default.
    pub const DEFAULT: Self = Self(32 << 20);
    /// 64 KiB.
    pub const MIN: usize = 64 << 10;
    /// 64 MiB, the memory limit of one runtime, which the batch must fit in once it crosses.
    pub const MAX: usize = 64 << 20;

    /// `text` as a whole number of bytes from [`InputBytes::MIN`] to [`InputBytes::MAX`].
    ///
    /// # Errors
    /// `ZN-L613` ([`crate::error::InputBytesError`]) for anything else.
    pub fn parse(text: &str) -> Result<Self, crate::error::InputBytesError> {
        match text.trim().parse::<usize>() {
            Ok(n) if (Self::MIN..=Self::MAX).contains(&n) => Ok(Self(n)),
            _ => Err(crate::error::InputBytesError {
                given: text.to_owned(),
            }),
        }
    }

    /// [`InputBytes::VAR`] through `get`, [`InputBytes::DEFAULT`] when unset.
    ///
    /// # Errors
    /// As [`InputBytes::parse`].
    pub fn from_vars(
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, crate::error::InputBytesError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    /// The bytes.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

impl Default for InputBytes {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What a call answered without a timing adds to its caller's sandbox time (rule 20): `(waited,
/// ran)` up to `now`. A call a thread took (`taken`) waited until then and ran since, even if its
/// caller stopped waiting first; one whose deadline ended the wait (`expired`) before any thread
/// took it waited the whole time; any other (refused at submission, dropped by its thread before
/// it ran) never reached a thread and adds nothing.
fn unanswered(
    taken: Option<Instant>,
    expired: bool,
    submitted: Instant,
    now: Instant,
) -> Option<(Duration, Duration)> {
    match taken {
        Some(at) => Some((
            at.saturating_duration_since(submitted),
            now.saturating_duration_since(at),
        )),
        None if expired => Some((now.saturating_duration_since(submitted), Duration::ZERO)),
        None => None,
    }
}

// ── A refused build waited out once (#559) ──

impl Runtime {
    /// The cap of every backoff window the pool answers with ([`PoolConfig::load_backoff`],
    /// `ZN_LOGIC_LOAD_BACKOFF_MS` on the server): the longest a caller that waits out a refused
    /// build ([`zn_runtime::LogicError::retry_after`]) may wait. Zero for a runtime without logic,
    /// which refuses no build.
    #[must_use]
    pub fn load_backoff(&self) -> Duration {
        self.pool
            .as_ref()
            .map_or(Duration::ZERO, |p| p.config().load_backoff)
    }
}

// ── Settle halvings | docs/decisions.md 2.2 "Settle pages" ──

/// Settle pages of the server's lanes tried again at half their ids since the process started
/// (rule 20; the server's metrics listener reads it as `zn_settle_halvings_total`). The install's
/// halvings are reported by the install itself, per tenant ([`crate::Effects::halvings`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SettleStats {
    pub request: u64,
    pub job: u64,
}

/// The counters behind [`SettleStats`].
#[derive(Debug, Default)]
struct Halvings {
    request: AtomicU64,
    job: AtomicU64,
}

impl Runtime {
    /// Counts one settle page of `lane` tried again at half its ids (the install's are counted by
    /// its own report, not here).
    pub(crate) fn halved(&self, lane: crate::effects::Halving) {
        use crate::effects::Halving;
        let counter = match lane {
            Halving::Request => &self.halvings.request,
            Halving::Job => &self.halvings.job,
            Halving::Install => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Settle pages of the server's lanes tried again at half their ids (rule 20).
    #[must_use]
    pub fn settle_stats(&self) -> SettleStats {
        let read = |c: &AtomicU64| c.load(Ordering::Relaxed);
        SettleStats {
            request: read(&self.halvings.request),
            job: read(&self.halvings.job),
        }
    }
}

// ── Records passed over | docs/decisions.md 5 "A held bridge", #1083 ──

/// Records a server's writes left as they were since the process started, because a required field
/// their logic reads holds no value (rule 20; the server's metrics listener reads it as
/// `zn_logic_empty_inputs_total`). An install reports its own, per tenant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EmptyStats {
    /// Stored computes not run, one per record and field.
    pub computes: u64,
    /// Constraints not judged, one per record and constraint.
    pub constraints: u64,
}

/// The counters behind [`EmptyStats`].
#[derive(Debug, Default)]
struct Passed {
    computes: AtomicU64,
    constraints: AtomicU64,
}

impl Runtime {
    /// Counts what one write left ([`crate::Effects::skipped`]).
    pub fn passed_over(&self, skipped: EmptyStats) {
        let add = |c: &AtomicU64, n: u64| c.fetch_add(n, Ordering::Relaxed);
        add(&self.passed.computes, skipped.computes);
        add(&self.passed.constraints, skipped.constraints);
    }

    /// The records passed over so far.
    #[must_use]
    pub fn empty_stats(&self) -> EmptyStats {
        let read = |c: &AtomicU64| c.load(Ordering::Relaxed);
        EmptyStats {
            computes: read(&self.passed.computes),
            constraints: read(&self.passed.constraints),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_call_waits_at_most_until_its_deadline() {
        let (tx, rx) = oneshot::channel();
        let reply = Answer(tx, Arc::default());
        let started = Instant::now();
        let deadline = started + Duration::from_millis(50);
        let (result, timing) = answer(rx, deadline).await;
        assert_eq!(result.map_err(|e| e.code), Err(LogicCode::Expired));
        assert_eq!(timing, None);
        let waited = started.elapsed();
        // Only the lower bound is deterministic; `Expired` already proves the wait ended.
        assert!(waited >= Duration::from_millis(50), "{waited:?}");
        // The caller stopped waiting: its thread sees the call as abandoned.
        assert!(reply.closed());
    }

    #[test]
    fn the_records_passed_over_add_up_by_kind() {
        let runtime = Runtime::empty();
        assert_eq!(runtime.empty_stats(), EmptyStats::default());
        for (computes, constraints) in [(2, 0), (1, 5)] {
            runtime.passed_over(EmptyStats {
                computes,
                constraints,
            });
        }
        let all = EmptyStats {
            computes: 3,
            constraints: 5,
        };
        assert_eq!(runtime.empty_stats(), all);
    }

    #[tokio::test]
    async fn an_answer_in_time_is_returned_and_a_dropped_sender_is_unavailable() {
        let (tx, rx) = oneshot::channel();
        let reply = Answer(tx, Arc::default());
        assert!(!reply.closed());
        Box::new(reply).send(Ok(Output::Json(serde_json::json!(1))));
        let far = Instant::now() + Duration::from_secs(60);
        assert_eq!(
            answer(rx, far).await,
            (Ok(Output::Json(serde_json::json!(1))), None)
        );
        let (tx, rx) = oneshot::channel::<Timed>();
        drop(tx);
        let (dropped, timing) = answer(rx, far).await;
        assert_eq!(
            (dropped.map_err(|e| e.code), timing),
            (Err(LogicCode::Unavailable), None)
        );
    }

    #[tokio::test]
    async fn an_answer_from_an_engine_thread_carries_its_timing() {
        let (tx, rx) = oneshot::channel();
        let timing = Timing {
            taken: Instant::now(),
            ran: Duration::from_millis(7),
        };
        Box::new(Answer(tx, Arc::default()))
            .send_timed(Ok(Output::Json(serde_json::json!(2))), timing);
        let far = Instant::now() + Duration::from_secs(60);
        assert_eq!(
            answer(rx, far).await,
            (Ok(Output::Json(serde_json::json!(2))), Some(timing))
        );
    }

    #[tokio::test]
    async fn a_call_counts_its_engine_time_in_the_callers_unit_of_work() {
        let runtime = sales();
        let begin = zn_obs::Begin::new(zn_obs::Channel::Job);
        let (outputs, done) = zn_obs::scope(begin, async {
            [
                runtime.call(1, "sales", amount()).await,
                runtime.call(1, "sales", amount()).await,
            ]
        })
        .await;
        assert!(outputs.iter().all(|o| o.as_ref().is_ok_and(is_amount)));
        let s = done.sandbox;
        assert_eq!(s.calls, 2, "{s:?}");
        assert!(s.ran > Duration::ZERO, "{s:?}");
        // A refused call (no logic) never reached a thread: not counted.
        let ((), none) = zn_obs::scope(zn_obs::Begin::new(zn_obs::Channel::Http), async {
            assert!(runtime.call(1, "contacts", amount()).await.is_err());
        })
        .await;
        assert_eq!(none.sandbox.calls, 0);
    }

    #[tokio::test]
    async fn a_call_inside_a_request_takes_the_earlier_deadline() {
        let own = Duration::from_secs(10);
        // Outside any request: its own deadline from now.
        let before = Instant::now();
        let alone = deadline_for(own);
        assert!(alone >= before + own && alone <= Instant::now() + own);
        // A request ending sooner: the request's deadline.
        let soon = Instant::now() + Duration::from_secs(1);
        assert_eq!(within(soon, async { deadline_for(own) }).await, soon);
        // A request ending later: still the call's own.
        let late = Instant::now() + Duration::from_secs(3600);
        let inside = within(late, async { deadline_for(own) }).await;
        assert!(inside < late && inside <= Instant::now() + own);
        // A request already past its deadline hands that deadline on, so the pool refuses the call
        // at submission (`ZN-L611`, zn-runtime's pool tests).
        let past = Instant::now();
        assert_eq!(within(past, async { deadline_for(own) }).await, past);
    }

    // ── One trial per module version, one runtime per tenant (RT-3) ──

    /// The spec examples (base, contacts, sales) and the sales bundle, the one with logic, on two
    /// engine threads.
    fn sales() -> Arc<Runtime> {
        let bundle = include_str!("../../../spec/examples/sales/dist/logic.js");
        runtime_of(PoolConfig::for_cores(2), bundle)
    }

    /// The spec examples' registry with `bundle` as the sales module's bundle text.
    fn runtime_of(config: PoolConfig, bundle: &str) -> Arc<Runtime> {
        let texts = [
            include_str!("../../../spec/examples/base/dist/manifest.json"),
            include_str!("../../../spec/examples/contacts/dist/manifest.json"),
            include_str!("../../../spec/examples/sales/dist/manifest.json"),
        ];
        let manifests: Vec<zn_engine::manifest::Manifest> = texts
            .iter()
            .map(|t| serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}")))
            .collect();
        let registry = Registry::load(&manifests, &zn_engine::physical::Catalog::default())
            .unwrap_or_else(|e| panic!("{e:?}"));
        let bundles = HashMap::from([("sales".to_owned(), bundle.to_owned())]);
        let runtime = Runtime::new(config, &registry, &bundles).unwrap_or_else(|e| panic!("{e:?}"));
        Arc::new(runtime)
    }

    /// The formula compute `quantity * price` rounded to 2, on one line.
    fn amount() -> Call {
        use zn_runtime::{Batch, Column, ColumnSpec, ColumnType, Expect, Values};
        let text = |v: &str| Column::new(Values::Str(vec![v.to_owned()]));
        let batch = Batch::new(1)
            .with("quantity", text("2"))
            .and_then(|b| b.with("price", text("1.25")))
            .unwrap_or_else(|e| panic!("{e:?}"));
        let spec = ColumnSpec {
            name: "amount".to_owned(),
            ty: ColumnType::Str,
            nullable: true,
        };
        Call::new(
            "sales$order_line$compute$amount",
            batch,
            Expect::Columns(vec![spec]),
        )
    }

    fn is_amount(output: &Output) -> bool {
        let Output::Columns(batch) = output else {
            return false;
        };
        batch
            .column("amount")
            .map(zn_runtime::Column::values)
            .is_some_and(|v| *v == zn_runtime::Values::Str(vec!["2.50".to_owned()]))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_first_calls_share_one_trial_and_each_tenant_builds_once() {
        let runtime = sales();
        assert_eq!(
            runtime.stats().map(|s| s.trials),
            Some(0),
            "nothing at start"
        );
        // 16 first calls of one tenant at once: one trial, one runtime.
        let mut calls = tokio::task::JoinSet::new();
        for _ in 0..16 {
            let runtime = Arc::clone(&runtime);
            calls.spawn(async move { runtime.call(1, "sales", amount()).await });
        }
        while let Some(done) = calls.join_next().await {
            let output = done.unwrap_or_else(|e| panic!("{e}"));
            assert!(output.as_ref().is_ok_and(is_amount), "{output:?}");
        }
        let stats = runtime.stats().unwrap_or_default();
        assert_eq!(
            (stats.trials, stats.trials_shared, stats.builds, stats.ran),
            (1, 0, 1, 16),
            "{stats:?}"
        );
        // Four more tenants on the same version: a runtime each, no trial.
        for tenant in 2..=5 {
            let output = runtime.call(tenant, "sales", amount()).await;
            assert!(output.as_ref().is_ok_and(is_amount), "{output:?}");
        }
        let stats = runtime.stats().unwrap_or_default();
        assert_eq!((stats.trials, stats.builds), (1, 5), "{stats:?}");
    }

    #[test]
    fn only_a_bundle_that_does_not_load_is_remembered_for_good() {
        assert!(kept(LogicCode::Load));
        for code in [
            LogicCode::Timeout,
            LogicCode::Unavailable,
            LogicCode::Memory,
            LogicCode::Expired,
        ] {
            assert!(!kept(code), "{code:?}");
        }
    }

    // ── A failed load: answered from memory for a window, never past the call's deadline ──

    /// One engine thread with `load_cpu`, `call_deadline` and `load_backoff`.
    fn config(load_cpu: Duration, call_deadline: Duration, load_backoff: Duration) -> PoolConfig {
        let base = PoolConfig::for_cores(1);
        PoolConfig {
            limits: zn_runtime::Limits {
                load_cpu,
                ..base.limits
            },
            call_deadline,
            load_backoff,
            ..base
        }
    }

    #[test]
    fn the_backoff_cap_is_the_pools_and_zero_without_logic() {
        assert_eq!(Runtime::empty().load_backoff(), Duration::ZERO);
        let cap = Duration::from_millis(1234);
        let runtime = spinning(config(Duration::from_secs(1), Duration::from_secs(1), cap));
        assert_eq!(runtime.load_backoff(), cap);
    }

    /// The sales module with a bundle whose top level never ends.
    fn spinning(config: PoolConfig) -> Arc<Runtime> {
        runtime_of(config, "for (;;) {}\n")
    }

    /// The code `runtime` answers a sales call of `tenant` with; `None` for an answer.
    async fn code_of(runtime: &Arc<Runtime>, tenant: i64) -> Option<LogicCode> {
        match runtime.call(tenant, "sales", amount()).await {
            Ok(_) => None,
            Err(LogicFault::Logic { error, .. }) => Some(error.code),
            Err(other) => panic!("{other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_first_call_waits_for_the_load_only_until_its_deadline() {
        // The trial spins for 2 s; each call gives up at its own 100 ms deadline.
        let window = Duration::from_secs(3600);
        let runtime = spinning(config(
            Duration::from_secs(2),
            Duration::from_millis(100),
            window,
        ));
        assert_eq!(code_of(&runtime, 1).await, Some(LogicCode::Expired));
        // A second call meanwhile waits for the trial's turn on the async side, no install of its own.
        assert_eq!(code_of(&runtime, 2).await, Some(LogicCode::Expired));
        let sales = runtime.bundles.get("sales").expect("the sales bundle");
        let until = Instant::now() + Duration::from_secs(30);
        while sales.remembered().is_none() {
            assert!(Instant::now() < until, "the trial never ended");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let stats = runtime.stats().unwrap_or_default();
        assert_eq!(
            (stats.trials, stats.trials_shared, stats.loads_expired),
            (1, 0, 2),
            "{stats:?}"
        );
        // The trial ended past `load_cpu`; inside the window that is the answer, with no trial.
        assert_eq!(code_of(&runtime, 3).await, Some(LogicCode::Timeout));
        assert_eq!(runtime.stats().map(|s| s.trials), Some(1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn calls_inside_the_window_run_one_trial() {
        let runtime = spinning(config(
            Duration::from_millis(20),
            Duration::from_secs(10),
            zn_runtime::MAX_LOAD_BACKOFF,
        ));
        let mut calls = tokio::task::JoinSet::new();
        for tenant in 1..=5 {
            let runtime = Arc::clone(&runtime);
            calls.spawn(async move { code_of(&runtime, tenant).await });
        }
        while let Some(done) = calls.join_next().await {
            assert_eq!(done.ok().flatten(), Some(LogicCode::Timeout));
        }
        for tenant in 6..=10 {
            assert_eq!(code_of(&runtime, tenant).await, Some(LogicCode::Timeout));
        }
        let stats = runtime.stats().unwrap_or_default();
        assert_eq!((stats.trials, stats.trials_shared), (1, 0), "{stats:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn after_the_window_the_load_is_tried_again() {
        let shortest = Duration::from_millis(1);
        let runtime = spinning(config(
            Duration::from_millis(20),
            Duration::from_secs(10),
            shortest,
        ));
        assert_eq!(code_of(&runtime, 1).await, Some(LogicCode::Timeout));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(code_of(&runtime, 1).await, Some(LogicCode::Timeout));
        assert_eq!(runtime.stats().map(|s| s.trials), Some(2));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_load_out_of_memory_is_not_remembered_past_its_window() {
        // A runtime cannot be built in 4 KiB: `logic.memory`, which may be the host running short,
        // so it is tried again once the window has passed.
        let mut config = config(
            Duration::from_secs(10),
            Duration::from_secs(10),
            Duration::from_millis(1),
        );
        config.limits.memory_bytes = 4 << 10;
        let bundle = include_str!("../../../spec/examples/sales/dist/logic.js");
        let runtime = runtime_of(config, bundle);
        assert_eq!(code_of(&runtime, 1).await, Some(LogicCode::Memory));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(code_of(&runtime, 1).await, Some(LogicCode::Memory));
        assert_eq!(runtime.stats().map(|s| s.trials), Some(2));
    }

    #[test]
    fn the_window_starts_at_a_second_and_doubles_up_to_the_cap() {
        let cap = Duration::from_secs(5);
        let mut windows = Vec::new();
        let mut previous = None;
        for _ in 0..5 {
            let window = next_window(previous, cap);
            windows.push(window.as_secs());
            previous = Some(window);
        }
        assert_eq!(windows, [1, 2, 4, 5, 5]);
        // A cap under a second is the window from the first failure on.
        let shortest = Duration::from_millis(1);
        assert_eq!(next_window(None, shortest), shortest);
        assert_eq!(next_window(Some(shortest), shortest), shortest);
        let most = zn_runtime::MAX_LOAD_BACKOFF;
        assert_eq!(next_window(Some(most), most), most);
    }

    #[tokio::test]
    async fn failures_in_a_row_widen_the_window_and_a_load_starts_it_over() {
        let runtime = sales();
        let sales = runtime.bundles.get("sales").expect("the sales bundle");
        let window = || {
            let failed = sales.failed.lock().unwrap_or_else(PoisonError::into_inner);
            failed.as_ref().map(|f| f.window.as_secs())
        };
        let cap = Duration::from_secs(4);
        let timeout = Err(LogicError::new(LogicCode::Timeout, "x"));
        let mut seen = Vec::new();
        for _ in 0..4 {
            sales.record(&timeout, cap);
            seen.push(window());
        }
        assert_eq!(seen, [Some(1), Some(2), Some(4), Some(4)]);
        assert!(sales.remembered().is_some(), "inside its window");
        sales.record(&Ok(()), cap);
        assert_eq!(window(), None, "a load clears the failures");
        sales.record(&timeout, cap);
        assert_eq!(window(), Some(1), "and the next failure starts at a second");
        // A bundle that does not load is the answer for good, whatever the window.
        sales.record(&Err(LogicError::new(LogicCode::Load, "x")), cap);
        let kept = sales.failed.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(kept.as_ref().is_some_and(|f| f.until.is_none()));
    }

    #[tokio::test]
    async fn a_call_past_its_deadline_is_late_and_loads_nothing() {
        let runtime = sales();
        let late = within(Instant::now(), code_of(&runtime, 1)).await;
        assert_eq!(late, Some(LogicCode::Late));
        let stats = runtime.stats().unwrap_or_default();
        assert_eq!(
            (stats.trials, stats.builds, stats.late),
            (0, 0, 1),
            "{stats:?}"
        );
    }

    #[test]
    fn the_input_limit_setting_is_read_within_its_range() {
        let get = |v: Option<&'static str>| move |_: &str| v.map(str::to_owned);
        assert_eq!(InputBytes::from_vars(get(None)), Ok(InputBytes::DEFAULT));
        assert_eq!(
            InputBytes::DEFAULT.get(),
            zn_runtime::Limits::default().input_bytes,
            "the engine's default"
        );
        assert_eq!(
            InputBytes::MAX,
            zn_runtime::Limits::default().memory_bytes,
            "one runtime's memory limit"
        );
        assert_eq!(InputBytes::default(), InputBytes::DEFAULT);
        assert_eq!(
            InputBytes::from_vars(get(Some("65536"))).map(InputBytes::get),
            Ok(65_536)
        );
        assert_eq!(
            InputBytes::from_vars(get(Some(" 67108864 "))).map(InputBytes::get),
            Ok(64 << 20)
        );
        for bad in ["65535", "67108865", "", "x", "-1", "1e6"] {
            let e = InputBytes::parse(bad).err();
            assert_eq!(
                e.as_ref().map(crate::error::InputBytesError::code),
                Some("ZN-L613"),
                "{bad:?}"
            );
            let text = e.map_or_else(String::new, |e| e.to_string());
            assert!(text.starts_with("ZN-L613: the logic input limit"), "{text}");
            assert!(text.contains("65536 to 67108864"), "{text}");
        }
    }

    #[test]
    fn a_call_left_unanswered_by_its_deadline_still_counts_its_time() {
        let submitted = Instant::now();
        let at = submitted + Duration::from_millis(30);
        let now = submitted + Duration::from_millis(100);
        // Taken by a thread: waited until the take, ran since, whatever ended the wait.
        let split = Some((Duration::from_millis(30), Duration::from_millis(70)));
        assert_eq!(unanswered(Some(at), true, submitted, now), split);
        assert_eq!(unanswered(Some(at), false, submitted, now), split);
        // Never taken, the deadline ended the wait: all of it waiting in the queue.
        assert_eq!(
            unanswered(None, true, submitted, now),
            Some((Duration::from_millis(100), Duration::ZERO))
        );
        // Never taken, answered otherwise (refused, dropped): never on a thread, not counted.
        assert_eq!(unanswered(None, false, submitted, now), None);
        // The note a thread leaves through the reply is what the caller reads.
        let (tx, _rx) = oneshot::channel();
        let taken = Arc::new(OnceLock::new());
        let reply = Answer(tx, Arc::clone(&taken));
        reply.taken(at);
        reply.taken(now);
        assert_eq!(taken.get(), Some(&at), "the first take is kept");
    }

    /// Each server lane's halvings are counted apart, from zero; the install's are not counted here.
    #[test]
    fn settle_halvings_count_by_lane() {
        use crate::effects::Halving;
        let r = Runtime::empty();
        assert_eq!(r.settle_stats(), SettleStats::default());
        r.halved(Halving::Request);
        r.halved(Halving::Job);
        r.halved(Halving::Job);
        r.halved(Halving::Install);
        assert_eq!(r.settle_stats(), SettleStats { request: 1, job: 2 });
    }

    /// The deadline is ahead outside any request, and inside one until it passes.
    #[tokio::test]
    async fn the_deadline_is_ahead_until_it_passes() {
        let now = Instant::now();
        assert!(deadline_ahead_at(now), "outside a request");
        let until = now + Duration::from_secs(60);
        within(until, async {
            assert!(deadline_ahead_at(now));
            assert!(!deadline_ahead_at(until), "spent at the deadline");
            assert!(!deadline_ahead_at(until + Duration::from_millis(1)));
        })
        .await;
    }
}
