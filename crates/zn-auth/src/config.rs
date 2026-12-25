//! Settings of the sign-in and session machinery, with production defaults (docs/decisions.md 7.1).

use std::num::NonZeroUsize;
use std::time::Duration;

use crate::breached::BreachedFile;
use crate::error::AuthError;
use crate::limiter::Rate;
use crate::password::HashParams;
use zn_sql::audit::BodyLimit;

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
    /// How long a token the database did not know is answered from memory (`ZN-A502` without a
    /// round trip), at most [`UNKNOWN_CACHE_TTL_MAX`]; zero stores none (docs/decisions.md 7.1
    /// "Unknown tokens"). A token sign-in issues is never shadowed by such an entry.
    pub unknown_cache_ttl: Duration,
    /// Most bytes the unknown tokens hold in all, each counted as [`UNKNOWN_ENTRY_BYTES`]; at least
    /// one entry.
    pub unknown_cache_bytes: usize,
    /// Most unknown tokens of one tenant held (1 to `unknown_cache_bytes /
    /// UNKNOWN_ENTRY_BYTES`): a tenant at it evicts its own oldest, never another tenant's.
    pub unknown_cache_tenant_capacity: usize,
    /// Session lookups that find no live session, per client network (an IPv4 address, an IPv6 /64;
    /// an IPv4 /24 and an IPv6 /48 16 times it, an IPv6 /56 4 times): beyond it a request whose
    /// token is not answered from memory gets `ZN-A533` (429, `Retry-After`) before any lookup.
    pub unknown_per_network: Rate,
    /// Most client networks with a bucket of that allowance (at least
    /// `crate::limiter::MIN_CAPACITY`, 4): a full map evicts the least recently used.
    pub unknown_networks: usize,
    /// How long a token a read found live (or a sign-in issued) skips the per-network allowance,
    /// at most [`LIVE_CACHE_TTL_MAX`]; zero marks none. It grants nothing: every lookup still
    /// reads the session or finds its principal, and a refusal, a logout, a user or tenant forget
    /// drop the mark (docs/decisions.md 7.1 "Unknown tokens").
    pub live_cache_ttl: Duration,
    /// Most bytes the live tokens hold in all, each counted as [`UNKNOWN_ENTRY_BYTES`]; at least
    /// one entry.
    pub live_cache_bytes: usize,
    /// Most live tokens of one tenant (1 to `live_cache_bytes / UNKNOWN_ENTRY_BYTES`): a tenant at
    /// it evicts its own oldest, never another tenant's.
    pub live_cache_tenant_capacity: usize,
    /// The breached-password list (`ZN_BREACHED_FILE`). [`AuthConfig::default`] has it `Off`, a
    /// default for tests and embedding only: the server has no default and refuses to start with
    /// the variable unset (`ZN-A623`), so a deployment names a file or `off` on purpose
    /// (docs/decisions.md 7.9 "Where it ships").
    pub breached: BreachedFile,
    /// Longest one breached-list check may take (`ZN_BREACHED_TIMEOUT_MS`, 100 ms to 60 s); a
    /// password set past it answers `ZN-A626` and is not set.
    pub breached_timeout: Duration,
    /// Most bytes of the breached-list file (`ZN_BREACHED_MAX_BYTES`, 1 KiB to 1 TiB); a larger
    /// file is refused (`ZN-A622`).
    pub breached_max_bytes: u64,
    /// Most shards in the breached-list file's header (`ZN_BREACHED_MAX_SHARDS`, 1 to
    /// [`BREACHED_SHARDS_MAX`]); the header is held in memory, 32 bytes a shard.
    pub breached_max_shards: usize,
    /// Most bytes of one audit record (`ZN_AUDIT_BODY_BYTES`): a password change writes its
    /// `password.set` or `password.reset` record with it (docs/decisions.md 7.7). Through the
    /// record API the largest one fits [`BodyLimit::MIN`]; only a long operator name can pass a
    /// limit, which refuses the change (`ZN-A563`).
    pub audit_body: BodyLimit,
    /// Password sets per signed-in user, whatever the target and the channel (rule 19: an
    /// expensive operation is limited per actor, not only per tenant): beyond it a set answers
    /// `ZN-A504` (429, `Retry-After`) before any check, read or hash. An operator's command (no
    /// actor) is not counted. The server sets it from `ZN_AUTH_PASSWORD_SETS_PER_MINUTE`.
    pub password_sets_per_actor: Rate,
    /// Most users with a bucket of that allowance (at least `crate::limiter::MIN_CAPACITY`, 4): a
    /// full map evicts the least recently used (`ZN_AUTH_PASSWORD_SET_ACTORS`).
    pub password_set_actors: usize,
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

