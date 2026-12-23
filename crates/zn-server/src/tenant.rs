//! The tenant layer: the request's host picks the tenant (`docs/decisions.md` section 7.1).
//!
//! The host comes from the request target's authority (HTTP/2) or the `Host` header, lowercased and
//! without port or trailing dot. It is looked up in `zn_tenant_host` through the in-process host
//! cache ([`TenantCache`]). An unknown, malformed or inactive host is `404 ZN-H404`, never a default
//! tenant. A host the cache does not hold is looked up only while the client's network has lookups
//! of unknown hosts left (`ZN_UNKNOWN_HOSTS_PER_MINUTE`); without one the answer is `429 ZN-H428`
//! with `Retry-After`, whatever the host, and nothing is sent. A known host past the cache's TTL is
//! refreshed without spending that allowance.

mod cache;
mod clock;
mod lookups;

// Appended: the host change log read while serving.
pub mod changes;

use std::borrow::Cow;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::header::HOST;
use axum::http::uri::Authority;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use zn_auth::http::ClientIp;

pub use cache::{
    DEFAULT_KNOWN, DEFAULT_UNKNOWN, HostBounds, HostStats, MAX_KNOWN, MAX_UNKNOWN, MIN_KNOWN,
    MIN_UNKNOWN, MISS_TTL, Refused, SHARDS, TenantCache, WARM_PAGE, WarmEnd, Warmed,
};
pub use lookups::{
    DEFAULT_NETWORKS, DEFAULT_PER_MINUTE, HostRate, MAX_NETWORKS, MAX_PER_MINUTE, MIN_NETWORKS,
};

use crate::error::{ApiError, code};
use crate::state::AppState;

/// `429`: the client's network has no lookup of an unknown host left (`ZN_UNKNOWN_HOSTS_PER_MINUTE`).
pub const UNKNOWN_HOSTS_LIMITED: &str = "ZN-H428";

/// The longest host a lookup is made for (`zn_sql::control::normal_host` agrees).
const MAX_HOST: usize = 253;

/// The host of a request target authority or `Host` value: no port, no brackets, normalised
/// (borrowed when it already is); `None` when malformed.
#[must_use]
pub fn host_of(authority: &str) -> Option<Cow<'_, str>> {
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
    normal(host)
}

/// What `zn_sql::control::normal_host` answers, without a copy when `host` is already normal (the
/// usual case): the cache is asked with the borrowed host, so a hit allocates nothing.
fn normal(host: &str) -> Option<Cow<'_, str>> {
    let host = host.strip_suffix('.').unwrap_or(host);
    let valid = !host.is_empty()
        && host.len() <= MAX_HOST
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'));
    if !valid {
        return None;
    }
    Some(if host.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(host.to_ascii_lowercase())
    } else {
        Cow::Borrowed(host)
    })
}

fn unknown_host() -> Response {
    unknown_host_error().into_response()
}

/// `429 ZN-H428` with the `Retry-After` delay rounded up to whole seconds, at least one (a zero
/// would invite an immediate retry).
fn limited(wait: Duration) -> Response {
    let mut e = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        UNKNOWN_HOSTS_LIMITED,
        "too many lookups of sites that are not served here came from this network",
    )
    .fix("retry after the Retry-After delay");
    let up = u64::from(wait.subsec_nanos() > 0);
    let secs = wait.as_secs().saturating_add(up).max(1);
    e.retry_after = Some(Duration::from_secs(secs));
    e.into_response()
}

/// Middleware: resolves the tenant and inserts its [`zn_sql::query::TenantId`] into the request
/// extensions.
pub async fn layer(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let client = req.extensions().get::<ClientIp>().map(|c| c.0);
    // Clones of shared bytes, no copy: the host borrows from them while the request moves on.
    let authority = req.uri().authority().cloned();
    let header = match authority {
        Some(_) => None,
        None => req.headers().get(HOST).cloned(),
    };
    let Some(host) = request_host(authority.as_ref(), header.as_ref()) else {
        return unknown_host();
    };
    let control = state.control();
    let found = state
        .tenants()
        .resolve(&host, client, async || control.tenant_for_host(&host).await)
        .await;
    match found {
        Ok(Some(tenant)) => {
            req.extensions_mut().insert(tenant);
            next.run(req).await
        }
        Ok(None) => unknown_host(),
        Err(Refused::Limited(wait)) => limited(wait),
        Err(Refused::Lookup(e)) => ApiError::db(&e).into_response(),
    }
}

