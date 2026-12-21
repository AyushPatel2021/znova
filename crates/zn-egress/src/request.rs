//! An outbound request as callers build it. No third-party type appears here.

use std::fmt;

use std::sync::Arc;

use crate::destination::Destination;
use crate::error::EgressError;
use crate::limits::Limits;
use crate::secret::{Secret, SecretValue};
use crate::source::BodySource;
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
    /// A stored secret in its template, opened per hop (docs/decisions.md 7.6 "Opening").
    Secret(SecretValue),
}

/// What a header value puts on the wire: text as it is, or a secret opened for the hop.
pub(crate) enum Wire<'a> {
    Text(&'a str),
    Secret(&'a SecretValue),
}

/// A request header value. A sensitive value (a token, a key) is never logged or shown by `Debug`,
/// and is dropped when a redirect leaves the origin it was meant for.
///
/// A stored secret is a value too ([`HeaderValue::secret`]): a secret reference and a template such
/// as `Bearer {{secret}}`, opened only right before a hop's connection and only for one of the
/// secret's bound origins; otherwise it behaves like a sensitive value.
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
        matches!(self.0, Repr::Sensitive(_) | Repr::Secret(_))
    }

    /// The stored secret this value carries, if it is one.
    pub(crate) fn secret_value(&self) -> Option<&SecretValue> {
        match &self.0 {
            Repr::Secret(s) => Some(s),
            _ => None,
        }
    }

    /// What to put on the wire; a secret is opened by the hop that sends it.
    pub(crate) fn wire(&self) -> Wire<'_> {
        match &self.0 {
            Repr::Plain(v) | Repr::Sensitive(v) => Wire::Text(v),
            Repr::Secret(s) => Wire::Secret(s),
        }
    }

    #[cfg(test)]
    pub(crate) fn open(&self) -> &str {
        match self.wire() {
            Wire::Text(v) => v,
            Wire::Secret(_) => "",
        }
    }
}

impl fmt::Debug for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Repr::Plain(v) => write!(f, "{v:?}"),
            Repr::Sensitive(_) => f.write_str("<sensitive>"),
            Repr::Secret(s) => write!(f, "{s:?}"),
        }
    }
}

// ── Stored secrets | decisions 7.6 slice 2 ──
impl HeaderValue {
    /// The stored `secret` in `template`, which holds `{{secret}}` exactly once in header text
    /// (`Bearer {{secret}}`). Opened only right before a hop's connection, and only when the hop's
    /// origin is one of the secret's: the first hop off them is `ZN-G870`, a redirect off them
    /// `ZN-G871`; a redirect to another of them keeps it. Never logged or shown by `Debug`.
    ///
    /// # Errors
    /// `ZN-G875` for another template.
    pub fn secret(secret: Arc<dyn Secret>, template: &str) -> Result<Self, EgressError> {
        SecretValue::new(secret, template).map(|s| Self(Repr::Secret(s)))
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
    /// The tenant the request is made for (its fair shares); `None`: the operator's own call.
    pub(crate) tenant: Option<Tenant>,
    /// Which cross-origin redirects the caller allows beyond the defaults.
    pub(crate) redirects: Redirects,
}

/// A request body with its content type.
#[derive(Clone)]
pub(crate) struct Body {
    pub(crate) content_type: String,
    pub(crate) data: Data,
}

/// Where a request body's bytes are: in memory, or in a source read as they are sent.
#[derive(Clone)]
pub(crate) enum Data {
    Bytes(Vec<u8>),
    Source(Arc<dyn BodySource>),
}

impl Body {
    /// A body held in memory.
    pub(crate) fn bytes(content_type: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self {
            content_type: content_type.into(),
            data: Data::Bytes(bytes),
        }
    }

    /// The body's length in bytes, its `Content-Length`.
    pub(crate) fn len(&self) -> u64 {
        match &self.data {
            Data::Bytes(bytes) => bytes.len() as u64,
            Data::Source(source) => source.len(),
        }
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The bytes may hold personal data or tokens: only their size is shown.
        f.debug_struct("Body")
            .field("content_type", &self.content_type)
            .field("len", &self.len())
            .field("streamed", &matches!(self.data, Data::Source(_)))
            .finish()
    }
}

impl Request {
    /// A request made for `caller` (a tenant, or the operator's own call: there is no default), with
    /// no headers or body and [`Limits::default`].
    #[must_use]
    pub fn new(
        method: Method,
        url: impl Into<String>,
        destination: Destination,
        caller: Caller,
    ) -> Self {
        Self {
            method,
            url: url.into(),
            destination,
            headers: Vec::new(),
            body: None,
            limits: Limits::default(),
            tenant: caller.tenant(),
            redirects: Redirects::default(),
        }
    }

    #[must_use]
    pub fn get(url: impl Into<String>, destination: Destination, caller: Caller) -> Self {
        Self::new(Method::Get, url, destination, caller)
    }

