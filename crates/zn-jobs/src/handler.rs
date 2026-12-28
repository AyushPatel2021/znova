//! What runs a job: one handler per `kind`, registered by the process that owns the work (the server
//! registers module schedules and the framework sweep).

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;
use zn_sql::{Db, DbError, Tx};

use crate::effect::{Effect, EffectKeyer, EffectKeys, OutcomeSink};
use crate::error::JobsError;
use crate::job::{FRAMEWORK_KINDS, Job, RunAs, refused};

/// The future a handler returns.
pub type Running<'a> = Pin<Box<dyn Future<Output = Result<(), Failure>> + Send + 'a>>;

/// Why a job did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Worth trying again (a busy engine, a lost connection): retried after a backoff while attempts
    /// remain.
    Retry(String),
    /// Can never succeed as it is (a bad payload, a principal who can no longer act): buried now.
    Never(String),
    /// Not a failure: the job must wait (a spent shared budget, #703), from a plain handler or an
    /// effect handler's claim. Its transaction rolls back and the job is `ready` again this long
    /// after the release's now (the database clock), the attempt its lease took given back and its
    /// last error kept, so waiting never spends the attempts. As [`Finish::Later`]: at least
    /// [`crate::MIN_LATER`] (a shorter wait is raised to it) and at most [`crate::MAX_LATER`]
    /// (`ZN-J713` otherwise, and the job is buried). The worker adds no jitter: jobs waiting on one
    /// budget should each jitter their wait. Since a wait gives the attempt back, attempts never end
    /// a job that keeps waiting: the handler holds its own deadline, from the payload or a domain
    /// record, and past it returns [`Failure::Never`]. From an effect handler's record (after its
    /// perform) a wait counts as [`Failure::Retry`]: the attempt is spent, so an effect is never
    /// repeated without bound.
    Later(Duration),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retry(m) | Self::Never(m) => f.write_str(m),
            Self::Later(wait) => write!(f, "waits {} s", wait.as_secs_f64()),
        }
    }
}

impl From<zn_sql::DbError> for Failure {
    /// A database error is worth a retry: it may be a lost connection or a serialization failure.
    fn from(e: zn_sql::DbError) -> Self {
        Self::Retry(e.to_string())
    }
}

/// Runs jobs of one kind. Everything it writes goes through `tx`, the transaction of the job's tenant
/// that also marks the job done, so the work commits exactly when the job does.
pub trait Handler: Send + Sync + 'static {
    fn run<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Running<'a>;
}

/// How a kind runs: in one transaction with its completion, as an effect in three phases, or page
/// by page inside one lease ([`crate::BulkHandler`]).
#[derive(Clone)]
pub(crate) enum Runs {
    Plain(Arc<dyn Handler>),
    Effect(Arc<dyn Effect>),
    Bulk(Arc<dyn crate::BulkHandler>, crate::Pace),
}

/// A registered kind: how it runs, whether it carries its caller (a `zn.*` kind run as the user
/// who caused it, the principal reloaded at run), and whether it is tenant work.
#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) runs: Runs,
    pub(crate) caller: bool,
    /// Marked at registration ([`Handlers::with_tenant_work`]): the kind runs module logic or starts
    /// it, so a tenant admitted for framework work only (held or suspended) never runs it.
    pub(crate) tenant_work: bool,
}

/// The handlers of a worker, by kind, and the host's principal reader for caller-carrying kinds.
#[derive(Clone, Default)]
pub struct Handlers {
    kinds: HashMap<String, Entry>,
    callers: Option<Arc<dyn Callers>>,
    /// The host's keyed digest of effect keys: effect kinds need one (`ZN-J713`).
    keys: Option<Arc<dyn EffectKeyer>>,
    /// The host's admission check, asked before every page of a bulk job: bulk kinds need one
    /// (`ZN-J713`, #898).
    admission: Option<Arc<dyn crate::Admission>>,
}

impl Handlers {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `handler` for `kind`, replacing any earlier one.
    #[must_use]
    pub fn with(self, kind: impl Into<String>, handler: impl Handler) -> Self {
        self.entry_for(kind, Runs::Plain(Arc::new(handler)), false)
    }

    /// The plain handler of `kind`; `None` for an effect kind or an unknown one.
    #[must_use]
    pub fn get(&self, kind: &str) -> Option<Arc<dyn Handler>> {
        match self.kinds.get(kind).map(|e| &e.runs) {
            Some(Runs::Plain(h)) => Some(h.clone()),
            _ => None,
        }
    }