/// Warms the host cache from the control connection at start ([`TenantCache::warm`]) for at most
/// `deadline` (`ZN_TENANT_CACHE_WARM_MS`); the pages read stay, and a stop (the deadline or a
/// failure) is logged and leaves the other hosts to be looked up on first use, as without warming.
pub async fn warm(state: &AppState, deadline: Duration) {
    let control = state.control();
    let started = std::time::Instant::now();
    let warmed = state
        .tenants()
        .warm(deadline, async |after: &str, limit| {
            control.active_hosts(after, limit).await
        })
        .await;
    let (hosts, pages, ms) = (warmed.hosts, warmed.pages, started.elapsed().as_millis());
    let skipped = warmed.skipped;
    match warmed.end {
        WarmEnd::Done => tracing::info!(hosts, skipped, pages, ms, "host cache warmed"),
        WarmEnd::Deadline => tracing::warn!(
            hosts,
            skipped,
            pages,
            ms,
            "warming the host cache stopped at ZN_TENANT_CACHE_WARM_MS: the other hosts are looked up on first use"
        ),
        WarmEnd::Failed(e) => tracing::warn!(
            code = e.code(),
            hosts,
            skipped,
            pages,
            "warming the host cache failed: the other hosts are looked up on first use"
        ),
        WarmEnd::Off => {
            tracing::info!("host cache not warmed (ZN_TENANT_CACHE_WARM_MS or the TTL is 0)");
        }
    }
}

/// `404 ZN-H404`: no site at this address. Also the answer of the admission layer for a suspended
/// tenant ([`crate::admission::Refused::Suspended`]), so a caller never tells a suspended tenant from
/// a host nobody serves.
pub(crate) fn unknown_host_error() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        code::UNKNOWN_HOST,
        "no site is served at this address",
    )
}

// ── The request's host, one reading for every user | review of PR #403, N1 ──

/// The host the tenant layer resolves a request by: the target's authority, else its `Host`
/// header, through [`host_of`]; `None` when there is none or it is malformed (the layer then
/// answers `404`). A route that needs the host calls this with the same request parts, so it reads
/// exactly the host the tenant was picked by, normalisation included, and no request pays for
/// carrying it on routes that do not.
#[must_use]
pub fn request_host<'a>(
    authority: Option<&'a Authority>,
    header: Option<&'a HeaderValue>,
) -> Option<Cow<'a, str>> {
    let raw = match (authority, header) {
        (Some(a), _) => Some(a.as_str()),
        (None, Some(h)) => h.to_str().ok(),
        (None, None) => None,
    };
    raw.and_then(host_of)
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
        // A host already normal is borrowed, never copied.
        assert!(matches!(
            host_of("acme.example:443"),
            Some(Cow::Borrowed(_))
        ));
        assert!(matches!(host_of("Acme.example"), Some(Cow::Owned(_))));
    }

    #[test]
    fn hosts_normalise_exactly_as_the_control_table_does() {
        let long = "a".repeat(MAX_HOST);
        let longer = "a".repeat(MAX_HOST + 1);
        let cases = [
            "acme.example",
            "ACME.example",
            "acme.example.",
            "acme.example..",
            ".",
            "",
            "a_b.example",
            "a b",
            "::1",
            "2001:DB8::1",
            "x-y.example",
            "b\u{fc}ro.example",
            "tab\t.example",
            &long,
            &format!("{long}."),
            &longer,
        ];
        for host in cases {
            assert_eq!(
                normal(host).map(Cow::into_owned),
                zn_sql::control::normal_host(host),
                "{host:?}"
            );
        }
    }

    #[test]
    fn a_limited_client_gets_429_with_the_wait_rounded_up() {
        for (wait, header) in [
            (Duration::ZERO, "1"),
            (Duration::from_millis(1), "1"),
            (Duration::from_secs(20), "20"),
            (Duration::from_millis(20_001), "21"),
        ] {
            let answer = limited(wait);
            assert_eq!(answer.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(
                answer
                    .headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
                Some(header)
            );
        }
    }

    /// The route reads the host the layer resolved by: the authority first, else the header, both
    /// normalised (review of PR #403, N1).
    #[test]
    fn the_request_host_is_the_layers_reading() {
        let authority: Option<Authority> = "Acme.Example:8443".parse().ok();
        let header = HeaderValue::from_static("Other.Example.");
        assert_eq!(
            request_host(authority.as_ref(), Some(&header)),
            Some("acme.example".into())
        );
        assert_eq!(
            request_host(None, Some(&header)),
            Some("other.example".into())
        );
        let bad = HeaderValue::from_static("a:b");
        assert_eq!(request_host(None, Some(&bad)), None);
        assert_eq!(request_host(None, None), None);
    }
}
