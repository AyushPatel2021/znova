//! Typed errors of this crate, with stable codes (`ZN-J7xx`, docs/error-codes.md).

use std::fmt;

use zn_sql::{DbError, IdentError};

/// Stable codes, also written at the start of a job's `last_error`.
pub mod code {
    /// The queue could not be read or written.
    pub const DATABASE: &str = "ZN-J701";
    /// A leased job's kind has no handler, or its principal is malformed: it is buried.
    pub const NO_HANDLER: &str = "ZN-J702";
    /// The handler failed; the job is retried while attempts remain, else buried.
    pub const FAILED: &str = "ZN-J703";
    /// The lease ran out (or the job was buried) before the job finished: its work rolled back.
    pub const LEASE_LOST: &str = "ZN-J704";
    /// The job ran longer than its lease and was stopped.
    pub const TIMED_OUT: &str = "ZN-J705";
    /// The handler panicked; the job is retried once its lease runs out.
    pub const PANICKED: &str = "ZN-J706";
    /// A job's kind and principal do not match: `zn.*` kinds run as the framework, every other kind
    /// as a user or a role. Refused at enqueue; a row that holds one anyway is buried.
    pub const PRINCIPAL: &str = "ZN-J707";
    /// The worker's share per tenant is 0 or above the job pool's share per tenant.
    pub const SHARE: &str = "ZN-J708";
    /// A tenant's visit (tick, lease) did not finish within its bound: logged, the worker moves on.
    pub const VISIT_TIMED_OUT: &str = "ZN-J709";
    /// Jobs cut at shutdown could not be given back in time: they run again once their leases end.
    pub const RELEASE_AT_SHUTDOWN: &str = "ZN-J710";
    /// The listing of tenants with due work failed or timed out: logged, retried next poll.
    pub const DUE_LISTING: &str = "ZN-J718";
    /// The spread setting is above its maximum.
    pub const SPREAD: &str = "ZN-J719";
    /// The due listing's window of due schedule rows cannot be sized to the worst case of rows left
    /// overdue: the worker does not start.
    pub const SCAN: &str = "ZN-J720";
    /// The due page or the visit bound is outside its range: the worker does not start.
    pub const POLL: &str = "ZN-J721";
    /// A handler or its registration broke the contract (a `Finish::Later` or a `Failure::Later`
    /// beyond `MAX_LATER`, a caller-carrying kind outside `zn.*` or without the host's principal
    /// reader).
    pub const EFFECT_MISUSE: &str = "ZN-J713";
    /// An effect job's record transaction failed after its perform: the units it performed run again
    /// (at least once, with the same effect keys).
    pub const RECORD_FAILED: &str = "ZN-J714";
    /// The effects setting or the effects share per tenant is outside its range.
    pub const EFFECTS: &str = "ZN-J715";
    /// A caller-carrying framework kind was enqueued through the module path: only the host enqueues
    /// them (`enqueue_caller`).
    pub const HOST_ONLY: &str = "ZN-J716";
    /// The user a caller-carrying job runs as can no longer act (gone, inactive): it is buried.
    pub const CALLER_GONE: &str = "ZN-J717";
    /// The queue depth read for the metrics did not finish within its deadline: logged and counted
    /// as a failed read, the last counts stay.
    pub const DEPTH_TIMED_OUT: &str = "ZN-J711";
    /// A job's payload is over `ZN_JOBS_PAYLOAD_BYTES`: it is not enqueued.
    pub const PAYLOAD: &str = "ZN-J712";
    /// A job's idempotency key is over `MAX_KEY_CHARS` characters: it is not enqueued.
    pub const KEY: &str = "ZN-J730";
    /// Another payload limit is already in force in this process.
    pub const PAYLOAD_SET: &str = "ZN-J731";
    /// Logged: a lease buried jobs of a kind no worker ran within the grace
    /// (`ZN_JOBS_UNHANDLED_GRACE_H`); each carries this code in its `last_error`.
    pub const UNHANDLED: &str = "ZN-J820";
    /// A requeue by id found no dead job with that id inside the keep period for this tenant.
    pub const REQUEUE_MISSING: &str = "ZN-J840";
    /// A requeue names a kind no handler of this release runs: nothing is requeued.
    pub const REQUEUE_NO_HANDLER: &str = "ZN-J841";
    /// A dead job's principal does not fit its kind: it stays dead.
    pub const REQUEUE_SHAPE: &str = "ZN-J842";
    /// A requeue page met a lock wait or a deadlock on each try and rolled back whole.
    pub const REQUEUE_LOCKED: &str = "ZN-J843";
    /// The requeue page setting is out of range, or its largest record over the body limit.
    pub const REQUEUE_PAGE: &str = "ZN-J844";
    /// A requeue page's guarded update changed another number of rows than it locked.
    pub const REQUEUE_COUNT: &str = "ZN-J845";
    /// The unpark statements per round (`ZN_JOBS_UNPARK_PAGES`) are outside their range.
    pub const UNPARK_PAGES: &str = "ZN-J747";
    /// The time between two full unpark passes (`ZN_JOBS_UNPARK_PASS_S`) is outside its range.
    pub const UNPARK_PASS: &str = "ZN-J748";
}

