//! The tenant layer: the request's host picks the tenant (`docs/decisions.md` section 7.1).
//!
//! The host comes from the request target's authority (HTTP/2) or the `Host` header, lowercased and
//! without port or trailing dot. It is looked up in `zn_tenant_host` through a small in-process cache.
//! An unknown, malformed or inactive host is `404 ZN-H404`, never a default tenant.
//!
//! Known hosts (hits) and unknown ones (misses) are kept apart, each with its own bound: misses for a
//! short time, so random hosts cannot turn into a query each, and a flood of them can only ever evict
//! other misses, never a known host. Concurrent requests for the same uncached host share one lookup.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::HOST;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use zn_sql::control::normal_host;
use zn_sql::query::TenantId;

use crate::error::{ApiError, code};
use crate::state::AppState;

/// Most known hosts kept; when full, expired ones go first, then every known host.
const MAX_HITS: usize = 100_000;
/// Most unknown hosts kept; when full, expired ones go first, then every unknown host.
const MAX_MISSES: usize = 10_000;
/// How long an unknown host is remembered, at most.
const MISS_TTL: Duration = Duration::from_secs(5);

/// Hosts with the time they were looked up, bounded.
struct Bounded<T> {
    max: usize,
    entries: HashMap<String, (T, Instant)>,
}

impl<T> Bounded<T> {
    fn new(max: usize) -> Self {
        Self {
            max,
            entries: HashMap::new(),
        }
    }

    fn get(&self, host: &str, now: Instant, ttl: Duration) -> Option<&T> {
        let (value, at) = self.entries.get(host)?;
        (now.saturating_duration_since(*at) < ttl).then_some(value)
    }

    fn put(&mut self, host: &str, value: T, now: Instant, ttl: Duration) {
        if self.entries.len() >= self.max && !self.entries.contains_key(host) {
            self.entries
                .retain(|_, (_, at)| now.saturating_duration_since(*at) < ttl);
            if self.entries.len() >= self.max {
                self.entries.clear();
            }
        }
        self.entries.insert(host.to_owned(), (value, now));
    }
}

/// Resolved hosts: known ones for the configured TTL, unknown ones for at most [`MISS_TTL`].
pub struct TenantCache {
    ttl: Duration,
    hits: Mutex<Bounded<TenantId>>,
    misses: Mutex<Bounded<()>>,
    /// One lock per host being looked up right now, so concurrent requests share the lookup.
    pending: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl TenantCache {
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        Self::bounded(ttl, MAX_HITS, MAX_MISSES)
    }

    fn bounded(ttl: Duration, hits: usize, misses: usize) -> Self {
        Self {
            ttl,
            hits: Mutex::new(Bounded::new(hits)),
            misses: Mutex::new(Bounded::new(misses)),
            pending: Mutex::new(HashMap::new()),
        }
    }

    fn miss_ttl(&self) -> Duration {
        self.ttl.min(MISS_TTL)
    }

    /// The cached answer for `host` at `now`: `Some(answer)` while fresh.
    pub fn get(&self, host: &str, now: Instant) -> Option<Option<TenantId>> {
        let hits = self.hits.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&tenant) = hits.get(host, now, self.ttl) {
            return Some(Some(tenant));
        }
        drop(hits);
        let misses = self.misses.lock().unwrap_or_else(PoisonError::into_inner);
        misses.get(host, now, self.miss_ttl()).map(|()| None)
    }

    pub fn put(&self, host: &str, found: Option<TenantId>, now: Instant) {
        if self.ttl.is_zero() {
            return;
        }
        if let Some(tenant) = found {
            self.misses
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entries
                .remove(host);
            self.hits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put(host, tenant, now, self.ttl);
        } else {
            self.hits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entries
                .remove(host);
            self.misses
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put(host, (), now, self.miss_ttl());
        }
    }

    /// Hosts cached, known and unknown.
    #[must_use]
    pub fn len(&self) -> usize {
        let hits = self.hits.lock().unwrap_or_else(PoisonError::into_inner);
        let misses = self.misses.lock().unwrap_or_else(PoisonError::into_inner);
        hits.entries.len() + misses.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The tenant of `host`: from the cache, else from `lookup`, run once for all requests that
    /// ask for the same host at the same time.
    ///
    /// # Errors
    /// Whatever `lookup` fails with; failures are not cached.
    pub async fn resolve<E, F>(&self, host: &str, lookup: F) -> Result<Option<TenantId>, E>
    where
        F: AsyncFnOnce() -> Result<Option<TenantId>, E>,
    {
        if let Some(found) = self.get(host, Instant::now()) {
            return Ok(found);
        }
        let slot = Slot::take(&self.pending, host);
        let _turn = slot.lock().lock().await;
        // Whoever held the lock before may have answered already.
        if let Some(found) = self.get(host, Instant::now()) {
            return Ok(found);
        }
        let found = lookup().await;
        if let Ok(found) = found {
            self.put(host, found, Instant::now());
        }
        found
    }
}