/// The longest [`AuthConfig::unknown_cache_ttl`] accepted: a refusal kept longer would only save
/// round trips the per-network limit already bounds.
pub const UNKNOWN_CACHE_TTL_MAX: Duration = Duration::from_secs(5);

/// The default [`AuthConfig::unknown_cache_bytes`] (16 MiB, about 140,000 tokens).
pub const UNKNOWN_CACHE_BYTES: usize = 16 << 20;

/// The default [`AuthConfig::unknown_cache_tenant_capacity`] (about 1.9 MiB of one tenant).
pub const UNKNOWN_CACHE_TENANT_CAPACITY: usize = 16_384;

/// The longest [`AuthConfig::live_cache_ttl`] accepted: the longest session (7 days).
pub const LIVE_CACHE_TTL_MAX: Duration = Duration::from_hours(7 * 24);

/// The longest [`AuthConfig::breached_timeout`] accepted.
pub const BREACHED_TIMEOUT_MAX: Duration = Duration::from_mins(1);

/// The shortest [`AuthConfig::breached_timeout`] accepted.
pub const BREACHED_TIMEOUT_MIN: Duration = Duration::from_millis(100);

/// The smallest [`AuthConfig::breached_max_bytes`] accepted (1 KiB).
pub const BREACHED_BYTES_MIN: u64 = 1 << 10;

/// The largest [`AuthConfig::breached_max_bytes`] accepted (1 TiB).
pub const BREACHED_BYTES_MAX: u64 = 1 << 40;

/// The largest [`AuthConfig::breached_max_shards`] accepted: a header of 32 MiB.
pub const BREACHED_SHARDS_MAX: usize = 1 << 20;

/// The default [`AuthConfig::unknown_networks`].
pub const UNKNOWN_NETWORKS: usize = 100_000;

/// The default [`AuthConfig::password_set_actors`].
pub const PASSWORD_SET_ACTORS: usize = 10_000;

