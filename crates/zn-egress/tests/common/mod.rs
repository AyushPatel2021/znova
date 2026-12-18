//! A local HTTP and HTTPS server for the egress tests: fixed routes for sizes, stalls, redirects and
//! echoes; test certificates made at run time (nothing secret is committed). No external network.

#![allow(
    dead_code,
    clippy::unwrap_used,
    reason = "test fixtures: each test file uses a different subset; a broken fixture should panic"
)]

use std::convert::Infallible;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio::time::Sleep;
use tokio_rustls::TlsAcceptor;

/// A response body: all at once, in chunks without a length, one chunk and then silence, or one byte
/// every `every` (never idle for long, never done soon).
pub enum TestBody {
    Full(Option<Bytes>),
    Chunks {
        left: usize,
        size: usize,
    },
    Stall {
        first: Option<Bytes>,
        sleep: Pin<Box<Sleep>>,
    },
    Drip {
        left: usize,
        every: Duration,
        sleep: Pin<Box<Sleep>>,
    },
}

impl Body for TestBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match &mut *self {
            Self::Full(b) => Poll::Ready(b.take().map(|b| Ok(Frame::data(b)))),
            Self::Chunks { left, size } => {
                if *left == 0 {
                    return Poll::Ready(None);
                }
                *left -= 1;
                Poll::Ready(Some(Ok(Frame::data(Bytes::from(vec![b'x'; *size])))))
            }
            Self::Stall { first, sleep } => {
                if let Some(b) = first.take() {
                    return Poll::Ready(Some(Ok(Frame::data(b))));
                }
                sleep.as_mut().poll(cx).map(|()| None)
            }
            Self::Drip { left, every, sleep } => {
                if *left == 0 {
                    return Poll::Ready(None);
                }
                if sleep.as_mut().poll(cx).is_pending() {
                    return Poll::Pending;
                }
                *left -= 1;
                let next = tokio::time::Instant::now() + *every;
                sleep.as_mut().reset(next);
                Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b" ")))))
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Full(b) => SizeHint::with_exact(b.as_ref().map_or(0, |b| b.len() as u64)),
            _ => SizeHint::default(),
        }
    }
}

fn reply(status: u16, content_type: Option<&str>, body: TestBody) -> Response<TestBody> {
    let mut r = Response::builder().status(status);
    if let Some(t) = content_type {
        r = r.header("content-type", t);
    }
    r.body(body).unwrap()
}

fn full(bytes: impl Into<Bytes>) -> TestBody {
    TestBody::Full(Some(bytes.into()))
}

fn redirect(status: u16, location: &str) -> Response<TestBody> {
    Response::builder()
        .status(status)
        .header("location", location)
        .header("content-type", "text/html")
        .body(full("<a>moved</a>"))
        .unwrap()
}

/// What one request that reached the server carried: its path and whether it had the credential
/// headers the redirect tests send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub authorization: bool,
    pub x_api_key: bool,
    /// The `authorization` value as received (the stored-secret tests check what was sent).
    pub authorization_value: Option<String>,
}

/// Every request the server received, in order.
pub type Hits = Arc<Mutex<Vec<Hit>>>;

