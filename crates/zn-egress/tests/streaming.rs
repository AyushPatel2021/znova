//! Egress streaming against a local server (docs/decisions.md 7.8 "Egress streaming"): a request body
//! read from a source and a response body handed out by chunk, 100 MiB each through a 1 MiB body
//! budget with resident memory measured, a stalled chunk past the read timeout, responses longer or
//! shorter than their length, sources that lie about theirs, and the budget given back by a dropped
//! stream. No external network.
//!
//! The tests take one lock in turn, so the memory tests measure their own transfers only.

mod common;

use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request as HttpRequest, Response as HttpResponse};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWriteExt, ReadBuf};
use tokio::net::TcpListener;
use zn_egress::{
    BodySource, Caller, Egress, EgressError, LengthProblem, Limits, Method, Opening, Request,
    Settings, SourceProblem, SourceReader, Tenant,
};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
/// The test pattern repeats every 251 bytes (a prime, so it never lines up with a chunk size).
const PERIOD: usize = 251;
/// The largest slice of the pattern compared at once.
const SPAN: usize = 4 * 1024 * 1024;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The pattern, long enough to compare any chunk at any offset with one slice comparison.
static PATTERN: LazyLock<Vec<u8>> = LazyLock::new(|| {
    (0..PERIOD + SPAN)
        .map(|i| u8::try_from(i % PERIOD).unwrap_or(0))
        .collect()
});

/// The pattern bytes at `offset`, `len` long (at most [`SPAN`]).
fn pattern(offset: u64, len: usize) -> &'static [u8] {
    let start = usize::try_from(offset % PERIOD as u64).unwrap_or(0);
    &PATTERN[start..start + len]
}

// ── the server ──

/// What the upload route received: bytes, whether they matched the pattern, whether the body
/// ended whole (hyper ends a body only when its `Content-Length` is complete).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Received {
    bytes: u64,
    matched: bool,
    whole: bool,
}

/// A response body of `left` pattern bytes made as they are sent, 64 KiB at a time, declaring
/// `declared` when given; `stall` waits that long before ending (a server gone silent).
struct Generated {
    sent: u64,
    left: u64,
    declared: Option<u64>,
    stall: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Body for Generated {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.left == 0 {
            return match self.stall.as_mut() {
                Some(sleep) => sleep.as_mut().poll(cx).map(|()| None),
                None => Poll::Ready(None),
            };
        }
        let n = self.left.min(64 * KIB);
        let chunk = Bytes::copy_from_slice(pattern(self.sent, usize::try_from(n).unwrap_or(0)));
        self.sent += n;
        self.left -= n;
        Poll::Ready(Some(Ok(Frame::data(chunk))))
    }

    fn size_hint(&self) -> SizeHint {
        self.declared
            .map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

fn generated(len: u64, declared: Option<u64>) -> Generated {
    Generated {
        sent: 0,
        left: len,
        declared,
        stall: None,
    }
}

fn reply(status: u16, body: Generated) -> HttpResponse<Generated> {
    let mut r = HttpResponse::builder()
        .status(status)
        .header("content-type", "application/octet-stream");
    if let Some(n) = body.declared {
        r = r.header("content-length", n);
    }
    r.body(body)
        .unwrap_or_else(|_| HttpResponse::new(generated(0, None)))
}

/// Reads an upload, comparing it with the pattern as it arrives.
async fn receive(mut body: Incoming) -> Received {
    let mut got = Received {
        bytes: 0,
        matched: true,
        whole: false,
    };
    loop {
        match std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
            None => {
                got.whole = true;
                return got;
            }
            Some(Err(_)) => return got,
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    got.matched &= data[..] == *pattern(got.bytes, data.len());
                    got.bytes += data.len() as u64;
                }
            }
        }
    }
}

