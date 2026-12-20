//! One HTTP/1.1 exchange over a connection that is already open (and checked): send the request, read
//! the head within the read timeout, check the size, length and content type, then read the body
//! within the cap or hand it out as a stream within one window of the body budget.

use std::pin::pin;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::header::{
    ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderName, LOCATION, USER_AGENT,
};
use hyper::{HeaderMap, Request as HttpRequest};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::body::{self, Count, Full, Outgoing};
use crate::budget::{Budget, Key};
use crate::error::{EgressError, LengthProblem};
use crate::limits::{Limits, MAX_HEAD, MAX_HEADERS};
use crate::redirect::{self, Hop};
use crate::request::{Data, Wire};
use crate::source::{SourceBody, Upload};
use crate::stream::{Chunks, Driver, Held};

/// Headers only this crate sets: the framing and connection headers, which a caller could otherwise
/// use to smuggle a second request or reach another virtual host.
const RESERVED: [&str; 11] = [
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "proxy-connection",
    "proxy-authorization",
];

/// The head and body of one response.
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Content,
}

/// A response body: read whole, or handed out as a stream.
pub(crate) enum Content {
    Whole(Vec<u8>),
    Stream(Box<Chunks>),
}

impl Content {
    /// The bytes read so far (a stream's are counted when it ends).
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Whole(bytes) => bytes.len(),
            Self::Stream(_) => 0,
        }
    }
}

/// How the final response's body is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Whole,
    Stream,
}

/// A request ready for the wire, with what its source body reports, if it has one.
pub(crate) struct Built {
    pub(crate) request: HttpRequest<Outgoing>,
    pub(crate) upload: Option<(Upload, u64)>,
}

impl Answer {
    /// The redirect target, when this answer is a redirect the caller wants followed.
    pub(crate) fn location(&self) -> Option<Result<&str, ()>> {
        self.headers
            .get(LOCATION)
            .map(|v| v.to_str().map_err(|_| ()))
    }
}

/// Builds the wire request; refuses invalid and reserved headers before any connection is opened.
/// A stored secret is only checked against the hop's origin here (`ZN-G870`): [`open_secrets`] adds
/// it once the hop holds its slots, right before the connection.
pub(crate) fn build(hop: &Hop) -> Result<Built, EgressError> {
    let mut request = HttpRequest::builder()
        .method(hop.method.as_str())
        .uri(hop.target.path.as_str())
        .header(HOST, hop.target.origin.host_header());
    let invalid = |name: &str| EgressError::InvalidHeader {
        name: name.to_owned(),
    };
    let mut agent = false;
    let mut encoding = false;
    for (name, value) in &hop.headers {
        if RESERVED.contains(&name.as_str()) {
            return Err(EgressError::ReservedHeader { name: name.clone() });
        }
        let header = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid(name))?;
        agent |= header == USER_AGENT;
        encoding |= header == ACCEPT_ENCODING;
        match value.wire() {
            Wire::Text(text) => {
                let mut wire =
                    hyper::header::HeaderValue::from_str(text).map_err(|_| invalid(name))?;
                wire.set_sensitive(value.is_sensitive());
                request = request.header(header, wire);
            }
            Wire::Secret(secret) => {
                let origin = hop.target.origin.canonical();
                if !secret.allows(&origin) {
                    return Err(EgressError::SecretOffOrigin {
                        name: secret.name().to_owned(),
                        origin,
                    });
                }
            }
        }
    }
    if !agent {
        request = request.header(USER_AGENT, "znova");
    }
    if !encoding {
        // Nothing here decodes a compressed body, and the cap counts what arrives.
        request = request.header(ACCEPT_ENCODING, "identity");
    }
    let mut upload = None;
    let outgoing = match &hop.body {
        Some(body) => {
            let value = hyper::header::HeaderValue::from_str(&body.content_type)
                .map_err(|_| invalid("content-type"))?;
            request = request
                .header(CONTENT_TYPE, value)
                .header(CONTENT_LENGTH, body.len());
            match &body.data {
                Data::Bytes(bytes) => Outgoing::Full(Full::new(bytes.clone())),
                Data::Source(source) => {
                    // Opened by the connection's first poll, so a hop that never connects never
                    // opens it.
                    let watch = Upload::default();
                    upload = Some((watch.clone(), source.len()));
                    Outgoing::Source(Box::new(SourceBody::new(source.as_ref(), watch)))
                }
            }
        }
        None if matches!(hop.method.as_str(), "POST" | "PUT" | "PATCH") => {
            request = request.header(CONTENT_LENGTH, 0);
            Outgoing::Full(Full::new(Vec::new()))
        }
        None => Outgoing::Full(Full::new(Vec::new())),
    };
    let request = request.body(outgoing).map_err(|e| EgressError::Protocol {
        origin: hop.target.origin.to_string(),
        detail: e.to_string(),
    })?;
    Ok(Built { request, upload })
}

