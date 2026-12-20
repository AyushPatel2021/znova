//! A response read completely within the request's limits.

use std::fmt;

use hyper::HeaderMap;

/// The final response of a request, after any redirects.
pub struct Response {
    pub(crate) status: u16,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
    pub(crate) origin: String,
    pub(crate) redirects: u8,
}

impl Response {
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The first value of a header (name case-insensitive), when it is visible ASCII text.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        first(&self.headers, name)
    }

    /// Every value of a header that is visible ASCII text, in order.
    #[must_use]
    pub fn headers(&self, name: &str) -> Vec<&str> {
        all(&self.headers, name)
    }

    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    #[must_use]
    pub fn into_body(self) -> Vec<u8> {
        self.body
    }

    /// The origin that answered (after redirects), e.g. `https://api.example.com`.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// How many redirects were followed.
    #[must_use]
    pub fn redirects(&self) -> u8 {
        self.redirects
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Headers and body may carry tokens or personal data: only their shape is shown.
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("origin", &self.origin)
            .field("headers", &self.headers.len())
            .field("body_len", &self.body.len())
            .field("redirects", &self.redirects)
            .finish()
    }
}

/// The first value of a header that is visible ASCII text.
pub(crate) fn first<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Every value of a header that is visible ASCII text, in order.
pub(crate) fn all<'a>(headers: &'a HeaderMap, name: &str) -> Vec<&'a str> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use hyper::header::{HeaderValue, SET_COOKIE};

    use super::*;

    #[test]
    fn accessors_and_debug() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.append(SET_COOKIE, HeaderValue::from_static("a=canary"));
        headers.append(SET_COOKIE, HeaderValue::from_static("b=2"));
        headers.append("x-bin", HeaderValue::from_bytes(b"\xff").unwrap());
        let r = Response {
            status: 201,
            headers,
            body: b"{}".to_vec(),
            origin: "https://a.test".to_owned(),
            redirects: 1,
        };
        assert_eq!(r.status(), 201);
        assert_eq!(r.content_type(), Some("application/json"));
        assert_eq!(r.header("Set-Cookie"), Some("a=canary"));
        assert_eq!(r.headers("set-cookie"), ["a=canary", "b=2"]);
        assert_eq!(r.header("x-bin"), None);
        assert_eq!(r.header("missing"), None);
        assert_eq!(r.origin(), "https://a.test");
        assert_eq!(r.redirects(), 1);
        assert_eq!(r.body(), b"{}");
        let debug = format!("{r:?}");
        assert!(!debug.contains("canary"), "{debug}");
        assert_eq!(r.into_body(), b"{}");
    }
}
