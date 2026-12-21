//! Time, size and content limits of one request, redirects included.

use std::time::Duration;

use crate::error::EgressError;

/// The most redirects any request may follow.
pub const MAX_REDIRECTS: u8 = 3;
/// The largest response body any request may accept.
pub const MAX_BODY: usize = 256 * 1024 * 1024;
/// The largest response head (status line and headers).
pub(crate) const MAX_HEAD: usize = 64 * 1024;
/// The most response headers.
pub(crate) const MAX_HEADERS: usize = 100;

/// Which response content types a request accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ContentTypes {
    /// Media types (`type/subtype`, lower case, without parameters).
    Only(Vec<String>),
    /// Any type: for byte downloads whose type is the payload's own (object storage reads).
    Any,
}

/// The limits of one request. Start from [`Limits::default`] (10 s connect, 30 s read, 60 s total,
/// 10 MiB, 3 redirects, `application/json` only) and narrow or widen what the call needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    connect: Duration,
    read: Duration,
    total: Duration,
    max_body: usize,
    redirects: u8,
    content_types: ContentTypes,
    /// The exact body length a `2xx` answer must have (decisions 7.8 "Egress streaming").
    exact: Option<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            read: Duration::from_secs(30),
            total: Duration::from_secs(60),
            max_body: 10 * 1024 * 1024,
            redirects: MAX_REDIRECTS,
            content_types: ContentTypes::Only(vec!["application/json".to_owned()]),
            exact: None,
        }
    }
}

impl Limits {
    /// Resolving the name and opening the connection, TLS included.
    #[must_use]
    pub fn connect(mut self, timeout: Duration) -> Self {
        self.connect = timeout;
        self
    }

    /// The longest wait for the response head or for the next piece of the body.
    #[must_use]
    pub fn read(mut self, timeout: Duration) -> Self {
        self.read = timeout;
        self
    }

    /// The whole request, every redirect included.
    #[must_use]
    pub fn total(mut self, timeout: Duration) -> Self {
        self.total = timeout;
        self
    }

    /// The largest response body accepted, in bytes (at most [`MAX_BODY`]).
    #[must_use]
    pub fn max_body(mut self, bytes: usize) -> Self {
        self.max_body = bytes;
        self
    }

    /// How many redirects to follow (at most [`MAX_REDIRECTS`]); 0 returns a redirect response as is.
    #[must_use]
    pub fn redirects(mut self, count: u8) -> Self {
        self.redirects = count;
        self
    }

    /// The response content types accepted (`type/subtype`; parameters such as `charset` are ignored
    /// when matching).
    #[must_use]
    pub fn content_types(mut self, types: &[&str]) -> Self {
        self.content_types =
            ContentTypes::Only(types.iter().map(|t| t.to_ascii_lowercase()).collect());
        self
    }

    /// Accepts any response content type, and a response without one.
    #[must_use]
    pub fn any_content_type(mut self) -> Self {
        self.content_types = ContentTypes::Any;
        self
    }

    pub(crate) fn connect_timeout(&self) -> Duration {
        self.connect
    }

    pub(crate) fn read_timeout(&self) -> Duration {
        self.read
    }

    pub(crate) fn total_timeout(&self) -> Duration {
        self.total
    }

    pub(crate) fn body_cap(&self) -> usize {
        self.max_body
    }

    pub(crate) fn redirect_limit(&self) -> u8 {
        self.redirects
    }

    /// Whether a response's `Content-Type` value (`None`: no such header) is accepted: any value, or
    /// none, under [`Limits::any_content_type`]; otherwise one of the listed media types.
    pub(crate) fn accepts(&self, content_type: Option<&str>) -> bool {
        match &self.content_types {
            ContentTypes::Any => true,
            ContentTypes::Only(types) => content_type.is_some_and(|value| {
                let media = value
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                types.contains(&media)
            }),
        }
    }