/// Opens the stored secrets of `hop` onto `request` (built by [`build`]), each checked against the
/// hop's origin again: called once the hop holds its slots and passed its breaker, right before the
/// connection, so a value is opened only for a request that goes out and never waits in a queue.
/// Returns how many were opened. `ZN-G870`, `ZN-G872` to `ZN-G874`, `ZN-G876`.
pub(crate) fn open_secrets(
    hop: &Hop,
    request: &mut HttpRequest<Outgoing>,
) -> Result<u64, EgressError> {
    let origin = hop.target.origin.canonical();
    let mut opened = 0;
    for (name, value) in &hop.headers {
        let Some(secret) = value.secret_value() else {
            continue;
        };
        let header = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| EgressError::InvalidHeader { name: name.clone() })?;
        request.headers_mut().append(header, secret.wire(&origin)?);
        opened += 1;
    }
    Ok(opened)
}

/// What one exchange needs past its connection and request.
pub(crate) struct Exchange<'a> {
    pub(crate) limits: &'a Limits,
    pub(crate) origin: &'a str,
    /// A redirect will be followed: its body is not read.
    pub(crate) follow: bool,
    pub(crate) bytes: Bytes<'a>,
    pub(crate) mode: Mode,
    /// The request's total deadline, which a streamed body must end by.
    pub(crate) deadline: tokio::time::Instant,
}

/// Sends `built` over `io` and reads the answer within the limits. A redirect that will be followed
/// is answered without reading its body.
pub(crate) async fn exchange<IO>(
    io: IO,
    built: Built,
    x: &Exchange<'_>,
) -> Result<Answer, EgressError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Built { request, upload } = built;
    // A source body keeps one window of the body budget while it is sent.
    let mut upload_share = match &upload {
        Some((_, len)) => Some(x.bytes.window_for(Some(*len)).await?),
        None => None,
    };
    let upload = upload.map(|(watch, _)| watch);
    let is_head = request.method() == hyper::Method::HEAD;
    let (response, driver) = send(io, request, upload.as_ref(), x).await?;
    let status = response.status().as_u16();
    let (parts, incoming) = response.into_parts();
    let mut answer = Answer {
        status,
        headers: parts.headers,
        body: Content::Whole(Vec::new()),
    };
    if x.follow && redirect::is_redirect(status) {
        return Ok(answer);
    }
    let shape = Shape::check(&answer.headers, status, is_head, x)?;
    match x.mode {
        Mode::Stream => {
            let window = if shape.bodiless {
                None
            } else {
                Some(x.bytes.window_for(shape.expect).await?)
            };
            let held = Held {
                window,
                upload: upload_share.take(),
                driver: Some(driver),
                ..Held::default()
            };
            answer.body = Content::Stream(Box::new(Chunks::new(
                incoming,
                shape.count(),
                x.limits.read_timeout(),
                x.deadline,
                x.origin,
                x.bytes.window_usize(),
                held,
            )));
        }
        Mode::Whole if !is_head => {
            answer.body = Content::Whole(read_whole(incoming, &shape, upload.as_ref(), x).await?);
        }
        Mode::Whole => {}
    }
    drop(upload_share);
    Ok(answer)
}

