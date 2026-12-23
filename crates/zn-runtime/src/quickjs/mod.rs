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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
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
        compile_within(source, &COMPILE)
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

/// The longest a compile may take, on the monotonic clock: past it the caller gets `logic.timeout`.
/// QuickJS-ng's parser asks no interrupt handler, so the deadline is kept by compiling on a thread of
/// its own and waiting for it at most this long. A compile left behind still ends, bounded by
/// [`COMPILE_MEMORY`], and keeps its slot until then. Generous for the reason [`REALM_CPU`] is.
const COMPILE_TIME: Duration = Duration::from_secs(10);

/// The engine's stack limit while parsing: nesting deeper than it is `logic.load`, never an overflow of
/// the host's stack.
const COMPILE_STACK: usize = 1 << 20;

/// The compile thread's stack: the engine's limit with room for the host's own frames around it.
const COMPILE_THREAD_STACK: usize = 4 << 20;

/// Compiles running at once in the process, those past their deadline included until they end: one
/// more is refused with `logic.unavailable`, so no caller can start threads without bound.
const COMPILE_SLOTS: usize = 8;

/// The process's compile slots.
static SLOTS: Slots = Slots::new(COMPILE_SLOTS);

/// What every compile of [`QuickJs`] runs within.
const COMPILE: CompileBounds = CompileBounds {
    time: COMPILE_TIME,
    stack: COMPILE_STACK,
    slots: &SLOTS,
};

/// The bounds of one compile: its deadline, the engine's stack limit and the slots it takes one of.
#[derive(Debug, Clone, Copy)]
struct CompileBounds {
    time: Duration,
    stack: usize,
    slots: &'static Slots,
}

/// A count of compiles running, at most `max`.
#[derive(Debug)]
struct Slots {
    max: usize,
    taken: AtomicUsize,
}

impl Slots {
    const fn new(max: usize) -> Self {
        Self {
            max,
            taken: AtomicUsize::new(0),
        }
    }

    /// One slot, or `None` when all are taken.
    fn take(&'static self) -> Option<Slot> {
        self.taken
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.max).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot(self))
    }

    #[cfg(test)]
    fn taken(&self) -> usize {
        self.taken.load(Ordering::Acquire)
    }
}

/// A taken slot, given back when dropped.
#[derive(Debug)]
struct Slot(&'static Slots);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.taken.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Compiles `source` on a thread of its own within `bounds`: `logic.unavailable` when every slot is
/// taken or no thread starts, `logic.timeout` past the deadline, `logic.load` when the thread ends
/// without an answer (a panic in the engine), else the compile's own answer.
fn compile_within(source: &Source, bounds: &CompileBounds) -> Result<Bytecode, LogicError> {
    let slot = bounds.slots.take().ok_or_else(|| {
        LogicError::new(
            LogicCode::Unavailable,
            "too many modules are being compiled at once; try again shortly",
        )
    })?;
    let (answer, answered) = mpsc::sync_channel(1);
    let owned = source.clone();
    let stack = bounds.stack;
    std::thread::Builder::new()
        .name("zn-logic-compile".to_owned())
        .stack_size(COMPILE_THREAD_STACK.max(stack.saturating_mul(2)))
        .spawn(move || {
            let compiled = compile_here(&owned, stack);
            // The slot is free before the answer wakes the caller.
            drop(slot);
            // A caller past its deadline is gone: nobody reads this answer.
            let _ = answer.send(compiled);
        })
        .map_err(|e| {
            LogicError::new(
                LogicCode::Unavailable,
                format!("cannot start a compile thread: {e}"),
            )
        })?;
    match answered.recv_timeout(bounds.time) {
        Ok(compiled) => compiled,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(LogicError::new(
            LogicCode::Timeout,
            format!(
                "compiling the module took longer than {} ms",
                bounds.time.as_millis()
            ),
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(LogicError::new(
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
