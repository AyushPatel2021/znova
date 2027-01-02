//! What every handler shares: the request pool, the control connection, the installed registry, the
//! module logic and the limits. Cheap to clone.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use zn_auth::{AuthError, PrincipalSource};
use zn_engine::registry::Registry;
use zn_logic::{Plan, Runtime};
use zn_sql::Db;
use zn_sql::control::Control;
use zn_sql::query::TenantId;

use crate::admission::Holds;
use crate::holds::{HoldStats, Watch};
use crate::inflight::InFlight;
use crate::proxy::{ProxyCounts, ProxyStats, TrustedProxies};
use crate::records::{Idempotency, KeyMeter, Reads, RunMeter, SequenceMeter};
use crate::tenant::TenantCache;
use crate::zones::Zones;

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    db: Db,
    control: Control,
    registry: Registry,
    tenants: TenantCache,
    zones: Zones,
    /// What logic runs when records change.
    plan: Plan,
    runtime: Arc<Runtime>,
    /// Sets passwords; the sign-in machinery, once it exists ([`AppState::set_passwords`]).
    passwords: OnceLock<Arc<dyn Passwords>>,
    /// Set once the pool was found unsafe ([`crate::startup::watch_sessions`]); never cleared.
    unsafe_pool: AtomicBool,
    /// The tenants held after their data could not be moved ([`crate::admission`]); swapped whole.
    holds: RwLock<Arc<Holds>>,
    /// The operator's read settings ([`AppState::set_reads`]); the defaults until set.
    reads: OnceLock<Reads>,
    /// The operator's request key settings ([`AppState::set_idempotency`]); the defaults until set.
    idempotency: OnceLock<Idempotency>,
    /// What keyed writes did, per tenant and route (rule 20).
    key_meter: KeyMeter,
    /// The request slots per tenant ([`AppState::set_in_flight`]); none until set.
    in_flight: OnceLock<InFlight>,
    /// The refreshes of `holds` ([`crate::holds`]): counts, failures in a row, the view's age.
    hold_watch: Watch,
    /// The partition headroom ([`crate::partitions`]).
    headroom: crate::partitions::Headroom,
    /// The master key as the start's key check found it ([`AppState::set_keys`]); none until set.
    keys: OnceLock<zn_secret::Keys>,
    /// The peers whose forwarding header names the client ([`AppState::set_trusted_proxies`]); none
    /// until set.
    trusted_proxies: OnceLock<TrustedProxies>,
    /// How the requests' client addresses were found ([`crate::proxy`]).
    proxy_counts: ProxyCounts,
    /// The suspended tenants ([`crate::suspended`]); swapped whole, empty until the start's read.
    suspended: RwLock<Arc<crate::suspended::Suspended>>,
    /// The reads of `suspended`: counts, failures in a row, the view's age.
    suspended_watch: Watch,
    /// The readiness verdict shared by every probe ([`crate::health`]).
    ready: crate::health::Ready,
    /// What the write path's runs did (rule 20; decisions 2.3 "Writes in runs").
    run_meter: RunMeter,
    /// The columns install runs made nullable ([`crate::relaxed`]); swapped whole, no view until
    /// the start's read.
    relaxed: RwLock<Arc<crate::relaxed::Relaxed>>,
    /// The reads of the relaxed columns ([`crate::relaxed::refresh`]).
    relaxed_watch: Watch,
    /// The continued pages over a required field, by the statement they sent.
    relaxed_pages: crate::relaxed::Pages,
    /// The filestore ([`AppState::set_files`]); none until set, and none without `ZN_FILES_STORE`.
    files: OnceLock<Arc<zn_files::Files>>,
    /// The audit body limit of the record writes' records ([`AppState::set_audit_body`]); the
    /// default until set.
    audit_body: OnceLock<zn_sql::audit::BodyLimit>,
    /// The write allowances per principal ([`AppState::set_writes`]); the defaults until set.
    writes: OnceLock<crate::writes::Writes>,
    /// The rows a delete's walk reads per page ([`AppState::set_cascade_inline`]); the default
    /// until set.
    cascade_inline: OnceLock<u32>,
    /// The due ids per settle page ([`AppState::set_recompute_page`]); the default until set.
    recompute_page: OnceLock<u32>,
    /// Notified after each read of the suspended tenants that succeeded
    /// ([`AppState::suspended_read`], #753).
    suspended_read: tokio::sync::Notify,
    /// How long a job page a delete job's reliance refused keeps waiting
    /// ([`AppState::set_relied_give_up`], #833); the default until set.
    relied_give_up: OnceLock<std::time::Duration>,
    /// What the sequence draws gave and refused (rule 20; decisions 7.17 part 7, #557).
    sequence_meter: SequenceMeter,
    /// The live delete jobs one tenant may hold ([`AppState::set_cascade_live_jobs`], #833 step
    /// 5b); the default until set.
    cascade_live_jobs: OnceLock<u32>,
    /// The revivals of an ended delete job's dead queue job ([`AppState::set_cascade_revivals`],
    /// #934); the default until set.
    cascade_revivals: OnceLock<u32>,
    /// The schema the planner creates module tables in, read by the role check at start
    /// ([`AppState::set_cascade_schema`]); a delete job's edge gate names it.
    cascade_schema: OnceLock<String>,
    /// The references of the bridges that wait ([`AppState::set_held_keys`]); a delete job relies on
    /// them like on the registry's.
    held_keys: OnceLock<Vec<zn_schema::HeldKey>>,
    /// How a bulk job's run is paced ([`AppState::set_bulk_pace`], `ZN_BULK_RUN_S`,
    /// `ZN_BULK_PAUSE_MS`).
    bulk_pace: OnceLock<zn_jobs::Pace>,
    /// What the delete jobs did, for the metrics.
    cascade_jobs: crate::cascade::job::Counters,
    /// The process's one outbound HTTP client ([`AppState::set_egress`], built from `ZN_EGRESS_*`
    /// at start); none until set.
    egress: OnceLock<zn_egress::Egress>,
}