/// Opens HTTP/1.1 over `io`, sends `request` and waits for the response head. The connection task
/// ends with the returned driver.
async fn send<IO>(
    io: IO,
    request: HttpRequest<Outgoing>,
    upload: Option<&Upload>,
    x: &Exchange<'_>,
) -> Result<(hyper::Response<Incoming>, Driver), EgressError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let origin = x.origin;
    let protocol = |e: hyper::Error| EgressError::Protocol {
        origin: origin.to_owned(),
        detail: e.to_string(),
    };
    let (mut sender, connection) = http1::Builder::new()
        .max_header_size(MAX_HEAD)
        .max_headers(MAX_HEADERS)
        // Read and write buffers stay within one stream window (at least the head's limit).
        .max_buf_size(x.bytes.window_usize().max(MAX_HEAD))
        .handshake::<_, Outgoing>(TokioIo::new(io))
        .await
        .map_err(protocol)?;
    // The connection task ends with the exchange: dropping the guard aborts it on every path.
    let driver = Driver(tokio::spawn(connection).abort_handle());
    let response = wait_head(
        sender.send_request(request),
        upload,
        x.limits.read_timeout(),
    )
    .await;
    let response = match response {
        Some(Ok(response)) => response,
        Some(Err(e)) => return Err(cut(upload, origin, protocol(e))),
        None => {
            let e = EgressError::ReadTimeout {
                origin: origin.to_owned(),
            };
            return Err(cut(upload, origin, e));
        }
    };
    Ok((response, driver))
}

/// What a source body reported wins over how the HTTP layer saw its failure.
fn cut(upload: Option<&Upload>, origin: &str, e: EgressError) -> EgressError {
    match upload.and_then(Upload::problem) {
        Some(problem) => EgressError::BodySource {
            origin: origin.to_owned(),
            problem,
        },
        None => e,
    }
}

/// What a response head says about its body, checked against the request's limits.
struct Shape {
    /// The declared `Content-Length`, already checked against the cap of a whole read.
    known: Option<usize>,
    /// The length the body must have: the exact length of a `2xx` answer, or the declared one.
    expect: Option<u64>,
    bodiless: bool,
}

impl Shape {
    /// Refuses a `2xx` answer declaring another length than the exact one (`ZN-G829`), a whole read
    /// declaring more than its cap (`ZN-G814`) and a content type not accepted (`ZN-G815`).
    fn check(
        headers: &HeaderMap,
        status: u16,
        is_head: bool,
        x: &Exchange<'_>,
    ) -> Result<Self, EgressError> {
        let (limits, origin) = (x.limits, x.origin);
        let declared = headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        // The request's exact length binds a successful answer only: an error page keeps its own.
        let exact = limits
            .exact()
            .filter(|_| (200..300).contains(&status) && status != 204);
        if let (Some(declared), Some(expected)) = (declared, exact)
            && declared != expected
        {
            return Err(EgressError::Length {
                origin: origin.to_owned(),
                problem: LengthProblem::Declared { declared, expected },
            });
        }
        // A streamed body is never held, so only a whole read is capped.
        if x.mode == Mode::Whole && declared.is_some_and(|n| n > limits.body_cap() as u64) {
            return Err(EgressError::TooLarge {
                origin: origin.to_owned(),
                limit: limits.body_cap(),
            });
        }
        let bodiless = is_head || matches!(status, 204 | 304) || declared == Some(0);
        if !bodiless && !redirect::is_redirect(status) {
            let found = headers
                .get(CONTENT_TYPE)
                .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
            if !limits.accepts(found.as_deref()) {
                return Err(EgressError::ContentType {
                    origin: origin.to_owned(),
                    status,
                    found,
                });
            }
        }
        Ok(Self {
            known: declared.and_then(|n| usize::try_from(n).ok()),
            expect: if bodiless { None } else { exact.or(declared) },
            bodiless,
        })
    }