/// What can go wrong outside a job's own work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobsError {
    /// `ZN-J701`.
    Database(DbError),
    /// `ZN-J701`: a table name of the queue migration (a framework bug).
    Names(String),
    /// `ZN-J707`: the kind and the principal of a job to enqueue do not match.
    Principal(String),
    /// `ZN-J708`: the worker's share per tenant, and the job pool's share it may not pass.
    Share { per_tenant: u32, pool: u32 },
    /// `ZN-J719`: the spread setting, above `MAX_SPREAD`.
    Spread(std::time::Duration),
    /// `ZN-J709`: a step of a tenant's visit (its tick) did not finish within this bound.
    TimedOut(std::time::Duration),
    /// `ZN-J720`: the window the due listing needs (`2 x writers x (schedules + 1)`) and the most it
    /// may read.
    Scan {
        needed: u64,
        max: u32,
        writers: u32,
        schedules: u32,
    },
    /// `ZN-J721`: the setting named, its value and its range.
    Poll {
        setting: &'static str,
        value: u64,
        min: u64,
        max: u64,
    },
    /// `ZN-J713`: what broke the effect contract.
    Misuse(String),
    /// `ZN-J715`: the setting named, its value and its range.
    Effects {
        setting: &'static str,
        value: u64,
        min: u64,
        max: u64,
    },
    /// `ZN-J716`: the caller-carrying kind enqueued through the module path.
    HostOnly(String),
    /// `ZN-J711`: the queue depth read did not finish within this deadline.
    DepthTimedOut(std::time::Duration),
    /// `ZN-J712`: the payload's size as compact JSON and the limit; never its text.
    Payload { bytes: usize, max: usize },
    /// `ZN-J730`: the idempotency key's length and the limit; never its text.
    Key { chars: usize, max: usize },
    /// `ZN-J731`: the limit in force and the other one asked for.
    PayloadLimit { set: usize, asked: usize },
    /// `ZN-J747`: the unpark statements per round asked for (`crate::park::check_unpark`).
    UnparkPages(u32),
    /// `ZN-J748`: the time between two full unpark passes asked for.
    UnparkPass(std::time::Duration),
}

