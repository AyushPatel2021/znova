//! The fair share of requests in flight (CLAUDE.md rule 18; docs/decisions.md 8 "Listener limits"):
//! the record routes of one tenant hold at most `ZN_IN_FLIGHT_PER_TENANT` of the process's request
//! slots at once (`ZN_MAX_CONNECTIONS` in all), so one tenant's load never takes every slot from the
//! others.
//!
//! A request takes its slot after the tenant layer resolved its tenant, the admission layer admitted
//! it (a held tenant is refused as before and takes none) and the auth layer found its principal,
//! and before its handler starts; it gives it back once its answer is written to the socket (the
//! slot rides in the answer's body to its end, then [`crate::listener::Delivery`] holds it until
//! hyper's buffer is written), or when the connection closes. A client that reads an answer slowly
//! keeps its slot as long as it keeps the connection, so one tenant's slow readers fill its share,
//! never every connection. The slot is taken behind the auth layer on purpose: a
//! client that is not signed in to a tenant cannot spend that tenant's share, so an outsider cannot
//! shut a tenant's users out by holding its share; unsigned requests are bounded by the connection
//! slots and the header read timeout instead. The sign-in routes are bounded by their own slots
//! (`ZN_AUTH_HASH_PER_TENANT`) and allowances.
//!
//! Above its share a request answers `503 ZN-H441` with `Retry-After: 1` at once, never waiting,
//! while other tenants are still admitted; `503 ZN-H442` when every slot is in use (only in-process
//! callers can reach it: an HTTP/1.1 connection carries one request at a time and each holds a
//! connection slot). Both are the usual JSON error answer. [`InFlight::stats`] reports the slots
//! and the refusals per bound (`metrics::InFlightShares`, pool `requests_in_flight`).

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use zn_fair::{Busy, Fair, FairError, FairStats, Share};
use zn_sql::query::TenantId;

use crate::error::{ApiError, code};
use crate::listener::Delivery;
use crate::state::AppState;

/// How long a refused request is told to wait.
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// The request slots: `total` in the process, `per_tenant` for one tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InFlightLimits {
    pub total: u32,
    pub per_tenant: u32,
}

impl InFlightLimits {
    /// `total` slots, a tenant a quarter of them (at least 1): `ZN_IN_FLIGHT_PER_TENANT`'s default.
    #[must_use]
    pub fn quarter(total: u32) -> Self {
        Self {
            total,
            per_tenant: (total / 4).max(1),
        }
    }
}

/// The request slots, shared by every request of the process. Cheap to clone.
#[derive(Debug, Clone)]
pub struct InFlight {
    slots: Fair<TenantId>,
}

impl InFlight {
    /// The slots of `limits`.
    ///
    /// # Errors
    /// [`FairError`] for a `total` of 0 or a `per_tenant` of 0 or above `total`.
    pub fn new(limits: InFlightLimits) -> Result<Self, FairError> {
        Ok(Self {
            slots: Fair::new(limits.total, limits.per_tenant)?,
        })
    }

    /// A slot for a request of `tenant`, given back when dropped.
    ///
    /// # Errors
    /// `503 ZN-H441` when the tenant holds its share, `503 ZN-H442` when every slot is in use; both
    /// with `Retry-After: 1`.
    pub fn admit(&self, tenant: TenantId) -> Result<Share<TenantId>, ApiError> {
        self.slots.try_acquire(&tenant, 1).map_err(refused)
    }

    /// Slots in use, tenants holding some, and refusals per bound.
    #[must_use]
    pub fn stats(&self) -> FairStats {
        self.slots.stats()
    }
}

/// The answer for a refused slot.
fn refused(busy: Busy) -> ApiError {
    let mut e = match busy {
        Busy::Key => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            code::TENANT_IN_FLIGHT,
            "this site has as many requests in flight as it may; retry shortly",
        ),
        Busy::Total => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            code::ALL_IN_FLIGHT,
            "the server has as many requests in flight as it may; retry shortly",
        ),
    }
    .fix("retry after the time Retry-After gives");
    e.retry_after = Some(RETRY_AFTER);
    e
}

/// Middleware, behind the auth layer on the record routes: a slot of the request's tenant from
/// before its handler runs until its answer is written ([`Held`]), or [`InFlight::admit`]'s
/// refusal. Without slots set
/// ([`AppState::set_in_flight`]; in-process tools, tests) or without a tenant it lets the request
/// through.
pub async fn layer(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let tenant = req.extensions().get::<TenantId>().copied();
    let (Some(slots), Some(tenant)) = (state.in_flight(), tenant) else {
        return next.run(req).await;
    };
    match slots.admit(tenant) {
        Ok(slot) => {
            let delivery = Delivery::current();
            next.run(req).await.map(|body| {
                Body::new(Held {
                    body,
                    slot: Some(slot),
                    delivery,
                })
            })
        }
        Err(e) => e.into_response(),
    }
}

/// An answer's body holding its request's slot: given back at the body's end, its error or its drop
/// (to the connection's [`Delivery`] when there is one, which keeps it until the bytes are written).
/// It never says it has ended while it holds the slot, so hyper polls it once more after the last
/// bytes, when its buffer has room again, instead of dropping it with a whole answer still queued.
/// An outer layer that collects the body and then awaits something else would give the slot back
/// early, for that wait; the one that collects today (`observe::with_request`, small JSON error
/// answers) awaits nothing after it.
struct Held {
    body: Body,
    slot: Option<Share<TenantId>>,
    delivery: Option<Delivery>,
}