    /// Every kind with a handler, sorted: what a worker leases.
    #[must_use]
    pub fn kinds(&self) -> Vec<String> {
        let mut kinds: Vec<String> = self.kinds.keys().cloned().collect();
        kinds.sort();
        kinds
    }
}

impl fmt::Debug for Handlers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut kinds: Vec<&String> = self.kinds.keys().collect();
        kinds.sort();
        f.debug_tuple("Handlers").field(&kinds).finish()
    }
}

// ── Effect jobs and caller-carrying kinds (mail M0-C1, docs/decisions.md 2.3 "Effect jobs") ──

/// The future of [`EffectHandler::claim`].
pub type Claiming<'a, C> = Pin<Box<dyn Future<Output = Result<C, Failure>> + Send + 'a>>;
/// The future of [`EffectHandler::perform`].
pub type Performing<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
/// The future of [`EffectHandler::record`].
pub type Recording<'a> = Pin<Box<dyn Future<Output = Result<Finish, Failure>> + Send + 'a>>;
/// The future of [`Callers::load`].
pub type Loading<'a> = Pin<Box<dyn Future<Output = Result<Option<Acting>, DbError>> + Send + 'a>>;

/// How an effect job ends once its outcomes are recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// Nothing is left to perform: the job is `done`.
    Done,
    /// Units are left (a rate limit, an open breaker, deferred recipients): the job is `ready` again
    /// this long after the record transaction's now (the database clock), and the attempt its lease
    /// took is given back. At least [`crate::MIN_LATER`] (a shorter wait is raised to it) and at
    /// most [`crate::MAX_LATER`] (`ZN-J713` otherwise); the handler's own give-up time bounds how
    /// often it waits.
    Later(Duration),
}

/// A job whose work is an external effect (an SMTP conversation, a webhook call, an AI request). It
/// runs in three phases so no transaction or connection is held while the effect happens:
///
/// 1. [`EffectHandler::claim`] in its own short transaction, committed before anything is performed:
///    it marks the units it takes with its own claim token and returns what to perform.
/// 2. [`EffectHandler::perform`] with no transaction open: it starts no new unit after
///    `soft_deadline` and pushes each finished unit's outcome into the sink at once, so a hard stop
///    (the lease's end, shutdown) still records every unit that finished.
/// 3. [`EffectHandler::record`] in a fresh short transaction that always runs, even after the lease
///    was lost: it writes the outcomes guarded by its claim tokens; the worker then finishes the job
///    guarded by the lease token.
///
/// Delivery is at least once: a crash or a failed record between perform and record runs the units
/// again while the job has attempts left, each with the same [`crate::EffectKeys`] key (from the
/// unit's own identity, never its position in a claim), which a handler passes to the receiver's own
/// deduplication. On the job's last attempt its claimed units stay with the handler, whose own claim
/// expiry hands them to a later claim. Per-handler types are erased by the worker (it stores a boxed object), so any
/// `Claim` and `Outcome` types work.
pub trait EffectHandler: Send + Sync + 'static {
    /// What the claim took: the units to perform and their claim token.
    type Claim: Send + Sync + 'static;
    /// One finished unit.
    type Outcome: Send + Sync + 'static;

    fn claim<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Claiming<'a, Self::Claim>;

    fn perform<'a>(
        &'a self,
        job: &'a Job,
        claim: &'a Self::Claim,
        keys: EffectKeys,
        soft_deadline: Instant,
        sink: &'a OutcomeSink<Self::Outcome>,
    ) -> Performing<'a>;

    /// May run more than once for one perform (a failed transaction is tried again), so it writes
    /// only what its claim tokens still guard.
    fn record<'a>(
        &'a self,
        job: &'a Job,
        claim: &'a Self::Claim,
        outcomes: &'a [Self::Outcome],
        tx: &'a Tx,
    ) -> Recording<'a>;
}

/// The principal a caller-carrying job runs as, loaded again when it runs by the host's
/// [`Callers`]: opaque to this crate, read back by the handler with [`Acting::get`].
#[derive(Clone)]
pub struct Acting(Arc<dyn Any + Send + Sync>);

impl Acting {
    #[must_use]
    pub fn new<T: Any + Send + Sync>(principal: T) -> Self {
        Self(Arc::new(principal))
    }

    /// The principal, when it is a `T`.
    #[must_use]
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

impl fmt::Debug for Acting {
    /// Never the principal itself: it may hold personal data.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Acting(..)")
    }
}