/// What one unknown or live token costs against [`AuthConfig::unknown_cache_bytes`] or
/// [`AuthConfig::live_cache_bytes`].
pub const UNKNOWN_ENTRY_BYTES: usize = crate::cache::UNKNOWN_ENTRY_BYTES;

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
            unknown_cache_ttl: Duration::from_secs(3),
            unknown_cache_bytes: UNKNOWN_CACHE_BYTES,
            unknown_cache_tenant_capacity: UNKNOWN_CACHE_TENANT_CAPACITY,
            unknown_per_network: Rate {
                burst: 60,
                per: Duration::from_mins(1),
            },
            unknown_networks: UNKNOWN_NETWORKS,
            // The idle timeout: a token unused that long has ended, so a mark never outlives
            // what it remembers by more than the session would.
            live_cache_ttl: Duration::from_hours(8),
            live_cache_bytes: UNKNOWN_CACHE_BYTES,
            live_cache_tenant_capacity: UNKNOWN_CACHE_TENANT_CAPACITY,
            // Tests and embedding only: the server refuses an unset `ZN_BREACHED_FILE`.
            breached: BreachedFile::Off,
            breached_timeout: Duration::from_secs(2),
            breached_max_bytes: crate::breached::MAX_BYTES,
            breached_max_shards: crate::breached::MAX_SHARDS,
            audit_body: BodyLimit::default(),
            password_sets_per_actor: Rate {
                burst: 30,
                per: Duration::from_mins(1),
            },
            password_set_actors: PASSWORD_SET_ACTORS,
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
            (
                self.unknown_cache_ttl > UNKNOWN_CACHE_TTL_MAX,
                "unknown_cache_ttl",
            ),
            (
                self.unknown_cache_bytes < UNKNOWN_ENTRY_BYTES,
                "unknown_cache_bytes",
            ),
            (
                self.unknown_cache_tenant_capacity == 0
                    || self.unknown_cache_tenant_capacity > self.unknown_cache_capacity(),
                "unknown_cache_tenant_capacity",
            ),
            (
                self.unknown_per_network.burst == 0 || self.unknown_per_network.per.is_zero(),
                "unknown_per_network",
            ),
            (
                self.unknown_networks < crate::limiter::MIN_CAPACITY,
                "unknown_networks",
            ),
            (self.live_cache_ttl > LIVE_CACHE_TTL_MAX, "live_cache_ttl"),
            (
                self.live_cache_bytes < UNKNOWN_ENTRY_BYTES,
                "live_cache_bytes",
            ),
            (
                self.live_cache_tenant_capacity == 0
                    || self.live_cache_tenant_capacity > self.live_cache_capacity(),
                "live_cache_tenant_capacity",
            ),
            (
                self.password_sets_per_actor.burst == 0
                    || self.password_sets_per_actor.per.is_zero(),
                "password_sets_per_actor",
            ),
            (
                self.password_set_actors < crate::limiter::MIN_CAPACITY,
                "password_set_actors",
            ),
        ];
        match checks.iter().find(|(bad, _)| *bad) {
            Some((_, what)) => Err(AuthError::Config(what)),
            None => self.validate_breached(),
        }
    }

    /// The breached list's settings (docs/decisions.md 7.9).
    fn validate_breached(&self) -> Result<(), AuthError> {
        let checks = [
            (
                !(BREACHED_TIMEOUT_MIN..=BREACHED_TIMEOUT_MAX).contains(&self.breached_timeout),
                "breached_timeout",
            ),
            (
                !(BREACHED_BYTES_MIN..=BREACHED_BYTES_MAX).contains(&self.breached_max_bytes),
                "breached_max_bytes",
            ),
            (
                !(1..=BREACHED_SHARDS_MAX).contains(&self.breached_max_shards),
                "breached_max_shards",
            ),
            (
                self.breached == BreachedFile::Path(std::path::PathBuf::new()),
                "breached",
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

    /// How many unknown tokens `unknown_cache_bytes` holds in all.
    #[must_use]
    pub fn unknown_cache_capacity(&self) -> usize {
        self.unknown_cache_bytes / UNKNOWN_ENTRY_BYTES
    }

    /// How many live tokens `live_cache_bytes` holds in all.
    #[must_use]
    pub fn live_cache_capacity(&self) -> usize {
        self.live_cache_bytes / UNKNOWN_ENTRY_BYTES
    }

    /// The bounds a breached-list file must fit.
    #[must_use]
    pub fn breached_settings(&self) -> crate::breached::Settings {
        crate::breached::Settings {
            max_bytes: self.breached_max_bytes,
            max_shards: self.breached_max_shards,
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
        assert_eq!(ok(|c| c.unknown_cache_ttl = Duration::ZERO), Ok(()), "off");
        assert_eq!(ok(|c| c.unknown_cache_ttl = UNKNOWN_CACHE_TTL_MAX), Ok(()));
        assert_eq!(
            ok(|c| {
                c.unknown_cache_bytes = UNKNOWN_ENTRY_BYTES;
                c.unknown_cache_tenant_capacity = 1;
            }),
            Ok(()),
            "one entry"
        );
        assert_eq!(
            ok(|c| c.unknown_cache_tenant_capacity = c.unknown_cache_capacity()),
            Ok(())
        );
        let c = AuthConfig {
            touch_percent: 1,
            ..AuthConfig::default()
        };
        assert_eq!(c.touch_every(), Duration::from_secs(288));
        assert!(c.unknown_cache_capacity() >= c.unknown_cache_tenant_capacity);
        assert_eq!(ok(|c| c.unknown_networks = 4), Ok(()));
        assert_eq!(ok(|c| c.live_cache_ttl = Duration::ZERO), Ok(()), "off");
        assert_eq!(ok(|c| c.live_cache_ttl = LIVE_CACHE_TTL_MAX), Ok(()));
        assert_eq!(
            ok(|c| {
                c.live_cache_bytes = UNKNOWN_ENTRY_BYTES;
                c.live_cache_tenant_capacity = 1;
            }),
            Ok(())
        );
        assert_eq!(
            ok(|c| c.live_cache_tenant_capacity = c.live_cache_capacity()),
            Ok(())
        );
        assert_eq!(
            AuthConfig::default().live_cache_ttl,
            AuthConfig::default().session_idle,
            "the idle timeout"
        );
    }

    #[test]
    fn each_setting_is_checked() {
        type Edit = fn(&mut AuthConfig);
        let cases: [(Edit, &str); 31] = [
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
            (
                |c| c.unknown_cache_ttl = Duration::from_millis(5001),
                "unknown_cache_ttl",
            ),
            (
                |c| c.unknown_cache_bytes = UNKNOWN_ENTRY_BYTES - 1,
                "unknown_cache_bytes",
            ),
            (
                |c| c.unknown_cache_tenant_capacity = 0,
                "unknown_cache_tenant_capacity",
            ),
            (
                |c| c.unknown_cache_tenant_capacity = c.unknown_cache_capacity() + 1,
                "unknown_cache_tenant_capacity",
            ),
            (|c| c.unknown_per_network.burst = 0, "unknown_per_network"),
            (
                |c| c.unknown_per_network.per = Duration::ZERO,
                "unknown_per_network",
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

    #[test]
    fn breached_settings_hold_at_their_limits() {
        type Edit = fn(&mut AuthConfig);
        let ok: [Edit; 7] = [
            |c| c.breached_timeout = BREACHED_TIMEOUT_MIN,
            |c| c.breached_timeout = BREACHED_TIMEOUT_MAX,
            |c| c.breached_max_bytes = BREACHED_BYTES_MIN,
            |c| c.breached_max_bytes = BREACHED_BYTES_MAX,
            |c| c.breached_max_shards = 1,
            |c| c.breached_max_shards = BREACHED_SHARDS_MAX,
            |c| c.breached = BreachedFile::Path("/srv/breached.bin".into()),
        ];
        for edit in ok {
            let mut c = AuthConfig::default();
            edit(&mut c);
            assert_eq!(c.validate(), Ok(()));
        }
        let bad: [(Edit, &str); 7] = [
            (
                |c| c.breached_timeout = Duration::from_millis(99),
                "breached_timeout",
            ),
            (
                |c| c.breached_timeout = BREACHED_TIMEOUT_MAX + Duration::from_millis(1),
                "breached_timeout",
            ),
            (
                |c| c.breached_max_bytes = BREACHED_BYTES_MIN - 1,
                "breached_max_bytes",
            ),
            (
                |c| c.breached_max_bytes = BREACHED_BYTES_MAX + 1,
                "breached_max_bytes",
            ),
            (|c| c.breached_max_shards = 0, "breached_max_shards"),
            (
                |c| c.breached_max_shards = BREACHED_SHARDS_MAX + 1,
                "breached_max_shards",
            ),
            (|c| c.breached = BreachedFile::Path("".into()), "breached"),
        ];
        for (edit, what) in bad {
            let mut c = AuthConfig::default();
            edit(&mut c);
            assert_eq!(c.validate(), Err(AuthError::Config(what)), "{what}");
        }
        let d = AuthConfig::default();
        assert_eq!(
            d.breached,
            BreachedFile::Off,
            "tests and embedding run without a list"
        );
        assert_eq!(d.breached_timeout, Duration::from_secs(2));
        assert_eq!(d.breached_settings(), crate::breached::Settings::default());
    }

    #[test]
    fn each_unknown_and_live_token_setting_is_checked() {
        type Edit = fn(&mut AuthConfig);
        let cases: [(Edit, &str); 6] = [
            (|c| c.unknown_networks = 3, "unknown_networks"),
            (|c| c.unknown_networks = 0, "unknown_networks"),
            (
                |c| c.live_cache_ttl = LIVE_CACHE_TTL_MAX + Duration::from_millis(1),
                "live_cache_ttl",
            ),
            (
                |c| c.live_cache_bytes = UNKNOWN_ENTRY_BYTES - 1,
                "live_cache_bytes",
            ),
            (
                |c| c.live_cache_tenant_capacity = 0,
                "live_cache_tenant_capacity",
            ),
            (
                |c| c.live_cache_tenant_capacity = c.live_cache_capacity() + 1,
                "live_cache_tenant_capacity",
            ),
        ];
        for (edit, what) in cases {
            let mut c = AuthConfig::default();
            edit(&mut c);
            assert_eq!(c.validate(), Err(AuthError::Config(what)), "{what}");
        }
    }

    #[test]
    fn the_password_sets_per_actor_are_checked_at_their_limits() {
        type Edit = fn(&mut AuthConfig);
        let d = AuthConfig::default();
        assert_eq!(
            (
                d.password_sets_per_actor.burst,
                d.password_sets_per_actor.per
            ),
            (30, Duration::from_mins(1))
        );
        assert_eq!(d.password_set_actors, 10_000);
        let cases: [(Edit, &str); 3] = [
            (
                |c| c.password_sets_per_actor.burst = 0,
                "password_sets_per_actor",
            ),
            (
                |c| c.password_sets_per_actor.per = Duration::ZERO,
                "password_sets_per_actor",
            ),
            (|c| c.password_set_actors = 3, "password_set_actors"),
        ];
        for (edit, what) in cases {
            let mut c = AuthConfig::default();
            edit(&mut c);
            assert_eq!(c.validate(), Err(AuthError::Config(what)), "{what}");
        }
        let edge = AuthConfig {
            password_sets_per_actor: Rate {
                burst: 1,
                per: Duration::from_mins(1),
            },
            password_set_actors: 4,
            ..AuthConfig::default()
        };
        assert_eq!(edge.validate(), Ok(()));
    }
}