/// One request's share of a host's lookup lock. Dropping it (also when the request is cancelled
/// mid-lookup) releases the share, and the last one out removes the host from the map.
struct Slot<'a> {
    pending: &'a Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    host: &'a str,
    /// `None` only while dropping.
    lock: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl<'a> Slot<'a> {
    fn take(
        pending: &'a Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
        host: &'a str,
    ) -> Self {
        let lock = Arc::clone(
            pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(host.to_owned())
                .or_default(),
        );
        Self {
            pending,
            host,
            lock: Some(lock),
        }
    }

    fn lock(&self) -> &tokio::sync::Mutex<()> {
        // Set from `take` until `drop`.
        self.lock.as_deref().unwrap_or(&NEVER_HELD)
    }
}

/// Stands in for a slot's lock after it was released; never reached.
static NEVER_HELD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        // Clones and drops of the per-host locks happen only under `pending`, so the last one out
        // sees the map's reference alone and removes the host.
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        drop(self.lock.take());
        if pending
            .get(self.host)
            .is_some_and(|l| Arc::strong_count(l) == 1)
        {
            pending.remove(self.host);
        }
    }
}

/// The host of a request target authority or `Host` value: no port, no brackets, normalised;
/// `None` when malformed.
#[must_use]
pub fn host_of(authority: &str) -> Option<String> {
    let host = if let Some(rest) = authority.strip_prefix('[') {
        // `[v6]` or `[v6]:port`.
        let (v6, after) = rest.split_once(']')?;
        if !(after.is_empty() || after.starts_with(':')) {
            return None;
        }
        v6
    } else {
        match authority.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            Some(_) => return None,
            None => authority,
        }
    };
    if host.contains('@') {
        return None;
    }
    normal_host(host)
}

fn unknown_host() -> Response {
    ApiError::new(
        StatusCode::NOT_FOUND,
        code::UNKNOWN_HOST,
        "no site is served at this address",
    )
    .into_response()
}

