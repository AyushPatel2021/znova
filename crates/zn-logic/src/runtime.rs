//! The logic runtime of a serving process: each installed module's bundle compiled once, and a pool
//! of engine threads that loads it per (tenant, module) on first use (docs/decisions.md 2.1, 2.2).
//!
//! A bundle is compiled at start under the name `<module>/dist/logic.js`. The first call into a
//! module, from any tenant, installs that bytecode in the pool for every tenant: one trial load on
//! the blocking pool, never on the async reactor, which calls into the module at the same time wait
//! for instead of repeating (single flight, RT-3). Each tenant's runtime is then built from the
//! bytecode on its engine thread at the tenant's first call; no tenant's runtime is ever shared.
//! Every error's frames are mapped back to the module's sources through `logic.files` before anyone
//! sees them.
//!
//! Every call is submitted with a deadline, [`PoolConfig::call_deadline`] from its submission or the
//! deadline of the request it serves ([`within`]) if that is earlier, and its answer awaited at most
//! until then: a call still queued when its caller gives up (the deadline, or the request dropped)
//! is skipped by its engine thread, never run, and one submitted after the request's deadline is
//! refused at once (`logic.late`, `ZN-L611`) (audit 2.3). A request's calls so share its budget.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{OnceCell, oneshot};
use zn_engine::manifest::LOGIC_FILE;
use zn_engine::registry::Registry;
use zn_runtime::{
    Bytecode, Call, LogicCode, LogicEngine, LogicError, ModuleKey, Output, Pool, PoolConfig,
    PoolStats, QuickJs, Reply, Source, SourceMap,
};

use crate::error::LogicFault;

struct Bundle {
    /// The bundle's SHA-256 from the manifest: a new one reloads the runtimes.
    version: String,
    code: Bytecode,
    map: SourceMap,
    /// The outcome of installing the bytecode in the pool, set by the first call that got one to
    /// keep: success, or a failure the next try would repeat (the bundle does not load, or not
    /// within its memory). A failure that may pass on a retry (`logic.timeout` on a loaded host,
    /// `logic.unavailable`) is not kept, so the next call tries again.
    installed: OnceCell<Result<(), LogicError>>,
}

/// Compiled bundles and the engine threads that run them. Share it behind an [`Arc`].
pub struct Runtime {
    /// `None` only for [`Runtime::empty`], which has no bundles either.
    pool: Option<Pool<QuickJs>>,
    bundles: HashMap<String, Bundle>,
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
                    installed: OnceCell::new(),
                },
            );
        }
        Ok(Self {
            pool: Some(pool),
            bundles: compiled,
        })
    }

    /// A runtime with no logic at all: every call answers `logic.not_found`. For an installation
    /// without bundles, and for tests of paths that run no logic.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            pool: None,
            bundles: HashMap::new(),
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
        let installed = match bundle
            .installed
            .get_or_try_init(|| self.install(module))
            .await
        {
            Ok(kept) => kept.clone(),
            Err(again) => Err(again),
        };
        installed.map_err(|e| fault(module, &function, bundle.map.error(e)))?;
        let key = ModuleKey::new(tenant, module);
        let (tx, rx) = oneshot::channel();
        let deadline = deadline_for(pool.config().call_deadline);
        pool.submit(key, call, deadline, Answer(tx));
        let result = answer(rx, deadline).await;
        result.map_err(|e| fault(module, &function, bundle.map.error(e)))
    }

    /// What the logic pool queued, ran and refused, and the runtimes and trial loads it built
    /// (rule 20, read by the server's metrics listener); `None` when no installed module has logic.
    #[must_use]
    pub fn stats(&self) -> Option<PoolStats> {
        self.pool.as_ref().map(Pool::stats)
    }

    /// Installs `module`'s bytecode in the pool for every tenant, on the blocking pool (the trial
    /// load runs the bundle's top-level code). `Ok` holds an outcome to keep; `Err` one to try again.
    async fn install(self: &Arc<Self>, module: &str) -> Result<Result<(), LogicError>, LogicError> {
        let (this, name) = (Arc::clone(self), module.to_owned());
        let outcome = tokio::task::spawn_blocking(move || {
            let (Some(b), Some(pool)) = (this.bundles.get(&name), &this.pool) else {
                return Err(LogicError::new(
                    LogicCode::NotFound,
                    "the module has no logic",
                ));
            };
            pool.install_bytecode(&name, &b.version, b.code.clone())
        })
        .await
        .map_err(|e| LogicError::new(LogicCode::Unavailable, format!("loading the module: {e}")))?;
        match outcome {
            Err(e) if retried(e.code) => Err(e),
            kept => Ok(kept),
        }
    }
}