async fn route(
    req: HttpRequest<Incoming>,
    uploads: Arc<Mutex<Vec<Received>>>,
) -> Result<HttpResponse<Generated>, Infallible> {
    let path = req.uri().path().to_owned();
    let number = |prefix: &str| {
        path.strip_prefix(prefix)
            .and_then(|n| n.parse::<u64>().ok())
    };
    Ok(if let Some(n) = number("/download/") {
        reply(200, generated(n, Some(n)))
    } else if let Some(n) = number("/chunked/") {
        reply(200, generated(n, None))
    } else if let Some(n) = number("/missing/") {
        // An error answer keeps its own length whatever the request expects.
        reply(404, generated(n, Some(n)))
    } else if path == "/stall" {
        // One chunk, then five seconds of silence before the end.
        let mut body = generated(64 * KIB, None);
        body.stall = Some(Box::pin(tokio::time::sleep(Duration::from_secs(5))));
        reply(200, body)
    } else if path == "/upload" {
        let got = receive(req.into_body()).await;
        uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(got);
        reply(200, generated(16, Some(16)))
    } else if path == "/to-upload" {
        // Takes the whole body first, as a server that redirects after reading it.
        let got = receive(req.into_body()).await;
        assert!(got.whole && got.matched, "{got:?}");
        HttpResponse::builder()
            .status(307)
            .header("location", "/upload")
            .header("content-length", 0)
            .body(generated(0, None))
            .unwrap_or_else(|_| HttpResponse::new(generated(0, None)))
    } else if path == "/no-read" {
        // Never reads the body: the upload stalls once the socket buffers are full.
        tokio::time::sleep(Duration::from_secs(5)).await;
        reply(200, generated(0, Some(0)))
    } else {
        reply(404, generated(0, Some(0)))
    })
}

struct Server {
    origin: String,
    uploads: Arc<Mutex<Vec<Received>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    fn uploads(&self) -> Vec<Received> {
        self.uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[allow(
    clippy::unwrap_used,
    reason = "test fixture: a broken fixture should panic"
)]
async fn server() -> Server {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let uploads = Arc::new(Mutex::new(Vec::new()));
    let seen = uploads.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| route(req, seen.clone()));
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Server {
        origin,
        uploads,
        task,
    }
}

/// A head declaring 1000 bytes followed by 500 of them.
static SHORT: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut answer =
        b"HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: 1000\r\n\r\n"
            .to_vec();
    answer.extend_from_slice(&[b'x'; 500]);
    answer
});

/// A server that answers every connection with `answer` as raw bytes, then closes it.
#[allow(
    clippy::unwrap_used,
    reason = "test fixture: a broken fixture should panic"
)]
async fn raw(answer: &'static [u8]) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = [0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut head).await;
            let _ = stream.write_all(answer).await;
            let _ = stream.shutdown().await;
        }
    });
    (origin, task)
}

// ── sources ──

/// How a test source behaves past its honest bytes.
#[derive(Debug, Clone, Copy)]
enum Lie {
    None,
    /// Yields this many bytes fewer than it declares.
    Short(u64),
    /// Yields this many bytes more than it declares.
    Long(u64),
    /// Cannot be opened.
    Open,
    /// Waits forever after this many bytes.
    Stall(u64),
    /// Honest, but yields 64 KiB at a time with this pause before each.
    Slow(Duration),
}

/// A source of pattern bytes made as they are read: nothing of it is ever held whole.
struct Pattern {
    len: u64,
    lie: Lie,
    opens: AtomicUsize,
}

fn source(len: u64, lie: Lie) -> Arc<Pattern> {
    Arc::new(Pattern {
        len,
        lie,
        opens: AtomicUsize::new(0),
    })
}

struct PatternReader {
    at: u64,
    end: u64,
    stall_at: Option<u64>,
    pace: Option<(Duration, Pin<Box<tokio::time::Sleep>>)>,
}

impl AsyncRead for PatternReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.stall_at.is_some_and(|at| self.at >= at) {
            return Poll::Pending;
        }
        let mut most = SPAN;
        if let Some((every, sleep)) = self.pace.as_mut() {
            if sleep.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            let next = tokio::time::Instant::now() + *every;
            sleep.as_mut().reset(next);
            most = 64 * 1024;
        }
        let left = self.end - self.at;
        let n = usize::try_from(left)
            .unwrap_or(usize::MAX)
            .min(buf.remaining())
            .min(most);
        buf.put_slice(pattern(self.at, n));
        self.at += n as u64;
        Poll::Ready(Ok(()))
    }
}

