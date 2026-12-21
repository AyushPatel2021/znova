//! One HTTP/1.1 exchange over a connection that is already open (and checked): send the request, read
//! the head within the read timeout, check the size, length and content type, then read the body
//! within the cap or hand it out as a stream within one window of the body budget.

use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::header::{
    ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderName, LOCATION, USER_AGENT,
};
use hyper::{HeaderMap, Request as HttpRequest};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use zn_fair::Share;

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

/// A built request whose source body holds its window of the body budget ([`ready`]).
pub(crate) struct Ready {
    request: HttpRequest<Outgoing>,
    upload: Option<Sending>,
}

/// A source body on its way out: what it reports, its length, and its window while it holds one.
struct Sending {
    watch: Upload,
    len: u64,
    share: Option<Share<Key>>,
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
    ready: Ready,
    x: &Exchange<'_>,
) -> Result<Answer, EgressError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Ready {
        request,
        mut upload,
    } = ready;
    let is_head = request.method() == hyper::Method::HEAD;
    let watch = upload.as_ref().map(|s| s.watch.clone());
    let (response, driver) = send(io, request, watch.as_ref(), x).await?;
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
                Some(answer_share(x, x.bytes.window_bytes(shape.expect), upload.as_mut()).await?)
            };
            let held = Held {
                window,
                upload: upload.and_then(|s| s.share),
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
                watch,
                held,
            )));
        }
        Mode::Whole if !is_head => {
            answer.body = Content::Whole(read_whole(incoming, &shape, upload.as_mut(), x).await?);
        }
        Mode::Whole => {}
    }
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
    // The connection task ends with the exchange: dropping the guard aborts it on every path. It
    // also ends at the total deadline, so a stream nobody reads never keeps its socket past it.
    let driver =
        Driver(tokio::spawn(tokio::time::timeout_at(x.deadline, connection)).abort_handle());
    let response = wait_head(
        sender.send_request(request),
        upload,
        x.limits.read_timeout(),
    )
    .await;
    let response = match response {
        Some(Ok(response)) => response,
        Some(Err(e)) => return Err(cut(upload, origin, x.past_deadline(protocol(e)))),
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
pub(crate) fn cut(upload: Option<&Upload>, origin: &str, e: EgressError) -> EgressError {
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
    sending: Option<&mut Sending>,
    x: &Exchange<'_>,
) -> Result<Vec<u8>, EgressError> {
    let (limits, origin) = (x.limits, x.origin);
    let upload = sending.as_ref().map(|s| s.watch.clone());
    let upload = upload.as_ref();
    // The bytes this body may take are reserved first (audit2 E3): the declared length, or the cap
    // when none is declared; a body that cannot have one reserves nothing.
    let reserve = if shape.bodiless {
        0
    } else {
        shape.known.unwrap_or(limits.body_cap())
    };
    let _bytes = answer_share(x, u64::try_from(reserve).unwrap_or(u64::MAX), sending).await?;
    let read = body::read(
        incoming,
        limits.body_cap(),
        shape.known,
        shape.count(),
        limits.read_timeout(),
        origin,
    )
    .await
    .map_err(|e| cut(upload, origin, x.past_deadline(e)))?;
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
    /// The bytes of one window for a streamed body of `len` bytes (a shorter body takes only its
    /// length).
    fn window_bytes(&self, len: Option<u64>) -> u64 {
        len.map_or(self.window, |n| n.min(self.window))
    }

    fn window_usize(&self) -> usize {
        usize::try_from(self.window).unwrap_or(usize::MAX)
    }
}

// ── the body budget without hold-and-wait | rev143 MUST 1 ──

/// Gives a source body its window of the body budget before the connection is opened, so the wait
/// for it never holds an idle socket (`ZN-G823`).
pub(crate) async fn ready(built: Built, bytes: &Bytes<'_>) -> Result<Ready, EgressError> {
    let Built { request, upload } = built;
    let upload = match upload {
        Some((watch, len)) => Some(Sending {
            watch,
            len,
            share: Some(
                bytes
                    .budget
                    .body(bytes.tenant, bytes.window_bytes(Some(len)))
                    .await?,
            ),
        }),
        None => None,
    };
    Ok(Ready { request, upload })
}

/// Reserves `bytes` of the body budget for the answer without waiting on the budget while the
/// request body's window is held: two calls each holding one and waiting for the other's would
/// starve each other until `ZN-G823`. A body already sent gives its window back first (the normal
/// case: a server answers once it has read the body). An answer that comes earlier waits for its
/// bytes and for the rest of the body together: bytes free at once are taken beside the body's
/// window (`Settings::stream_window` is at most half a tenant's share, so one call always fits),
/// and once the body is sent its window is given back while the wait goes on. A body that fails or
/// stops moving for the read timeout meanwhile ends the request (`ZN-G828`, `ZN-G812`).
async fn answer_share(
    x: &Exchange<'_>,
    bytes: u64,
    sending: Option<&mut Sending>,
) -> Result<Share<Key>, EgressError> {
    let reserve = x.bytes.budget.body(x.bytes.tenant, bytes);
    let Some(sending) = sending.filter(|s| s.share.is_some()) else {
        return reserve.await;
    };
    if sending.watch.done(sending.len) {
        sending.share = None;
        return reserve.await;
    }
    let watch = sending.watch.clone();
    let mut reserve = pin!(reserve);
    let mut finish = pin!(watch.finished(sending.len, x.limits.read_timeout()));
    let first = std::future::poll_fn(|cx| {
        if let Poll::Ready(share) = reserve.as_mut().poll(cx) {
            return Poll::Ready(First::Reserved(share));
        }
        finish.as_mut().poll(cx).map(First::Sent)
    })
    .await;
    match first {
        First::Reserved(share) => share,
        First::Sent(true) => {
            sending.share = None;
            reserve.await
        }
        First::Sent(false) => Err(cut(
            Some(&watch),
            x.origin,
            EgressError::ReadTimeout {
                origin: x.origin.to_owned(),
            },
        )),
    }
}

/// What ended first while an early answer waited for its bytes.
enum First {
    Reserved(Result<Share<Key>, EgressError>),
    /// The request body was sent (`true`), or failed or stopped moving (`false`).
    Sent(bool),
}

// ── a break at the total deadline | rev143 ──

impl Exchange<'_> {
    /// `e`, or the total timeout (`ZN-G813`) when it is seen at or past the deadline: the
    /// connection's task is cut at that instant, as the request's own total timer fires, and the
    /// break it causes may be seen first: it must answer like that timer, never `ZN-G811` or
    /// `ZN-G829`.
    fn past_deadline(&self, e: EgressError) -> EgressError {
        if tokio::time::Instant::now() >= self.deadline {
            return EgressError::TotalTimeout {
                origin: self.origin.to_owned(),
            };
        }
        e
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

    // ── the body budget without hold-and-wait | rev143 MUST 1 ──

    const KIB: u64 = 1024;
    const TENANT: Key = Some(crate::request::Tenant(1));

    /// A 1 MiB budget for one tenant, whose waits for bytes last half a second.
    fn budget() -> Budget {
        Budget::new(&crate::Settings {
            body_bytes: 1024 * KIB,
            body_bytes_per_tenant: 1024 * KIB,
            body_wait: Duration::from_millis(500),
            ..crate::Settings::default()
        })
        .unwrap()
    }

    /// An exchange over `budget` whose read timeout is 100 ms.
    fn exchanging<'a>(budget: &'a Budget, limits: &'a Limits) -> Exchange<'a> {
        Exchange {
            limits,
            origin: "https://a.test:443",
            follow: false,
            bytes: Bytes {
                budget,
                tenant: TENANT,
                window: 256 * KIB,
            },
            mode: Mode::Stream,
            deadline: tokio::time::Instant::now() + Duration::from_secs(60),
        }
    }

    /// A source body of 1000 bytes holding `kib` KiB of the budget, `sent` bytes of it sent.
    async fn sending(budget: &Budget, kib: u64, sent: u64) -> Sending {
        let watch = Upload::default();
        watch
            .progress
            .store(sent, std::sync::atomic::Ordering::Relaxed);
        Sending {
            watch,
            len: 1000,
            share: Some(budget.body(TENANT, kib * KIB).await.unwrap()),
        }
    }

    fn quick() -> Limits {
        Limits::default().read(Duration::from_millis(100))
    }

    #[tokio::test]
    async fn a_sent_body_gives_its_window_back_before_the_answer_waits() {
        let (b, limits) = (budget(), quick());
        let x = exchanging(&b, &limits);
        // Another call holds the other half: holding this body's window while waiting for the
        // answer's would wait out the budget and fail with ZN-G823.
        let _other = b.body(TENANT, 512 * KIB).await.unwrap();
        let mut body = sending(&b, 512, 1000).await;
        let share = at_once(answer_share(&x, 512 * KIB, Some(&mut body))).unwrap();
        assert_eq!(share.permits(), 512);
        assert!(body.share.is_none());
        assert_eq!(b.bytes_stats().in_use, 1024);
        // Without a source body, or with its window already given back, it is a plain wait.
        drop(share);
        assert_eq!(answer_share(&x, KIB, None).await.unwrap().permits(), 1);
        assert_eq!(
            answer_share(&x, KIB, Some(&mut body))
                .await
                .unwrap()
                .permits(),
            1
        );
    }

    #[tokio::test]
    async fn an_early_answer_takes_free_bytes_beside_the_body_window() {
        let (b, limits) = (budget(), quick());
        let x = exchanging(&b, &limits);
        let mut body = sending(&b, 256, 10).await;
        let share = answer_share(&x, 256 * KIB, Some(&mut body)).await.unwrap();
        assert_eq!(share.permits(), 256);
        assert!(body.share.is_some(), "the body is still on its way");
        assert_eq!(b.bytes_stats().in_use, 512);
    }

    #[tokio::test]
    async fn an_early_answer_on_a_full_budget_waits_for_its_body_then_takes_its_window() {
        // Waits for bytes and for the body last a minute: only the steps below end the wait.
        let b = Budget::new(&crate::Settings {
            body_bytes: 1024 * KIB,
            body_bytes_per_tenant: 1024 * KIB,
            body_wait: Duration::from_secs(60),
            ..crate::Settings::default()
        })
        .unwrap();
        let limits = Limits::default();
        let x = exchanging(&b, &limits);
        let _other = b.body(TENANT, 512 * KIB).await.unwrap();
        let mut body = sending(&b, 512, 10).await;
        let watch = body.watch.clone();
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        // The answer's future borrows the body until it ends.
        let share = {
            let mut answer = std::pin::pin!(answer_share(&x, 512 * KIB, Some(&mut body)));
            assert!(answer.as_mut().poll(&mut cx).is_pending());
            // The rest of the body goes out in two steps, each made by the test before it polls.
            let step = |sent| {
                watch
                    .progress
                    .store(sent, std::sync::atomic::Ordering::Relaxed);
                watch.moved.notify_one();
            };
            step(500);
            assert!(answer.as_mut().poll(&mut cx).is_pending(), "half sent");
            step(1000);
            // Sent: the body's window goes back and the answer takes it in the same poll.
            let std::task::Poll::Ready(share) = answer.as_mut().poll(&mut cx) else {
                panic!("the answer still waits once its body was sent");
            };
            share.unwrap()
        };
        assert_eq!(share.permits(), 512);
        assert!(body.share.is_none());
        assert_eq!(
            b.bytes_stats().in_use,
            1024,
            "the other call's half and the answer's"
        );
    }

    #[tokio::test]
    async fn an_early_answer_whose_body_stalls_or_fails_ends_the_request() {
        let (b, limits) = (budget(), quick());
        let x = exchanging(&b, &limits);
        let _other = b.body(TENANT, 512 * KIB).await.unwrap();
        // Nothing moves for the read timeout: the server stopped reading.
        let mut body = sending(&b, 512, 10).await;
        let started = tokio::time::Instant::now();
        let e = answer_share(&x, 512 * KIB, Some(&mut body))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G812", "{e}");
        assert!(started.elapsed() >= Duration::from_millis(100));
        // A source that failed answers its own problem.
        let problem = crate::error::SourceProblem::Short {
            declared: 1000,
            sent: 10,
        };
        body.watch.fault.set(problem).unwrap();
        let e = answer_share(&x, 512 * KIB, Some(&mut body))
            .await
            .unwrap_err();
        assert_eq!(
            e,
            EgressError::BodySource {
                origin: "https://a.test:443".to_owned(),
                problem
            }
        );
        // The budget's own wait still bounds it: past it, the answer is refused like any body.
        let slow = Limits::default().read(Duration::from_secs(5));
        let x = exchanging(&b, &slow);
        drop(body);
        let mut body = sending(&b, 256, 10).await;
        let _rest = b.body(TENANT, 256 * KIB).await.unwrap();
        let e = answer_share(&x, 512 * KIB, Some(&mut body))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G823", "{e}");
        assert!(body.share.is_some());
    }

    /// Polls `f` once: its answer when it needs no wait at all (no timer, no other task).
    fn at_once<F: Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        match f
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        {
            std::task::Poll::Ready(out) => out,
            std::task::Poll::Pending => panic!("it waited"),
        }
    }

    /// A source of `.0` bytes, never opened here.
    struct Unopened(u64);

    impl crate::BodySource for Unopened {
        fn len(&self) -> u64 {
            self.0
        }

        fn open(&self) -> crate::Opening {
            Box::pin(async { Err(std::io::ErrorKind::NotFound.into()) })
        }
    }

    #[tokio::test]
    async fn a_source_body_takes_its_window_before_the_connection() {
        let b = budget();
        let body = crate::request::Body::bytes("text/plain", b"x".to_vec());
        let plain = build(&hop(vec![], Some(body), Method::Put)).unwrap();
        let bytes = Bytes {
            budget: &b,
            tenant: TENANT,
            window: 256 * KIB,
        };
        let ready = super::ready(plain, &bytes).await.unwrap();
        assert!(ready.upload.is_none());
        assert_eq!(b.bytes_stats().in_use, 0);
        // A source body holds one window, or its length when shorter, from before the connection.
        for (len, kib) in [(1000, 1), (10 * 1024 * KIB, 256)] {
            let body = crate::request::Body {
                content_type: "application/octet-stream".to_owned(),
                data: Data::Source(std::sync::Arc::new(Unopened(len))),
            };
            let built = build(&hop(vec![], Some(body), Method::Put)).unwrap();
            let ready = super::ready(built, &bytes).await.unwrap();
            let sending = ready.upload.unwrap();
            assert_eq!(sending.len, len);
            assert_eq!(sending.share.map(|s| s.permits()), Some(kib));
            assert_eq!(b.bytes_stats().in_use, 0, "given back when dropped");
        }
        assert_eq!(bytes.window_bytes(Some(10)), 10);
        assert_eq!(bytes.window_bytes(Some(10 * 1024 * KIB)), 256 * KIB);
        assert_eq!(bytes.window_bytes(None), 256 * KIB);
    }

    #[tokio::test]
    async fn a_break_at_the_deadline_answers_the_total_timeout() {
        let (b, limits) = (budget(), quick());
        let broken = || EgressError::Protocol {
            origin: "https://a.test:443".to_owned(),
            detail: "connection closed".to_owned(),
        };
        let mut x = exchanging(&b, &limits);
        assert_eq!(x.past_deadline(broken()), broken());
        for deadline in [
            tokio::time::Instant::now(),
            tokio::time::Instant::now() - Duration::from_secs(1),
        ] {
            x.deadline = deadline;
            assert_eq!(x.past_deadline(broken()).code(), "ZN-G813");
        }
    }
}
