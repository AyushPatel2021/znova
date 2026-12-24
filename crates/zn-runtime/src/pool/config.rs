//! Pool sizing and its checks.

use std::time::Duration;

use crate::call::Limits;
use crate::error::LogicError;

/// Calls waiting per thread by default.
const QUEUE: usize = 1024;

/// The default cap of a failed load's window (`ZN_LOGIC_LOAD_BACKOFF_MS`).
pub const LOAD_BACKOFF: Duration = Duration::from_secs(30);

/// The longest [`PoolConfig::load_backoff`] may be: one hour.
pub const MAX_LOAD_BACKOFF: Duration = Duration::from_secs(3600);

/// The default [`PoolConfig::first_build_window`]: 1 s.
pub const FIRST_BUILD_WINDOW: Duration = Duration::from_secs(1);

/// The default memory budget of the kept runtimes (`ZN_LOGIC_MEMORY`): 4 GiB.
pub const MEMORY_BUDGET: usize = 4 << 30;

/// The default share of one tenant: an eighth of the budget (at least one runtime's limit).
const TENANT_SHARE_DIVISOR: usize = 8;

/// Pool sizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolConfig {
    /// Engine threads (at least one).
    pub threads: usize,
    /// Limits of every runtime.
    pub limits: Limits,
    /// A runtime unused this long is dropped (more than zero).
    pub idle: Duration,
    /// Calls waiting per thread; one more is refused as busy (`logic.unavailable`).
    pub queue: usize,
    /// Stack of each engine thread; at least twice `limits.stack_bytes`, which the engine enforces itself.
    pub thread_stack_bytes: usize,
    /// The most memory the runtimes kept between calls may hold together, on every thread, as
    /// measured after their build and their calls; the least recently used idle ones go to keep
    /// within it. `threads * limits.memory_bytes` must fit in it, so the runtimes running a call
    /// (one per thread, each within its limit) always fit.
    pub memory_budget: usize,
    /// Calls of one tenant waiting per thread (1 to `queue`); one more is refused at once as
    /// `logic.tenant_busy` (`ZN-L610`), while other tenants' calls still queue (CLAUDE.md rule 18,
    /// a fair share per tenant).
    pub queue_per_tenant: usize,
    /// The longest a call may take from its submission to its answer, its wait in the queue
    /// included, when the caller names no tighter deadline (`Pool::call`, `zn_logic::Runtime`).
    pub call_deadline: Duration,
    /// The cap of the window `zn_logic::Runtime` answers a module's failed load (a trial past
    /// `load_cpu`, out of memory, or the pool unable to take it) with before it tries the load again:
    /// 1 s, doubling with each failure in a row up to this (1 ms to [`MAX_LOAD_BACKOFF`],
    /// [`LOAD_BACKOFF`] by default; `ZN_LOGIC_LOAD_BACKOFF_MS`), so a module whose top level never
    /// ends soon costs one trial per window, not one per call. It also caps the window a tenant's
    /// failed build of a runtime is refused for on its engine thread (`logic.unavailable`, no
    /// build; docs/decisions.md 2.1 "Failed builds back off").
    pub load_backoff: Duration,
    /// The most memory one tenant's kept runtimes may hold together (`limits.memory_bytes` to
    /// `memory_budget`): past it, that tenant's own least recently used idle runtimes go first, so
    /// one tenant never pushes out others' beyond its share (CLAUDE.md rule 18).
    pub tenant_memory: usize,
    /// The window a tenant's first failed build of a runtime in a row is refused for on its engine
    /// thread (1 ms to [`MAX_LOAD_BACKOFF`], [`FIRST_BUILD_WINDOW`] by default), doubling with each
    /// failure after it up to `load_backoff` (docs/decisions.md 2.1 "Failed builds back off"). Not
    /// an operator setting: a test lengthens it so counters alone prove the refusals, never the
    /// wall clock.
    pub first_build_window: Duration,
}