/// Whether an install that failed with `code` may pass on a retry, so its outcome is not kept: the
/// trial ran past its deadline on a loaded host, or the pool could not take it.
fn retried(code: LogicCode) -> bool {
    matches!(code, LogicCode::Timeout | LogicCode::Unavailable)
}

/// A call's answer channel: its call is skipped once the caller stopped waiting.
struct Answer(oneshot::Sender<Result<Output, LogicError>>);

impl Reply for Answer {
    fn send(self: Box<Self>, result: Result<Output, LogicError>) {
        // A failed send means the caller was dropped meanwhile: nobody to answer.
        let _ = self.0.send(result);
    }

    fn closed(&self) -> bool {
        self.0.is_closed()
    }
}

/// The answer of a submitted call, awaited at most until `deadline`; the receiver is dropped on
/// return, so a call still queued then is skipped by its thread.
async fn answer(
    rx: oneshot::Receiver<Result<Output, LogicError>>,
    deadline: Instant,
) -> Result<Output, LogicError> {
    match tokio::time::timeout_at(deadline.into(), rx).await {
        Ok(answer) => answer.unwrap_or_else(|_| {
            Err(LogicError::new(
                LogicCode::Unavailable,
                "the engine thread dropped the call",
            ))
        }),
        Err(_) => Err(LogicError::new(
            LogicCode::Expired,
            "the call did not answer before its deadline",
        )),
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

/// The deadline of a call submitted now: `own` from now, or the request's deadline if earlier.
fn deadline_for(own: Duration) -> Instant {
    let own = Instant::now() + own;
    REQUEST_DEADLINE
        .try_with(|request| (*request).min(own))
        .unwrap_or(own)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_call_waits_at_most_until_its_deadline() {
        let (tx, rx) = oneshot::channel();
        let reply = Answer(tx);
        let started = Instant::now();
        let deadline = started + Duration::from_millis(50);
        let result = answer(rx, deadline).await;
        assert_eq!(result.map_err(|e| e.code), Err(LogicCode::Expired));
        let waited = started.elapsed();
        // Only the lower bound is deterministic; `Expired` already proves the wait ended.
        assert!(waited >= Duration::from_millis(50), "{waited:?}");
        // The caller stopped waiting: its thread sees the call as abandoned.
        assert!(reply.closed());
    }

    #[tokio::test]
    async fn an_answer_in_time_is_returned_and_a_dropped_sender_is_unavailable() {
        let (tx, rx) = oneshot::channel();
        let reply = Answer(tx);
        assert!(!reply.closed());
        Box::new(reply).send(Ok(Output::Json(serde_json::json!(1))));
        let far = Instant::now() + Duration::from_secs(60);
        assert_eq!(
            answer(rx, far).await,
            Ok(Output::Json(serde_json::json!(1)))
        );
        let (tx, rx) = oneshot::channel::<Result<Output, LogicError>>();
        drop(tx);
        let dropped = answer(rx, far).await.map_err(|e| e.code);
        assert_eq!(dropped, Err(LogicCode::Unavailable));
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
        let bundle = include_str!("../../../spec/examples/sales/dist/logic.js");
        let bundles = HashMap::from([("sales".to_owned(), bundle.to_owned())]);
        let runtime = Runtime::new(PoolConfig::for_cores(2), &registry, &bundles)
            .unwrap_or_else(|e| panic!("{e:?}"));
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
    fn only_a_failure_that_may_pass_is_tried_again() {
        assert!(retried(LogicCode::Timeout) && retried(LogicCode::Unavailable));
        for kept in [LogicCode::Load, LogicCode::Memory, LogicCode::NotFound] {
            assert!(!retried(kept), "{kept:?}");
        }
    }
}