    fn count(&self) -> Count {
        Count::new(self.expect)
    }
}

/// Reads a whole body within the cap, its bytes reserved first.
async fn read_whole(
    incoming: Incoming,
    shape: &Shape,
    upload: Option<&Upload>,
    x: &Exchange<'_>,
) -> Result<Vec<u8>, EgressError> {
    let (limits, origin) = (x.limits, x.origin);
    // The bytes this body may take are reserved first (audit2 E3): the declared length, or the cap
    // when none is declared; a body that cannot have one reserves nothing.
    let reserve = if shape.bodiless {
        0
    } else {
        shape.known.unwrap_or(limits.body_cap())
    };
    let _bytes = x
        .bytes
        .budget
        .body(x.bytes.tenant, u64::try_from(reserve).unwrap_or(u64::MAX))
        .await?;
    let read = body::read(
        incoming,
        limits.body_cap(),
        shape.known,
        shape.count(),
        limits.read_timeout(),
        origin,
    )
    .await
    .map_err(|e| cut(upload, origin, e))?;
    // A source that failed after the server answered still cut the request.
    match upload.and_then(Upload::problem) {
        Some(problem) => Err(EgressError::BodySource {
            origin: origin.to_owned(),
            problem,
        }),
        None => Ok(read),
    }
}

/// Waits for the response head. Without a source body that is one read timeout; with one, the wait
/// starts again while the body makes progress, so a long upload is not taken for a silent server,
/// and a server that stops reading it (or a source that stalls) fails after one read timeout.
async fn wait_head<F: Future>(
    response: F,
    upload: Option<&Upload>,
    idle: Duration,
) -> Option<F::Output> {
    let mut response = pin!(response);
    let mut seen = upload.map_or(0, Upload::sent);
    loop {
        if let Ok(out) = tokio::time::timeout(idle, response.as_mut()).await {
            return Some(out);
        }
        let now = upload.map_or(0, Upload::sent);
        if now == seen {
            return None;
        }
        seen = now;
    }
}

/// Where the bytes of a body are reserved: the egress's budget, under the request's tenant, and the
/// window a streamed body takes at a time.
pub(crate) struct Bytes<'a> {
    pub(crate) budget: &'a Budget,
    pub(crate) tenant: Key,
    pub(crate) window: u64,
}

