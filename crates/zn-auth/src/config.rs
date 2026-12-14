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
    /// `last_seen` is written once this share of `session_idle` (in percent, 1 to 50) has passed
    /// since the last write, so most requests write nothing and a cached session stays cached:
    /// at the default 10 % of 8 hours, once per 48 minutes. Idle expiry is exact to within it
    /// (owner, decisions 8; audit 4.8).
    pub touch_percent: u32,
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
    /// Most bytes the principal cache holds in all, counted per entry from its token, roles,
    /// companies and zone (`crate::cache::entry_bytes`).
    pub principal_cache_bytes: usize,
    /// Most bytes of one tenant's principals in the cache (1 to `principal_cache_bytes`): a tenant
    /// at it evicts its own least recently used session, never another tenant's. An entry above
    /// it on its own is not cached (its requests read the database), never refused.
    pub principal_cache_tenant_bytes: usize,
    /// Most password hashes one tenant computes at once (1 to `hash_concurrency`), so a sign-in
    /// flood on one tenant leaves slots for the others; a sign-in that waits `hash_wait` for its
    /// tenant's share gets `ZN-A532`.
    pub hash_per_tenant: usize,
    /// Most companies `GET /auth/me` lists; it also answers how many there are and whether the
    /// list goes on, and the client reads the rest through a search of the company model. The
    /// server sets it from `ZN_COMPANIES_INLINE`.
    pub me_companies: usize,
    /// Most sessions of one tenant whose principal is held in memory (1 to
    /// `principal_cache_capacity`): a tenant at it evicts its own least recently used session, so
    /// one tenant cannot take every entry slot.
    pub principal_cache_tenant_capacity: usize,
}

/// The default [`AuthConfig::principal_cache_bytes`] (256 MiB).
pub const PRINCIPAL_CACHE_BYTES: usize = 256 << 20;

/// The default [`AuthConfig::principal_cache_tenant_bytes`] (32 MiB).
pub const PRINCIPAL_CACHE_TENANT_BYTES: usize = 32 << 20;

/// The default [`AuthConfig::principal_cache_tenant_capacity`]: an eighth of the default capacity,
/// the same share as the tenant's bytes.
pub const PRINCIPAL_CACHE_TENANT_CAPACITY: usize = 12_500;

/// The longest [`AuthConfig::principal_cache_ttl`] accepted.
pub const PRINCIPAL_CACHE_TTL_MAX: Duration = Duration::from_mins(1);

impl Default for AuthConfig {
    fn default() -> Self {
        let hash_concurrency = std::thread::available_parallelism()
            .map_or(1, NonZeroUsize::get)
            .min(8);
        Self {
            hash: HashParams::FLOOR,
            hash_concurrency,
            hash_memory_budget_kib: 1024 * 1024,
            hash_wait: Duration::from_secs(5),
            failure_floor: Duration::from_millis(500),
            session_idle: Duration::from_hours(8),
            session_absolute: Duration::from_hours(7 * 24),
            touch_percent: 10,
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
            principal_cache_bytes: PRINCIPAL_CACHE_BYTES,
            principal_cache_tenant_bytes: PRINCIPAL_CACHE_TENANT_BYTES,
            hash_per_tenant: (hash_concurrency / 2).max(1),
            me_companies: 1_000,
            principal_cache_tenant_capacity: PRINCIPAL_CACHE_TENANT_CAPACITY,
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
            (!(1..=50).contains(&self.touch_percent), "touch_percent"),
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
            (self.principal_cache_bytes == 0, "principal_cache_bytes"),
            (
                self.principal_cache_tenant_bytes == 0
                    || self.principal_cache_tenant_bytes > self.principal_cache_bytes,
                "principal_cache_tenant_bytes",
            ),
            (
                self.hash_per_tenant == 0 || self.hash_per_tenant > self.hash_concurrency,
                "hash_per_tenant",
            ),
            (
                self.principal_cache_tenant_capacity == 0
                    || self.principal_cache_tenant_capacity > self.principal_cache_capacity,
                "principal_cache_tenant_capacity",
            ),
        ];
        match checks.iter().find(|(bad, _)| *bad) {
            Some((_, what)) => Err(AuthError::Config(what)),
            None => Ok(()),
        }
    }

    /// How long after its last write a session's `last_seen` is written again: `touch_percent` of
    /// `session_idle`.
    #[must_use]
    pub fn touch_every(&self) -> Duration {
        self.session_idle * self.touch_percent / 100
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
        assert!((1..=c.hash_concurrency).contains(&c.hash_per_tenant));
        assert_eq!(c.hash_per_tenant, (c.hash_concurrency / 2).max(1));
        assert_eq!(c.touch_every(), Duration::from_mins(48), "10 % of 8 hours");
    }

    #[test]
    fn bounds_hold_at_their_limits() {
        let ok = |edit: fn(&mut AuthConfig)| {
            let mut c = AuthConfig::default();
            edit(&mut c);
            c.validate()
        };
        // Each at the edge of its range passes.
        assert_eq!(ok(|c| c.touch_percent = 1), Ok(()));
        assert_eq!(ok(|c| c.touch_percent = 50), Ok(()));
        assert_eq!(
            ok(|c| c.principal_cache_tenant_bytes = c.principal_cache_bytes),
            Ok(())
        );
        assert_eq!(ok(|c| c.principal_cache_tenant_bytes = 1), Ok(()));
        assert_eq!(ok(|c| c.hash_per_tenant = c.hash_concurrency), Ok(()));
        assert_eq!(ok(|c| c.hash_per_tenant = 1), Ok(()));
        assert_eq!(ok(|c| c.me_companies = 0), Ok(()), "only the count");
        assert_eq!(ok(|c| c.principal_cache_tenant_capacity = 1), Ok(()));
        assert_eq!(
            ok(|c| c.principal_cache_tenant_capacity = c.principal_cache_capacity),
            Ok(())
        );
        let c = AuthConfig {
            touch_percent: 1,
            ..AuthConfig::default()
        };
        assert_eq!(c.touch_every(), Duration::from_secs(288));
    }

    #[test]
    fn each_setting_is_checked() {
        type Edit = fn(&mut AuthConfig);
        let cases: [(Edit, &str); 25] = [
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
            (|c| c.touch_percent = 0, "touch_percent"),
            (|c| c.touch_percent = 51, "touch_percent"),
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
            (|c| c.principal_cache_bytes = 0, "principal_cache_bytes"),
            (
                |c| c.principal_cache_tenant_bytes = 0,
                "principal_cache_tenant_bytes",
            ),
            (
                |c| c.principal_cache_tenant_bytes = c.principal_cache_bytes + 1,
                "principal_cache_tenant_bytes",
            ),
            (|c| c.hash_per_tenant = 0, "hash_per_tenant"),
            (
                |c| c.hash_per_tenant = c.hash_concurrency + 1,
                "hash_per_tenant",
            ),
            (
                |c| c.principal_cache_tenant_capacity = 0,
                "principal_cache_tenant_capacity",
            ),
            (
                |c| c.principal_cache_tenant_capacity = c.principal_cache_capacity + 1,
                "principal_cache_tenant_capacity",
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