impl Held {
    fn release(&mut self) {
        if let Some(slot) = self.slot.take() {
            match &self.delivery {
                Some(delivery) => delivery.hold(slot),
                None => drop(slot),
            }
        }
    }
}

impl HttpBody for Held {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.body).poll_frame(cx);
        if matches!(polled, Poll::Ready(None | Some(Err(_)))) {
            this.release();
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.slot.is_none() && self.body.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.body.size_hint()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use axum::http::header::RETRY_AFTER as RETRY;

    use super::*;

    #[test]
    fn a_quarter_of_the_slots_is_the_default_share() {
        assert_eq!(
            InFlightLimits::quarter(4096),
            InFlightLimits {
                total: 4096,
                per_tenant: 1024
            }
        );
        assert_eq!(InFlightLimits::quarter(3).per_tenant, 1, "at least one");
        assert_eq!(InFlightLimits::quarter(1).per_tenant, 1);
    }

    #[test]
    fn slots_must_fit() {
        let zero = InFlight::new(InFlightLimits {
            total: 0,
            per_tenant: 0,
        });
        assert_eq!(zero.err(), Some(FairError::NoPermits));
        let above = InFlight::new(InFlightLimits {
            total: 2,
            per_tenant: 3,
        });
        assert_eq!(
            above.err(),
            Some(FairError::PerKey {
                per_key: 3,
                total: 2
            })
        );
    }

    #[test]
    fn a_tenant_at_its_share_is_refused_while_others_are_admitted() {
        let slots = InFlight::new(InFlightLimits {
            total: 3,
            per_tenant: 2,
        });
        let Ok(slots) = slots else {
            panic!("{slots:?}");
        };
        let (a, b, c) = (TenantId(1), TenantId(2), TenantId(3));
        let first = slots.admit(a);
        let second = slots.admit(a);
        assert!(first.is_ok() && second.is_ok());
        let third = slots.admit(a).err();
        assert_eq!(
            third.as_ref().map(|e| (e.status, e.code, e.retry_after)),
            Some((
                StatusCode::SERVICE_UNAVAILABLE,
                "ZN-H441",
                Some(Duration::from_secs(1))
            ))
        );
        // Another tenant still gets the last slot; then every slot is in use.
        let other = slots.admit(b);
        assert!(other.is_ok());
        let full = slots.admit(c).err();
        assert_eq!(full.as_ref().map(|e| e.code), Some("ZN-H442"));
        let s = slots.stats();
        assert_eq!((s.in_use, s.keys, s.busy_key, s.busy_total), (3, 2, 1, 1));
        // A slot given back is taken again by its tenant.
        drop(first);
        assert!(slots.admit(a).is_ok());
        let s = slots.stats();
        assert_eq!(
            (s.in_use, s.busy_key),
            (2, 1),
            "the dropped admission gave its slot back"
        );
    }

    #[test]
    fn a_refusal_is_the_usual_error_answer_with_retry_after() {
        let answer = refused(Busy::Key).into_response();
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            answer
                .headers()
                .get(RETRY)
                .map(axum::http::HeaderValue::as_bytes),
            Some(&b"1"[..])
        );
        assert_eq!(
            answer
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .map(axum::http::HeaderValue::as_bytes),
            Some(&b"application/json"[..])
        );
        let total = refused(Busy::Total);
        assert_eq!((total.code, total.status.as_u16()), ("ZN-H442", 503));
    }

    #[test]
    fn an_answer_holds_its_slot_until_its_body_ends_or_drops() {
        let Ok(slots) = InFlight::new(InFlightLimits {
            total: 2,
            per_tenant: 1,
        }) else {
            panic!("slots");
        };
        let tenant = TenantId(1);
        let held = |slots: &InFlight| {
            slots.admit(tenant).map(|slot| Held {
                body: Body::from("answer"),
                slot: Some(slot),
                delivery: None,
            })
        };
        let Ok(mut body) = held(&slots) else {
            panic!("admitted");
        };
        assert!(!body.is_end_stream(), "never ended while it holds the slot");
        assert_eq!(body.size_hint().exact(), Some(6));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let first = Pin::new(&mut body).poll_frame(&mut cx);
        assert!(matches!(first, Poll::Ready(Some(Ok(_)))));
        assert_eq!(slots.stats().in_use, 1, "the last bytes are not its end");
        assert!(held(&slots).is_err(), "the tenant's share is still taken");
        let end = Pin::new(&mut body).poll_frame(&mut cx);
        assert!(matches!(end, Poll::Ready(None)));
        assert_eq!(slots.stats().in_use, 0, "given back at its end");
        assert!(body.is_end_stream());
        drop(body);
        assert_eq!(slots.stats().in_use, 0, "given back once");
        // A body dropped before its end (the connection closed) gives it back too.
        let Ok(cut) = held(&slots) else {
            panic!("admitted again");
        };
        assert_eq!(slots.stats().in_use, 1);
        drop(cut);
        assert_eq!(slots.stats().in_use, 0);
    }
}