impl AppState {
    /// `tenant_cache` is how long a resolved host is trusted (zero turns the cache off); `holds` are
    /// the held tenants startup found ([`crate::admission`]). No module logic runs: see
    /// [`AppState::with_logic`].
    #[must_use]
    pub fn new(
        db: Db,
        control: Control,
        registry: Registry,
        tenant_cache: Duration,
        holds: Holds,
    ) -> Self {
        Self::with_logic(
            db,
            control,
            registry,
            tenant_cache,
            Arc::new(Runtime::empty()),
            holds,
        )
    }

    /// [`AppState::new`] with the modules' logic compiled in `runtime`.
    #[must_use]
    pub fn with_logic(
        db: Db,
        control: Control,
        registry: Registry,
        tenant_cache: Duration,
        runtime: Arc<Runtime>,
        holds: Holds,
    ) -> Self {
        let plan = Plan::new(&registry);
        Self {
            inner: Arc::new(Inner {
                db,
                control,
                registry,
                tenants: TenantCache::new(tenant_cache),
                zones: Zones::new(),
                plan,
                runtime,
                passwords: OnceLock::new(),
                unsafe_pool: AtomicBool::new(false),
                holds: RwLock::new(Arc::new(holds)),
                reads: OnceLock::new(),
                idempotency: OnceLock::new(),
                key_meter: KeyMeter::default(),
                in_flight: OnceLock::new(),
                hold_watch: Watch::new(),
                headroom: crate::partitions::Headroom::default(),
                keys: OnceLock::new(),
                trusted_proxies: OnceLock::new(),
                proxy_counts: ProxyCounts::default(),
                suspended: RwLock::new(Arc::new(crate::suspended::Suspended::none())),
                suspended_watch: Watch::new(),
                ready: crate::health::Ready::default(),
                run_meter: RunMeter::default(),
                relaxed: RwLock::new(Arc::new(crate::relaxed::Relaxed::none())),
                relaxed_watch: Watch::new(),
                relaxed_pages: crate::relaxed::Pages::default(),
                files: OnceLock::new(),
                audit_body: OnceLock::new(),
                writes: OnceLock::new(),
                cascade_inline: OnceLock::new(),
                recompute_page: OnceLock::new(),
                suspended_read: tokio::sync::Notify::new(),
                relied_give_up: OnceLock::new(),
                sequence_meter: SequenceMeter::default(),
                cascade_live_jobs: OnceLock::new(),
                cascade_revivals: OnceLock::new(),
                cascade_schema: OnceLock::new(),
                held_keys: OnceLock::new(),
                bulk_pace: OnceLock::new(),
                cascade_jobs: crate::cascade::job::Counters::default(),
                egress: OnceLock::new(),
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

    /// Users' time zones and their offsets.
    #[must_use]
    pub fn zones(&self) -> &Zones {
        &self.inner.zones
    }

    /// What logic runs when records change.
    #[must_use]
    pub fn plan(&self) -> &Plan {
        &self.inner.plan
    }

    /// The modules' compiled logic.
    #[must_use]
    pub fn runtime(&self) -> &Arc<Runtime> {
        &self.inner.runtime
    }

    /// Plugs in the password setter; only the first one counts.
    pub fn set_passwords(&self, passwords: Arc<dyn Passwords>) {
        // A second call would replace a working setter with another; the first one stays.
        let _ = self.inner.passwords.set(passwords);
    }

    /// The password setter, once the sign-in machinery exists.
    #[must_use]
    pub fn passwords(&self) -> Option<&Arc<dyn Passwords>> {
        self.inner.passwords.get()
    }

    /// The held tenants now; channels ask [`crate::admission::tenant_admission`] instead.
    #[must_use]
    pub fn holds(&self) -> Arc<Holds> {
        Arc::clone(
            &self
                .inner
                .holds
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Swaps in `holds` (a refresh while serving); requests already admitted finish.
    pub fn replace_holds(&self, holds: Holds) {
        *self
            .inner
            .holds
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(holds);
    }

    /// After a committed write that touched `models` in `tenant`: when one of them is the principal,
    /// the role or the company model ([`AppState::touches_principals`]), the sign-in machinery drops
    /// the tenant's cached principals, so a user deactivated or given other roles or companies, or
    /// whose company or role was deleted with its links, is read again at their next request
    /// (docs/decisions.md 7.1 "Principal cache").
    pub fn principals_changed<'a>(&self, tenant: TenantId, models: impl Iterator<Item = &'a str>) {
        if self.touches_principals(models) {
            self.forget_principals(tenant);
        }
    }

    /// Whether a write that touched `models` may have changed a principal: one of them is the
    /// principal model, the role model or the company model (the target of the principal's
    /// companies, whose delete takes the user links along). A plain company rename counts too; it
    /// costs a re-read only.
    pub fn touches_principals<'a>(&self, mut models: impl Iterator<Item = &'a str>) -> bool {
        let registry = self.registry();
        let Some(p) = registry.principal() else {
            return false;
        };
        let company = registry
            .get(p.model)
            .and_then(|m| m.field(&p.companies))
            .and_then(|f| f.target);
        let watched = [Some(p.model), Some(p.role_model), company]
            .map(|m| m.and_then(|m| registry.get(m)).map(|m| m.id.as_str()));
        models.any(|m| watched.contains(&Some(m)))
    }

    /// Drops `tenant`'s cached principals in this process (no sign-in machinery: nothing).
    pub fn forget_principals(&self, tenant: TenantId) {
        if let Some(passwords) = self.passwords() {
            passwords.forget_principals(tenant);
        }
    }

    /// Sets the operator's read settings (page sizes, the inline company bound); only the first
    /// call counts, and it must come before the first request, which otherwise fixes the defaults
    /// (a later call is logged and ignored).
    pub fn set_reads(&self, reads: Reads) {
        if self.inner.reads.set(reads).is_err() {
            tracing::warn!("read settings were already fixed; the later ones are ignored");
        }
    }

    /// The operator's read settings ([`Reads::default`] unless [`AppState::set_reads`] came first).
    #[must_use]
    pub fn reads(&self) -> &Reads {
        self.inner.reads.get_or_init(Reads::default)
    }

    /// Sets the operator's request key settings; as [`AppState::set_reads`], only the first call
    /// counts and it must come before the first request.
    pub fn set_idempotency(&self, settings: Idempotency) {
        if self.inner.idempotency.set(settings).is_err() {
            tracing::warn!("request key settings were already fixed; the later ones are ignored");
        }
    }

    /// The operator's request key settings ([`Idempotency::default`] unless set first).
    #[must_use]
    pub fn idempotency(&self) -> &Idempotency {
        self.inner.idempotency.get_or_init(Idempotency::default)
    }

    /// What keyed writes did since start, per route ([`KeyMeter`], rule 20).
    #[must_use]
    pub fn key_meter(&self) -> &KeyMeter {
        &self.inner.key_meter
    }

    /// Sets the request slots per tenant ([`crate::inflight`]); only the first call counts (a later
    /// one is logged and ignored). Until set, nothing is capped: the server's start sets them, an
    /// in-process tool or a test that does not runs without.
    pub fn set_in_flight(&self, slots: InFlight) {
        if self.inner.in_flight.set(slots).is_err() {
            tracing::warn!("the request slots were already set; the later ones are ignored");
        }
    }

    /// The request slots, once set.
    #[must_use]
    pub fn in_flight(&self) -> Option<&InFlight> {
        self.inner.in_flight.get()
    }

    /// The refreshes of the held tenants ([`crate::holds::refresh`]).
    #[must_use]
    pub fn hold_watch(&self) -> &Watch {
        &self.inner.hold_watch
    }

    /// The held tenants now and their refreshes, for the operator listener (rule 20).
    #[must_use]
    pub fn hold_stats(&self) -> HoldStats {
        self.inner.hold_watch.counts(self.holds().len())
    }

    /// The partition headroom view ([`crate::partitions::refresh`]).
    #[must_use]
    pub fn headroom(&self) -> &crate::partitions::Headroom {
        &self.inner.headroom
    }

    /// The partition headroom per table and its reads, for the operator listener (rule 20).
    #[must_use]
    pub fn partition_stats(&self) -> crate::partitions::PartitionStats {
        self.inner.headroom.stats()
    }

    // ── Stored secrets (docs/decisions.md 7.6) ──

    /// Sets the master key the start checked; only the first call counts, before the first request.
    pub fn set_keys(&self, keys: zn_secret::Keys) {
        if self.inner.keys.set(keys).is_err() {
            tracing::warn!("the master key was already set; the later one is ignored");
        }
    }

    /// The master key as the start found it: absent until [`AppState::set_keys`], so every secret
    /// use is refused (`ZN-G840`) until the start's check ran.
    #[must_use]
    pub fn keys(&self) -> zn_secret::Keys {
        self.inner
            .keys
            .get()
            .cloned()
            .unwrap_or_else(zn_secret::Keys::absent)
    }

    /// Sets `ZN_TRUSTED_PROXIES` ([`crate::proxy`]); call it before the first request, which would
    /// otherwise fix the default (no proxy trusted). A second call is ignored with a warning.
    pub fn set_trusted_proxies(&self, proxies: TrustedProxies) {
        if self.inner.trusted_proxies.set(proxies).is_err() {
            tracing::warn!("the trusted proxies were already set; the later ones are ignored");
        }
    }

    /// The trusted proxies: none until set.
    #[must_use]
    pub fn trusted_proxies(&self) -> &TrustedProxies {
        self.inner
            .trusted_proxies
            .get_or_init(TrustedProxies::default)
    }

    /// The counters behind [`AppState::proxy_stats`].
    #[must_use]
    pub(crate) fn proxy_counts(&self) -> &ProxyCounts {
        &self.inner.proxy_counts
    }

    /// How the requests' client addresses were found, for the operator listener (rule 20).
    #[must_use]
    pub fn proxy_stats(&self) -> ProxyStats {
        self.inner.proxy_counts.snapshot()
    }

    // ── Suspended tenants and readiness (docs/decisions.md 7.1, 8) ──

    /// The suspended tenants now; channels ask [`crate::admission::tenant_admission`] instead.
    #[must_use]
    pub fn suspended(&self) -> Arc<crate::suspended::Suspended> {
        Arc::clone(
            &self
                .inner
                .suspended
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Swaps in `suspended` (the start's read or a refresh); requests already admitted finish.
    pub fn replace_suspended(&self, suspended: crate::suspended::Suspended) {
        *self
            .inner
            .suspended
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(suspended);
    }

    /// The reads of the suspended tenants ([`crate::suspended::refresh`]).
    #[must_use]
    pub fn suspended_watch(&self) -> &Watch {
        &self.inner.suspended_watch
    }

    /// The suspended tenants now and their reads, for the operator listener (rule 20).
    #[must_use]
    pub fn suspended_stats(&self) -> crate::suspended::SuspendedStats {
        let c = self.inner.suspended_watch.counts(self.suspended().len());
        crate::suspended::SuspendedStats {
            // The shared `Watch` names its view size `held` (it was the holds' first); here it is
            // the number of suspended tenants passed to `counts` above.
            suspended: c.held,
            refreshes: c.refreshes,
            failures: c.failures,
            failing: c.failing,
            age: c.age,
        }
    }

    /// The readiness verdict every probe shares ([`crate::health::ready`]).
    #[must_use]
    pub fn ready(&self) -> &crate::health::Ready {
        &self.inner.ready
    }

    /// What readiness probes did, for the operator listener (rule 20).
    #[must_use]
    pub fn ready_stats(&self) -> crate::health::ReadyStats {
        self.inner.ready.stats()
    }

    /// What the write path's runs did since start ([`RunMeter`], rule 20).
    #[must_use]
    pub fn run_meter(&self) -> &RunMeter {
        &self.inner.run_meter
    }

    /// The relaxed columns now ([`crate::relaxed`]): what a keyset page may trust, and until when.
    #[must_use]
    pub fn relaxed(&self) -> Arc<crate::relaxed::Relaxed> {
        self.inner
            .relaxed
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Swaps in `relaxed` (the start's read or a refresh); pages already planned finish on theirs.
    pub fn replace_relaxed(&self, relaxed: crate::relaxed::Relaxed) {
        *self
            .inner
            .relaxed
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(relaxed);
    }

    /// The reads of the relaxed columns ([`crate::relaxed::refresh`]).
    #[must_use]
    pub fn relaxed_watch(&self) -> &Watch {
        &self.inner.relaxed_watch
    }

    /// The continued pages over a required field, counted by the statement they sent.
    #[must_use]
    pub fn relaxed_pages(&self) -> &crate::relaxed::Pages {
        &self.inner.relaxed_pages
    }

    /// The relaxed columns now, their reads and the pages that read them, for the operator
    /// listener (rule 20).
    #[must_use]
    pub fn relaxed_stats(&self) -> crate::relaxed::RelaxedStats {
        let reads = self.inner.relaxed_watch.counts(0);
        crate::relaxed::RelaxedStats::of(self.relaxed().len(), reads, &self.inner.relaxed_pages)
    }

    // ── the filestore | docs/decisions.md 7.8 ──

    /// Sets the filestore ([`crate::files`]); call it before the first request. A second call is
    /// ignored with a warning.
    pub fn set_files(&self, files: zn_files::Files) {
        if self.inner.files.set(Arc::new(files)).is_err() {
            tracing::warn!("the filestore was already set; the later one is ignored");
        }
    }

    /// The filestore, when one is configured (else every files route answers `503 ZN-F230`).
    #[must_use]
    pub fn files(&self) -> Option<&zn_files::Files> {
        self.inner.files.get().map(Arc::as_ref)
    }

    /// The filestore, shared (to close its spool at stop after the state moved on).
    #[must_use]
    pub fn files_arc(&self) -> Option<Arc<zn_files::Files>> {
        self.inner.files.get().cloned()
    }

    // ── The record writes' audit records (docs/decisions.md 7.7, 7.17 part 5) ──

    /// Sets `ZN_AUDIT_BODY_BYTES` for the records the record writes append (`sequence.explicit`);
    /// as [`AppState::set_reads`], only the first call counts and it must come before the first
    /// request.
    pub fn set_audit_body(&self, limit: zn_sql::audit::BodyLimit) {
        if self.inner.audit_body.set(limit).is_err() {
            tracing::warn!("the audit body limit was already fixed; the later one is ignored");
        }
    }

    /// The audit body limit ([`zn_sql::audit::BodyLimit::DEFAULT`] unless set first).
    #[must_use]
    pub fn audit_body(&self) -> zn_sql::audit::BodyLimit {
        *self
            .inner
            .audit_body
            .get_or_init(zn_sql::audit::BodyLimit::default)
    }

    // ── Writes per principal (docs/decisions.md 8 "Writes per principal") ──

    /// Sets the write allowances (`ZN_WRITE*`); as [`AppState::set_reads`], only the first call
    /// counts and it must come before the first request.
    pub fn set_writes(&self, writes: crate::writes::Writes) {
        if self.inner.writes.set(writes).is_err() {
            tracing::warn!("the write allowances were already fixed; the later ones are ignored");
        }
    }

    /// The write allowances (the defaults of [`crate::writes::WriteSettings`] unless set first).
    #[must_use]
    pub fn writes(&self) -> &crate::writes::Writes {
        self.inner
            .writes
            .get_or_init(|| crate::writes::Writes::new(crate::writes::WriteSettings::default()))
    }

    // ── A delete's walk (docs/decisions.md 2.2 "On the write path, as built") ──

    /// Sets `ZN_CASCADE_INLINE`, the rows a delete's walk reads and notes per page; as
    /// [`AppState::set_reads`], only the first call counts and it must come before the first
    /// request.
    pub fn set_cascade_inline(&self, rows: u32) {
        if self.inner.cascade_inline.set(rows.max(1)).is_err() {
            tracing::warn!("the delete walk's page was already fixed; the later one is ignored");
        }
    }

    /// The rows a delete's walk reads per page ([`zn_logic::effects::REACH_PAGE`] unless set first).
    #[must_use]
    pub fn cascade_inline(&self) -> u32 {
        *self
            .inner
            .cascade_inline
            .get_or_init(|| zn_logic::effects::REACH_PAGE)
    }

    // ── Settle pages (docs/decisions.md 2.2 "Settle pages") ──

    /// Sets `ZN_RECOMPUTE_PAGE`, the due ids one settle page recomputes or checks; as
    /// [`AppState::set_reads`], only the first call counts and it must come before the first
    /// request.
    pub fn set_recompute_page(&self, rows: u32) {
        if self.inner.recompute_page.set(rows.max(1)).is_err() {
            tracing::warn!("the settle page was already fixed; the later one is ignored");
        }
    }

    /// The due ids one settle page recomputes or checks ([`zn_logic::effects::RECOMPUTE_PAGE`]
    /// unless set first).
    #[must_use]
    pub fn recompute_page(&self) -> u32 {
        *self
            .inner
            .recompute_page
            .get_or_init(|| zn_logic::effects::RECOMPUTE_PAGE)
    }

    // ── a suspended tenant's parked jobs | unpark (#753) ──

    /// Notified (one permit kept, never more) after each read of the suspended tenants that
    /// succeeded ([`crate::suspended::start`], [`crate::suspended::refresh`]): the job worker's
    /// unpark rounds follow it ([`crate::jobs::unpark`]).
    #[must_use]
    pub fn suspended_read(&self) -> &tokio::sync::Notify {
        &self.inner.suspended_read
    }

    // ── a job page a delete job's reliance refused (#833) ──

    /// Sets `ZN_JOBS_RELIED_GIVE_UP_H`: how long after its enqueue a job page refused by a delete
    /// job's reliance (`ZN-H446`) keeps waiting before it is buried; as [`AppState::set_reads`],
    /// only the first call counts and it must come before the worker starts.
    pub fn set_relied_give_up(&self, give_up: std::time::Duration) {
        if self.inner.relied_give_up.set(give_up).is_err() {
            tracing::warn!("the relied give-up was already fixed; the later one is ignored");
        }
    }

    /// How long a job page refused by a delete job's reliance keeps waiting
    /// ([`crate::jobs::RELIED_GIVE_UP`] unless set first).
    #[must_use]
    pub fn relied_give_up(&self) -> std::time::Duration {
        *self
            .inner
            .relied_give_up
            .get_or_init(|| crate::jobs::RELIED_GIVE_UP)
    }

    // ── draw metrics | #557 ──

    /// What the sequence draws gave and refused since start ([`SequenceMeter`], rule 20).
    #[must_use]
    pub fn sequence_meter(&self) -> &SequenceMeter {
        &self.inner.sequence_meter
    }

    // ── the live delete jobs a tenant may hold | #833 step 5b ──

    /// Sets `ZN_CASCADE_LIVE_JOBS`: the live delete jobs one tenant may hold, passed to every
    /// start ([`zn_sql::cascade::Start::live`]); as [`AppState::set_reads`], only the first call
    /// counts and it must come before the first request.
    pub fn set_cascade_live_jobs(&self, jobs: u32) {
        if self.inner.cascade_live_jobs.set(jobs).is_err() {
            tracing::warn!("the live delete job cap was already fixed; the later one is ignored");
        }
    }

    /// The live delete jobs one tenant may hold ([`zn_sql::cascade::LIVE_JOBS`] unless set first).
    #[must_use]
    pub fn cascade_live_jobs(&self) -> u32 {
        *self
            .inner
            .cascade_live_jobs
            .get_or_init(|| zn_sql::cascade::LIVE_JOBS)
    }

    /// Sets the schema the planner creates module tables in (`zn_sql::across::AcrossCheck`'s
    /// `schema`, read once at start): a delete job's edge gate names it, never the search path. Only
    /// the first call counts.
    pub fn set_cascade_schema(&self, schema: String) {
        if self.inner.cascade_schema.set(schema).is_err() {
            tracing::warn!("the planner's schema was already fixed; the later one is ignored");
        }
    }

    /// The schema the planner creates module tables in; `None` until the start read it.
    #[must_use]
    pub fn cascade_schema(&self) -> Option<&str> {
        self.inner.cascade_schema.get().map(String::as_str)
    }

    /// Sets how a bulk job's run is paced (`ZN_BULK_RUN_S`, `ZN_BULK_PAUSE_MS`), read when the job
    /// worker's handlers are built. Only the first call counts.
    pub fn set_bulk_pace(&self, pace: zn_jobs::Pace) {
        if self.inner.bulk_pace.set(pace).is_err() {
            tracing::warn!("the bulk pace was already fixed; the later one is ignored");
        }
    }

    /// How a bulk job's run is paced; the defaults until set.
    #[must_use]
    pub fn bulk_pace(&self) -> zn_jobs::Pace {
        *self.inner.bulk_pace.get_or_init(zn_jobs::Pace::default)
    }

    /// What the delete jobs did since the start.
    #[must_use]
    pub fn cascade_jobs(&self) -> &crate::cascade::job::Counters {
        &self.inner.cascade_jobs
    }
}

/// A future [`Passwords::set`] returns.
pub type Setting<'a> = Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'a>>;

/// What the record API asks of the sign-in machinery: set a user's password, creating the credential
/// under `login`, and drop the principals it holds in memory after users or roles changed
/// (docs/decisions.md 7.1). `by` names the caller for the change's audit record (docs/decisions.md
/// 7.7) and holds the request's host, a context word of the strength rules (docs/decisions.md 7.9).
pub trait Passwords: Send + Sync {
    fn set<'a>(
        &'a self,
        tenant: TenantId,
        user: i64,
        login: &'a str,
        password: &'a str,
        by: &'a zn_auth::SetBy<'a>,
    ) -> Setting<'a>;

    /// Drops every cached principal of `tenant`.
    fn forget_principals(&self, tenant: TenantId);

    /// [`Passwords::set`] on the caller's own record: `false`, and nothing changed (no audit
    /// record either), unless the credential is still the operator's setup one (docs/decisions.md
    /// 7.9).
    fn set_own<'a>(
        &'a self,
        tenant: TenantId,
        user: i64,
        login: &'a str,
        password: &'a str,
        by: &'a zn_auth::SetBy<'a>,
    ) -> SettingOwn<'a>;
}

/// A future [`Passwords::set_own`] returns.
pub type SettingOwn<'a> = Pin<Box<dyn Future<Output = Result<bool, AuthError>> + Send + 'a>>;

impl<S: PrincipalSource> Passwords for zn_auth::Auth<S> {
    fn set<'a>(
        &'a self,
        tenant: TenantId,
        user: i64,
        login: &'a str,
        password: &'a str,
        by: &'a zn_auth::SetBy<'a>,
    ) -> Setting<'a> {
        Box::pin(self.set_password(tenant, user, login, password, false, by))
    }

    fn forget_principals(&self, tenant: TenantId) {
        zn_auth::Auth::forget_principals(self, tenant);
    }

    fn set_own<'a>(
        &'a self,
        tenant: TenantId,
        user: i64,
        login: &'a str,
        password: &'a str,
        by: &'a zn_auth::SetBy<'a>,
    ) -> SettingOwn<'a> {
        Box::pin(self.set_own_password(tenant, user, login, password, by))
    }
}

// ── the revivals of an ended delete job's dead queue job | #934 ──

impl AppState {
    /// Sets `ZN_CASCADE_REVIVALS`: how many times the sweep revives an ended delete job's dead
    /// queue job ([`zn_sql::cascade::Revive::cap`]); as [`AppState::set_reads`], only the first call
    /// counts and it must come before the worker's handlers are built.
    pub fn set_cascade_revivals(&self, revivals: u32) {
        if self.inner.cascade_revivals.set(revivals).is_err() {
            tracing::warn!(
                "the delete job revival cap was already fixed; the later one is ignored"
            );
        }
    }

    /// The revivals of an ended delete job's dead queue job ([`zn_sql::cascade::REVIVALS`] unless
    /// set first).
    #[must_use]
    pub fn cascade_revivals(&self) -> u32 {
        *self
            .inner
            .cascade_revivals
            .get_or_init(|| zn_sql::cascade::REVIVALS)
    }
}

// ── the outbound HTTP client | #943 ──

impl AppState {
    /// Sets the process's one outbound HTTP client (built from `ZN_EGRESS_*`; docs/decisions.md 7.2
    /// "Shared bounds"); call it before the first request. Only the first call counts: every
    /// caller shares one client's budgets, failed-name cache and breakers.
    pub fn set_egress(&self, egress: zn_egress::Egress) {
        if self.inner.egress.set(egress).is_err() {
            tracing::warn!("the egress client was already set; the later one is ignored");
        }
    }

    /// The outbound HTTP client, once the start set it (a state a test or a CLI command built
    /// without serving has none).
    #[must_use]
    pub fn egress(&self) -> Option<&zn_egress::Egress> {
        self.inner.egress.get()
    }
}

// ── the references of the bridges that wait | #1083 ──

impl AppState {
    /// Sets the references the database holds for bridges that wait ([`zn_schema::held_keys`] of
    /// the release the start serves, decisions 5 "A held bridge"); call it before the first request.
    /// Only the first call counts.
    pub fn set_held_keys(&self, keys: Vec<zn_schema::HeldKey>) {
        if self.inner.held_keys.set(keys).is_err() {
            tracing::warn!(
                "the waiting bridges' references were already set; the later is ignored"
            );
        }
    }

    /// The references of the bridges that wait; none until the start set them.
    #[must_use]
    pub fn held_keys(&self) -> &[zn_schema::HeldKey] {
        self.inner.held_keys.get().map_or(&[], Vec::as_slice)
    }
}
