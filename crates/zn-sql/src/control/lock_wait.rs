//! How long [`super::Migrator::lock`] waits for the framework migration lock, and how long a
//! concurrent DDL step waits for its locks ([`ConcurrentLock`]) (rule 18: every lock wait has a
//! timeout, a named setting with a documented default and range).

use std::time::Duration;

use crate::error::DbError;

/// The longest wait for the framework migration lock; `ZN_MIGRATION_LOCK_WAIT_MS`.
///
/// A second server starting while the first one migrates legitimately waits for it, so the default is
/// long (10 minutes); a holder stuck for longer is a problem an operator must see, as an error with
/// a code, never a start that hangs without a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LockWait(Duration);

impl LockWait {
    /// The environment variable that sets it.
    pub const VAR: &'static str = "ZN_MIGRATION_LOCK_WAIT_MS";
    /// The shortest wait: 1 second.
    pub const MIN_MS: u64 = 1_000;
    /// The longest wait: 24 hours.
    pub const MAX_MS: u64 = 86_400_000;
    /// The default: 10 minutes.
    pub const DEFAULT: Self = Self(Duration::from_millis(600_000));

    /// `ms` milliseconds.
    ///
    /// # Errors
    /// `ZN-S396` when `ms` is not from [`LockWait::MIN_MS`] to [`LockWait::MAX_MS`].
    pub fn new(ms: u64) -> Result<Self, DbError> {
        if (Self::MIN_MS..=Self::MAX_MS).contains(&ms) {
            Ok(Self(Duration::from_millis(ms)))
        } else {
            Err(DbError::LockWaitSetting {
                given: ms.to_string(),
            })
        }
    }

    /// The setting as written in the environment or on the command line: decimal digits only,
    /// surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-S396` when `text` is not a whole number from [`LockWait::MIN_MS`] to [`LockWait::MAX_MS`];
    /// the error quotes at most its first 32 characters.
    pub fn parse(text: &str) -> Result<Self, DbError> {
        let trimmed = text.trim();
        let refused = || DbError::LockWaitSetting {
            given: trimmed.chars().take(32).collect(),
        };
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(refused());
        }
        trimmed
            .parse::<u64>()
            .map_err(|_| refused())
            .and_then(|ms| Self::new(ms).map_err(|_| refused()))
    }

    /// The setting from the environment through `get` (unset: [`LockWait::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-S396`, as [`LockWait::parse`].
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, DbError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    /// The wait.
    #[must_use]
    pub const fn get(self) -> Duration {
        self.0
    }
}

impl Default for LockWait {
    fn default() -> Self {
        Self::DEFAULT
    }
}

// ── the lock wait of concurrent DDL (decisions 5 "Concurrent steps wait longer") ──

/// How long a DDL step that cannot run in a transaction (`CREATE INDEX CONCURRENTLY`, `DROP INDEX
/// CONCURRENTLY`, `DETACH PARTITION ... CONCURRENTLY`, its `FINALIZE`; `DdlOp::in_transaction` false)
/// waits for its locks; `ZN_INSTALL_CONCURRENT_LOCK_MS`.
///
/// While it waits for every transaction older than its snapshot, a long read included, such a step
/// holds only `SHARE UPDATE EXCLUSIVE`, which readers and writers pass; at its end `DETACH ...
/// CONCURRENTLY`'s second transaction and `FINALIZE` take `ACCESS EXCLUSIVE` on the partition, and
/// `DROP INDEX CONCURRENTLY` on the index. Under the DDL
/// `lock_timeout` (3 s) a reader holding its snapshot longer, which the server's statement and
/// transaction timeouts allow, failed the step after its whole build and left the index `INVALID`.
/// So the step runs under this longer wait and the DDL one is put back after it. Never zero
/// ("forever"): an operator's `psql` session left open in a transaction would then hang a
/// migration without a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConcurrentLock(u32);

impl ConcurrentLock {
    /// The environment variable that sets it.
    pub const VAR: &'static str = "ZN_INSTALL_CONCURRENT_LOCK_MS";
    /// The shortest wait: 1 second.
    pub const MIN_MS: u32 = 1_000;
    /// The longest wait: 24 hours.
    pub const MAX_MS: u32 = 86_400_000;
    /// The default: 10 minutes.
    pub const DEFAULT: Self = Self(600_000);

    /// `ms` milliseconds.
    ///
    /// # Errors
    /// `ZN-S397` when `ms` is not from [`ConcurrentLock::MIN_MS`] to [`ConcurrentLock::MAX_MS`].
    pub fn new(ms: u64) -> Result<Self, DbError> {
        match u32::try_from(ms) {
            Ok(ms) if (Self::MIN_MS..=Self::MAX_MS).contains(&ms) => Ok(Self(ms)),
            _ => Err(DbError::ConcurrentLockSetting {
                given: ms.to_string(),
            }),
        }
    }