impl PartialEq for Acting {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The host's principal reader (the serving process's, which knows the principal declaration): a
/// caller-carrying job's user is loaded again before its handler runs, and one who can no longer act
/// (`None`: gone, inactive, no company) buries the job with `ZN-J717`.
pub trait Callers: Send + Sync + 'static {
    fn load<'a>(&'a self, db: &'a Db, tenant: TenantId, user: i64) -> Loading<'a>;
}

impl Handlers {
    fn entry_for(mut self, kind: impl Into<String>, runs: Runs, caller: bool) -> Self {
        self.kinds.insert(
            kind.into(),
            Entry {
                runs,
                caller,
                tenant_work: false,
            },
        );
        self
    }

    /// Registers the effect handler `handler` for `kind`, replacing any earlier one.
    #[must_use]
    pub fn with_effect(self, kind: impl Into<String>, handler: impl EffectHandler) -> Self {
        self.entry_for(kind, Runs::Effect(Arc::new(handler)), false)
    }

    /// Registers `handler` for the caller-carrying framework kind `kind` (`zn.*`, run as the user who
    /// caused it; the host enqueues it with [`crate::enqueue_caller`]).
    #[must_use]
    pub fn with_caller(self, kind: impl Into<String>, handler: impl Handler) -> Self {
        self.entry_for(kind, Runs::Plain(Arc::new(handler)), true)
    }

    /// [`Handlers::with_caller`] for an effect handler.
    #[must_use]
    pub fn with_caller_effect(self, kind: impl Into<String>, handler: impl EffectHandler) -> Self {
        self.entry_for(kind, Runs::Effect(Arc::new(handler)), true)
    }

    /// The host's principal reader, which caller-carrying kinds need.
    #[must_use]
    pub fn with_callers(mut self, callers: impl Callers) -> Self {
        self.callers = Some(Arc::new(callers));
        self
    }

    /// The effect kinds, sorted.
    #[must_use]
    pub fn effect_kinds(&self) -> Vec<String> {
        self.sorted(|e| matches!(e.runs, Runs::Effect(_)))
    }

    /// The caller-carrying kinds, sorted.
    #[must_use]
    pub fn caller_kinds(&self) -> Vec<String> {
        self.sorted(|e| e.caller)
    }

    fn sorted(&self, keep: impl Fn(&Entry) -> bool) -> Vec<String> {
        let mut kinds: Vec<String> = self
            .kinds
            .iter()
            .filter(|(_, e)| keep(e))
            .map(|(k, _)| k.clone())
            .collect();
        kinds.sort();
        kinds
    }

    pub(crate) fn entry(&self, kind: &str) -> Option<&Entry> {
        self.kinds.get(kind)
    }

    pub(crate) fn callers(&self) -> Option<&Arc<dyn Callers>> {
        self.callers.as_ref()
    }

    /// `ZN-J713` when a caller-carrying kind is not a framework kind (`zn.*`), or there is one and no
    /// principal reader.
    pub(crate) fn check(&self) -> Result<(), JobsError> {
        let callers = self.caller_kinds();
        if let Some(kind) = callers.iter().find(|k| !k.starts_with(FRAMEWORK_KINDS)) {
            return Err(JobsError::Misuse(format!(
                "the caller-carrying kind {kind:?} is not a framework kind ({FRAMEWORK_KINDS}*)"
            )));
        }
        if !callers.is_empty() && self.callers.is_none() {
            return Err(JobsError::Misuse(
                "caller-carrying kinds need the host's principal reader (Handlers::with_callers)"
                    .to_owned(),
            ));
        }
        if !self.effect_kinds().is_empty() && self.keys.is_none() {
            return Err(JobsError::Misuse(
                "effect kinds need the host's key source (Handlers::with_effect_keys)".to_owned(),
            ));
        }
        self.check_bulk()
    }

    /// The host's keyed digest of effect keys ([`crate::EffectKeys`]): the server's is HMAC-SHA256
    /// under a key derived from the master key (`zn_secret::MasterKey::keyed`). Effect kinds need
    /// one: [`crate::Worker::new`] refuses them without it (`ZN-J713`).
    #[must_use]
    pub fn with_effect_keys(mut self, keyer: impl EffectKeyer) -> Self {
        self.keys = Some(Arc::new(keyer));
        self
    }

    pub(crate) fn effect_keys(&self) -> Option<&Arc<dyn EffectKeyer>> {
        self.keys.as_ref()
    }
}