async fn route(
    req: Request<Incoming>,
    port: u16,
    scheme: &'static str,
    hits: Hits,
) -> Result<Response<TestBody>, Infallible> {
    let json = Some("application/json");
    let path = req.uri().path().to_owned();
    hits.lock().unwrap().push(Hit {
        path: path.clone(),
        authorization: req.headers().contains_key("authorization"),
        x_api_key: req.headers().contains_key("x-api-key"),
        authorization_value: req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
    });
    Ok(match path.as_str() {
        "/json" => reply(200, json, full(r#"{"ok":true}"#)),
        "/json-charset" => reply(200, Some("application/json; charset=utf-8"), full("{}")),
        "/html" => reply(200, Some("text/html"), full("<p>hi</p>")),
        "/untyped" => reply(200, None, full("data")),
        "/error-html" => reply(500, Some("text/html"), full("<p>oops</p>")),
        "/empty" => reply(204, None, TestBody::Full(None)),
        "/big" => reply(200, json, full(vec![b'x'; 2048])),
        "/chunked" => reply(
            200,
            json,
            TestBody::Chunks {
                left: 4,
                size: 1024,
            },
        ),
        "/slow-head" => {
            tokio::time::sleep(Duration::from_secs(5)).await;
            reply(200, json, full("{}"))
        }
        "/stall-body" => reply(
            200,
            json,
            TestBody::Stall {
                first: Some(Bytes::from_static(b"{")),
                sleep: Box::pin(tokio::time::sleep(Duration::from_secs(5))),
            },
        ),
        "/drip" => reply(
            200,
            json,
            TestBody::Drip {
                left: 100,
                every: Duration::from_millis(50),
                sleep: Box::pin(tokio::time::sleep(Duration::from_millis(50))),
            },
        ),
        "/echo" => {
            let has = |name: &str| req.headers().contains_key(name);
            let body = format!(
                r#"{{"method":"{}","authorization":{},"x_api_key":{},"host":"{}","agent":"{}","encoding":"{}","query":"{}"}}"#,
                req.method(),
                has("authorization"),
                has("x-api-key"),
                req.headers()
                    .get("host")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or(""),
                req.headers()
                    .get("user-agent")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or(""),
                req.headers()
                    .get("accept-encoding")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or(""),
                req.uri().query().unwrap_or(""),
            );
            reply(200, json, full(body))
        }
        "/to-echo" => redirect(302, "/echo"),
        "/post-to-echo" => redirect(307, "/echo"),
        "/loop" => redirect(302, "/loop"),
        "/no-location" => reply(302, Some("text/html"), full("")),
        "/to-loopback-https" => redirect(302, &format!("https://127.0.0.1:{port}/json")),
        "/to-other-origin" => redirect(302, &format!("{scheme}://localhost:{port}/echo")),
        "/to-metadata" => redirect(302, "https://169.254.169.254/latest/meta-data/"),
        "/to-mapped" => redirect(301, &format!("https://[::ffff:127.0.0.1]:{port}/json")),
        "/post-to-other-origin" => redirect(307, &format!("{scheme}://localhost:{port}/echo")),
        // The same host and port over plain http: a downgrade.
        "/to-http" => redirect(302, &format!("http://127.0.0.1:{port}/echo")),
        // 8 MiB in 64 KiB chunks made as they are sent, without a Content-Length.
        "/large" => reply(
            200,
            Some("application/octet-stream"),
            TestBody::Chunks {
                left: 128,
                size: 64 * 1024,
            },
        ),
        // 1 MiB with its Content-Length.
        "/mib" => reply(
            200,
            Some("application/octet-stream"),
            full(vec![b'y'; 1024 * 1024]),
        ),
        _ => reply(404, json, full(r#"{"error":"not found"}"#)),
    })
}

/// A plain HTTP server on 127.0.0.1; dropping the handle stops it.
pub struct Server {
    pub addr: SocketAddr,
    hits: Hits,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.addr.port())
    }

    pub fn https_url(&self, host: &str, path: &str) -> String {
        format!("https://{host}:{}{path}", self.addr.port())
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The requests received so far.
    pub fn hits(&self) -> Vec<Hit> {
        self.hits.lock().unwrap().clone()
    }
}

pub async fn http() -> Server {
    http_on(0).await
}

/// A plain HTTP server on 127.0.0.1 at `port` (0: any free port).
pub async fn http_on(port: u16) -> Server {
    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let hits = Hits::default();
    let seen = hits.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| route(req, port, "http", seen.clone()));
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Server { addr, hits, task }
}

/// A test CA (as PEM, for `Operator::trust_only`) and an HTTPS server whose certificate it signed,
/// valid for `localhost` and `127.0.0.1`.
pub struct Tls {
    pub server: Server,
    pub ca_pem: Vec<u8>,
    /// A PEM CA that signed nothing here.
    pub other_ca_pem: Vec<u8>,
}

fn ca(
    name: &str,
) -> (
    rcgen::Issuer<'static, rcgen::KeyPair>,
    CertificateDer<'static>,
) {
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    (rcgen::Issuer::new(params, key), cert.der().clone())
}

pub async fn https() -> Tls {
    let (issuer, ca_der) = ca("zn-egress test CA");
    let (_, other_der) = ca("zn-egress other CA");
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf = rcgen::CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![leaf.der().clone()], key)
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let hits = Hits::default();
    let seen = hits.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let seen = seen.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(move |req| route(req, port, "https", seen.clone()));
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            });
        }
    });
    Tls {
        server: Server { addr, hits, task },
        ca_pem: pem(&ca_der),
        other_ca_pem: pem(&other_der),
    }
}

/// PEM text of a DER certificate (base64 with 64-column lines).
fn pem(der: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = Vec::new();
    for chunk in der.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                b64.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]);
            } else {
                b64.push(b'=');
            }
        }
    }
    let mut out = b"-----BEGIN CERTIFICATE-----\n".to_vec();
    for line in b64.chunks(64) {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out.extend_from_slice(b"-----END CERTIFICATE-----\n");
    out
}

/// A tracing subscriber that keeps every event's fields as text, for the log canary tests.
#[derive(Clone, Default)]
pub struct Capture(pub Arc<Mutex<Vec<String>>>);

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        write!(self.0, "{}={value:?} ", field.name()).unwrap();
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = format!("{} ", event.metadata().target());
        event.record(&mut Fields(&mut line));
        self.0.lock().unwrap().push(line);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

impl Capture {
    pub fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl Capture {
    /// Makes this the subscriber of the current thread until the guard drops (the tests run on a
    /// current-thread runtime, so every task of the request logs here).
    pub fn install(&self) -> tracing::dispatcher::DefaultGuard {
        tracing::dispatcher::set_default(&tracing::Dispatch::new(self.clone()))
    }
}

/// A TCP server that accepts connections and never sends a byte (a stalled TLS handshake).
pub async fn silent() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            open.push(stream);
        }
    });
    Server {
        addr,
        hits: Hits::default(),
        task,
    }
}

