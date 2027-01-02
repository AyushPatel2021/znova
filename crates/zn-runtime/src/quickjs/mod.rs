//! The QuickJS-ng adapter (tier 1: native, in-process, on engine threads) through rquickjs.
//!
//! Module code can run whenever the host touches an engine value it made (getters, Proxy traps, setters
//! on prototypes, `toJSON`), so the CPU deadline stays armed for the whole time the host is inside the
//! engine: building the input, the call, reading the result and classifying errors. Once it fires, every
//! further instruction is interrupted until the host leaves.

mod errors;
mod from_js;
mod globals;
mod raw;
mod realm;
mod to_js;

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use rquickjs::context::intrinsic::{
    Eval, Json, MapSet, Promise, Proxy, RegExp, RegExpCompiler, TypedArrays,
};
use rquickjs::{
    CatchResultExt, CaughtError, Context, Ctx, Function, Module, Persistent, Runtime, Value,
    WriteOptions,
};

use crate::call::{Call, Expect, Limits, Output};
use crate::engine::{Bytecode, LogicEngine, LogicInstance, Source};
use crate::error::{LogicCode, LogicError};
use from_js::Reader;
use globals::{Guard, HostState};
use zn_fair::{Fair, FairError};

/// What an instance gets: standard objects without `Date`, `Performance`, `WeakRef` or `DOMException`.
/// `Promise` is needed to evaluate a module and removed from the globals afterwards.
type Intrinsics = (
    RegExpCompiler,
    RegExp,
    Json,
    Proxy,
    MapSet,
    TypedArrays,
    Promise,
);
/// Compiling also needs the parser entry point; instances never get it, so `eval` and `new Function`
/// throw there.
type CompileIntrinsics = (
    Eval,
    RegExpCompiler,
    RegExp,
    Json,
    Proxy,
    MapSet,
    TypedArrays,
    Promise,
);

/// Memory for compiling one module (parsing only; no module code runs).
const COMPILE_MEMORY: usize = 256 << 20;

/// A runtime holding this share of its memory limit after a call is treated as having hit the limit:
/// a call can stop just short of the limit and keep its garbage reachable in module scope. (Running out
/// of memory itself cannot be caught: QuickJS-ng makes every `InternalError` uncatchable, and a call
/// that ends in one retires its runtime.)
const NEAR_LIMIT_PERCENT: usize = 90;

/// Measuring memory walks the whole heap (about 3.5 us on an idle runtime, more on a big one), so it runs
/// after a call that failed or took at least this long (filling a memory limit takes far longer), and
/// after every [`MEMORY_CHECK_EVERY`]th call as a backstop.
const MEMORY_CHECK_AFTER: Duration = Duration::from_micros(250);
const MEMORY_CHECK_EVERY: u32 = 16;

/// The deadline for building the realm (`globals::install`: freezing the built-ins and installing the
/// host set), which is the host's own fixed work, so it never counts against the module's
/// `Limits::load_cpu`. Generous because unoptimized test builds of the engine take tens of milliseconds;
/// an optimized build takes a few.
const REALM_CPU: Duration = Duration::from_secs(10);