// ── Tenant work and framework upkeep (docs/decisions.md 2.3 "Admission") ──

impl Handlers {
    /// Registers `handler` for `kind` as tenant work, replacing any earlier one: a kind that runs
    /// module logic or starts it (a module schedule, a purge of module records). A tenant admitted
    /// for framework work only never runs it, whatever its name.
    #[must_use]
    pub fn with_tenant_work(mut self, kind: impl Into<String>, handler: impl Handler) -> Self {
        self.kinds.insert(
            kind.into(),
            Entry {
                runs: Runs::Plain(Arc::new(handler)),
                caller: false,
                tenant_work: true,
            },
        );
        self
    }

    /// The kinds registered as tenant work, sorted.
    #[must_use]
    pub fn tenant_work_kinds(&self) -> Vec<String> {
        self.sorted(|e| e.tenant_work)
    }
}

impl Entry {
    /// Whether the kind is framework upkeep, all a tenant admitted for framework work only runs:
    /// a plain kind run as the framework, marked neither tenant work nor caller-carrying. Every
    /// effect kind and every principal-carrying kind is tenant work by its shape.
    pub(crate) fn upkeep(&self) -> bool {
        matches!(self.runs, Runs::Plain(_)) && !self.caller && !self.tenant_work
    }
}

// ── whether a job's principal fits its kind | requeue of a dead job (#660) ──

impl Handlers {
    /// Whether a job of `kind` may run as `run_as` under these handlers, and why not (`ZN-J707`'s
    /// reason, without the code): a caller-carrying kind runs as a user and nothing else, every other
    /// kind as [`crate::mismatch`] says. The one check: the worker's burial and the requeue
    /// (docs/decisions.md 2.3 "Requeue of a dead job") both call it.
    ///
    /// # Errors
    /// The reason the principal does not fit the kind.
    pub fn fits(&self, kind: &str, run_as: &RunAs) -> Result<(), String> {
        let caller = self.entry(kind).is_some_and(|e| e.caller);
        refused(kind, run_as, caller).map_or(Ok(()), Err)
    }
}

// ── bulk jobs: page by page inside one lease (docs/decisions.md 2.3 "Bulk jobs", #833 step 5a) ──

impl Handlers {
    /// Registers the bulk handler `handler` for `kind` as tenant work, replacing any earlier one:
    /// its pages commit one by one inside one lease, paced by `pace` ([`crate::BulkHandler`]). A
    /// tenant admitted for framework work only never runs it.
    #[must_use]
    pub fn with_bulk(
        mut self,
        kind: impl Into<String>,
        handler: impl crate::BulkHandler,
        pace: crate::Pace,
    ) -> Self {
        self.kinds.insert(
            kind.into(),
            Entry {
                runs: Runs::Bulk(Arc::new(handler), pace),
                caller: false,
                tenant_work: true,
            },
        );
        self
    }

    /// The host's admission check ([`crate::Admission`]), asked again before every page of a bulk
    /// job, as an import's is between pages: bulk kinds need one ([`crate::Worker::new`] refuses
    /// them without it, `ZN-J713`).
    #[must_use]
    pub fn with_admission(mut self, admission: impl crate::Admission) -> Self {
        self.admission = Some(Arc::new(admission));
        self
    }

    pub(crate) fn admission(&self) -> Option<&Arc<dyn crate::Admission>> {
        self.admission.as_ref()
    }