impl BodySource for Pattern {
    fn len(&self) -> u64 {
        self.len
    }

    fn open(&self) -> Opening {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let (end, stall_at) = match self.lie {
            Lie::None | Lie::Open | Lie::Slow(_) => (self.len, None),
            Lie::Short(n) => (self.len - n, None),
            Lie::Long(n) => (self.len + n, None),
            Lie::Stall(at) => (self.len, Some(at)),
        };
        let fails = matches!(self.lie, Lie::Open);
        let pace = match self.lie {
            Lie::Slow(every) => Some(every),
            _ => None,
        };
        Box::pin(async move {
            if fails {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let pace = pace.map(|every| (every, Box::pin(tokio::time::sleep(every))));
            Ok(Box::new(PatternReader {
                at: 0,
                end,
                stall_at,
                pace,
            }) as SourceReader)
        })
    }
}

// ── helpers ──

#[allow(
    clippy::unwrap_used,
    reason = "test fixture: a broken fixture should panic"
)]
fn egress(budget: u64) -> Egress {
    Egress::with_settings(Settings {
        body_bytes: budget,
        body_bytes_per_tenant: budget,
        ..Settings::default()
    })
    .unwrap()
}

fn get(server: &Server, path: &str) -> Request {
    Request::get(
        server.url(path),
        common::operator(&server.origin),
        Caller::Tenant(Tenant(7)),
    )
    .limits(bytes())
}

fn put(server: &Server, path: &str, body: Arc<Pattern>) -> Request {
    Request::new(
        Method::Put,
        server.url(path),
        common::operator(&server.origin),
        Caller::Tenant(Tenant(7)),
    )
    .body_from("application/octet-stream", body)
    .limits(bytes())
}

fn bytes() -> Limits {
    Limits::default()
        .any_content_type()
        .total(Duration::from_secs(120))
}