/// Exported functions, sorted by name.
type Exports = Vec<(String, Persistent<Function<'static>>)>;

/// The QuickJS-ng engine. Holds no state; every instance has its own runtime.
#[derive(Debug, Clone, Copy, Default)]
pub struct QuickJs;

impl QuickJs {
    /// The adapter name recorded in its bytecode.
    pub const NAME: &'static str = "quickjs-ng";
}

impl LogicEngine for QuickJs {
    type Instance = Instance;

    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn compile(&self, source: &Source) -> Result<Bytecode, LogicError> {
        let limits = limits();
        if source.text.len() > limits.bytes {
            return Err(LogicError::new(
                LogicCode::Load,
                format!(
                    "the source is {} bytes, over the {} bytes one compile takes \
                     (ZN_LOGIC_COMPILE_BYTES)",
                    source.text.len(),
                    limits.bytes
                ),
            ));
        }
        run_bounded(source, limits.time, &slots()?, compile_here)
    }

    fn instantiate(&self, code: &Bytecode, limits: &Limits) -> Result<Instance, LogicError> {
        code.check_engine(Self::NAME)?;
        limits.validate()?;
        let realm = realm::code()?;
        // No limit is set yet: a failure here is the host's memory, not the module's.
        let runtime = Runtime::new().map_err(|e| host_failed(&e))?;
        runtime.set_memory_limit(limits.memory_bytes);
        runtime.set_max_stack_size(limits.stack_bytes);
        let guard = Rc::new(Guard::default());
        let handler_guard = Rc::clone(&guard);
        runtime.set_interrupt_handler(Some(Box::new(move || handler_guard.expired())));
        let context = Context::custom::<Intrinsics>(&runtime).map_err(|e| load_failed(&e))?;
        let host = Rc::new(HostState::default());

        let exports = context.with(|ctx| {
            build_realm(&ctx, &host, realm, &guard, REALM_CPU)?;
            guard.arm(limits.load_cpu);
            let loaded = load(&ctx, code);
            if guard.disarm() {
                return Err(errors::timeout());
            }
            loaded
        })?;

        let mut instance = Instance {
            exports,
            guard,
            host,
            limits: *limits,
            poisoned: false,
            unmeasured: 0,
            measured: 0,
            context,
            runtime,
        };
        // Measured once as built, so the pool accounts what the runtime holds from the start.
        instance.measured = instance.memory_used();
        Ok(instance)
    }
}

/// Evaluates the module in the frozen realm and collects its exported functions. A failure discards the
/// runtime, so its flag is not kept. An uncatchable error can still pass without failing the load: one
/// raised in an async function after an `await` runs in a job, which skips the function's `finally`
/// blocks and settles nothing, while the module's own evaluation succeeds. The runtime is kept then,
/// accepted because no call has run and no call data exists yet: whatever module state the job left half
/// written was made by the module's own top level.
fn load(ctx: &Ctx<'_>, code: &Bytecode) -> Result<Exports, LogicError> {
    let fail = |e| errors::classify(ctx, e, LogicCode::Load, &Cell::default());
    let namespace = raw::load_module(ctx.clone(), code)
        .and_then(Module::eval)
        .and_then(|(module, promise)| {
            promise.finish::<()>()?;
            module.namespace()
        })
        .catch(ctx)
        .map_err(fail)?;
    let mut exports = Vec::new();
    for key in namespace.keys::<String>() {
        let key = key.catch(ctx).map_err(fail)?;
        let value: Value = namespace.get(key.as_str()).catch(ctx).map_err(fail)?;
        if let Some(function) = value.into_function() {
            exports.push((key, Persistent::save(ctx, function)));
        }
    }
    exports.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(exports)
}

/// A loaded module in its own QuickJS-ng runtime. Not `Send`: it stays on the thread that made it.
pub struct Instance {
    // Field order is drop order: engine values before the context and the runtime that own them.
    exports: Exports,
    guard: Rc<Guard>,
    host: Rc<HostState>,
    limits: Limits,
    poisoned: bool,
    /// Calls since memory was last measured.
    unmeasured: u32,
    /// Bytes the runtime held when last measured: as built, then after each call that measured.
    measured: usize,
    context: Context,
    runtime: Runtime,
}

impl Instance {
    fn near_limit(&self) -> bool {
        self.measured >= self.limits.memory_bytes / 100 * NEAR_LIMIT_PERCENT
    }
}

impl LogicInstance for Instance {
    fn call(&mut self, call: &Call) -> Result<Output, LogicError> {
        if self.poisoned {
            return Err(LogicError::new(
                LogicCode::Unavailable,
                "this runtime hit a limit and must be replaced",
            ));
        }
        let size = call.input.byte_size();
        if size > self.limits.input_bytes {
            return Err(LogicError::new(
                LogicCode::InputBudget,
                format!(
                    "the input batch is {size} bytes, over the budget of {}",
                    self.limits.input_bytes
                ),
            ));
        }
        let Ok(index) = self
            .exports
            .binary_search_by(|(name, _)| name.as_str().cmp(&call.function))
        else {
            return Err(LogicError::new(
                LogicCode::NotFound,
                format!("the module exports no function {:?}", call.function),
            ));
        };
        let function = self.exports[index].1.clone();
        // `null` params (the common case for computes) skip the JSON round trip.
        let params = if call.params.is_null() {
            None
        } else {
            Some(
                serde_json::to_string(&call.params)
                    .map_err(|e| LogicError::input(format!("params are not JSON: {e}")))?,
            )
        };
        self.host
            .action
            .set(matches!(call.expect, Expect::WriteSet));
        let cpu = self.limits.effective_cpu(call.cpu);
        let output_bytes = self.limits.output_bytes;

        let started = Instant::now();
        let uncatchable = Cell::new(false);
        let result = self.context.with(|ctx| {
            self.guard.arm(cpu);
            let result = run(&ctx, function, call, params, output_bytes, &uncatchable);
            if self.guard.disarm() {
                return Err(errors::timeout());
            }
            result
        });
        // An uncatchable error skipped the logic's `finally` blocks, so its module state may be half
        // written: the runtime is never reused, whatever the error's code.
        let hit_limit = uncatchable.get()
            || matches!(&result, Err(e) if matches!(e.code, LogicCode::Timeout | LogicCode::Memory));
        self.unmeasured += 1;
        let measure = result.is_err()
            || started.elapsed() >= MEMORY_CHECK_AFTER
            || self.unmeasured >= MEMORY_CHECK_EVERY;
        if measure {
            self.unmeasured = 0;
            self.measured = self.memory_used();
        }
        if hit_limit || (measure && self.near_limit()) {
            self.poisoned = true;
        }
        result
    }

    fn exports(&self) -> Vec<String> {
        self.exports.iter().map(|(name, _)| name.clone()).collect()
    }

    fn memory_used(&self) -> usize {
        usize::try_from(self.runtime.memory_usage().malloc_size).unwrap_or(0)
    }

    fn poisoned(&self) -> bool {
        self.poisoned
    }

    fn memory_held(&self) -> usize {
        self.measured
    }

    fn remeasure(&mut self) -> Option<usize> {
        if self.unmeasured == 0 {
            return None;
        }
        self.unmeasured = 0;
        self.measured = self.memory_used();
        if self.near_limit() {
            self.poisoned = true;
        }
        Some(self.measured)
    }
}

/// Builds the input, calls the function and reads the result, all under the caller's deadline. Sets
/// `uncatchable` when the engine raised an uncatchable error on the way ([`errors::classify`]).
fn run(
    ctx: &Ctx<'_>,
    function: Persistent<Function<'static>>,
    call: &Call,
    params: Option<String>,
    output_bytes: usize,
    uncatchable: &Cell<bool>,
) -> Result<Output, LogicError> {
    let fail = |e| errors::classify(ctx, e, LogicCode::Error, uncatchable);
    let function = function.restore(ctx).catch(ctx).map_err(fail)?;
    let batch = to_js::batch(ctx, &call.input).catch(ctx).map_err(fail)?;
    let params = match params {
        Some(json) => ctx.json_parse(json).catch(ctx).map_err(fail)?,
        None => Value::new_null(ctx.clone()),
    };
    let returned = function
        .call::<_, Value>((batch, params))
        .catch(ctx)
        .map_err(fail)?;
    let mut reader = Reader {
        ctx,
        rows: call.input.len(),
        budget: output_bytes,
        uncatchable,
    };
    reader.output(returned, &call.expect)
}

fn load_failed(e: &rquickjs::Error) -> LogicError {
    if matches!(e, rquickjs::Error::Allocation) {
        LogicError::new(LogicCode::Memory, "the engine could not allocate a runtime")
    } else {
        LogicError::new(LogicCode::Load, e.to_string())
    }
}

/// A runtime the host could not allocate before any limit applied: host state, never the module's,
/// so `logic.unavailable` (a caller may retry), not `logic.memory`.
fn host_failed(e: &rquickjs::Error) -> LogicError {
    if matches!(e, rquickjs::Error::Allocation) {
        LogicError::new(
            LogicCode::Unavailable,
            "the host could not allocate a runtime",
        )
    } else {
        LogicError::new(LogicCode::Load, e.to_string())
    }
}

/// A failure while building the realm: out of memory stays `logic.memory` (the runtime's limit cannot
/// hold the realm), anything else is the host's (`logic.unavailable`). `realm.js` throws only errors, so
/// a thrown value that is not one is the engine failing to allocate the out-of-memory error itself
/// (QuickJS-ng then leaves `null`). Any failure discards the runtime, so an uncatchable one needs no
/// retiring.
fn realm_failed<'js>(ctx: &Ctx<'js>, e: CaughtError<'js>) -> LogicError {
    let not_an_error = matches!(e, CaughtError::Value(_));
    let error = errors::classify(ctx, e, LogicCode::Unavailable, &Cell::default());
    if not_an_error {
        errors::memory()
    } else {
        error
    }
}

