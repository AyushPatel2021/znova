//! Settings of the sign-in and session machinery, with production defaults (docs/decisions.md 7.1).

use std::num::NonZeroUsize;
use std::time::Duration;

use crate::error::AuthError;
use crate::limiter::Rate;
use crate::password::HashParams;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthConfig {
    /// Argon2id parameters; the server may raise them with [`HashParams::calibrate`] at startup.
    pub hash: HashParams,
    /// Most password hashes computed at once.
    pub hash_concurrency: usize,
    /// Most memory all concurrent hashes may use together: `memory_kib * hash_concurrency` must fit.
    pub hash_memory_budget_kib: u64,
    /// Longest a sign-in waits for a hashing slot before `ZN-A505`.
    pub hash_wait: Duration,
    /// Every refused sign-in (`ZN-A501`) takes at least this long from the start of the request, so
    /// unknown logins, wrong passwords and locked accounts cannot be told apart by timing. Keep it
    /// above one hash plus one database write; raise it with the hash parameters.
    pub failure_floor: Duration,
    /// A session ends after this long without a request.
    pub session_idle: Duration,
    /// A session ends this long after sign-in, however active.
    pub session_absolute: Duration,
    /// `last_seen` is written at most this often per session, so most requests write nothing.
    pub touch_every: Duration,
    /// Failed sign-ins for one login from one client network (/32, /64) within `lockout_window`
    /// that lock that login for that network for `lockout_window`.
    pub lockout_threshold: u32,
    /// The counting window and the lock length per client network; the count restarts after it.
    pub lockout_window: Duration,
    /// Failed sign-ins for one login from all networks within `backstop_window` after which every
    /// further failure backs off exponentially (1 s, 2 s, 4 s, ... up to `backoff_max`).
    pub backstop_threshold: u32,
    pub backstop_window: Duration,
    pub backoff_max: Duration,
    /// Sign-in attempts per `(tenant, login, client network)`.
    pub per_login: Rate,
    /// Sign-in attempts per client network (an IPv4 address, an IPv6 /64); its /24, or its /56 and
    /// /48, allow a multiple of it (`crate::limiter`).
    pub per_network: Rate,
    /// Most keys each rate-limit map holds, at least `crate::limiter::MIN_CAPACITY` (4); a full map
    /// evicts the least recently used.
    pub limiter_capacity: usize,
    /// How long a session's principal is served from memory after it was read (zero: never). Also the
    /// longest another process's revocation, password change or user change can go unseen here
    /// (docs/decisions.md 7.1 "Principal cache"); at most [`PRINCIPAL_CACHE_TTL_MAX`].
    pub principal_cache_ttl: Duration,
    /// Most sessions whose principal is held in memory.
    pub principal_cache_capacity: usize,
}

/// The longest [`AuthConfig::principal_cache_ttl`] accepted.
pub const PRINCIPAL_CACHE_TTL_MAX: Duration = Duration::from_mins(1);

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            hash: HashParams::FLOOR,
            hash_concurrency: std::thread::available_parallelism()
                .map_or(1, NonZeroUsize::get)
                .min(8),
            hash_memory_budget_kib: 1024 * 1024,
            hash_wait: Duration::from_secs(5),
            failure_floor: Duration::from_millis(500),
            session_idle: Duration::from_hours(8),
            session_absolute: Duration::from_hours(7 * 24),
            touch_every: Duration::from_mins(1),
            lockout_threshold: 10,
            lockout_window: Duration::from_mins(15),
            backstop_threshold: 100,
            backstop_window: Duration::from_hours(1),
            backoff_max: Duration::from_mins(15),
            per_login: Rate {
                burst: 10,
                per: Duration::from_mins(15),
            },
            per_network: Rate {
                burst: 30,
                per: Duration::from_mins(1),
            },
            limiter_capacity: 100_000,
            principal_cache_ttl: Duration::from_secs(10),
            principal_cache_capacity: 100_000,
        }
    }
}