/// The highest resident memory and body budget seen while `work` runs, sampled every millisecond:
/// what the process grew by in KiB, and the most body budget in use in KiB.
async fn peaks<T>(egress: &Egress, work: impl Future<Output = T>) -> (T, u64, u32) {
    let before = common::rss_kib();
    let rss = Arc::new(AtomicU64::new(before));
    let budget = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let sampler = {
        let (egress, rss, budget) = (egress.clone(), rss.clone(), budget.clone());
        tokio::spawn(async move {
            loop {
                budget.fetch_max(egress.stats().body_kib.in_use, Ordering::SeqCst);
                rss.fetch_max(common::rss_kib(), Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };
    let out = work.await;
    sampler.abort();
    let grew = rss.load(Ordering::SeqCst).saturating_sub(before);
    (out, grew, budget.load(Ordering::SeqCst))
}

/// Reads a stream to its end, checking every chunk against the pattern; the bytes read and the
/// largest chunk.
async fn drain(stream: &mut zn_egress::Streamed) -> Result<(u64, usize), EgressError> {
    let (mut total, mut largest) = (0u64, 0usize);
    while let Some(chunk) = stream.chunk().await? {
        assert!(
            chunk[..] == *pattern(total, chunk.len()),
            "bytes at {total}"
        );
        total += chunk.len() as u64;
        largest = largest.max(chunk.len());
    }
    Ok((total, largest))
}

// ── 100 MiB through a 1 MiB body budget ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_100_mib_download_streams_through_a_1_mib_budget() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    let size = 100 * MIB;
    // Warm up the allocator and the connection path, then measure from there.
    let mut warm = egress
        .stream(get(&server, "/download/4194304"))
        .await
        .unwrap();
    drain(&mut warm).await.unwrap();
    drop(warm);
    let _ = &*PATTERN;

    let started = Instant::now();
    let ((total, largest), grew_kib, budget_kib) = peaks(
        &egress,
        Box::pin(async {
            let request =
                get(&server, &format!("/download/{size}")).limits(bytes().exact_length(size));
            let mut stream = egress.stream(request).await.unwrap();
            assert_eq!(stream.length(), Some(size));
            assert_eq!(stream.status(), 200);
            let read = drain(&mut stream).await.unwrap();
            assert_eq!(stream.received(), size);
            read
        }),
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(total, size);
    assert!(largest <= 256 * 1024, "a chunk of {largest} bytes");
    // One window of the budget, never the 100 MiB the length would have reserved.
    assert_eq!(budget_kib, 256, "the stream window, in KiB");
    assert!(
        grew_kib < 16 * 1024,
        "resident memory grew by {grew_kib} KiB for 100 MiB in {elapsed:?}"
    );
    assert_eq!(egress.stats().body_kib.in_use, 0);

    // Without a length the stream takes the same window.
    let mut chunked = egress
        .stream(get(&server, &format!("/chunked/{}", 8 * MIB)))
        .await
        .unwrap();
    assert_eq!(chunked.length(), None);
    assert_eq!(egress.stats().body_kib.in_use, 256);
    assert_eq!(drain(&mut chunked).await.unwrap().0, 8 * MIB);
    assert_eq!(egress.stats().body_kib.in_use, 0, "given back at the end");

    // The guard is the window: read whole, the same body must reserve its length and is refused
    // at once by the 1 MiB budget.
    let whole =
        get(&server, &format!("/download/{size}")).limits(bytes().max_body(zn_egress::MAX_BODY));
    let e = egress.send(whole).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G823", "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_100_mib_upload_streams_from_a_source_through_a_1_mib_budget() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    let size = 100 * MIB;
    let warm = egress
        .send(put(&server, "/upload", source(4 * MIB, Lie::None)))
        .await
        .unwrap();
    assert_eq!(warm.status(), 200);
    let _ = &*PATTERN;

    let body = source(size, Lie::None);
    let started = Instant::now();
    let (answer, grew_kib, budget_kib) = peaks(
        &egress,
        Box::pin(egress.send(put(&server, "/upload", body.clone()))),
    )
    .await;
    let elapsed = started.elapsed();
    let answer = answer.unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.body().len(), 16);
    assert_eq!(
        server.uploads().last().copied(),
        Some(Received {
            bytes: size,
            matched: true,
            whole: true
        })
    );
    assert_eq!(body.opens.load(Ordering::SeqCst), 1);
    // The upload's window plus the 16 bytes of the answer, never the 100 MiB.
    assert!(budget_kib <= 256 + 1, "{budget_kib} KiB reserved");
    assert!(
        budget_kib >= 256,
        "the upload holds its window: {budget_kib} KiB"
    );
    assert!(
        grew_kib < 16 * 1024,
        "resident memory grew by {grew_kib} KiB for 100 MiB in {elapsed:?}"
    );
    assert_eq!(egress.stats().body_kib.in_use, 0);
}

// ── stalls past the read timeout ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_chunk_fails_after_the_read_timeout() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    let request = get(&server, "/stall").limits(bytes().read(Duration::from_millis(300)));
    let mut stream = egress.stream(request).await.unwrap();
    let mut first = 0;
    while first < 64 * 1024 {
        first += stream.chunk().await.unwrap().map_or(0, <[u8]>::len);
    }
    assert_eq!(first, 64 * 1024);
    let started = Instant::now();
    let e = stream.chunk().await.unwrap_err();
    assert_eq!(e.code(), "ZN-G812", "{e}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    // The failed stream gave everything back while it is still held, and keeps its answer.
    assert_eq!(egress.stats().body_kib.in_use, 0);
    assert_eq!(egress.stats().requests.in_use, 0);
    assert_eq!(stream.chunk().await.unwrap_err(), e);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_upload_fails_after_the_read_timeout() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    let quick = || bytes().read(Duration::from_millis(300));
    // A source that stops yielding after 1 MiB.
    let stalled = put(&server, "/upload", source(8 * MIB, Lie::Stall(MIB))).limits(quick());
    let started = Instant::now();
    let e = egress.send(stalled).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G812", "{e}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    // A server that stops reading: the connection's buffers fill, then nothing moves.
    let unread = put(&server, "/no-read", source(64 * MIB, Lie::None)).limits(quick());
    let started = Instant::now();
    let e = egress.send(unread).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G812", "{e}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    // An upload that keeps moving is no stall, though it lasts far longer than the read timeout:
    // 20 chunks of 64 KiB, 100 ms apart, read timeout 300 ms.
    let moving = put(
        &server,
        "/upload",
        source(20 * 64 * KIB, Lie::Slow(Duration::from_millis(100))),
    )
    .limits(quick());
    let started = Instant::now();
    assert_eq!(egress.send(moving).await.unwrap().status(), 200);
    assert!(
        started.elapsed() >= Duration::from_millis(1500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        server.uploads().last().copied(),
        Some(Received {
            bytes: 20 * 64 * KIB,
            matched: true,
            whole: true
        })
    );
    assert_eq!(egress.stats().body_kib.in_use, 0);
}

// ── lengths ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_response_shorter_than_its_length_is_cut() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    // Declares 1000 bytes, sends 500 and closes the connection.
    let (origin, _task) = raw(&SHORT).await;
    let short = || {
        Request::get(
            format!("{origin}/x"),
            common::operator(&origin),
            Caller::Operator,
        )
        .limits(bytes())
    };
    let mut stream = egress.stream(short()).await.unwrap();
    assert_eq!(stream.length(), Some(1000));
    let mut got = 0;
    let e = loop {
        match stream.chunk().await {
            Ok(Some(chunk)) => got += chunk.len() as u64,
            Ok(None) => panic!("a cut body read as whole"),
            Err(e) => break e,
        }
    };
    assert_eq!(
        e,
        EgressError::Length {
            origin: origin.clone(),
            problem: LengthProblem::Short {
                expected: 1000,
                received: 500
            }
        }
    );
    assert_eq!(got, 500);
    // Read whole, the same cut is the same code.
    let e = egress.send(short()).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G829", "{e}");
    // Without a Content-Length, the exact length says how long it must be.
    let request =
        get(&server, &format!("/chunked/{}", 100 * KIB)).limits(bytes().exact_length(200 * KIB));
    let mut stream = egress.stream(request).await.unwrap();
    let e = drain(&mut stream).await.unwrap_err();
    assert!(
        matches!(
            e,
            EgressError::Length {
                problem: LengthProblem::Short {
                    expected: 204_800,
                    received: 102_400
                },
                ..
            }
        ),
        "{e}"
    );
    assert_eq!(egress.stats().body_kib.in_use, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_response_longer_than_its_length_is_cut() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    // A chunked body going on past the exact length: the chunk that passes it is never handed out.
    let request =
        get(&server, &format!("/chunked/{}", 2 * MIB)).limits(bytes().exact_length(MIB + 1));
    let mut stream = egress.stream(request).await.unwrap();
    assert_eq!(stream.length(), Some(MIB + 1));
    let e = drain(&mut stream).await.unwrap_err();
    assert_eq!(
        e,
        EgressError::Length {
            origin: server.origin.clone(),
            problem: LengthProblem::Long { expected: MIB + 1 }
        }
    );
    assert!(stream.received() <= MIB + 1, "{}", stream.received());
    // A declared length other than the exact one is refused before the body, with no window taken.
    let request = get(&server, "/download/1000").limits(bytes().exact_length(999));
    let e = egress.stream(request).await.unwrap_err();
    assert_eq!(
        e,
        EgressError::Length {
            origin: server.origin.clone(),
            problem: LengthProblem::Declared {
                declared: 1000,
                expected: 999
            }
        }
    );
    let e = egress
        .send(get(&server, "/download/1000").limits(bytes().exact_length(1001)))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G829", "{e}");
    // An error answer keeps its own length.
    let missing = get(&server, "/missing/40").limits(bytes().exact_length(999));
    let mut stream = egress.stream(missing).await.unwrap();
    assert_eq!((stream.status(), stream.length()), (404, Some(40)));
    assert_eq!(drain(&mut stream).await.unwrap().0, 40);
    assert_eq!(egress.stats().body_kib.in_use, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bytes_past_a_declared_length_never_reach_the_caller() {
    let _serial = SERIAL.lock().await;
    let (origin, _task) = raw(
        b"HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: 10\r\n\r\n\
          0123456789EXTRA-BYTES",
    )
    .await;
    let egress = egress(MIB);
    let request = Request::get(
        format!("{origin}/x"),
        common::operator(&origin),
        Caller::Operator,
    )
    .limits(bytes());
    let mut stream = egress.stream(request).await.unwrap();
    let mut got = Vec::new();
    while let Some(chunk) = stream.chunk().await.unwrap() {
        got.extend_from_slice(chunk);
    }
    assert_eq!(got, b"0123456789");
    let request = Request::get(
        format!("{origin}/x"),
        common::operator(&origin),
        Caller::Operator,
    )
    .limits(bytes());
    assert_eq!(egress.send(request).await.unwrap().body(), b"0123456789");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_unlike_its_length_cuts_the_upload() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    let size = MIB;
    let send = |lie| egress.send(put(&server, "/upload", source(size, lie)));
    let origin = server.origin.clone();
    assert_eq!(
        send(Lie::Short(10)).await.unwrap_err(),
        EgressError::BodySource {
            origin: origin.clone(),
            problem: SourceProblem::Short {
                declared: size,
                sent: size - 10
            }
        }
    );
    assert_eq!(
        send(Lie::Long(1)).await.unwrap_err(),
        EgressError::BodySource {
            origin: origin.clone(),
            problem: SourceProblem::Long { declared: size }
        }
    );
    assert_eq!(
        send(Lie::Open).await.unwrap_err(),
        EgressError::BodySource {
            origin,
            problem: SourceProblem::Read(io::ErrorKind::PermissionDenied)
        }
    );
    // The server never took a cut body for a whole one.
    assert!(
        server.uploads().iter().all(|u| !u.whole),
        "{:?}",
        server.uploads()
    );
    assert_eq!(egress.stats().body_kib.in_use, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_same_origin_307_sends_the_source_again_from_the_start() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    let body = source(3 * MIB, Lie::None);
    let answer = egress
        .send(put(&server, "/to-upload", body.clone()))
        .await
        .unwrap();
    assert_eq!((answer.status(), answer.redirects()), (200, 1));
    // The redirect read the whole body too; the upload route recorded the second sending.
    assert_eq!(
        server.uploads(),
        [Received {
            bytes: 3 * MIB,
            matched: true,
            whole: true
        }]
    );
    // Both hops read the source from its first byte.
    assert_eq!(body.opens.load(Ordering::SeqCst), 2);
}

// ── the budget given back ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_stream_gives_its_budget_and_slots_back() {
    let _serial = SERIAL.lock().await;
    let server = server().await;
    let egress = egress(MIB);
    let mut stream = egress
        .stream(get(&server, &format!("/download/{}", 100 * MIB)))
        .await
        .unwrap();
    assert!(stream.chunk().await.unwrap().is_some());
    let held = egress.stats();
    assert_eq!(held.body_kib.in_use, 256, "one window while it is open");
    assert_eq!(held.requests.in_use, 1, "the request's slot");
    assert_eq!(held.origins.in_use, 1, "the origin's slot");
    assert_eq!(held.tenant_origins.in_use, 1);
    drop(stream);
    let back = egress.stats();
    assert_eq!(back.body_kib.in_use, 0);
    assert_eq!(back.requests.in_use, 0);
    assert_eq!(back.origins.in_use, 0);
    assert_eq!(back.tenant_origins.in_use, 0);
    // Four windows fill the 1 MiB budget; a fifth stream waits, then is refused like any body.
    let tight = Egress::with_settings(Settings {
        body_bytes: MIB,
        body_bytes_per_tenant: MIB,
        body_wait: Duration::from_millis(50),
        ..Settings::default()
    })
    .unwrap();
    let mut open = Vec::new();
    for _ in 0..4 {
        open.push(
            tight
                .stream(get(&server, &format!("/download/{}", 100 * MIB)))
                .await
                .unwrap(),
        );
    }
    let e = tight
        .stream(get(&server, &format!("/download/{}", 100 * MIB)))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G823", "{e}");
    open.pop();
    let mut fifth = tight
        .stream(get(&server, &format!("/download/{}", 100 * MIB)))
        .await
        .unwrap();
    assert!(fifth.chunk().await.unwrap().is_some());
}