impl Bytes<'_> {
    /// One window for a streamed body of `len` bytes (a shorter body takes only its length).
    async fn window_for(&self, len: Option<u64>) -> Result<zn_fair::Share<Key>, EgressError> {
        let bytes = len.map_or(self.window, |n| n.min(self.window));
        self.budget.body(self.tenant, bytes).await
    }

    fn window_usize(&self) -> usize {
        usize::try_from(self.window).unwrap_or(usize::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::destination::Destination;
    use crate::request::{Body, HeaderValue, Method};
    use crate::target::Target;

    fn hop(headers: Vec<(&str, HeaderValue)>, body: Option<Body>, method: Method) -> Hop {
        Hop {
            target: Target::parse("https://a.test:8443/p?q=1").unwrap(),
            destination: Destination::Public,
            method,
            headers: headers
                .into_iter()
                .map(|(n, v)| (n.to_owned(), v))
                .collect(),
            body,
            redirects: crate::request::Redirects::default(),
        }
    }

    #[test]
    fn builds_host_agent_and_framing() {
        let r = build(&hop(
            vec![("x-key", HeaderValue::sensitive("k"))],
            Some(Body::bytes("application/json", b"{}".to_vec())),
            Method::Post,
        ))
        .unwrap()
        .request;
        assert_eq!(r.method(), "POST");
        assert_eq!(r.uri(), "/p?q=1");
        let h = r.headers();
        assert_eq!(h[HOST], "a.test:8443");
        assert_eq!(h[USER_AGENT], "znova");
        assert_eq!(h[ACCEPT_ENCODING], "identity");
        assert_eq!(h[CONTENT_TYPE], "application/json");
        assert_eq!(h[CONTENT_LENGTH], "2");
        assert!(h["x-key"].is_sensitive());
    }

    #[test]
    fn caller_agent_and_encoding_win_and_empty_posts_say_zero() {
        let r = build(&hop(
            vec![
                ("user-agent", HeaderValue::plain("module/1")),
                ("accept-encoding", HeaderValue::plain("gzip")),
            ],
            None,
            Method::Put,
        ))
        .unwrap()
        .request;
        let h = r.headers();
        assert_eq!(h.get_all(USER_AGENT).iter().count(), 1);
        assert_eq!(h[USER_AGENT], "module/1");
        assert_eq!(h[ACCEPT_ENCODING], "gzip");
        assert_eq!(h[CONTENT_LENGTH], "0");
        let get = build(&hop(vec![], None, Method::Get)).unwrap().request;
        assert!(get.headers().get(CONTENT_LENGTH).is_none());
    }

    #[test]
    fn reserved_and_invalid_headers_are_refused() {
        for name in RESERVED {
            let e = build(&hop(
                vec![(name, HeaderValue::plain("x"))],
                None,
                Method::Get,
            ))
            .err()
            .unwrap();
            assert_eq!(e.code(), "ZN-G810", "{name}");
        }
        for (name, value) in [
            ("bad name", "x"),
            ("x-ok", "line\r\nbreak"),
            ("x-ok", "nul\0"),
        ] {
            let e = build(&hop(
                vec![(name, HeaderValue::sensitive(value))],
                None,
                Method::Get,
            ))
            .err()
            .unwrap();
            assert_eq!(e.code(), "ZN-G809", "{name}");
            assert!(!e.to_string().contains("break"), "{e}");
        }
        let e = build(&hop(
            vec![],
            Some(Body::bytes("bad\ntype", vec![])),
            Method::Post,
        ))
        .err()
        .unwrap();
        assert_eq!(e.code(), "ZN-G809");
    }

    // ── stored secrets | decisions 7.6 slice 2 ──

    struct Counted(std::sync::atomic::AtomicUsize);

    impl crate::Secret for Counted {
        fn name(&self) -> &'static str {
            "billing-api"
        }
        fn allows(&self, origin: &str) -> bool {
            origin == "https://a.test:8443"
        }
        fn open(&self) -> Result<crate::Opened, crate::Refused> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(crate::Opened::new(b"canary-x".to_vec()))
        }
    }

    #[test]
    fn a_secret_is_checked_at_build_and_opened_only_by_open_secrets() {
        let secret = std::sync::Arc::new(Counted(std::sync::atomic::AtomicUsize::new(0)));
        let h = hop(
            vec![
                (
                    "authorization",
                    HeaderValue::secret(secret.clone(), "Bearer {{secret}}").unwrap(),
                ),
                ("accept", HeaderValue::plain("application/json")),
            ],
            None,
            Method::Get,
        );
        let mut r = build(&h).unwrap().request;
        assert!(
            !r.headers().contains_key("authorization"),
            "not opened at build"
        );
        assert_eq!(secret.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(open_secrets(&h, &mut r).unwrap(), 1);
        assert_eq!(r.headers()["authorization"], "Bearer canary-x");
        assert!(r.headers()["authorization"].is_sensitive());
        assert_eq!(secret.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        // A plain request opens nothing.
        let plain = hop(vec![], None, Method::Get);
        let mut r = build(&plain).unwrap().request;
        assert_eq!(open_secrets(&plain, &mut r).unwrap(), 0);
        // Another origin is refused at build, before anything is opened.
        let mut off = h;
        off.target = Target::parse("https://b.test/p").unwrap();
        assert_eq!(build(&off).err().map(|e| e.code()), Some("ZN-G870"));
        assert_eq!(secret.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
