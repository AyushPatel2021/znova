//! An outbound request as callers build it. No third-party type appears here.

use std::fmt;

use crate::destination::Destination;
use crate::limits::Limits;
use crate::target::Target;

/// The request methods egress sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Repr {
    Plain(String),
    Sensitive(String),
}

/// A request header value. A sensitive value (a token, a key) is never logged or shown by `Debug`,
/// and is dropped when a redirect leaves the origin it was meant for.
///
/// Stored secrets plug in here: a value built from a secret reference and a template such as
/// `Bearer {{secret}}`, opened only when the request is sent, behaves like a sensitive value. It joins
/// as another constructor once secret storage exists, so callers do not change.
#[derive(Clone, PartialEq, Eq)]
pub struct HeaderValue(Repr);

impl HeaderValue {
    /// A value that may be logged, such as `Accept: application/json`.
    #[must_use]
    pub fn plain(value: impl Into<String>) -> Self {
        Self(Repr::Plain(value.into()))
    }

    /// A value that must never be logged or follow a redirect to another origin.
    #[must_use]
    pub fn sensitive(value: impl Into<String>) -> Self {
        Self(Repr::Sensitive(value.into()))
    }

    pub(crate) fn is_sensitive(&self) -> bool {
        matches!(self.0, Repr::Sensitive(_))
    }

    /// The value to put on the wire, opened at send time.
    pub(crate) fn open(&self) -> &str {
        match &self.0 {
            Repr::Plain(v) | Repr::Sensitive(v) => v,
        }
    }
}

impl fmt::Debug for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Repr::Plain(v) => write!(f, "{v:?}"),
            Repr::Sensitive(_) => f.write_str("<sensitive>"),
        }
    }
}

/// One outbound HTTP request.
#[derive(Clone)]
pub struct Request {
    pub(crate) method: Method,
    pub(crate) url: String,
    pub(crate) destination: Destination,
    pub(crate) headers: Vec<(String, HeaderValue)>,
    pub(crate) body: Option<Body>,
    pub(crate) limits: Limits,
}

/// A request body with its content type.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Body {
    pub(crate) content_type: String,
    pub(crate) bytes: Vec<u8>,
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The bytes may hold personal data or tokens: only their size is shown.
        f.debug_struct("Body")
            .field("content_type", &self.content_type)
            .field("len", &self.bytes.len())
            .finish()
    }
}

impl Request {
    /// A request with no headers or body and [`Limits::default`].
    #[must_use]
    pub fn new(method: Method, url: impl Into<String>, destination: Destination) -> Self {
        Self {
            method,
            url: url.into(),
            destination,
            headers: Vec::new(),
            body: None,
            limits: Limits::default(),
        }
    }

    #[must_use]
    pub fn get(url: impl Into<String>, destination: Destination) -> Self {
        Self::new(Method::Get, url, destination)
    }

    #[must_use]
    pub fn post(url: impl Into<String>, destination: Destination) -> Self {
        Self::new(Method::Post, url, destination)
    }

    /// Adds a header. Names are case-insensitive; adding one twice sends both values. The egress layer
    /// sets `host`, `content-length`, `content-type` (from [`Request::body`]) and the
    /// connection headers itself and refuses them here at send time.
    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: HeaderValue) -> Self {
        self.headers.push((name.into().to_ascii_lowercase(), value));
        self
    }

    /// Sets the body and its content type.
    #[must_use]
    pub fn body(mut self, content_type: impl Into<String>, bytes: Vec<u8>) -> Self {
        self.body = Some(Body {
            content_type: content_type.into(),
            bytes,
        });
        self
    }

    #[must_use]
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The path and query may hold tokens and header values credentials: only the origin, the
        // header names and the body's type and size are shown.
        let origin = Target::parse(&self.url)
            .map_or_else(|_| "<invalid url>".to_owned(), |t| t.origin.to_string());
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("origin", &origin)
            .field("destination", &self.destination)
            .field("headers", &header_names(&self.headers))
            .field("body", &self.body)
            .field("limits", &self.limits)
            .finish()
    }
}

/// The names of `headers`, in order, for `Debug` output that never shows a value.
pub(crate) fn header_names(headers: &[(String, HeaderValue)]) -> Vec<&str> {
    headers.iter().map(|(name, _)| name.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_values_never_show() {
        let r = Request::post("https://a.test/hook?token=canary-q", Destination::Public)
            .header("Authorization", HeaderValue::sensitive("Bearer canary-h"))
            .header("Accept", HeaderValue::plain("application/json"))
            .body("application/json", b"{\"canary-b\":1}".to_vec());
        let debug = format!("{r:?}");
        for hidden in [
            "canary-h", "canary-b", "canary-q", "token", "/hook", "Bearer",
        ] {
            assert!(!debug.contains(hidden), "{hidden} in {debug}");
        }
        assert!(debug.contains(r#"origin: "https://a.test""#), "{debug}");
        assert!(
            debug.contains(r#"headers: ["authorization", "accept"]"#),
            "{debug}"
        );
        assert!(debug.contains("method: Post"), "{debug}");
        assert!(debug.contains("destination: Public"), "{debug}");
        assert!(debug.contains("len: 14"), "{debug}");
        assert!(debug.contains("limits: Limits {"), "{debug}");
        let bad = format!(
            "{:?}",
            Request::get("not a url?token=canary-q", Destination::Public)
        );
        assert!(bad.contains(r#"origin: "<invalid url>""#), "{bad}");
        assert!(!bad.contains("canary-q"), "{bad}");
        assert_eq!(r.headers[0].0, "authorization");
        assert!(r.headers[0].1.is_sensitive());
        assert_eq!(r.headers[0].1.open(), "Bearer canary-h");
        assert!(!r.headers[1].1.is_sensitive());
        assert_eq!(r.headers[1].1.open(), "application/json");
    }

    #[test]
    fn methods_and_constructors() {
        let names: Vec<_> = [
            Method::Get,
            Method::Head,
            Method::Post,
            Method::Put,
            Method::Patch,
            Method::Delete,
        ]
        .iter()
        .map(|m| m.as_str())
        .collect();
        assert_eq!(names, ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"]);
        assert_eq!(
            Request::get("https://a.test", Destination::Public).method,
            Method::Get
        );
        let r = Request::post("https://a.test", Destination::Public)
            .limits(Limits::default().redirects(0));
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.limits.redirect_limit(), 0);
        assert!(r.body.is_none());
    }
}