/// Middleware: resolves the tenant and inserts its [`TenantId`] into the request extensions.
pub async fn layer(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let authority = req
        .uri()
        .authority()
        .map(|a| a.as_str().to_owned())
        .or_else(|| {
            req.headers()
                .get(HOST)
                .and_then(|h| h.to_str().ok())
                .map(str::to_owned)
        });
    let Some(host) = authority.as_deref().and_then(host_of) else {
        return unknown_host();
    };
    let control = state.control();
    let found = match state
        .tenants()
        .resolve(&host, async || control.tenant_for_host(&host).await)
        .await
    {
        Ok(found) => found,
        Err(e) => return ApiError::db(&e).into_response(),
    };
    match found {
        Some(tenant) => {
            req.extensions_mut().insert(tenant);
            next.run(req).await
        }
        None => unknown_host(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_lose_ports_and_brackets() {
        assert_eq!(host_of("Acme.Example:8080"), Some("acme.example".into()));
        assert_eq!(host_of("acme.example."), Some("acme.example".into()));
        assert_eq!(host_of("[::1]:8080"), Some("::1".into()));
        assert_eq!(host_of("[::1]"), Some("::1".into()));
        assert_eq!(host_of("[::1]x"), None);
        assert_eq!(host_of("[::1"), None);
        assert_eq!(host_of("a:b"), None);
        assert_eq!(host_of("user@acme.example"), None);
        assert_eq!(host_of(""), None);
        assert_eq!(host_of(":80"), None);
        // Unicode names are served only in their A-label (punycode) form.
        assert_eq!(host_of("b\u{fc}ro.example"), None);
        assert_eq!(
            host_of("xn--bro-hoa.example"),
            Some("xn--bro-hoa.example".into())
        );
    }

    #[test]
    fn the_cache_expires_hits_and_misses_separately() {
        let cache = TenantCache::new(Duration::from_secs(30));
        let t0 = Instant::now();
        assert!(cache.is_empty());
        cache.put("a", Some(TenantId(1)), t0);
        cache.put("b", None, t0);
        assert_eq!(cache.get("a", t0), Some(Some(TenantId(1))));
        assert_eq!(cache.get("b", t0), Some(None));
        assert_eq!(cache.get("c", t0), None);
        let later = t0 + Duration::from_secs(6);
        assert_eq!(cache.get("a", later), Some(Some(TenantId(1))));
        assert_eq!(cache.get("b", later), None, "misses live five seconds");
        assert_eq!(cache.get("a", t0 + Duration::from_secs(30)), None);
        let off = TenantCache::new(Duration::ZERO);
        off.put("a", Some(TenantId(1)), t0);
        assert_eq!(off.get("a", t0), None, "a zero TTL turns the cache off");
    }

    #[test]
    fn a_full_cache_drops_expired_entries_then_its_own_kind() {
        let cache = TenantCache::bounded(Duration::from_secs(30), 3, 4);
        let t0 = Instant::now();
        for i in 0..3 {
            cache.put(&format!("k{i}"), Some(TenantId(i)), t0);
        }
        for i in 0..4 {
            cache.put(&format!("m{i}"), None, t0);
        }
        assert_eq!(cache.len(), 7);
        // A flood of unknown hosts evicts unknown hosts only.
        for i in 4..40 {
            cache.put(&format!("m{i}"), None, t0);
        }
        for i in 0..3 {
            assert_eq!(cache.get(&format!("k{i}"), t0), Some(Some(TenantId(i))));
        }
        assert!(cache.len() <= 3 + 4);
        // Expired misses go before live ones: a minute later the new miss finds room.
        let later = t0 + Duration::from_secs(60);
        cache.put("fresh", None, later);
        assert_eq!(cache.get("fresh", later), Some(None));
        assert_eq!(cache.len(), 4, "three known hosts (stale) and one miss");
        // Known hosts: expired ones go first, then all of them, and a refresh never evicts.
        cache.put("k3", Some(TenantId(3)), later);
        assert_eq!(cache.get("k3", later), Some(Some(TenantId(3))));
        assert_eq!(cache.len(), 2);
        cache.put("k4", Some(TenantId(4)), later);
        cache.put("k5", Some(TenantId(5)), later);
        cache.put("k5", Some(TenantId(6)), later);
        assert_eq!(cache.len(), 4);
        cache.put("k6", Some(TenantId(7)), later);
        assert_eq!(
            cache.len(),
            2,
            "every known host was live, so they all went"
        );
        assert_eq!(cache.get("k6", later), Some(Some(TenantId(7))));
        // A host that becomes known (or unknown) is kept in one place only.
        cache.put("fresh", Some(TenantId(8)), later);
        assert_eq!(cache.get("fresh", later), Some(Some(TenantId(8))));
        cache.put("k6", None, later);
        assert_eq!(cache.get("k6", later), Some(None));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn concurrent_requests_for_one_host_share_the_lookup() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() else {
            panic!("runtime");
        };
        let cache = TenantCache::new(Duration::from_secs(30));
        let calls = AtomicUsize::new(0);
        let lookup = async || -> Result<Option<TenantId>, ()> {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Ok(Some(TenantId(5)))
        };
        let (a, b, c) = rt.block_on(async {
            tokio::join!(
                cache.resolve("acme.example", lookup),
                cache.resolve("acme.example", lookup),
                cache.resolve("acme.example", lookup),
            )
        });
        assert_eq!(
            (a, b, c),
            (
                Ok(Some(TenantId(5))),
                Ok(Some(TenantId(5))),
                Ok(Some(TenantId(5)))
            )
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
        // A request cancelled mid-lookup still leaves the host's slot behind for nobody.
        let never = async || -> Result<Option<TenantId>, ()> { std::future::pending().await };
        rt.block_on(async {
            tokio::select! {
                biased;
                _ = cache.resolve("gamma.example", never) => {}
                () = tokio::task::yield_now() => {}
            }
        });
        assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
        // A zero TTL keeps nothing.
        let off = TenantCache::new(Duration::ZERO);
        off.put("a", Some(TenantId(1)), Instant::now());
        assert!(off.is_empty());
        // Failures are not cached: the next request looks again.
        let failing = async || -> Result<Option<TenantId>, ()> { Err(()) };
        assert_eq!(rt.block_on(cache.resolve("beta.example", failing)), Err(()));
        assert_eq!(cache.get("beta.example", Instant::now()), None);
        assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
    }
}
