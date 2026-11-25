//! What runs a job: one handler per `kind`, registered by the process that owns the work (the server
//! registers module schedules and the framework sweep).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use zn_sql::Tx;

use crate::job::Job;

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
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retry(m) | Self::Never(m) => f.write_str(m),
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

/// The handlers of a worker, by kind.
#[derive(Clone, Default)]
pub struct Handlers(HashMap<String, Arc<dyn Handler>>);

impl Handlers {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `handler` for `kind`, replacing any earlier one.
    #[must_use]
    pub fn with(mut self, kind: impl Into<String>, handler: impl Handler) -> Self {
        self.0.insert(kind.into(), Arc::new(handler));
        self
    }

    #[must_use]
    pub fn get(&self, kind: &str) -> Option<Arc<dyn Handler>> {
        self.0.get(kind).cloned()
    }

    /// Every kind with a handler, sorted: what a worker leases.
    #[must_use]
    pub fn kinds(&self) -> Vec<String> {
        let mut kinds: Vec<String> = self.0.keys().cloned().collect();
        kinds.sort();
        kinds
    }
}

impl fmt::Debug for Handlers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut kinds: Vec<&String> = self.0.keys().collect();
        kinds.sort();
        f.debug_tuple("Handlers").field(&kinds).finish()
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
        let db = Failure::from(zn_sql::DbError::Connect("down".into()));
        assert!(matches!(db, Failure::Retry(m) if m.contains("down")));
    }
}