    #[must_use]
    pub fn post(url: impl Into<String>, destination: Destination, caller: Caller) -> Self {
        Self::new(Method::Post, url, destination, caller)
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
        self.body = Some(Body::bytes(content_type, bytes));
        self
    }

    #[must_use]
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Lets a 307 or 308 redirect to another origin resend the body. By default it is refused
    /// (`ZN-G826`): the body (a file, prompt text) would reach a server the caller never named.
    #[must_use]
    pub fn resend_body_across_origins(mut self) -> Self {
        self.redirects.body_across_origins = true;
        self
    }

    /// Lets an operator request follow a redirect off its endpoint's origin; the next hop is then a
    /// public destination with every public check. By default it is refused (`ZN-G826`).
    #[must_use]
    pub fn leave_operator_on_redirect(mut self) -> Self {
        self.redirects.leave_operator = true;
        self
    }
}

// ── streaming | decisions 7.8 "Egress streaming" ──
impl Request {
    /// Sets a body read from `source` as it is sent, with its content type: never held in memory,
    /// its `Content-Length` the source's declared length. Each hop that sends it opens the source
    /// again (a same-origin `307` or `308` resends it from the start). A source that yields fewer or
    /// more bytes than it declares cuts the request (`ZN-G828`).
    #[must_use]
    pub fn body_from(
        mut self,
        content_type: impl Into<String>,
        source: Arc<dyn BodySource>,
    ) -> Self {
        self.body = Some(Body {
            content_type: content_type.into(),
            data: Data::Source(source),
        });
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
            .field("tenant", &self.tenant)
            .field("redirects", &self.redirects)
            .finish()
    }
}

/// The tenant a request or connection is made for: the key of its fair shares (resolver slots,
/// requests in flight, body bytes in flight) and a field of its log lines. Callers build it from the
/// tenant id they hold (`Tenant(tenant_id.0)`); this crate does not depend on zn-sql, which uses it
/// in its tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tenant(pub i64);

/// Who a request is made for, chosen when it is built: a tenant (its fair shares, breakers and log
/// lines), or the operator's own call (the deployment's key).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Caller {
    Operator,
    Tenant(Tenant),
}

impl Caller {
    pub(crate) fn tenant(self) -> Option<Tenant> {
        match self {
            Self::Operator => None,
            Self::Tenant(tenant) => Some(tenant),
        }
    }
}

/// The cross-origin redirects a request may follow beyond the defaults (docs/decisions.md 7.2
/// "Redirects by hand").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Redirects {
    /// A 307 or 308 to another origin may resend the body.
    pub(crate) body_across_origins: bool,
    /// An operator request may follow a redirect off its origin (the next hop is public).
    pub(crate) leave_operator: bool,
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
        let r = Request::post(
            "https://a.test/hook?token=canary-q",
            Destination::Public,
            Caller::Operator,
        )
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
            Request::get(
                "not a url?token=canary-q",
                Destination::Public,
                Caller::Operator
            )
        );
        assert!(bad.contains(r#"origin: "<invalid url>""#), "{bad}");
        assert!(!bad.contains("canary-q"), "{bad}");
        assert_eq!(r.headers[0].0, "authorization");
        assert!(r.headers[0].1.is_sensitive());
        assert_eq!(r.headers[0].1.open(), "Bearer canary-h");
        assert!(!r.headers[1].1.is_sensitive());
        assert_eq!(r.headers[1].1.open(), "application/json");
    }

    struct Spool;

    impl BodySource for Spool {
        fn len(&self) -> u64 {
            5
        }

        fn open(&self) -> crate::Opening {
            Box::pin(async { Err(std::io::ErrorKind::NotFound.into()) })
        }
    }

    #[test]
    fn a_source_body_shows_its_length_only() {
        let r = Request::new(
            Method::Put,
            "https://a.test/t/1/canary-key",
            Destination::Public,
            Caller::Operator,
        )
        .body_from("application/octet-stream", Arc::new(Spool));
        let debug = format!("{r:?}");
        assert!(debug.contains("len: 5, streamed: true"), "{debug}");
        assert!(!debug.contains("canary"), "{debug}");
        let body = r.body.expect("a body");
        assert_eq!(body.len(), 5);
        assert!(!Spool.is_empty());
        let plain = Body::bytes("text/plain", b"abc".to_vec());
        assert_eq!(plain.len(), 3);
        assert!(format!("{plain:?}").contains("streamed: false"));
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
            Request::get("https://a.test", Destination::Public, Caller::Operator).method,
            Method::Get
        );
        let r = Request::post("https://a.test", Destination::Public, Caller::Operator)
            .limits(Limits::default().redirects(0));
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.limits.redirect_limit(), 0);
        assert!(r.body.is_none());
    }
}
