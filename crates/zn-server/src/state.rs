//! What every handler shares: the request pool, the control connection, the installed registry and
//! the limits. Cheap to clone.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use zn_engine::registry::Registry;
use zn_sql::Db;
use zn_sql::control::Control;

use crate::tenant::TenantCache;

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    db: Db,
    control: Control,
    registry: Registry,
    tenants: TenantCache,
    /// Set once the pool was found unsafe ([`crate::startup::watch_sessions`]); never cleared.
    unsafe_pool: AtomicBool,
}

impl AppState {
    /// `tenant_cache` is how long a resolved host is trusted (zero turns the cache off).
    #[must_use]
    pub fn new(db: Db, control: Control, registry: Registry, tenant_cache: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                control,
                registry,
                tenants: TenantCache::new(tenant_cache),
                unsafe_pool: AtomicBool::new(false),
            }),
        }
    }

    /// The request pool, connected as the application role.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.inner.db
    }

    #[must_use]
    pub fn control(&self) -> &Control {
        &self.inner.control
    }

    #[must_use]
    pub fn registry(&self) -> &Registry {
        &self.inner.registry
    }

    #[must_use]
    pub fn tenants(&self) -> &TenantCache {
        &self.inner.tenants
    }

    /// Takes the process out of service: readiness answers `503` from now on.
    pub fn mark_unsafe(&self) {
        self.inner.unsafe_pool.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_unsafe(&self) -> bool {
        self.inner.unsafe_pool.load(Ordering::Relaxed)
    }
}
