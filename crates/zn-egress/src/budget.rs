//! The shared budgets of an [`Egress`](crate::Egress) (audit2 E3; CLAUDE.md rule 18): requests in
//! flight per tenant and per origin, and response body bytes in flight per tenant, each a fair share
//! of a process-wide bound (`zn-fair`), so one tenant or one destination cannot take every slot.
//!
//! A request holds its tenant slot for its whole life (redirects included), an origin slot for each
//! hop, and body bytes only while its body is read: the `Content-Length` when declared, else the
//! request's body cap.

use std::time::Duration;

use zn_fair::{Busy, Fair, FairStats, Share};

use crate::error::{Bound, EgressError};
use crate::request::Tenant;
use crate::settings::{Settings, kib};

/// The key of a tenant's shares: `None` is the operator's own calls.
pub(crate) type Key = Option<Tenant>;

pub(crate) struct Budget {
    requests: Fair<Key>,
    origins: Fair<String>,
    tenant_origins: Fair<(Key, String)>,
    /// Every tenant together at one origin: the origin's slots minus the operator's reserve.
    tenants_at_origin: Fair<String>,
    bytes: Fair<Key>,
    request_wait: Duration,
    body_wait: Duration,
}

/// Builds a fair semaphore from checked settings.
pub(crate) fn fair<K: Eq + std::hash::Hash + Clone>(
    total: u32,
    per_key: u32,
    what: &'static str,
) -> Result<Fair<K>, EgressError> {
    Fair::new(total, per_key).map_err(|_| EgressError::Limits(what))
}

/// The bound a refusal names: a key's share is the tenant's (or the origin's for `per_key`).
pub(crate) fn bound(busy: Busy, per_key: Bound) -> Bound {
    match busy {
        Busy::Total => Bound::Total,
        Busy::Key => per_key,
    }
}

/// The slots one hop holds: the caller's share, the tenants' pool (tenant calls only), the origin's.
pub(crate) type OriginSlots = (Share<(Key, String)>, Option<Share<String>>, Share<String>);

impl Budget {
    pub(crate) fn new(settings: &Settings) -> Result<Self, EgressError> {
        Ok(Self {
            requests: fair(
                settings.requests,
                settings.requests_per_tenant,
                "requests_per_tenant must be 1 to requests",
            )?,
            origins: fair(
                settings.requests,
                settings.requests_per_origin,
                "requests_per_origin must be 1 to requests",
            )?,
            tenant_origins: fair(
                settings.requests,
                settings.requests_per_tenant_origin,
                "requests_per_tenant_origin must be 1 to requests_per_origin",
            )?,
            tenants_at_origin: fair(
                settings.requests,
                settings
                    .requests_per_origin
                    .saturating_sub(settings.origin_operator_reserve)
                    .max(1),
                "origin_operator_reserve must be 0 to requests_per_origin minus 1",
            )?,
            bytes: fair(
                kib(settings.body_bytes),
                kib(settings.body_bytes_per_tenant),
                "body_bytes_per_tenant must be 1 MiB to body_bytes",
            )?,
            request_wait: settings.request_wait,
            body_wait: settings.body_wait,
        })
    }

    /// A request slot for `tenant`, held until the request ends (`ZN-G824`).
    pub(crate) async fn request(&self, tenant: Key) -> Result<Share<Key>, EgressError> {
        self.requests
            .acquire(&tenant, 1, self.request_wait)
            .await
            .map_err(|busy| EgressError::Concurrency {
                bound: bound(busy, Bound::Tenant),
            })
    }

    /// Slots for one hop to `origin`: the caller's share of the origin first (so a caller at its
    /// own cap never holds one of the origin's slots while it waits), then the origin's
    /// (`ZN-G824`).
    pub(crate) async fn origin(
        &self,
        tenant: Key,
        origin: &str,
    ) -> Result<OriginSlots, EgressError> {
        let own = self
            .tenant_origins
            .acquire(&(tenant, origin.to_owned()), 1, self.request_wait)
            .await
            .map_err(|busy| EgressError::Concurrency {
                bound: bound(busy, Bound::TenantOrigin),
            })?;
        let tenants = if tenant.is_some() {
            Some(
                self.tenants_at_origin
                    .acquire(&origin.to_owned(), 1, self.request_wait)
                    .await
                    .map_err(|_| EgressError::Concurrency {
                        bound: Bound::Origin,
                    })?,
            )
        } else {
            None
        };
        let all = self
            .origins
            .acquire(&origin.to_owned(), 1, self.request_wait)
            .await
            .map_err(|busy| EgressError::Concurrency {
                bound: bound(busy, Bound::Origin),
            })?;
        Ok((own, tenants, all))
    }

    /// `bytes` of body for `tenant`, reserved before the body is read (`ZN-G823`). A body larger than
    /// the tenant's share can never fit and is refused at once.
    pub(crate) async fn body(&self, tenant: Key, bytes: u64) -> Result<Share<Key>, EgressError> {
        self.bytes
            .acquire(&tenant, kib(bytes), self.body_wait)
            .await
            .map_err(|busy| EgressError::BodyBudget {
                bound: bound(busy, Bound::Tenant),
            })
    }

    pub(crate) fn requests_stats(&self) -> FairStats {
        self.requests.stats()
    }

    pub(crate) fn origins_stats(&self) -> FairStats {
        self.origins.stats()
    }

    pub(crate) fn tenant_origins_stats(&self) -> FairStats {
        self.tenant_origins.stats()
    }

    pub(crate) fn tenants_at_origin_stats(&self) -> FairStats {
        self.tenants_at_origin.stats()
    }