impl Default for PoolConfig {
    /// One thread per core, default limits, and as many runtimes per thread as a 4 GiB budget allows.
    /// See [`PoolConfig::for_cores`].
    fn default() -> Self {
        Self::for_cores(Self::cores())
    }
}

impl PoolConfig {
    /// # Errors
    /// `logic.input` naming the first setting that is out of range.
    pub fn validate(&self) -> Result<(), LogicError> {
        let bad = |what: &str| Err(LogicError::input(format!("pool config: {what}")));
        self.limits.validate()?;
        if self.threads == 0 || self.queue == 0 {
            return bad("threads and queue must be at least 1");
        }
        if self.idle.is_zero() {
            return bad("idle must be positive");
        }
        if self.queue_per_tenant == 0 || self.queue_per_tenant > self.queue {
            return bad("queue_per_tenant must be between 1 and queue");
        }
        if u32::try_from(self.queue).is_err() {
            return bad("queue must fit in 32 bits");
        }
        if self.call_deadline.is_zero() {
            return bad("call_deadline must be positive");
        }
        if self.load_backoff < Duration::from_millis(1) || self.load_backoff > MAX_LOAD_BACKOFF {
            return bad("load_backoff must be between 1 ms and one hour");
        }
        if self.first_build_window < Duration::from_millis(1)
            || self.first_build_window > MAX_LOAD_BACKOFF
        {
            return bad("first_build_window must be between 1 ms and one hour");
        }
        if self.limits.cpu > self.limits.max_cpu {
            return bad("limits.cpu must not exceed limits.max_cpu");
        }
        if self.limits.stack_bytes.saturating_mul(2) > self.thread_stack_bytes {
            return bad("thread_stack_bytes must be at least twice limits.stack_bytes");
        }
        match self.threads.checked_mul(self.limits.memory_bytes) {
            Some(running) if running <= self.memory_budget => {}
            _ => return bad("threads * limits.memory_bytes exceeds memory_budget"),
        }
        if self.tenant_memory < self.limits.memory_bytes || self.tenant_memory > self.memory_budget
        {
            return bad("tenant_memory must be between limits.memory_bytes and memory_budget");
        }
        Ok(())
    }

    /// The default for a machine with `cores` cores: one engine thread per core, but never more threads
    /// than the 4 GiB budget holds running runtimes at the default limits (64 on a larger machine),
    /// so the default always passes [`PoolConfig::validate`]. The kept runtimes share the budget by
    /// measured memory, a tenant at most an eighth of it; one unused for 10 minutes goes. A thread
    /// queues 1,024 calls, a tenant at most a quarter of them; a call answers within 10 s.
    #[must_use]
    pub fn for_cores(cores: usize) -> Self {
        let limits = Limits::default();
        let memory_budget = MEMORY_BUDGET;
        Self {
            threads: Self::threads_for(cores, memory_budget, &limits),
            limits,
            idle: Duration::from_secs(600),
            queue: QUEUE,
            thread_stack_bytes: 8 << 20,
            memory_budget,
            queue_per_tenant: QUEUE / 4,
            call_deadline: Duration::from_secs(10),
            load_backoff: LOAD_BACKOFF,
            tenant_memory: Self::tenant_share(memory_budget, &limits),
            first_build_window: FIRST_BUILD_WINDOW,
        }
    }

    /// The most engine threads a budget allows: one runtime at its limit running on each (at
    /// least one, which [`PoolConfig::validate`] refuses when even that does not fit).
    #[must_use]
    pub fn most_threads(memory_budget: usize, limits: &Limits) -> usize {
        (memory_budget / limits.memory_bytes.max(1)).max(1)
    }

    /// The cores this machine offers (2 when it cannot tell): the default engine threads.
    #[must_use]
    pub fn cores() -> usize {
        std::thread::available_parallelism().map_or(2, usize::from)
    }

    /// The default engine threads for `cores` cores and a budget: one per core, at most
    /// [`PoolConfig::most_threads`] (so a larger budget allows more, up to the cores).
    #[must_use]
    pub fn threads_for(cores: usize, memory_budget: usize, limits: &Limits) -> usize {
        cores.clamp(1, Self::most_threads(memory_budget, limits))
    }