/// A port on 127.0.0.1 that nothing listens on.
pub async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

/// A resolver with a fixed answer, to point names at the local server without touching the system's
/// DNS.
pub enum Fixed {
    /// These addresses (the port in them is ignored by the client).
    Answer(Vec<std::net::IpAddr>),
    /// A lookup error.
    Fail,
    /// No answer ever.
    Never,
}

impl zn_egress::Resolve for Fixed {
    fn resolve<'a>(&'a self, _name: &'a str, _port: u16) -> zn_egress::Answers<'a> {
        Box::pin(async move {
            match self {
                // Port 1 proves the client connects on the URL's port, not the resolver's.
                Self::Answer(ips) => Ok(ips.iter().map(|ip| SocketAddr::new(*ip, 1)).collect()),
                Self::Fail => Err(std::io::Error::other("no such host")),
                Self::Never => std::future::pending().await,
            }
        })
    }
}

/// A client with the system's roots and resolver.
pub fn egress() -> zn_egress::Egress {
    zn_egress::Egress::new().unwrap()
}

/// An operator destination for `origin`, verified against the system's roots when it is https.
pub fn operator(origin: &str) -> zn_egress::Destination {
    zn_egress::Destination::Operator(zn_egress::Operator::new(origin).unwrap())
}

/// An operator destination for `origin` that trusts only the CA certificates in `pem`.
pub fn trusting(origin: &str, pem: &[u8]) -> zn_egress::Destination {
    zn_egress::Destination::Operator(
        zn_egress::Operator::new(origin)
            .unwrap()
            .trust_only(pem)
            .unwrap(),
    )
}

/// One field of the echo route's flat JSON answer, as text (strings without their quotes).
pub fn echoed(body: &[u8], key: &str) -> String {
    let text = std::str::from_utf8(body).unwrap();
    let start = text.find(&format!("\"{key}\":")).unwrap() + key.len() + 3;
    let rest = &text[start..];
    let rest = rest.strip_prefix('"').unwrap_or(rest);
    rest[..rest.find(['"', ',', '}']).unwrap()].to_owned()
}

// ── budgets and breaker fixtures | audit2 E2, E3 ──

/// A resolver that counts its calls and the calls in flight. By name: `slow*` sleeps 10 s and then
/// answers the loopback address, `bad*` fails, `private*` answers 10.0.0.1, anything else answers
/// the loopback address at once.
#[derive(Clone, Default)]
pub struct Counting {
    pub calls: Arc<std::sync::atomic::AtomicUsize>,
    pub live: Arc<std::sync::atomic::AtomicUsize>,
    pub peak: Arc<std::sync::atomic::AtomicUsize>,
}

struct Live(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Counting {
    pub fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn peak(&self) -> usize {
        self.peak.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl zn_egress::Resolve for Counting {
    fn resolve<'a>(&'a self, name: &'a str, port: u16) -> zn_egress::Answers<'a> {
        use std::sync::atomic::Ordering::SeqCst;
        self.calls.fetch_add(1, SeqCst);
        let live = self.live.fetch_add(1, SeqCst) + 1;
        self.peak.fetch_max(live, SeqCst);
        let guard = Live(self.live.clone());
        Box::pin(async move {
            let _guard = guard;
            if name.starts_with("slow") {
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
            if name.starts_with("bad") {
                return Err(std::io::Error::other("no such host"));
            }
            let ip = if name.starts_with("private") {
                std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1))
            } else {
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            };
            Ok(vec![SocketAddr::new(ip, port)])
        })
    }
}

/// An HTTP server that, while unhealthy, accepts each connection and closes it at once (a protocol
/// failure for the client); while healthy it serves the usual routes. Counts accepted connections.
pub struct Flaky {
    pub server: Server,
    pub healthy: Arc<std::sync::atomic::AtomicBool>,
    pub accepted: Arc<std::sync::atomic::AtomicUsize>,
}

impl Flaky {
    pub fn set_healthy(&self, healthy: bool) {
        self.healthy
            .store(healthy, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn accepted(&self) -> usize {
        self.accepted.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub async fn flaky() -> Flaky {
    use std::sync::atomic::Ordering::SeqCst;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let hits = Hits::default();
    let seen = hits.clone();
    let healthy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (is_healthy, count) = (healthy.clone(), accepted.clone());
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            count.fetch_add(1, SeqCst);
            if !is_healthy.load(SeqCst) {
                drop(stream);
                continue;
            }
            let seen = seen.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| route(req, port, "http", seen.clone()));
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Flaky {
        server: Server { addr, hits, task },
        healthy,
        accepted,
    }
}

/// The resident memory of this process in KiB (Linux), for the byte budget test.
pub fn rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}