    /// Refuses limits out of range.
    ///
    /// # Errors
    ///
    /// `ZN-G819` naming the limit.
    pub fn check(&self) -> Result<(), EgressError> {
        if self.connect.is_zero() || self.read.is_zero() || self.total.is_zero() {
            return Err(EgressError::Limits("timeouts must be above zero"));
        }
        if self.connect > self.total || self.read > self.total {
            return Err(EgressError::Limits(
                "connect and read timeouts must not exceed the total",
            ));
        }
        if self.max_body == 0 || self.max_body > MAX_BODY {
            return Err(EgressError::Limits("max_body must be 1 byte to 256 MiB"));
        }
        if self.redirects > MAX_REDIRECTS {
            return Err(EgressError::Limits("at most 3 redirects"));
        }
        if let ContentTypes::Only(types) = &self.content_types {
            let media = |t: &String| t.split_once('/').is_some_and(|(a, b)| token(a) && token(b));
            if types.is_empty() || !types.iter().all(media) {
                return Err(EgressError::Limits(
                    "content types must be a non-empty list of type/subtype",
                ));
            }
        }
        Ok(())
    }
}

fn token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
}

// ── streaming | decisions 7.8 "Egress streaming" ──
impl Limits {
    /// The exact body length a `2xx` answer with a body must have, such as a stored object's known
    /// size or a range's length: a `Content-Length` that differs is refused before the body is read,
    /// and a body that ends early or goes on past it is cut (`ZN-G829`). Other statuses (an error
    /// page, a redirect) keep their own length.
    #[must_use]
    pub fn exact_length(mut self, bytes: u64) -> Self {
        self.exact = Some(bytes);
        self
    }

    pub(crate) fn exact(&self) -> Option<u64> {
        self.exact
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let l = Limits::default();
        assert!(l.check().is_ok());
        assert_eq!(l.connect_timeout(), Duration::from_secs(10));
        assert_eq!(l.read_timeout(), Duration::from_secs(30));
        assert_eq!(l.total_timeout(), Duration::from_secs(60));
        assert_eq!(l.body_cap(), 10 * 1024 * 1024);
        assert_eq!(l.redirect_limit(), 3);
        assert_eq!(l.exact(), None);
        assert_eq!(Limits::default().exact_length(7).exact(), Some(7));
        assert!(Limits::default().exact_length(0).check().is_ok());
    }

    #[test]
    fn content_types_match_on_the_media_type() {
        let l = Limits::default().content_types(&["application/json", "Text/Plain"]);
        assert!(l.accepts(Some("application/json")));
        assert!(l.accepts(Some("Application/JSON; charset=utf-8")));
        assert!(l.accepts(Some(" text/plain ;q=1")));
        assert!(!l.accepts(Some("text/html")));
        assert!(!l.accepts(Some("application/json-seq")));
        assert!(!l.accepts(Some("")));
        assert!(!l.accepts(None));
        let any = Limits::default().any_content_type();
        assert!(any.accepts(Some("image/png")));
        assert!(any.accepts(None));
        assert!(Limits::default().any_content_type().check().is_ok());
    }

    #[test]
    fn out_of_range_limits_are_refused() {
        let refused = [
            Limits::default().connect(Duration::ZERO),
            Limits::default().read(Duration::ZERO),
            Limits::default().total(Duration::ZERO),
            Limits::default().total(Duration::from_secs(5)),
            Limits::default()
                .total(Duration::from_secs(20))
                .connect(Duration::from_secs(1)),
            Limits::default().max_body(0),
            Limits::default().max_body(MAX_BODY + 1),
            Limits::default().redirects(4),
            Limits::default().content_types(&[]),
            Limits::default().content_types(&["json"]),
            Limits::default().content_types(&["application/"]),
            Limits::default().content_types(&["application/json; charset=utf-8"]),
        ];
        for l in refused {
            assert_eq!(l.check().err().map(|e| e.code()), Some("ZN-G819"), "{l:?}");
        }
        let edge = Limits::default()
            .max_body(MAX_BODY)
            .redirects(0)
            .connect(Duration::from_millis(1))
            .read(Duration::from_secs(60))
            .content_types(&["application/vnd.api+json"]);
        assert!(edge.check().is_ok());
    }
}
