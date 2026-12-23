//! A tenant's upload rate in this process (docs/decisions.md 7.8 "Limits", CLAUDE.md rule 19:
//! expensive operations are rate limited): `ZN_FILES_TENANT_UPLOADS_PER_MINUTE` requests and
//! `ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE` bytes, counted as they arrive in fixed one-minute
//! windows; past either, `429 ZN-F249` with `Retry-After` until the window ends. A protection limit:
//! what a tenant stores in all is never limited.
//!
//! Memory: a tenant has an entry while its window is open; ended windows are dropped whenever the
//! map has doubled since the last sweep, so it is bounded by the tenants that uploaded in the last
//! minute.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;

use crate::error::FilesError;

const WINDOW: Duration = Duration::from_mins(1);

#[derive(Debug, Clone, Copy)]
struct Window {
    start: Instant,
    requests: u64,
    bytes: u64,
}

#[derive(Debug)]
struct Map {
    windows: HashMap<TenantId, Window>,
    /// The size past which ended windows are swept.
    sweep_at: usize,
}

/// The per-tenant counters.
#[derive(Debug)]
pub struct Rates {
    requests: u64,
    bytes: u64,
    map: Mutex<Map>,
}

impl Rates {
    #[must_use]
    pub fn new(requests_per_minute: u64, bytes_per_minute: u64) -> Self {
        Self {
            requests: requests_per_minute,
            bytes: bytes_per_minute,
            map: Mutex::new(Map {
                windows: HashMap::new(),
                sweep_at: 64,
            }),
        }
    }

    fn with<T>(&self, tenant: TenantId, now: Instant, f: impl FnOnce(&mut Window) -> T) -> T {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        if map.windows.len() >= map.sweep_at {
            map.windows.retain(|_, w| now < w.start + WINDOW);
            map.sweep_at = (map.windows.len() * 2).max(64);
        }
        let w = map.windows.entry(tenant).or_insert(Window {
            start: now,
            requests: 0,
            bytes: 0,
        });
        if now >= w.start + WINDOW {
            *w = Window {
                start: now,
                requests: 0,
                bytes: 0,
            };
        }
        f(w)
    }

    fn refuse(setting: &'static str, w: &Window, now: Instant) -> FilesError {
        let left = (w.start + WINDOW).saturating_duration_since(now);
        FilesError::Rate {
            setting,
            retry: Duration::from_secs(left.as_secs() + u64::from(left.subsec_nanos() > 0))
                .max(Duration::from_secs(1)),
        }
    }

    /// One more upload request of `tenant` at `now`.
    ///
    /// # Errors
    /// `ZN-F249` past `ZN_FILES_TENANT_UPLOADS_PER_MINUTE` (the request is not counted).
    pub fn request(&self, tenant: TenantId, now: Instant) -> Result<(), FilesError> {
        let limit = self.requests;
        self.with(tenant, now, |w| {
            if w.requests >= limit {
                return Err(Self::refuse("ZN_FILES_TENANT_UPLOADS_PER_MINUTE", w, now));
            }
            w.requests += 1;
            Ok(())
        })
    }

    /// `n` more bytes of `tenant` arrived at `now`.
    ///
    /// # Errors
    /// `ZN-F249` past `ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE` (the bytes are counted: they came).
    pub fn bytes(&self, tenant: TenantId, n: u64, now: Instant) -> Result<(), FilesError> {
        let limit = self.bytes;
        self.with(tenant, now, |w| {
            w.bytes = w.bytes.saturating_add(n);
            if w.bytes > limit {
                return Err(Self::refuse(
                    "ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE",
                    w,
                    now,
                ));
            }
            Ok(())
        })
    }

    /// Tenants with an open window (for the tests of the sweep).
    #[cfg(test)]
    fn tenants(&self) -> usize {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .windows
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T1: TenantId = TenantId(1);
    const T2: TenantId = TenantId(2);

    fn rate(r: Result<(), FilesError>) -> (&'static str, Duration) {
        match r {
            Err(FilesError::Rate { setting, retry }) => (setting, retry),
            other => panic!("expected ZN-F249, got {other:?}"),
        }
    }

    #[test]
    fn requests_are_refused_past_the_limit_until_the_window_ends() {
        let t0 = Instant::now();
        let r = Rates::new(3, 1 << 30);
        for _ in 0..3 {
            assert!(r.request(T1, t0).is_ok());
        }
        let (setting, retry) = rate(r.request(T1, t0 + Duration::from_millis(500)));
        assert_eq!(setting, "ZN_FILES_TENANT_UPLOADS_PER_MINUTE");
        assert_eq!(retry, Duration::from_secs(60));
        // Another tenant has its own count.
        assert!(r.request(T2, t0).is_ok());
        // Near the end, a second at least.
        let (_, retry) = rate(r.request(T1, t0 + Duration::from_millis(59_999)));
        assert_eq!(retry, Duration::from_secs(1));
        assert!(r.request(T1, t0 + WINDOW).is_ok());
    }

    #[test]
    fn bytes_are_counted_as_they_arrive_and_refused_one_past_the_limit() {
        let t0 = Instant::now();
        let r = Rates::new(10, 1000);
        assert!(r.bytes(T1, 600, t0).is_ok());
        assert!(r.bytes(T1, 400, t0).is_ok());
        let (setting, _) = rate(r.bytes(T1, 1, t0));
        assert_eq!(setting, "ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE");
        assert!(r.bytes(T2, 1000, t0).is_ok());
        assert!(r.bytes(T1, 1000, t0 + WINDOW).is_ok());
    }

    #[test]
    fn ended_windows_are_swept_so_memory_follows_the_last_minute() {
        let t0 = Instant::now();
        let r = Rates::new(10, 1000);
        for t in 0..200 {
            assert!(r.request(TenantId(t), t0).is_ok());
        }
        assert_eq!(r.tenants(), 200);
        // The map doubled to 256 before its next sweep: the 57th tenant of the next minute sweeps
        // every ended window.
        let later = t0 + WINDOW;
        for t in 1000..1057 {
            assert!(r.request(TenantId(t), later).is_ok());
        }
        assert_eq!(r.tenants(), 57, "every ended window was swept");
    }
}