/// Builds the realm (`globals::install`) under its own deadline `cpu`, before the module's load deadline
/// starts.
fn build_realm(
    ctx: &Ctx<'_>,
    host: &Rc<HostState>,
    realm: &Bytecode,
    guard: &Guard,
    cpu: Duration,
) -> Result<(), LogicError> {
    guard.arm(cpu);
    let built = globals::install(ctx, host, realm)
        .catch(ctx)
        .map_err(|e| realm_failed(ctx, e));
    if guard.disarm() {
        return Err(LogicError::new(
            LogicCode::Unavailable,
            "the host could not build the logic realm in time",
        ));
    }
    built
}

// ── Compiling: a deadline, its own stack and a bounded number at once ──

/// The engine's stack limit while parsing: nesting deeper than it is `logic.load`, never an overflow of
/// the host's stack.
const COMPILE_STACK: usize = 1 << 20;

/// The compile thread's stack: the engine's limit with room for the host's own frames around it.
const COMPILE_THREAD_STACK: usize = 4 << 20;

/// How long one compile may take, how many run at once in the process (those past their deadline
/// included until they end) and the largest source (`ZN_LOGIC_COMPILE_MS`, `ZN_LOGIC_COMPILE_SLOTS`,
/// `ZN_LOGIC_COMPILE_BYTES`; docs/structure.md section 7). Set once per process with [`QuickJs::configure_compile`] before the first compile; until then
/// [`CompileLimits::DEFAULT`].
///
/// QuickJS-ng's parser asks no interrupt handler, so the deadline is kept by compiling on a thread of
/// its own and waiting for it at most `time`; a compile left behind runs on until it ends, holding its
/// slot. How long that can be is set by `bytes` (docs/decisions.md 2.1 "Compiling has bounds" gives
/// the measured worst). Each slot can hold up to [`COMPILE_MEMORY`] outside `ZN_LOGIC_MEMORY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompileLimits {
    /// The longest a caller waits for one compile ([`CompileLimits::MIN_TIME`] to
    /// [`CompileLimits::MAX_TIME`]); past it the answer is `logic.timeout`.
    pub time: Duration,
    /// Compiles running at once (1 to [`CompileLimits::MAX_SLOTS`]); one more is
    /// `logic.unavailable`.
    pub slots: u32,
    /// The largest source compiled, in bytes ([`CompileLimits::MIN_BYTES`] to
    /// [`CompileLimits::MAX_BYTES`]); a larger one is `logic.load` before any work. The parser's
    /// worst time grows with the square of it, so it bounds how long a compile left behind runs.
    pub bytes: usize,
}