    /// `ZN-J713` when there is a bulk kind and no admission check, or a bulk kind's pace is outside
    /// its range ([`crate::Pace::check`]).
    fn check_bulk(&self) -> Result<(), JobsError> {
        let mut bulk: Vec<(&String, &crate::Pace)> = self
            .kinds
            .iter()
            .filter_map(|(kind, e)| match &e.runs {
                Runs::Bulk(_, pace) => Some((kind, pace)),
                _ => None,
            })
            .collect();
        bulk.sort_by_key(|(kind, _)| *kind);
        if !bulk.is_empty() && self.admission.is_none() {
            return Err(JobsError::Misuse(
                "bulk kinds need the host's admission check (Handlers::with_admission)".to_owned(),
            ));
        }
        for (kind, pace) in bulk {
            pace.check()
                .map_err(|why| JobsError::Misuse(format!("the bulk kind {kind:?}: {why}")))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;

    impl Handler for Nothing {
        fn run<'a>(&'a self, _job: &'a Job, _tx: &'a Tx) -> Running<'a> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn handlers_are_found_by_kind() {
        let h = Handlers::new().with("b", Nothing).with("a", Nothing);
        assert!(h.get("a").is_some() && h.get("c").is_none());
        assert_eq!(h.kinds(), ["a", "b"]);
        assert_eq!(format!("{h:?}"), "Handlers([\"a\", \"b\"])");
        assert_eq!(Failure::Retry("busy".into()).to_string(), "busy");
        assert_eq!(Failure::Never("bad".into()).to_string(), "bad");
        assert_eq!(
            Failure::Later(Duration::from_millis(1500)).to_string(),
            "waits 1.5 s"
        );
        let db = Failure::from(zn_sql::DbError::Connect("down".into()));
        assert!(matches!(db, Failure::Retry(m) if m.contains("down")));
    }

    struct Effectful;

    impl EffectHandler for Effectful {
        type Claim = ();
        type Outcome = ();

        fn claim<'a>(&'a self, _job: &'a Job, _tx: &'a Tx) -> Claiming<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn perform<'a>(
            &'a self,
            _job: &'a Job,
            _claim: &'a (),
            _keys: EffectKeys,
            _soft_deadline: Instant,
            _sink: &'a OutcomeSink<()>,
        ) -> Performing<'a> {
            Box::pin(async {})
        }

        fn record<'a>(
            &'a self,
            _job: &'a Job,
            _claim: &'a (),
            _outcomes: &'a [()],
            _tx: &'a Tx,
        ) -> Recording<'a> {
            Box::pin(async { Ok(Finish::Done) })
        }
    }

    struct NoOne;

    impl Callers for NoOne {
        fn load<'a>(&'a self, _db: &'a Db, _tenant: TenantId, _user: i64) -> Loading<'a> {
            Box::pin(async { Ok(None) })
        }
    }

    #[test]
    fn effect_and_caller_kinds_are_registered_apart() {
        let h = Handlers::new()
            .with("plain", Nothing)
            .with_effect("send", Effectful)
            .with_caller("zn.compose", Nothing)
            .with_caller_effect("zn.send", Effectful);
        assert_eq!(h.kinds(), ["plain", "send", "zn.compose", "zn.send"]);
        assert_eq!(h.effect_kinds(), ["send", "zn.send"]);
        assert_eq!(h.caller_kinds(), ["zn.compose", "zn.send"]);
        assert!(h.get("plain").is_some() && h.get("send").is_none());
        assert!(h.get("zn.compose").is_some());
        assert!(h.entry("zn.send").is_some_and(|e| e.caller));
        assert!(h.entry("send").is_some_and(|e| !e.caller));
        assert!(h.entry("other").is_none());
        // A caller-carrying kind needs the principal reader.
        let refused = h.check().map_err(|e| e.to_string());
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-J713: ") && e.contains("with_callers")),
            "{refused:?}"
        );
        let h = h.with_callers(NoOne);
        assert!(h.callers().is_some());
        // ... and effect kinds the host's key source.
        let keyless = h.check().map_err(|e| e.to_string());
        assert!(
            keyless
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-J713: ") && e.contains("with_effect_keys")),
            "{keyless:?}"
        );
        assert!(h.effect_keys().is_none());
        let h = h.with_effect_keys(|_: &[u8]| [9; 32]);
        assert!(h.effect_keys().is_some_and(|k| k.digest(b"m") == [9; 32]));
        assert_eq!(h.check(), Ok(()));
        // ... and must be a framework kind.
        let outside = Handlers::new()
            .with_caller("sales:send", Nothing)
            .with_callers(NoOne)
            .check()
            .map_err(|e| e.to_string());
        assert!(
            outside
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-J713: ") && e.contains("sales:send")),
            "{outside:?}"
        );
        assert_eq!(Handlers::new().with("a", Nothing).check(), Ok(()));
        // Re-registering replaces: the kind is plain again.
        let again = Handlers::new()
            .with_effect("k", Effectful)
            .with("k", Nothing);
        assert!(again.effect_kinds().is_empty() && again.get("k").is_some());
    }

    #[test]
    fn an_acting_principal_is_opaque_and_typed() {
        let a = Acting::new(42_i64);
        assert_eq!(a.get::<i64>(), Some(&42));
        assert_eq!(a.get::<String>(), None);
        assert_eq!(format!("{a:?}"), "Acting(..)");
        assert_eq!(a, a.clone());
        assert_ne!(a, Acting::new(42_i64));
        assert_eq!(
            Finish::Later(Duration::from_secs(3)),
            Finish::Later(Duration::from_secs(3))
        );
        assert_ne!(Finish::Done, Finish::Later(Duration::ZERO));
    }

    #[test]
    fn only_a_plain_kind_run_as_the_framework_and_not_marked_is_upkeep() {
        let h = Handlers::new()
            .with("zn.sweep", Nothing)
            .with_tenant_work("zn.purge", Nothing)
            .with_caller("zn.compose", Nothing)
            .with_effect("zn.send", Effectful)
            .with_caller_effect("zn.mail", Effectful);
        assert_eq!(h.tenant_work_kinds(), ["zn.purge"]);
        let upkeep: Vec<String> = h
            .kinds()
            .into_iter()
            .filter(|k| h.entry(k).is_some_and(Entry::upkeep))
            .collect();
        assert_eq!(upkeep, ["zn.sweep"]);
        // A tenant-work kind runs plain, and registering it again plain drops the mark.
        assert!(h.get("zn.purge").is_some());
        let again = h.with("zn.purge", Nothing);
        assert_eq!(again.tenant_work_kinds(), [] as [String; 0]);
        assert!(again.entry("zn.purge").is_some_and(Entry::upkeep));
    }

    #[test]
    fn a_principal_fits_its_kind_as_the_worker_judges_it() {
        let h = Handlers::new()
            .with("sales:sync", Nothing)
            .with_caller("zn.compose", Nothing);
        let role = RunAs::Role("sales:manager".into());
        assert_eq!(h.fits("sales:sync", &role), Ok(()));
        assert!(h.fits("sales:sync", &RunAs::User(3)).is_err());
        assert!(h.fits("sales:sync", &RunAs::Framework).is_err());
        assert_eq!(h.fits("zn.compose", &RunAs::User(3)), Ok(()));
        assert!(h.fits("zn.compose", &RunAs::Framework).is_err());
        // A kind no handler runs is judged by its name alone, as the worker's burial judges it.
        assert_eq!(h.fits("zn.other", &RunAs::Framework), Ok(()));
        assert!(h.fits("zn.other", &RunAs::User(3)).is_err());
    }

    struct Paged;

    impl crate::BulkHandler for Paged {
        fn page<'a>(&'a self, _job: &'a Job, _tx: &'a Tx) -> crate::Paging<'a> {
            Box::pin(async { Ok(crate::Step::Done) })
        }
    }

    #[test]
    fn bulk_kinds_need_an_admission_check_and_a_pace_in_range() {
        let misuse = |h: &Handlers| h.check().map_err(|e| e.to_string());
        let h = Handlers::new().with_bulk("zn.walk", Paged, crate::Pace::default());
        assert!(h.admission().is_none());
        let refused = misuse(&h);
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-J713: ") && e.contains("with_admission")),
            "{refused:?}"
        );
        let h = h.with_admission(|_| crate::Admit::All);
        assert!(
            h.admission()
                .is_some_and(|a| a.admit(TenantId(1)) == crate::Admit::All)
        );
        assert_eq!(h.check(), Ok(()));
        // The pace at its edges, and one past each.
        let paced = |run, pause| {
            Handlers::new()
                .with_bulk("zn.walk", Paged, crate::Pace::new(run, pause))
                .with_admission(|_| crate::Admit::All)
        };
        let ms = Duration::from_millis;
        assert_eq!(paced(crate::MIN_BULK_RUN, Duration::ZERO).check(), Ok(()));
        assert_eq!(
            paced(crate::MAX_BULK_RUN, crate::MAX_BULK_PAUSE).check(),
            Ok(())
        );
        for (run, pause, setting) in [
            (
                crate::MIN_BULK_RUN.saturating_sub(ms(1)),
                Duration::ZERO,
                "ZN_BULK_RUN_S",
            ),
            (crate::MAX_BULK_RUN + ms(1), Duration::ZERO, "ZN_BULK_RUN_S"),
            (
                crate::BULK_RUN,
                crate::MAX_BULK_PAUSE + ms(1),
                "ZN_BULK_PAUSE_MS",
            ),
        ] {
            let out = misuse(&paced(run, pause));
            assert!(
                out.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-J713: the bulk kind \"zn.walk\": ")
                        && e.contains(setting)),
                "{out:?}"
            );
        }
        // An admission check alone, with no bulk kind, is fine.
        assert_eq!(
            Handlers::new()
                .with_admission(|_| crate::Admit::All)
                .check(),
            Ok(())
        );
    }
}