    /// The setting as written in the environment: decimal digits only, surrounding white space
    /// ignored.
    ///
    /// # Errors
    /// `ZN-S397` when `text` is not a whole number from [`ConcurrentLock::MIN_MS`] to
    /// [`ConcurrentLock::MAX_MS`]; the error quotes at most its first 32 characters.
    pub fn parse(text: &str) -> Result<Self, DbError> {
        let trimmed = text.trim();
        let refused = || DbError::ConcurrentLockSetting {
            given: trimmed.chars().take(32).collect(),
        };
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(refused());
        }
        trimmed
            .parse::<u64>()
            .map_err(|_| refused())
            .and_then(|ms| Self::new(ms).map_err(|_| refused()))
    }

    /// The setting from the environment through `get` (unset: [`ConcurrentLock::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-S397`, as [`ConcurrentLock::parse`].
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, DbError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    /// The wait in milliseconds, as `lock_timeout` takes it.
    #[must_use]
    pub const fn millis(self) -> u32 {
        self.0
    }

    /// The wait.
    #[must_use]
    pub fn get(self) -> Duration {
        Duration::from_millis(u64::from(self.0))
    }
}

impl Default for ConcurrentLock {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(e: &DbError) -> &'static str {
        e.code()
    }

    #[test]
    fn the_default_is_ten_minutes_and_unset_gives_it() {
        assert_eq!(LockWait::DEFAULT.get(), Duration::from_secs(600));
        assert_eq!(LockWait::default(), LockWait::DEFAULT);
        assert_eq!(LockWait::from_vars(|_| None), Ok(LockWait::DEFAULT));
    }

    #[test]
    fn the_bounds_are_accepted_and_one_past_them_refused() {
        assert_eq!(
            LockWait::new(1_000).map(LockWait::get),
            Ok(Duration::from_secs(1))
        );
        assert_eq!(
            LockWait::new(86_400_000).map(LockWait::get),
            Ok(Duration::from_hours(24))
        );
        for bad in [0, 999, 86_400_001, u64::MAX] {
            let e = LockWait::new(bad);
            assert_eq!(e.as_ref().map_err(code), Err("ZN-S396"), "{bad}");
        }
    }

    #[test]
    fn text_is_digits_only_with_white_space_ignored() {
        assert_eq!(
            LockWait::parse(" 2000 \n").map(LockWait::get),
            Ok(Duration::from_secs(2))
        );
        for bad in [
            "",
            " ",
            "abc",
            "-5",
            "+5",
            "1.5",
            "1e3",
            "1 000",
            "999",
            "99999999999999999999999",
        ] {
            assert_eq!(
                LockWait::parse(bad).as_ref().map_err(code),
                Err("ZN-S396"),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn the_variable_is_read_and_a_bad_one_refused_quoting_at_most_32_characters() {
        let get = |v: &str| (v == LockWait::VAR).then(|| "5000".to_owned());
        assert_eq!(
            LockWait::from_vars(get).map(LockWait::get),
            Ok(Duration::from_secs(5))
        );
        let long = "x".repeat(100);
        let Err(DbError::LockWaitSetting { given }) = LockWait::parse(&long) else {
            panic!("expected a refusal");
        };
        assert_eq!(given.len(), 32);
        let text = LockWait::parse("0").map(drop).unwrap_err().to_string();
        assert!(text.starts_with("ZN-S396: "), "{text}");
    }

    #[test]
    fn the_busy_error_says_how_long_it_waited_and_names_no_holder() {
        let text = DbError::MigrationLockBusy { waited_ms: 1234 }.to_string();
        assert!(text.starts_with("ZN-S395: "), "{text}");
        assert!(text.contains("1234 ms"), "{text}");
    }

    #[test]
    fn the_concurrent_lock_is_ten_minutes_by_default_and_bounded_from_a_second_to_a_day() {
        assert_eq!(ConcurrentLock::DEFAULT.get(), Duration::from_secs(600));
        assert_eq!(ConcurrentLock::default(), ConcurrentLock::DEFAULT);
        assert_eq!(
            ConcurrentLock::from_vars(|_| None),
            Ok(ConcurrentLock::DEFAULT)
        );
        assert_eq!(
            ConcurrentLock::new(1_000).map(ConcurrentLock::millis),
            Ok(1_000)
        );
        assert_eq!(
            ConcurrentLock::new(86_400_000).map(ConcurrentLock::get),
            Ok(Duration::from_hours(24))
        );
        for bad in [0, 999, 86_400_001, u64::from(u32::MAX) + 1, u64::MAX] {
            let e = ConcurrentLock::new(bad);
            assert_eq!(e.as_ref().map_err(code), Err("ZN-S397"), "{bad}");
        }
    }

    #[test]
    fn the_concurrent_lock_is_read_as_digits_only() {
        let get = |v: &str| (v == ConcurrentLock::VAR).then(|| " 1000\n".to_owned());
        assert_eq!(
            ConcurrentLock::from_vars(get).map(ConcurrentLock::millis),
            Ok(1_000)
        );
        for bad in [
            "", " ", "0", "-5", "+5", "1.5", "1e3", "1 000", "999", "86400001",
        ] {
            assert_eq!(
                ConcurrentLock::parse(bad).as_ref().map_err(code),
                Err("ZN-S397"),
                "{bad:?}"
            );
        }
        let long = "9".repeat(100);
        let Err(DbError::ConcurrentLockSetting { given }) = ConcurrentLock::parse(&long) else {
            panic!("expected a refusal");
        };
        assert_eq!(given.len(), 32);
        let text = ConcurrentLock::parse("0")
            .map(drop)
            .unwrap_err()
            .to_string();
        assert!(
            text.starts_with("ZN-S397: ") && text.contains("1000 to 86400000"),
            "{text}"
        );
    }
}