impl CompileLimits {
    /// 30 s, 8 at once, 4 MiB of source: about twice the worst parse measured at 4 MiB
    /// (docs/decisions.md 2.1 "Compiling has bounds"), while real bundles are under 100 KiB.
    pub const DEFAULT: Self = Self {
        time: Duration::from_secs(30),
        slots: 8,
        bytes: 4 << 20,
    };
    /// The shortest deadline: 1 s.
    pub const MIN_TIME: Duration = Duration::from_secs(1);
    /// The longest deadline: one hour.
    pub const MAX_TIME: Duration = Duration::from_secs(3_600);
    /// The most compiles at once.
    pub const MAX_SLOTS: u32 = 1_024;
    /// The smallest source limit: 64 KiB.
    pub const MIN_BYTES: usize = 64 << 10;
    /// The largest source limit: 16 MiB. Labels parse in time growing with the square of their
    /// count (13.4 s at 4 MiB, docs/decisions.md 2.1), so a compile abandoned at this limit runs on
    /// for about 4 minutes; at 64 MiB it would be about an hour.
    pub const MAX_BYTES: usize = 16 << 20;

    /// Whether both are in range.
    ///
    /// # Errors
    /// `logic.input` naming the one out of range.
    pub fn validate(&self) -> Result<(), LogicError> {
        if self.time < Self::MIN_TIME || self.time > Self::MAX_TIME {
            return Err(LogicError::input(format!(
                "compile limits: time must be {} to {} ms",
                Self::MIN_TIME.as_millis(),
                Self::MAX_TIME.as_millis()
            )));
        }
        if self.slots == 0 || self.slots > Self::MAX_SLOTS {
            return Err(LogicError::input(format!(
                "compile limits: slots must be 1 to {}",
                Self::MAX_SLOTS
            )));
        }
        if self.bytes < Self::MIN_BYTES || self.bytes > Self::MAX_BYTES {
            return Err(LogicError::input(format!(
                "compile limits: bytes must be {} to {}",
                Self::MIN_BYTES,
                Self::MAX_BYTES
            )));
        }
        Ok(())
    }
}