impl fmt::Display for JobsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(e) => write!(f, "{}: the job queue is unavailable: {e}", code::DATABASE),
            Self::Names(e) => write!(f, "{}: a queue table name is invalid: {e}", code::DATABASE),
            Self::Principal(e) => write!(f, "{}: {e}", code::PRINCIPAL),
            Self::Share { per_tenant, pool } => write!(
                f,
                "{}: the jobs one tenant runs at once must be between 1 and the job pool's share of {pool} connections per tenant, not {per_tenant}",
                code::SHARE
            ),
            Self::Scan {
                needed,
                max,
                writers,
                schedules,
            } => write!(
                f,
                "{}: the due listing must read {needed} due schedule rows (2 x {writers} job writers x ({schedules} schedules + 1)) to never miss a tenant, above its maximum of {max}: lower ZN_JOBS_WRITERS or raise ZN_JOBS_DUE_SCAN_MAX (at most 10000)",
                code::SCAN
            ),
            Self::TimedOut(d) => write!(
                f,
                "{}: a step of the tenant's job visit did not finish within {} ms",
                code::VISIT_TIMED_OUT,
                d.as_millis()
            ),
            Self::Spread(d) => write!(
                f,
                "{}: the spread of schedule firings must be at most {} s, not {} s",
                code::SPREAD,
                crate::schedule::MAX_SPREAD.as_secs(),
                d.as_secs()
            ),
            Self::Poll {
                setting,
                value,
                min,
                max,
            } => write!(
                f,
                "{}: {setting} must be between {min} and {max}, not {value}",
                code::POLL
            ),
            Self::Misuse(e) => write!(f, "{}: {e}", code::EFFECT_MISUSE),
            Self::Effects {
                setting,
                value,
                min,
                max,
            } => write!(
                f,
                "{}: {setting} must be between {min} and {max}, not {value}",
                code::EFFECTS
            ),
            Self::HostOnly(kind) => write!(
                f,
                "{}: kind {kind:?} carries its caller and is enqueued by the host only",
                code::HOST_ONLY
            ),
            Self::Payload { bytes, max } => write!(
                f,
                "{}: the job's payload is {bytes} bytes, over the limit of {max} (ZN_JOBS_PAYLOAD_BYTES)",
                code::PAYLOAD
            ),
            Self::Key { chars, max } => write!(
                f,
                "{}: the job's idempotency key is {chars} characters, over the limit of {max}",
                code::KEY
            ),
            Self::PayloadLimit { set, asked } => write!(
                f,
                "{}: a job payload limit of {set} bytes is already in force in this process, so {asked} is refused",
                code::PAYLOAD_SET
            ),
            Self::DepthTimedOut(d) => write!(
                f,
                "{}: the job queue depth was not read within {} ms; the last counts stay",
                code::DEPTH_TIMED_OUT,
                d.as_millis()
            ),
            Self::UnparkPages(n) => write!(
                f,
                "{}: ZN_JOBS_UNPARK_PAGES must be between 1 and {}, not {n}",
                code::UNPARK_PAGES,
                crate::park::MAX_UNPARK_PAGES
            ),
            Self::UnparkPass(d) => write!(
                f,
                "{}: ZN_JOBS_UNPARK_PASS_S must be whole seconds between 1 and {}, not {}",
                code::UNPARK_PASS,
                crate::park::MAX_UNPARK_PASS.as_secs(),
                if d.subsec_nanos() == 0 {
                    format!("{} s", d.as_secs())
                } else {
                    format!("{} ms", d.as_millis())
                }
            ),
        }
    }
}

impl std::error::Error for JobsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(e) => Some(e),
            Self::Names(_)
            | Self::Principal(_)
            | Self::Share { .. }
            | Self::Spread(_)
            | Self::TimedOut(_)
            | Self::Scan { .. }
            | Self::Poll { .. }
            | Self::Misuse(_)
            | Self::Effects { .. }
            | Self::HostOnly(_)
            | Self::DepthTimedOut(_)
            | Self::Payload { .. }
            | Self::Key { .. }
            | Self::PayloadLimit { .. }
            | Self::UnparkPages(_)
            | Self::UnparkPass(_) => None,
        }
    }
}

impl JobsError {
    /// The error's stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Database(_) | Self::Names(_) => code::DATABASE,
            Self::Principal(_) => code::PRINCIPAL,
            Self::Share { .. } => code::SHARE,
            Self::Spread(_) => code::SPREAD,
            Self::TimedOut(_) => code::VISIT_TIMED_OUT,
            Self::Scan { .. } => code::SCAN,
            Self::Poll { .. } => code::POLL,
            Self::Misuse(_) => code::EFFECT_MISUSE,
            Self::Effects { .. } => code::EFFECTS,
            Self::HostOnly(_) => code::HOST_ONLY,
            Self::DepthTimedOut(_) => code::DEPTH_TIMED_OUT,
            Self::Payload { .. } => code::PAYLOAD,
            Self::Key { .. } => code::KEY,
            Self::PayloadLimit { .. } => code::PAYLOAD_SET,
            Self::UnparkPages(_) => code::UNPARK_PAGES,
            Self::UnparkPass(_) => code::UNPARK_PASS,
        }
    }
}

impl From<DbError> for JobsError {
    fn from(e: DbError) -> Self {
        Self::Database(e)
    }
}