    pub(crate) fn bytes_stats(&self) -> FairStats {
        self.bytes.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn small() -> Settings {
        Settings {
            requests: 3,
            requests_per_tenant: 2,
            requests_per_origin: 2,
            requests_per_tenant_origin: 1,
            origin_operator_reserve: 0,
            request_wait: Duration::from_millis(5),
            body_bytes: 4 * 1024 * 1024,
            body_bytes_per_tenant: 2 * 1024 * 1024,
            body_wait: Duration::from_millis(5),
            ..Settings::default()
        }
    }

    #[test]
    fn requests_per_tenant_at_the_limit_and_one_past() {
        run(async {
            let b = Budget::new(&small()).unwrap();
            let t = Some(Tenant(1));
            let one = b.request(t).await.unwrap();
            let two = b.request(t).await.unwrap();
            let e = b.request(t).await.unwrap_err();
            assert_eq!(
                e,
                EgressError::Concurrency {
                    bound: Bound::Tenant
                }
            );
            // Another tenant (and the operator) still get the last slot; then the total refuses.
            let other = b.request(Some(Tenant(2))).await.unwrap();
            let e = b.request(None).await.unwrap_err();
            assert_eq!(
                e,
                EgressError::Concurrency {
                    bound: Bound::Total
                }
            );
            assert_eq!(b.requests_stats().in_use, 3);
            drop((one, two, other));
            assert_eq!(b.requests_stats().in_use, 0);
            assert_eq!(b.requests_stats().busy_key, 1);
            assert_eq!(b.requests_stats().busy_total, 1);
        });
    }

    #[test]
    fn origins_at_the_limit_and_one_past() {
        run(async {
            let b = Budget::new(&small()).unwrap();
            let a = "https://a.test";
            let t = |n| Some(Tenant(n));
            let _one = b.origin(t(1), a).await.unwrap();
            // Tenant 1 at its share of the origin (1); tenant 2 takes the origin's last slot.
            let e = b.origin(t(1), a).await.unwrap_err();
            assert_eq!(
                e,
                EgressError::Concurrency {
                    bound: Bound::TenantOrigin
                }
            );
            let _two = b.origin(t(2), a).await.unwrap();
            let e = b.origin(None, a).await.unwrap_err();
            assert_eq!(
                e,
                EgressError::Concurrency {
                    bound: Bound::Origin
                }
            );
            // A refused origin slot gives the caller's own share back.
            assert_eq!(b.tenant_origins_stats().in_use, 2);
            let _three = b.origin(t(1), "https://b.test").await.unwrap();
            assert_eq!(b.origins_stats().keys, 2);
            assert_eq!(b.tenant_origins_stats().keys, 3);
        });
    }

    #[test]
    fn many_tenants_saturating_an_origin_leave_the_operator_its_reserve() {
        run(async {
            let s = Settings {
                requests: 64,
                requests_per_tenant: 8,
                requests_per_origin: 8,
                requests_per_tenant_origin: 4,
                origin_operator_reserve: 2,
                ..small()
            };
            let b = Budget::new(&s).unwrap();
            let a = "https://a.test";
            let mut held = Vec::new();
            // Tenants take the origin's 6 non-reserved slots (4 + 2), the next one is refused.
            for (n, count) in [(1, 4), (2, 2)] {
                for _ in 0..count {
                    held.push(b.origin(Some(Tenant(n)), a).await.unwrap());
                }
            }
            let e = b.origin(Some(Tenant(3)), a).await.unwrap_err();
            assert_eq!(
                e,
                EgressError::Concurrency {
                    bound: Bound::Origin
                }
            );
            // The operator still gets its reserve, then the origin is full for everyone.
            held.push(b.origin(None, a).await.unwrap());
            held.push(b.origin(None, a).await.unwrap());
            assert!(b.origin(None, a).await.is_err());
            drop(held);
            assert_eq!(b.origins_stats().in_use, 0);
        });
    }

    #[test]
    fn body_bytes_at_the_limit_and_one_past() {
        run(async {
            let b = Budget::new(&small()).unwrap();
            let t = Some(Tenant(1));
            let mib = 1024 * 1024;
            // The tenant's whole share fits; one byte more can never fit.
            let whole = b.body(t, 2 * mib).await.unwrap();
            assert_eq!(whole.permits(), 2048);
            let e = b.body(Some(Tenant(2)), 2 * mib + 1).await.unwrap_err();
            assert_eq!(
                e,
                EgressError::BodyBudget {
                    bound: Bound::Tenant
                }
            );
            // The tenant at its share waits, then is refused; others share the rest.
            let e = b.body(t, 1).await.unwrap_err();
            assert_eq!(
                e,
                EgressError::BodyBudget {
                    bound: Bound::Tenant
                }
            );
            let other = b.body(Some(Tenant(2)), 2 * mib).await.unwrap();
            let e = b.body(None, 1).await.unwrap_err();
            assert_eq!(
                e,
                EgressError::BodyBudget {
                    bound: Bound::Total
                }
            );
            assert_eq!(b.bytes_stats().in_use, 4096);
            drop((whole, other));
            assert_eq!(b.bytes_stats().in_use, 0);
            // Nothing to read reserves nothing.
            assert_eq!(b.body(t, 0).await.unwrap().permits(), 0);
        });
    }

    #[test]
    fn invalid_shares_are_limits_errors() {
        let e = fair::<u8>(1, 2, "x").err().unwrap();
        assert_eq!(e, EgressError::Limits("x"));
        assert_eq!(bound(Busy::Key, Bound::Origin), Bound::Origin);
        assert_eq!(bound(Busy::Total, Bound::Origin), Bound::Total);
    }
}