impl Default for CompileLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The process's compile limits, fixed by the first [`QuickJs::configure_compile`] or compile.
static LIMITS: OnceLock<CompileLimits> = OnceLock::new();

/// The process's compile slots, made at the first compile from [`LIMITS`].
static SLOTS: OnceLock<Result<Fair<()>, FairError>> = OnceLock::new();

impl QuickJs {
    /// Sets this process's compile limits; a start calls it before anything compiles. Setting the
    /// limits already in force is a no-op.
    ///
    /// # Errors
    /// `logic.input` for limits out of range, or when other limits are already in force (set
    /// earlier, or the defaults a compile already used).
    pub fn configure_compile(limits: CompileLimits) -> Result<(), LogicError> {
        limits.validate()?;
        let set = *LIMITS.get_or_init(|| limits);
        if set == limits {
            Ok(())
        } else {
            Err(LogicError::input(format!(
                "compile limits: {} ms, {} slots and {} bytes are already in force in this process",
                set.time.as_millis(),
                set.slots,
                set.bytes
            )))
        }
    }
}

impl QuickJs {
    /// The process's compile slots (pool `logic_compile` of the metrics); `None` until the first
    /// compile made them.
    #[must_use]
    pub fn compile_stats() -> Option<zn_fair::FairStats> {
        SLOTS.get().and_then(|s| s.as_ref().ok()).map(Fair::stats)
    }
}

fn limits() -> CompileLimits {
    *LIMITS.get_or_init(CompileLimits::default)
}

/// The slots compiles take: the process's, or in a test the ones its thread set.
fn slots() -> Result<Fair<()>, LogicError> {
    #[cfg(test)]
    if let Some(own) = TEST_SLOTS.with(|s| s.borrow().clone()) {
        return Ok(own);
    }
    SLOTS
        .get_or_init(|| {
            let n = limits().slots;
            Fair::new(n, n)
        })
        .clone()
        .map_err(|e| LogicError::new(LogicCode::Unavailable, format!("compile slots: {e}")))
}

