//! The Fetch Metadata cross-site check (docs/decisions.md section 7).

use axum::http::header::{HOST, HeaderMap, ORIGIN};
use axum::http::{HeaderName, Method};

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// `true` when the request must be refused as cross-site:
///
/// - with `Sec-Fetch-Site`: anything but `same-origin` or `none` (a typed address or bookmark);
/// - without it: an unsafe method whose `Origin` is `null` or names another host than `Host`.
///   Safe methods and requests without `Origin` (non-browser clients) pass.
#[must_use]
pub fn cross_site(method: &Method, headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get(SEC_FETCH_SITE) {
        return !matches!(site.to_str(), Ok("same-origin" | "none"));
    }
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return false;
    }
    let Some(origin) = headers.get(ORIGIN) else {
        return false;
    };
    let Ok(origin) = origin.to_str() else {
        return true;
    };
    let Some((_, origin_host)) = origin.split_once("://") else {
        // `null` (sandboxed frames, some redirects) or garbage.
        return true;
    };
    let host = headers.get(HOST).and_then(|h| h.to_str().ok());
    host.is_none_or(|host| !origin_host.eq_ignore_ascii_case(host))
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(HeaderName::from_static(k), HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn fetch_metadata_allows_only_same_origin_and_none() {
        for (site, refused) in [
            ("same-origin", false),
            ("none", false),
            ("same-site", true),
            ("cross-site", true),
            ("SAME-ORIGIN", true),
            ("", true),
        ] {
            let h = headers(&[("sec-fetch-site", site)]);
            assert_eq!(cross_site(&Method::POST, &h), refused, "{site}");
            assert_eq!(cross_site(&Method::GET, &h), refused, "{site} on GET");
        }
        let mut h = HeaderMap::new();
        h.insert(
            SEC_FETCH_SITE,
            HeaderValue::from_bytes(b"\xff").expect("opaque byte"),
        );
        assert!(cross_site(&Method::GET, &h));
    }

    #[test]
    fn without_fetch_metadata_unsafe_methods_compare_origin_and_host() {
        let same = headers(&[
            ("origin", "https://acme.example.com"),
            ("host", "acme.example.com"),
        ]);
        assert!(!cross_site(&Method::POST, &same));
        let case = headers(&[
            ("origin", "https://ACME.example.com"),
            ("host", "acme.example.com"),
        ]);
        assert!(!cross_site(&Method::POST, &case));
        let port = headers(&[
            ("origin", "http://localhost:8080"),
            ("host", "localhost:8080"),
        ]);
        assert!(!cross_site(&Method::DELETE, &port));
        let other = headers(&[
            ("origin", "https://other.example.com"),
            ("host", "acme.example.com"),
        ]);
        assert!(cross_site(&Method::POST, &other));
        assert!(!cross_site(&Method::GET, &other), "safe methods pass");
        assert!(!cross_site(&Method::HEAD, &other));
        assert!(!cross_site(&Method::OPTIONS, &other));
        let null = headers(&[("origin", "null"), ("host", "acme.example.com")]);
        assert!(cross_site(&Method::PUT, &null));
        let no_host = headers(&[("origin", "https://acme.example.com")]);
        assert!(cross_site(&Method::PATCH, &no_host));
        // Non-browser clients send no Origin.
        assert!(!cross_site(
            &Method::POST,
            &headers(&[("host", "acme.example.com")])
        ));
        let mut opaque = HeaderMap::new();
        opaque.insert(
            ORIGIN,
            HeaderValue::from_bytes(b"https://\xff").expect("opaque byte"),
        );
        assert!(cross_site(&Method::POST, &opaque));
    }
}