    /// The default share of one tenant in a budget: an eighth of it, at least one runtime's limit,
    /// at most the budget.
    #[must_use]
    pub fn tenant_share(memory_budget: usize, limits: &Limits) -> usize {
        (memory_budget / TENANT_SHARE_DIVISOR)
            .max(limits.memory_bytes)
            .min(memory_budget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LogicCode;

    #[test]
    fn the_default_fits_its_budget() {
        assert_eq!(PoolConfig::default().validate(), Ok(()));
        let c = PoolConfig::default();
        assert_eq!((c.queue, c.queue_per_tenant), (1024, 256));
        // The tenant share at both ends of its range.
        for queue_per_tenant in [1, c.queue] {
            let at = PoolConfig {
                queue_per_tenant,
                ..c
            };
            assert_eq!(at.validate(), Ok(()), "{queue_per_tenant}");
        }
        assert_eq!(c.load_backoff, Duration::from_secs(30));
        for load_backoff in [Duration::from_millis(1), MAX_LOAD_BACKOFF] {
            let at = PoolConfig { load_backoff, ..c };
            assert_eq!(at.validate(), Ok(()), "{load_backoff:?}");
        }
        assert_eq!(c.first_build_window, Duration::from_secs(1));
        for first_build_window in [Duration::from_millis(1), MAX_LOAD_BACKOFF] {
            let at = PoolConfig {
                first_build_window,
                ..c
            };
            assert_eq!(at.validate(), Ok(()), "{first_build_window:?}");
        }
    }

    #[test]
    fn every_bad_setting_is_named() {
        type Break = fn(&mut PoolConfig);
        let cases: [(Break, &str); 19] = [
            (|c| c.threads = 0, "at least 1"),
            (|c| c.idle = Duration::ZERO, "idle"),
            (|c| c.queue = 0, "at least 1"),
            (|c| c.limits.cpu = c.limits.max_cpu * 2, "max_cpu"),
            (
                |c| c.thread_stack_bytes = c.limits.stack_bytes,
                "thread_stack_bytes",
            ),
            (|c| c.threads = usize::MAX, "memory_budget"),
            (
                |c| c.threads = c.memory_budget / c.limits.memory_bytes + 1,
                "memory_budget",
            ),
            (
                |c| c.tenant_memory = c.limits.memory_bytes - 1,
                "tenant_memory",
            ),
            (|c| c.tenant_memory = c.memory_budget + 1, "tenant_memory"),
            (
                |c| c.memory_budget = c.limits.memory_bytes - 1,
                "memory_budget",
            ),
            (|c| c.limits.memory_bytes = 0, "memory_bytes"),
            (|c| c.queue_per_tenant = 0, "queue_per_tenant"),
            (|c| c.queue_per_tenant = c.queue + 1, "queue_per_tenant"),
            (
                |c| {
                    c.queue = usize::MAX;
                    c.queue_per_tenant = 1;
                },
                "32 bits",
            ),
            (|c| c.call_deadline = Duration::ZERO, "call_deadline"),
            (
                |c| c.load_backoff = Duration::from_micros(999),
                "load_backoff",
            ),
            (
                |c| c.load_backoff = MAX_LOAD_BACKOFF + Duration::from_millis(1),
                "load_backoff",
            ),
            (
                |c| c.first_build_window = Duration::from_micros(999),
                "first_build_window",
            ),
            (
                |c| c.first_build_window = MAX_LOAD_BACKOFF + Duration::from_millis(1),
                "first_build_window",
            ),
        ];
        for (breaks, needle) in cases {
            let mut config = PoolConfig::default();
            breaks(&mut config);
            let err = config
                .validate()
                .map_err(|e| (e.code, e.message.contains(needle)));
            assert_eq!(err, Err((LogicCode::Input, true)), "{needle}");
        }
    }

    #[test]
    fn the_default_for_any_core_count_fits_its_budget() {
        let most = PoolConfig::default().memory_budget / Limits::default().memory_bytes;
        // Odd counts too: the running runtimes (one per thread at its limit) always fit the budget.
        for cores in [0, 1, 2, 3, 5, 7, 8, 63, 64, 65, 127, 128, 256, 1 << 20] {
            let config = PoolConfig::for_cores(cores);
            assert_eq!(config.validate(), Ok(()), "{cores} cores");
            assert_eq!(config.threads, cores.clamp(1, most), "{cores} cores");
            assert!(config.threads * config.limits.memory_bytes <= config.memory_budget);
        }
        assert_eq!(most, 64);
        let c = PoolConfig::default();
        assert_eq!((c.memory_budget, c.tenant_memory), (4 << 30, 512 << 20));
        assert_eq!(c.idle, Duration::from_secs(600));
        // The tenant share at both ends of its range, and the threads at the most the budget holds.
        for tenant_memory in [c.limits.memory_bytes, c.memory_budget] {
            let at = PoolConfig { tenant_memory, ..c };
            assert_eq!(at.validate(), Ok(()), "{tenant_memory}");
        }
        let full = PoolConfig {
            threads: PoolConfig::most_threads(c.memory_budget, &c.limits),
            ..c
        };
        assert_eq!((full.threads, full.validate()), (64, Ok(())));
    }

    #[test]
    fn a_budget_smaller_than_one_runtime_is_refused_never_rounded_up() {
        // The budget holds no runtime at its limit: the threads still come out at one (never
        // zero), and validate refuses the result instead of letting it pass its budget.
        let limits = Limits::default();
        let budget = limits.memory_bytes - 1;
        assert_eq!(PoolConfig::most_threads(budget, &limits), 1);
        let small = PoolConfig {
            threads: PoolConfig::most_threads(budget, &limits),
            memory_budget: budget,
            tenant_memory: PoolConfig::tenant_share(budget, &limits),
            ..PoolConfig::default()
        };
        assert_eq!(
            small.tenant_memory, budget,
            "the share is at most the budget"
        );
        let err = small.validate().map_err(|e| (e.code, e.message));
        assert_eq!(
            err,
            Err((
                LogicCode::Input,
                "pool config: threads * limits.memory_bytes exceeds memory_budget".to_owned()
            ))
        );
        // Three threads in a budget of three runtimes fit; one byte less does not.
        let three = PoolConfig {
            threads: 3,
            memory_budget: 3 * limits.memory_bytes,
            tenant_memory: limits.memory_bytes,
            ..PoolConfig::default()
        };
        assert_eq!(three.validate(), Ok(()));
        let short = PoolConfig {
            memory_budget: three.memory_budget - 1,
            ..three
        };
        assert!(short.validate().is_err());
        assert_eq!(
            PoolConfig::tenant_share(3 * limits.memory_bytes, &limits),
            limits.memory_bytes
        );
    }

    #[test]
    fn the_default_threads_follow_the_cores_up_to_what_the_budget_holds() {
        let limits = Limits::default();
        // 128 cores and 16 GiB (256 runtimes at their limit): one thread per core.
        assert_eq!(PoolConfig::threads_for(128, 16 << 30, &limits), 128);
        // The default 4 GiB holds 64; a small budget holds fewer; never zero.
        assert_eq!(PoolConfig::threads_for(128, 4 << 30, &limits), 64);
        assert_eq!(PoolConfig::threads_for(8, 128 << 20, &limits), 2);
        assert_eq!(PoolConfig::threads_for(0, 4 << 30, &limits), 1);
        assert!(PoolConfig::cores() >= 1);
        let big = PoolConfig {
            threads: PoolConfig::threads_for(128, 16 << 30, &limits),
            memory_budget: 16 << 30,
            tenant_memory: PoolConfig::tenant_share(16 << 30, &limits),
            ..PoolConfig::default()
        };
        assert_eq!(big.validate(), Ok(()));
    }
}