#[cfg(test)]
thread_local! {
    /// Slots of a test's own for the compiles its thread starts.
    static TEST_SLOTS: std::cell::RefCell<Option<Fair<()>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `work` on `source` on a thread of its own, the engine's stack limited to [`COMPILE_STACK`],
/// holding one of `slots` until it ends: `logic.unavailable` when every slot is taken or no thread
/// starts, `logic.timeout` when no answer came within `time`, `logic.load` when `work` panicked or the
/// thread ended without an answer, else `work`'s answer.
fn run_bounded<F>(
    source: &Source,
    time: Duration,
    slots: &Fair<()>,
    work: F,
) -> Result<Bytecode, LogicError>
where
    F: FnOnce(&Source, usize) -> Result<Bytecode, LogicError> + Send + 'static,
{
    let slot = slots.try_acquire(&(), 1).map_err(|_| {
        LogicError::new(
            LogicCode::Unavailable,
            "too many modules are being compiled at once; try again shortly",
        )
    })?;
    let answer = Arc::new(Answer::default());
    let reply = Reply(Arc::clone(&answer));
    let owned = source.clone();
    std::thread::Builder::new()
        .name("zn-logic-compile".to_owned())
        .stack_size(COMPILE_THREAD_STACK)
        .spawn(move || {
            let compiled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                work(&owned, COMPILE_STACK)
            }))
            .unwrap_or_else(|_| {
                Err(LogicError::new(
                    LogicCode::Load,
                    "the compile ended without an answer",
                ))
            });
            // The slot is free before the answer wakes the caller.
            drop(slot);
            // A caller past its deadline is gone: nobody reads this answer.
            reply.send(compiled);
        })
        .map_err(|e| {
            LogicError::new(
                LogicCode::Unavailable,
                format!("cannot start a compile thread: {e}"),
            )
        })?;
    match answer.wait(time) {
        Answered::Done(compiled) => compiled,
        Answered::Waiting => Err(LogicError::new(
            LogicCode::Timeout,
            format!(
                "compiling the module took longer than {} ms",
                time.as_millis()
            ),
        )),
        Answered::Gone => Err(LogicError::new(
            LogicCode::Load,
            "the compile ended without an answer",
        )),
    }
}

/// Compiles `source` on this thread, the engine's stack limited to `stack` bytes. Compiling runs no
/// module code; the runtime is dropped right after, so an uncatchable failure needs no retiring.
fn compile_here(source: &Source, stack: usize) -> Result<Bytecode, LogicError> {
    let runtime = Runtime::new().map_err(|e| load_failed(&e))?;
    runtime.set_memory_limit(COMPILE_MEMORY);
    runtime.set_max_stack_size(stack);
    let context = Context::custom::<CompileIntrinsics>(&runtime).map_err(|e| load_failed(&e))?;
    let bytes = context.with(|ctx| {
        Module::declare(ctx.clone(), source.file.as_str(), source.text.as_str())
            .and_then(|m| m.write(WriteOptions::default()))
            .catch(&ctx)
            .map_err(|e| errors::classify(&ctx, e, LogicCode::Load, &Cell::default()))
    })?;
    Ok(Bytecode::new(QuickJs::NAME, &source.file, bytes))
}

// ── One compile's answer | #728 ──

/// Where a compile thread leaves its answer for the caller waiting on it. Allocated once before the
/// thread starts, and waiting on it allocates nothing, so a compile makes the same heap allocations
/// however its thread and the caller interleave. A channel did not: its receiver allocates a waker
/// entry, and on a thread's first wait a context, only when the answer is not there yet, which made the
/// bench gate's exact heap-block count flaky (docs/decisions.md 8 "Heap blocks are exact", #728).
#[derive(Default)]
struct Answer {
    state: Mutex<Answered>,
    ready: Condvar,
}

/// The state of an [`Answer`]. The first settled state stays.
#[derive(Default)]
enum Answered {
    #[default]
    Waiting,
    Done(Result<Bytecode, LogicError>),
    /// The thread ended without an answer.
    Gone,
}

impl Answer {
    /// Settles the answer unless it is settled already, and wakes the caller.
    fn settle(&self, answered: Answered) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*state, Answered::Waiting) {
            *state = answered;
            self.ready.notify_one();
        }
    }

    /// Waits at most `time` for the answer and takes it: [`Answered::Waiting`] when none came in time.
    /// Either way it is settled as [`Answered::Gone`] after, so an answer that comes too late is
    /// dropped by the thread that made it.
    fn wait(&self, time: Duration) -> Answered {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut state, _) = self
            .ready
            .wait_timeout_while(state, time, |s| matches!(s, Answered::Waiting))
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut *state, Answered::Gone)
    }
}

/// The compile thread's end of an [`Answer`]: dropped without [`Reply::send`] (the thread ended
/// another way), it settles the answer as [`Answered::Gone`].
struct Reply(Arc<Answer>);

impl Reply {
    fn send(self, compiled: Result<Bytecode, LogicError>) {
        self.0.settle(Answered::Done(compiled));
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.0.settle(Answered::Gone);
    }
}

pub fn stored(bytes: Vec<u8>) -> crate::engine::Bytecode {
    crate::engine::Bytecode::new("quickjs", "x", bytes)
}