impl From<IdentError> for JobsError {
    fn from(e: IdentError) -> Self {
        Self::Names(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_carry_their_code_and_source() {
        let db = JobsError::from(DbError::Connect("down".into()));
        assert!(db.to_string().starts_with("ZN-J701: "), "{db}");
        assert!(std::error::Error::source(&db).is_some());
        let names = JobsError::from(zn_sql::Ident::new("").err().unwrap_or_else(|| {
            panic!("an empty name is invalid");
        }));
        assert!(names.to_string().starts_with("ZN-J701: "), "{names}");
        assert!(std::error::Error::source(&names).is_none());
        let principal = JobsError::Principal("x".into());
        assert_eq!(principal.to_string(), "ZN-J707: x");
        assert!(std::error::Error::source(&principal).is_none());
        let share = JobsError::Share {
            per_tenant: 3,
            pool: 2,
        };
        assert!(share.to_string().starts_with("ZN-J708: "), "{share}");
        assert!(
            share
                .to_string()
                .ends_with("of 2 connections per tenant, not 3")
        );
        let spread = JobsError::Spread(std::time::Duration::from_secs(86_401));
        assert_eq!(
            spread.to_string(),
            "ZN-J719: the spread of schedule firings must be at most 86400 s, not 86401 s"
        );
        assert!(std::error::Error::source(&spread).is_none());
        let timed_out = JobsError::TimedOut(std::time::Duration::from_millis(300));
        assert_eq!(
            timed_out.to_string(),
            "ZN-J709: a step of the tenant's job visit did not finish within 300 ms"
        );
        assert_eq!(
            [&db, &names, &principal, &share, &spread, &timed_out].map(JobsError::code),
            [
                "ZN-J701", "ZN-J701", "ZN-J707", "ZN-J708", "ZN-J719", "ZN-J709"
            ]
        );
    }

    #[test]
    fn effect_errors_carry_their_codes() {
        let misuse = JobsError::Misuse("x".into());
        let effects = JobsError::Effects {
            setting: "ZN_JOBS_EFFECTS",
            value: 0,
            min: 1,
            max: 4096,
        };
        let host = JobsError::HostOnly("zn.mail.send".into());
        assert_eq!(misuse.to_string(), "ZN-J713: x");
        assert_eq!(
            effects.to_string(),
            "ZN-J715: ZN_JOBS_EFFECTS must be between 1 and 4096, not 0"
        );
        assert_eq!(
            host.to_string(),
            "ZN-J716: kind \"zn.mail.send\" carries its caller and is enqueued by the host only"
        );
        for e in [&misuse, &effects, &host] {
            assert!(std::error::Error::source(e).is_none());
        }
        assert_eq!(
            [&misuse, &effects, &host].map(JobsError::code),
            ["ZN-J713", "ZN-J715", "ZN-J716"]
        );
    }

    #[test]
    fn a_depth_read_past_its_deadline_carries_its_code() {
        let e = JobsError::DepthTimedOut(std::time::Duration::from_millis(3000));
        assert_eq!(
            e.to_string(),
            "ZN-J711: the job queue depth was not read within 3000 ms; the last counts stay"
        );
        assert_eq!(e.code(), "ZN-J711");
        assert!(std::error::Error::source(&e).is_none());
    }

    #[test]
    fn the_unpark_settings_carry_their_codes() {
        let pages = JobsError::UnparkPages(0);
        assert_eq!(
            pages.to_string(),
            "ZN-J747: ZN_JOBS_UNPARK_PAGES must be between 1 and 10000, not 0"
        );
        assert_eq!(pages.code(), "ZN-J747");
        let pass = JobsError::UnparkPass(std::time::Duration::from_secs(86_401));
        assert_eq!(
            pass.to_string(),
            "ZN-J748: ZN_JOBS_UNPARK_PASS_S must be whole seconds between 1 and 86400, not 86401 s"
        );
        let part = JobsError::UnparkPass(std::time::Duration::from_millis(1500));
        assert!(part.to_string().ends_with("not 1500 ms"), "{part}");
        assert_eq!(pass.code(), "ZN-J748");
        assert!(std::error::Error::source(&pass).is_none());
        assert!(std::error::Error::source(&pages).is_none());
    }
}
