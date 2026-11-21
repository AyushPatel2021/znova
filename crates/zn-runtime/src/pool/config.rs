//! Pool sizing and its checks.

use std::time::Duration;

use crate::call::Limits;
use crate::error::LogicError;

/// Pool sizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolConfig {
    /// Engine threads (at least one).
    pub threads: usize,
    /// Limits of every runtime.
    pub limits: Limits,
    /// A runtime unused this long is dropped.
    pub idle: Duration,
    /// Runtimes one thread keeps at most.
    pub max_per_thread: usize,
    /// Calls waiting per thread; one more is refused as busy (`logic.unavailable`).
    pub queue: usize,
    /// Stack of each engine thread; at least twice `limits.stack_bytes`, which the engine enforces itself.
    pub thread_stack_bytes: usize,
    /// The most memory all runtimes may hold together: `threads * max_per_thread * limits.memory_bytes`
    /// must fit in it.
    pub memory_budget: usize,
}

impl Default for PoolConfig {
    /// One thread per core, default limits, and as many runtimes per thread as a 4 GiB budget allows.
    /// See [`PoolConfig::for_cores`].
    fn default() -> Self {
        Self::for_cores(std::thread::available_parallelism().map_or(2, usize::from))
    }
}

impl PoolConfig {
    /// # Errors
    /// `logic.input` naming the first setting that is out of range.
    pub fn validate(&self) -> Result<(), LogicError> {
        let bad = |what: &str| Err(LogicError::input(format!("pool config: {what}")));
        self.limits.validate()?;
        if self.threads == 0 || self.max_per_thread == 0 || self.queue == 0 {
            return bad("threads, max_per_thread and queue must be at least 1");
        }
        if self.limits.cpu > self.limits.max_cpu {
            return bad("limits.cpu must not exceed limits.max_cpu");
        }
        if self.limits.stack_bytes.saturating_mul(2) > self.thread_stack_bytes {
            return bad("thread_stack_bytes must be at least twice limits.stack_bytes");
        }
        let worst = self
            .threads
            .checked_mul(self.max_per_thread)
            .and_then(|n| n.checked_mul(self.limits.memory_bytes));
        match worst {
            Some(total) if total <= self.memory_budget => Ok(()),
            _ => bad("threads * max_per_thread * limits.memory_bytes exceeds memory_budget"),
        }
    }

    /// The default for a machine with `cores` cores: one engine thread per core, but never more threads
    /// than the 4 GiB budget holds runtimes at the default limits (64 on a larger machine), so the
    /// default always passes [`PoolConfig::validate`]; then as many runtimes per thread as fit.
    #[must_use]
    pub fn for_cores(cores: usize) -> Self {
        let limits = Limits::default();
        let memory_budget = 4 << 30;
        let threads = cores.clamp(1, (memory_budget / limits.memory_bytes).max(1));
        Self {
            threads,
            limits,
            idle: Duration::from_secs(600),
            max_per_thread: (memory_budget / (threads * limits.memory_bytes)).max(1),
            queue: 1024,
            thread_stack_bytes: 8 << 20,
            memory_budget,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LogicCode;

    #[test]
    fn the_default_fits_its_budget() {
        assert_eq!(PoolConfig::default().validate(), Ok(()));
    }

    #[test]
    fn every_bad_setting_is_named() {
        type Break = fn(&mut PoolConfig);
        let cases: [(Break, &str); 8] = [
            (|c| c.threads = 0, "at least 1"),
            (|c| c.max_per_thread = 0, "at least 1"),
            (|c| c.queue = 0, "at least 1"),
            (|c| c.limits.cpu = c.limits.max_cpu * 2, "max_cpu"),
            (
                |c| c.thread_stack_bytes = c.limits.stack_bytes,
                "thread_stack_bytes",
            ),
            (|c| c.max_per_thread = usize::MAX, "memory_budget"),
            (
                |c| c.memory_budget = c.limits.memory_bytes - 1,
                "memory_budget",
            ),
            (|c| c.limits.memory_bytes = 0, "memory_bytes"),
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
        for cores in [0, 1, 2, 8, 63, 64, 65, 128, 256, 1 << 20] {
            let config = PoolConfig::for_cores(cores);
            assert_eq!(config.validate(), Ok(()), "{cores} cores");
            assert_eq!(config.threads, cores.clamp(1, most), "{cores} cores");
        }
        assert_eq!(most, 64);
        assert_eq!(PoolConfig::for_cores(256).max_per_thread, 1);
        assert_eq!(PoolConfig::for_cores(8).max_per_thread, 8);
    }
}