impl AuthConfig {
    /// # Errors
    /// `ZN-A518` naming the first setting out of range.
    pub fn validate(&self) -> Result<(), AuthError> {
        self.hash.validate()?;
        let memory = u64::from(self.hash.memory_kib)
            .saturating_mul(u64::try_from(self.hash_concurrency).unwrap_or(u64::MAX));
        let checks = [
            (self.hash_concurrency == 0, "hash_concurrency"),
            (
                memory > self.hash_memory_budget_kib,
                "hash_memory_budget_kib",
            ),
            (self.session_idle.is_zero(), "session_idle"),
            (
                self.session_absolute < self.session_idle,
                "session_absolute",
            ),
            (self.touch_every >= self.session_idle, "touch_every"),
            (self.lockout_threshold == 0, "lockout_threshold"),
            (self.lockout_window.is_zero(), "lockout_window"),
            (
                self.backstop_threshold < self.lockout_threshold,
                "backstop_threshold",
            ),
            (self.backstop_window.is_zero(), "backstop_window"),
            (self.backoff_max < Duration::from_secs(1), "backoff_max"),
            (self.per_login.burst == 0, "per_login"),
            (self.per_network.burst == 0, "per_network"),
            (
                self.limiter_capacity < crate::limiter::MIN_CAPACITY,
                "limiter_capacity",
            ),
            (
                self.principal_cache_ttl > PRINCIPAL_CACHE_TTL_MAX,
                "principal_cache_ttl",
            ),
            (
                self.principal_cache_capacity == 0,
                "principal_cache_capacity",
            ),
        ];
        match checks.iter().find(|(bad, _)| *bad) {
            Some((_, what)) => Err(AuthError::Config(what)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let mut c = AuthConfig::default();
        assert_eq!(c.validate(), Ok(()));
        c.principal_cache_ttl = PRINCIPAL_CACHE_TTL_MAX;
        assert_eq!(c.validate(), Ok(()));
        c.principal_cache_ttl = Duration::ZERO;
        assert_eq!(c.validate(), Ok(()), "zero turns the cache off");
        assert!((1..=8).contains(&c.hash_concurrency));
    }

    #[test]
    fn each_setting_is_checked() {
        type Edit = fn(&mut AuthConfig);
        let cases: [(Edit, &str); 17] = [
            (|c| c.hash.iterations = 1, "hash iterations"),
            (|c| c.hash_concurrency = 0, "hash_concurrency"),
            (
                |c| {
                    c.hash_concurrency = 64;
                    c.hash.memory_kib = 1024 * 1024;
                },
                "hash_memory_budget_kib",
            ),
            (|c| c.session_idle = Duration::ZERO, "session_idle"),
            (
                |c| c.session_absolute = Duration::from_secs(1),
                "session_absolute",
            ),
            (|c| c.touch_every = c.session_idle, "touch_every"),
            (|c| c.lockout_threshold = 0, "lockout_threshold"),
            (|c| c.lockout_window = Duration::ZERO, "lockout_window"),
            (|c| c.backstop_threshold = 5, "backstop_threshold"),
            (|c| c.backstop_window = Duration::ZERO, "backstop_window"),
            (|c| c.backoff_max = Duration::ZERO, "backoff_max"),
            (|c| c.per_login.burst = 0, "per_login"),
            (|c| c.per_network.burst = 0, "per_network"),
            (|c| c.limiter_capacity = 0, "limiter_capacity"),
            (|c| c.limiter_capacity = 3, "limiter_capacity"),
            (
                |c| c.principal_cache_ttl = Duration::from_secs(61),
                "principal_cache_ttl",
            ),
            (
                |c| c.principal_cache_capacity = 0,
                "principal_cache_capacity",
            ),
        ];
        for (edit, what) in cases {
            let mut c = AuthConfig::default();
            edit(&mut c);
            assert_eq!(c.validate(), Err(AuthError::Config(what)), "{what}");
        }
        // The smallest map that holds one attempt's buckets: three network levels and a login.
        let c = AuthConfig {
            limiter_capacity: 4,
            ..AuthConfig::default()
        };
        assert_eq!(c.validate(), Ok(()));
    }
}
