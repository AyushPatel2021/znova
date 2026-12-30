//! The listeners' limits over real sockets (docs/decisions.md 8 "Listener limits"; CLAUDE.md rules 18
//! and 19): a request head that does not arrive within the header read timeout and a kept-alive
//! connection idle past its timeout are closed and counted; beyond the connection cap nothing is
//! accepted until a connection closes; shutdown lets the request in flight finish; and the request
//! slots per tenant refuse a tenant above its share with `503 ZN-H441` while another tenant is still
//! served, behind the tenant, admission and auth layers. At the cap the connection idle longest is
//! asked to close for a new one; a client that stops reading is closed by the write timeout; a head
//! above its size or header count is answered `431`; shutdown drops what is left past its grace; a
//! request cut by its deadline or by its client gives its slot back, and a client reading its answer
//! slowly keeps its tenant's slot until the answer is written. The start applies the `ZN_*` settings.
//! Fairness is proven by the counters, never by how long something took; the waits below are hang
//! guards.

mod common;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::http::{Method, StatusCode};
use axum::routing::get;
use common::{ACME, BETA, Result, Server, USER, app_role, control_role, control_url};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use zn_server::config::Config;
use zn_server::inflight::{InFlight, InFlightLimits};
use zn_server::listener::{Connections, Limits, Listener, ListenerStats};
use zn_testkit::TestDb;

/// The longest any single step may take before the test gives up (a hang guard, never a claim).
const GUARD: Duration = Duration::from_secs(30);

/// A plain request on a kept-alive connection.
const GET: &[u8] = b"GET / HTTP/1.1\r\nHost: t.test\r\n\r\n";

/// The size of `/big`'s answer: far above what the socket buffers of both ends hold.
const BIG: usize = 32 << 20;

/// A router answering `/` with the peer's address, `/big` with [`BIG`] bytes and `/slow` once `gate`
/// is notified (counting the requests that reached it in `entered`).
fn router(gate: Arc<Notify>, entered: Arc<AtomicU32>) -> Router {
    Router::new()
        .route(
            "/",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        )
        .route("/big", get(|| async { vec![b'x'; BIG] }))
        .route(
            "/slow",
            get(move || async move {
                entered.fetch_add(1, Ordering::SeqCst);
                gate.notified().await;
                "done"
            }),
        )
}

/// `limits` served on a fresh loopback port until `stop` is notified: its address, its counters
/// and the serving task.
async fn serve(
    limits: Limits,
    app: Router,
    stop: Arc<Notify>,
) -> Result<(SocketAddr, Connections, tokio::task::JoinHandle<()>)> {
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let listener = Listener::new(tcp, limits)?;
    let addr = listener.local_addr()?;
    let connections = listener.connections();
    let task = tokio::spawn(listener.serve(app, async move { stop.notified().await }));
    Ok((addr, connections, task))
}

/// A connection to `addr`, through zn-egress (CLAUDE.md rule 12, also in tests).
async fn connect(egress: &zn_egress::Egress, addr: SocketAddr) -> Result<TcpStream> {
    let op = zn_egress::Destination::Operator(zn_egress::Operator::new(&format!("http://{addr}"))?);
    Ok(egress
        .connect_checked(&op, "127.0.0.1", addr.port(), Duration::from_secs(5))
        .await?
        .into_stream())
}

/// Reads one answer (head and its `Content-Length` body) from `stream`: its text.
async fn answer(stream: &mut TcpStream) -> Result<String> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| {
                    let (name, value) = l.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if body.len() >= length {
                return Ok(text);
            }
        }
        let n = tokio::time::timeout(GUARD, stream.read(&mut chunk)).await??;
        if n == 0 {
            return Err(format!("closed before a whole answer: {text:?}").into());
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
}

/// Sends `request` and reads its answer.
async fn exchange(stream: &mut TcpStream, request: &[u8]) -> Result<String> {
    stream.write_all(request).await?;
    answer(stream).await
}

/// Whether the server closes `stream` without sending anything more.
async fn closed_silently(stream: &mut TcpStream) -> Result<bool> {
    let mut rest = Vec::new();
    tokio::time::timeout(GUARD, stream.read_to_end(&mut rest)).await??;
    Ok(rest.is_empty())
}

/// Waits until `connections` satisfies `ready` (a counter reached, never a time).
async fn until(connections: &Connections, ready: impl Fn(&ListenerStats) -> bool) -> Result {
    tokio::time::timeout(GUARD, async {
        while !ready(&connections.stats()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(())
}

fn limits(header_read: Duration, idle: Duration, connections: u32) -> Limits {
    Limits {
        header_read,
        idle,
        connections,
        ..Limits::api()
    }
}

/// Waits until `entered` reached `n` (a counter, never a time).
async fn entered_reaches(entered: &AtomicU32, n: u32) -> Result {
    tokio::time::timeout(GUARD, async {
        while entered.load(Ordering::SeqCst) < n {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(())
}

#[test]
fn a_slow_or_missing_head_is_closed_and_counted() -> Result {
    zn_sql::block_on(async {
        let (gate, stop) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let app = router(gate, Arc::new(AtomicU32::new(0)));
        let short = limits(Duration::from_millis(300), Duration::from_mins(5), 8);
        let (addr, connections, task) = serve(short, app, Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        // Half a head, then nothing: closed with no answer at all.
        let mut slow = connect(&egress, addr).await?;
        slow.write_all(b"GET / HTTP/1.1\r\nHost: t.test\r\n")
            .await?;
        assert!(closed_silently(&mut slow).await?);
        // Not even a byte.
        let mut mute = connect(&egress, addr).await?;
        assert!(closed_silently(&mut mute).await?);
        until(&connections, |s| s.open == 0).await?;
        let s = connections.stats();
        assert_eq!(
            (s.accepted, s.header_timeouts, s.idle_closes),
            (2, 2, 0),
            "{s:?}"
        );
        stop.notify_one();
        tokio::time::timeout(GUARD, task).await??;
        Ok(())
    })?
}

#[test]
fn an_idle_connection_is_closed_and_a_next_head_has_the_header_timeout() -> Result {
    zn_sql::block_on(async {
        let (gate, stop) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let egress = zn_egress::Egress::new()?;
        // Idle past 300 ms after its answer: closed, counted idle.
        let app = router(Arc::clone(&gate), Arc::new(AtomicU32::new(0)));
        let idle = limits(Duration::from_mins(5), Duration::from_millis(300), 8);
        let (addr, connections, task) = serve(idle, app, Arc::clone(&stop)).await?;
        let mut kept = connect(&egress, addr).await?;
        let first = exchange(&mut kept, GET).await?;
        assert!(first.starts_with("HTTP/1.1 200"), "{first}");
        assert!(
            first.ends_with("127.0.0.1"),
            "the peer reaches the router: {first}"
        );
        // Kept alive: a second request on the same connection is served.
        let second = exchange(&mut kept, GET).await?;
        assert!(second.starts_with("HTTP/1.1 200"), "{second}");
        assert!(closed_silently(&mut kept).await?);
        until(&connections, |s| s.open == 0).await?;
        let s = connections.stats();
        assert_eq!(
            (s.accepted, s.header_timeouts, s.idle_closes),
            (1, 0, 1),
            "{s:?}"
        );
        stop.notify_one();
        tokio::time::timeout(GUARD, task).await??;
        // The same kept-alive wait with a long idle timeout: once the next head begins, it has the
        // header read timeout, not what is left of the idle one.
        let stop = Arc::new(Notify::new());
        let app = router(gate, Arc::new(AtomicU32::new(0)));
        let heads = limits(Duration::from_secs(2), Duration::from_mins(5), 8);
        let (addr, connections, task) = serve(heads, app, Arc::clone(&stop)).await?;
        let mut kept = connect(&egress, addr).await?;
        assert!(exchange(&mut kept, GET).await?.starts_with("HTTP/1.1 200"));
        kept.write_all(b"GET / HTTP/1.1\r\n").await?;
        assert!(closed_silently(&mut kept).await?);
        until(&connections, |s| s.open == 0).await?;
        let s = connections.stats();
        assert_eq!((s.header_timeouts, s.idle_closes), (1, 0), "{s:?}");
        stop.notify_one();
        tokio::time::timeout(GUARD, task).await??;
        Ok(())
    })?
}

#[test]
fn beyond_the_cap_a_busy_connection_is_never_evicted_and_one_going_idle_makes_room() -> Result {
    zn_sql::block_on(async {
        let (gate, stop) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let entered = Arc::new(AtomicU32::new(0));
        let app = router(Arc::clone(&gate), Arc::clone(&entered));
        let two = limits(Duration::from_mins(5), Duration::from_mins(5), 2);
        let (addr, connections, task) = serve(two, app, Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        // Both slots hold a request in flight.
        let slow = b"GET /slow HTTP/1.1\r\nHost: t.test\r\n\r\n";
        let mut first = connect(&egress, addr).await?;
        let mut second = connect(&egress, addr).await?;
        first.write_all(slow).await?;
        second.write_all(slow).await?;
        entered_reaches(&entered, 2).await?;
        // A third is accepted and held: nothing idle to ask, so it waits unserved.
        let mut third = connect(&egress, addr).await?;
        third.write_all(GET).await?;
        until(&connections, |s| s.full == 1).await?;
        let s = connections.stats();
        assert_eq!(
            (s.slots, s.open, s.accepted, s.evicted),
            (2, 2, 2, 0),
            "{s:?}"
        );
        let mut probe = [0_u8; 1];
        assert!(
            matches!(third.try_read(&mut probe), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "no answer before a slot frees"
        );
        // One answers and goes idle: it is asked to close, and the third is served on its slot.
        gate.notify_one();
        // Only the released one answers; the other's read stays pending with nothing read.
        let (done, released_first) = tokio::select! {
            a = answer(&mut first) => (a?, true),
            b = answer(&mut second) => (b?, false),
        };
        assert!(done.ends_with("done"), "{done}");
        let closed = if released_first {
            &mut first
        } else {
            &mut second
        };
        assert!(closed_silently(closed).await?, "the idle one was closed");
        let late = answer(&mut third).await?;
        assert!(late.starts_with("HTTP/1.1 200"), "{late}");
        let s = connections.stats();
        assert_eq!((s.accepted, s.evicted, s.full), (3, 1, 1), "{s:?}");
        gate.notify_one();
        stop.notify_one();
        drop((first, second, third));
        tokio::time::timeout(GUARD, task).await??;
        Ok(())
    })?
}

#[test]
fn at_the_cap_the_connection_idle_longest_is_closed_for_a_new_one() -> Result {
    zn_sql::block_on(async {
        let (gate, stop) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let app = router(gate, Arc::new(AtomicU32::new(0)));
        let two = limits(Duration::from_mins(5), Duration::from_mins(5), 2);
        let (addr, connections, task) = serve(two, app, Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        // Two kept-alive connections, idle after one request each (the older first).
        let mut older = connect(&egress, addr).await?;
        assert!(exchange(&mut older, GET).await?.starts_with("HTTP/1.1 200"));
        let mut newer = connect(&egress, addr).await?;
        assert!(exchange(&mut newer, GET).await?.starts_with("HTTP/1.1 200"));
        // A third, with every slot taken: served at once, the older idle one closed for it.
        let mut third = connect(&egress, addr).await?;
        let served = exchange(&mut third, GET).await?;
        assert!(served.starts_with("HTTP/1.1 200"), "{served}");
        assert!(closed_silently(&mut older).await?, "the older idle one");
        // The newer one is still served on its connection.
        assert!(exchange(&mut newer, GET).await?.starts_with("HTTP/1.1 200"));
        let s = connections.stats();
        assert_eq!(
            (s.open, s.accepted, s.full, s.evicted, s.idle_closes),
            (2, 3, 1, 1, 0),
            "{s:?}"
        );
        stop.notify_one();
        drop((newer, third));
        tokio::time::timeout(GUARD, task).await??;
        Ok(())
    })?
}

#[test]
fn a_client_that_stops_reading_is_closed_by_the_write_timeout() -> Result {
    zn_sql::block_on(async {
        let (gate, stop) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let app = router(gate, Arc::new(AtomicU32::new(0)));
        let short = Limits {
            write: Duration::from_secs(5),
            ..limits(Duration::from_mins(5), Duration::from_mins(5), 2)
        };
        let (addr, connections, task) = serve(short, app, Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        // Asks for an answer far above the socket buffers, then reads nothing.
        let mut stalled = connect(&egress, addr).await?;
        stalled
            .write_all(b"GET /big HTTP/1.1\r\nHost: t.test\r\n\r\n")
            .await?;
        until(&connections, |s| s.write_timeouts == 1 && s.open == 0).await?;
        let s = connections.stats();
        assert_eq!(
            (
                s.accepted,
                s.write_timeouts,
                s.header_timeouts,
                s.idle_closes
            ),
            (1, 1, 0, 0),
            "{s:?}"
        );
        // A client that reads takes the whole answer within the same timeout.
        let mut reader = connect(&egress, addr).await?;
        reader
            .write_all(b"GET /big HTTP/1.1\r\nHost: t.test\r\n\r\n")
            .await?;
        let (head, body) = drain(&mut reader, &[]).await?;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(body, BIG);
        assert_eq!(connections.stats().write_timeouts, 1);
        stop.notify_one();
        drop((stalled, reader));
        tokio::time::timeout(GUARD, task).await??;
        Ok(())
    })?
}

/// Reads one answer as it arrives, after the `first` bytes already read, keeping only its head:
/// the head and how many body bytes came (no copy of the body, so a reader of [`BIG`] never pauses
/// long enough to look stalled).
async fn drain(stream: &mut TcpStream, first: &[u8]) -> Result<(String, usize)> {
    let mut head = Vec::new();
    let mut chunk = vec![0_u8; 256 * 1024];
    let mut body = 0;
    let mut length = None;
    let mut fresh = first.len();
    chunk[..fresh].copy_from_slice(first);
    loop {
        if length.is_some() {
            body += fresh;
        } else {
            head.extend_from_slice(&chunk[..fresh]);
            if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                body = head.len() - end - 4;
                head.truncate(end);
                let text = String::from_utf8_lossy(&head).into_owned();
                length = Some(
                    text.lines()
                        .find_map(|l| {
                            let (name, value) = l.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0),
                );
                head = text.into_bytes();
            }
        }
        if let Some(length) = length
            && body >= length
        {
            return Ok((String::from_utf8_lossy(&head).into_owned(), body));
        }
        fresh = tokio::time::timeout(GUARD, stream.read(&mut chunk)).await??;
        if fresh == 0 {
            return Err(format!("closed after {body} body bytes").into());
        }
    }
}

/// A request head with `fields` header fields, `filler` bytes long in all (the last field padded).
fn head(fields: usize, filler: usize) -> Vec<u8> {
    let mut text = String::from("GET / HTTP/1.1\r\nHost: t.test\r\n");
    for i in 1..fields.saturating_sub(1) {
        let _ = write!(text, "x-f{i}: 1\r\n");
    }
    let end = "\r\n\r\n";
    let pad = filler.saturating_sub(text.len() + "x-pad: ".len() + end.len());
    if fields > 1 {
        text.push_str("x-pad: ");
        text.push_str(&"p".repeat(pad));
        text.push_str(end);
    } else {
        text.push_str("\r\n");
    }
    text.into_bytes()
}

#[test]
fn a_head_above_its_size_or_header_count_is_answered_431() -> Result {
    zn_sql::block_on(async {
        let (gate, stop) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let app = router(gate, Arc::new(AtomicU32::new(0)));
        let small = Limits {
            head_bytes: 8192,
            headers: 4,
            ..limits(Duration::from_mins(5), Duration::from_mins(5), 4)
        };
        let (addr, connections, task) = serve(small, app, Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        // At the limits: 4 fields, a head just under 8 KiB.
        let mut fits = connect(&egress, addr).await?;
        let at = head(4, 8000);
        assert_eq!(at.len(), 8000);
        let ok = exchange(&mut fits, &at).await?;
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        // Above the size: 431, then closed.
        let mut large = connect(&egress, addr).await?;
        let refused = exchange(&mut large, &head(4, 9000)).await?;
        assert!(refused.starts_with("HTTP/1.1 431"), "{refused}");
        assert!(closed_silently(&mut large).await?);
        // One field more than allowed: 431 too.
        let mut many = connect(&egress, addr).await?;
        let refused = exchange(&mut many, &head(5, 200)).await?;
        assert!(refused.starts_with("HTTP/1.1 431"), "{refused}");
        assert!(closed_silently(&mut many).await?);
        until(&connections, |s| s.open == 1).await?;
        stop.notify_one();
        drop(fits);
        tokio::time::timeout(GUARD, task).await??;
        Ok(())
    })?
}

#[test]
fn shutdown_drops_what_is_left_past_its_grace() -> Result {
    zn_sql::block_on(async {
        let (gate, stop) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let entered = Arc::new(AtomicU32::new(0));
        let app = router(gate, Arc::clone(&entered));
        let graced = Limits {
            grace: Duration::from_millis(200),
            ..limits(Duration::from_mins(5), Duration::from_mins(5), 4)
        };
        let (addr, connections, task) = serve(graced, app, Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        // A request whose handler never ends.
        let mut stuck = connect(&egress, addr).await?;
        stuck
            .write_all(b"GET /slow HTTP/1.1\r\nHost: t.test\r\n\r\n")
            .await?;
        entered_reaches(&entered, 1).await?;
        stop.notify_one();
        tokio::time::timeout(GUARD, task).await??;
        let s = connections.stats();
        assert_eq!((s.open, s.dropped), (0, 1), "{s:?}");
        let mut rest = Vec::new();
        let read = tokio::time::timeout(GUARD, stuck.read_to_end(&mut rest)).await?;
        assert!(
            read.is_err() || rest.is_empty(),
            "closed with no answer: {rest:?}"
        );
        Ok(())
    })?
}

#[test]
fn shutdown_finishes_the_request_in_flight_and_closes_idle_connections() -> Result {
    zn_sql::block_on(async {
        let (gate, stop) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let entered = Arc::new(AtomicU32::new(0));
        let app = router(Arc::clone(&gate), Arc::clone(&entered));
        let long = limits(Duration::from_mins(5), Duration::from_mins(5), 8);
        let (addr, connections, task) = serve(long, app, Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        let mut idle = connect(&egress, addr).await?;
        assert!(exchange(&mut idle, GET).await?.starts_with("HTTP/1.1 200"));
        let mut busy = connect(&egress, addr).await?;
        busy.write_all(b"GET /slow HTTP/1.1\r\nHost: t.test\r\n\r\n")
            .await?;
        tokio::time::timeout(GUARD, async {
            while entered.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        stop.notify_one();
        // The idle connection is closed at once; the request in flight holds serving open.
        assert!(closed_silently(&mut idle).await?);
        until(&connections, |s| s.open == 1).await?;
        assert!(!task.is_finished(), "a request is still in flight");
        gate.notify_one();
        let done = answer(&mut busy).await?;
        assert!(done.starts_with("HTTP/1.1 200"), "{done}");
        assert!(done.ends_with("done"), "{done}");
        assert!(closed_silently(&mut busy).await?, "closed after its answer");
        tokio::time::timeout(GUARD, task).await??;
        assert_eq!(connections.stats().open, 0);
        // Nothing listens any more.
        assert!(connect(&egress, addr).await.is_err());
        Ok(())
    })?
}

/// `POST /api/v1/models/{model}/search` with `{}` on `host` as `USER`: status, `Retry-After`, body.
async fn search(
    s: &Server,
    host: &str,
    model: &str,
) -> Result<(StatusCode, Option<String>, serde_json::Value)> {
    let req = axum::http::Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/models/{model}/search"))
        .header(axum::http::header::HOST, host)
        .header("x-test-user", USER)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from("{}"))?;
    let (status, headers, body) = s.send(req).await?;
    let retry = headers
        .get(axum::http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Ok((status, retry, body))
}

/// An owner session holding `ACCESS EXCLUSIVE` on `model`'s table until it is dropped.
async fn lock(s: &Server, model: &str) -> Result<zn_sql::admin::Admin> {
    let table = s
        .state
        .registry()
        .model(model)
        .ok_or("no such model")?
        .table
        .as_str()
        .to_owned();
    let holder = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
    holder
        .script(&format!(
            "BEGIN; LOCK TABLE \"{table}\" IN ACCESS EXCLUSIVE MODE"
        ))
        .await?;
    Ok(holder)
}

#[test]
fn a_tenant_above_its_share_is_refused_while_another_is_served() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state.set_in_flight(InFlight::new(InFlightLimits {
            total: 8,
            per_tenant: 1,
        })?);
        let slots = s.state.in_flight().ok_or("no request slots")?.clone();
        // ACME's one slot is held by a search waiting on a locked table.
        let holder = lock(&s, "demo:tag").await?;
        let held = search(&s, ACME, "demo:tag");
        let probe = async {
            tokio::time::timeout(GUARD, async {
                while slots.stats().in_use == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await?;
            // ACME again, on a table nobody holds: refused at once, before its handler runs.
            let refused = search(&s, ACME, "demo:item").await?;
            // Beta is still served.
            let beta = search(&s, BETA, "demo:item").await?;
            let stats = slots.stats();
            drop(holder);
            Ok::<_, Box<dyn std::error::Error>>((refused, beta, stats))
        };
        let (held, probed) = tokio::join!(held, probe);
        let (refused, beta, stats) = probed?;
        assert_eq!(
            refused.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{:?}",
            refused.2
        );
        assert_eq!(refused.1.as_deref(), Some("1"));
        assert_eq!(refused.2["code"], "ZN-H441");
        assert!(refused.2["message"].is_string() && refused.2["fix"].is_string());
        assert!(refused.2["request"].is_string(), "the usual error answer");
        assert_eq!(beta.0, StatusCode::OK, "{:?}", beta.2);
        // The held search was admitted: it ran (answered, or met the readers' own lock bound while
        // the table was held), never refused for the share.
        let held = held?;
        assert_ne!(held.2["code"], "ZN-H441", "{:?}", held.2);
        // Counted by bound: one tenant refusal, nothing for every slot in use.
        assert_eq!((stats.busy_key, stats.busy_total), (1, 0), "{stats:?}");
        // Every slot came back; ACME is admitted again.
        assert_eq!(slots.stats().in_use, 0);
        assert_eq!(search(&s, ACME, "demo:item").await?.0, StatusCode::OK);
        // A held tenant is refused as before, by the admission layer, and takes no slot.
        let refused_before = slots.stats().busy_key;
        s.state.replace_holds(zn_server::admission::Holds::new(
            vec![zn_install::Hold {
                tenant: s.acme,
                code: "ZN-M090".into(),
                message: "m".into(),
            }],
            2,
        ));
        let held_tenant = search(&s, ACME, "demo:item").await?;
        assert_eq!(held_tenant.2["code"], "ZN-H426");
        assert_eq!(
            (slots.stats().in_use, slots.stats().busy_key),
            (0, refused_before)
        );
        // A request with no principal is refused by the auth layer before it takes a slot.
        let unsigned = s
            .call(
                Method::POST,
                BETA,
                "/api/v1/models/demo:item/search",
                None,
                Some(&json!({})),
            )
            .await?;
        assert_eq!(unsigned.0, StatusCode::UNAUTHORIZED);
        assert_eq!(slots.stats().in_use, 0);
        Ok(())
    })?
}

/// `POST /api/v1/models/{model}/search` with `{}` on `host` as `USER`, as raw bytes.
fn search_bytes(host: &str, model: &str) -> Vec<u8> {
    format!(
        "POST /api/v1/models/{model}/search HTTP/1.1\r\nHost: {host}\r\nx-test-user: {USER}\r\n\
         content-type: application/json\r\ncontent-length: 2\r\n\r\n{{}}"
    )
    .into_bytes()
}

#[test]
fn a_request_cut_by_its_deadline_or_its_client_gives_its_slot_back() -> Result {
    zn_sql::block_on(async {
        // The deadline: a search waiting on a locked table is cut at 300 ms.
        let s = common::Server::with_deadline(Duration::from_millis(300)).await?;
        s.state.set_in_flight(InFlight::new(InFlightLimits {
            total: 8,
            per_tenant: 1,
        })?);
        let slots = s.state.in_flight().ok_or("no request slots")?.clone();
        let holder = lock(&s, "demo:tag").await?;
        let cut = search(&s, ACME, "demo:tag").await?;
        assert_eq!(cut.2["code"], "ZN-H419", "{:?}", cut.2);
        assert_eq!(slots.stats().in_use, 0, "the slot came back");
        // The client: the same search over a socket, the client gone while it waits.
        let stop = Arc::new(Notify::new());
        let (addr, connections, task) =
            serve(Limits::api(), s.app.clone(), Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        let mut gone = connect(&egress, addr).await?;
        gone.write_all(&search_bytes(ACME, "demo:tag")).await?;
        tokio::time::timeout(GUARD, async {
            while slots.stats().in_use == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        drop(gone);
        until(&connections, |c| c.open == 0).await?;
        tokio::time::timeout(GUARD, async {
            while slots.stats().in_use > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        drop(holder);
        // ACME's one slot is free again: its next request is served.
        let mut next = connect(&egress, addr).await?;
        let served = exchange(&mut next, &search_bytes(ACME, "demo:item")).await?;
        assert!(served.starts_with("HTTP/1.1 200"), "{served}");
        assert_eq!(slots.stats().busy_key, 0, "never refused for the share");
        stop.notify_one();
        drop(next);
        tokio::time::timeout(GUARD, task).await??;
        Ok(())
    })?
}

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// An empty module path, removed whatever the test's outcome.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A real start applies its listener settings, and its egress client (#943) is set from
/// `ZN_EGRESS_*` before the first request is served: a served request's scrape carries its series.
#[test]
fn the_start_applies_the_listener_settings() -> Result {
    zn_sql::block_on(async {
        let db = TestDb::new("server", "SELECT 1").await?;
        let app = app_role()?;
        let app = app.ident().as_str();
        zn_sql::admin::Admin::connect(db.owner_url())
            .await?
            .script(&format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM \"{app}\";\
                 ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM \"{app}\""
            ))
            .await?;
        let modules = Scratch(
            std::env::temp_dir().join(format!("zn-server-listener-{}", std::process::id())),
        );
        std::fs::create_dir_all(&modules.0)?;
        let (port, metrics_port) = (free_port()?, free_port()?);
        let vars: HashMap<&str, String> = [
            ("ZN_DATABASE_URL", db.app_url().to_owned()),
            ("ZN_ADMIN_DATABASE_URL", db.owner_url().to_owned()),
            // This start migrates as the owner (the test harness says so; the default is off).
            ("ZN_MIGRATE_ON_START", "on".to_owned()),
            ("ZN_CONTROL_DATABASE_URL", control_url(&db)?),
            // No breached list in tests, on purpose (decisions 7.9 "Where it ships").
            ("ZN_BREACHED_FILE", "off".to_owned()),
            ("ZN_MODULE_PATH", modules.0.display().to_string()),
            ("ZN_APP_ROLE", app_role()?.ident().as_str().to_owned()),
            (
                "ZN_CONTROL_ROLE",
                control_role()?.ident().as_str().to_owned(),
            ),
            (
                "ZN_ACROSS_ROLE",
                std::env::var("ZN_TEST_PG_ACROSS").unwrap_or_else(|_| "zn_across".to_owned()),
            ),
            ("ZN_LISTEN", format!("127.0.0.1:{port}")),
            ("ZN_METRICS_ADDR", format!("127.0.0.1:{metrics_port}")),
            ("ZN_JOBS", "off".to_owned()),
            ("ZN_HEADER_READ_TIMEOUT_MS", "300".to_owned()),
            ("ZN_MAX_CONNECTIONS", "6".to_owned()),
            ("ZN_METRICS_MAX_CONNECTIONS", "3".to_owned()),
            ("ZN_IN_FLIGHT_PER_TENANT", "2".to_owned()),
            ("ZN_EGRESS_REQUESTS", "100".to_owned()),
        ]
        .into_iter()
        .collect();
        let config = Config::from_vars(|k| vars.get(k).cloned())?;
        let egress = zn_egress::Egress::new()?;
        let api: SocketAddr = format!("127.0.0.1:{port}").parse()?;
        let operator: SocketAddr = format!("127.0.0.1:{metrics_port}").parse()?;
        let client = async {
            // Wait for the operator listener (bound after the API one): bounded attempts.
            let mut up = false;
            // A fresh client per attempt: refused connects while the start migrates would open
            // one client's circuit breaker for its cooldown (zn-egress), longer than this wait.
            for _ in 0..600 {
                if connect(&zn_egress::Egress::new()?, operator).await.is_ok() {
                    up = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !up {
                return Err("the operator listener never came up".into());
            }
            // A half head on the API listener: closed after 300 ms, not the default 10 s.
            let mut slow = connect(&egress, api).await?;
            slow.write_all(b"GET /health/live HTTP/1.1\r\n").await?;
            let silent = closed_silently(&mut slow).await?;
            // A request the API listener serves, before the scrape.
            let mut live = connect(&egress, api).await?;
            let served = exchange(
                &mut live,
                b"GET /health/live HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await?;
            if !served.starts_with("HTTP/1.1 200") {
                return Err(format!("the live probe was not served: {served}").into());
            }
            let mut scrape = connect(&egress, operator).await?;
            let text = exchange(
                &mut scrape,
                b"GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await?;
            Ok::<_, Box<dyn std::error::Error>>((silent, text))
        };
        let (silent, text) = tokio::select! {
            served = Box::pin(zn_server::serve(config)) => {
                return Err(format!("the server stopped: {served:?}").into());
            }
            done = client => done?,
        };
        assert!(silent, "closed without an answer");
        for series in [
            "zn_http_connection_slots{listener=\"api\"} 6",
            "zn_http_connection_slots{listener=\"operator\"} 3",
            "zn_http_connections_total{listener=\"api\",event=\"header_timeout\"} 1",
            "zn_fair_permits{pool=\"requests_in_flight\"} 6",
            // The server's egress client, from `ZN_EGRESS_REQUESTS`.
            "zn_fair_permits{pool=\"egress_requests\"} 100",
            "zn_egress_breakers{state=\"open\"} 0",
        ] {
            assert!(text.contains(series), "{series} in {text}");
        }
        Ok(())
    })?
}

#[test]
fn a_slow_reader_keeps_its_tenants_slot_until_its_answer_is_written() -> Result {
    zn_sql::block_on(async {
        // An answer far above what the socket buffers of both ends hold (tens of MiB).
        let s = Server::with_pool(&|c| {
            c.answer_bytes = 256 << 20;
            c.answer_memory = 6 * (256 << 20);
        })
        .await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, body, created_by)
               SELECT {t}, 'item ' || g, repeat('x', 6000), 7 FROM generate_series(1, 10000) AS g"
        ))
        .await?;
        s.state.set_in_flight(InFlight::new(InFlightLimits {
            total: 8,
            per_tenant: 1,
        })?);
        let slots = s.state.in_flight().ok_or("no request slots")?.clone();
        let stop = Arc::new(Notify::new());
        let long = Limits {
            write: Duration::from_mins(5),
            ..Limits::api()
        };
        let (addr, _, task) = serve(long, s.app.clone(), Arc::clone(&stop)).await?;
        let egress = zn_egress::Egress::new()?;
        let mut slow = connect(&egress, addr).await?;
        let wide = r#"{"limit":10000,"fields":["body"]}"#;
        slow.write_all(
            format!(
                "POST /api/v1/models/demo:item/search HTTP/1.1\r\nHost: {ACME}\r\n\
                 x-test-user: {USER}\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\n\r\n{wide}",
                wide.len()
            )
            .as_bytes(),
        )
        .await?;
        // A little of the answer is read, so its handler has returned; the rest waits on the client.
        let mut first = vec![0_u8; 1024];
        let n = tokio::time::timeout(GUARD, slow.read(&mut first)).await??;
        first.truncate(n);
        assert!(first.starts_with(b"HTTP/1.1 200"), "{first:?}");
        assert_eq!(slots.stats().in_use, 1, "held while its answer is written");
        // ACME's next request is refused for its share; BETA is still served.
        let refused = search(&s, ACME, "demo:tag").await?;
        assert_eq!(refused.2["code"], "ZN-H441", "{:?}", refused.2);
        let beta = search(&s, BETA, "demo:item").await?;
        assert_eq!(beta.0, StatusCode::OK, "{:?}", beta.2);
        // The client reads the rest: the whole answer, then the slot comes back.
        let (head, body) = drain(&mut slow, &first).await?;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(body > 60_000_000, "{body}");
        tokio::time::timeout(GUARD, async {
            while slots.stats().in_use > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        assert_eq!(search(&s, ACME, "demo:tag").await?.0, StatusCode::OK);
        assert_eq!(slots.stats().busy_key, 1, "refused once");
        // A client gone mid-answer: hyper's write fails, the connection closes and the slot it
        // held comes back with it.
        let mut gone = connect(&egress, addr).await?;
        gone.write_all(
            format!(
                "POST /api/v1/models/demo:item/search HTTP/1.1\r\nHost: {ACME}\r\n\
                 x-test-user: {USER}\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\n\r\n{wide}",
                wide.len()
            )
            .as_bytes(),
        )
        .await?;
        let mut begun = vec![0_u8; 1024];
        let n = tokio::time::timeout(GUARD, gone.read(&mut begun)).await??;
        assert!(begun[..n].starts_with(b"HTTP/1.1 200"));
        assert_eq!(slots.stats().in_use, 1, "held mid-answer");
        drop(gone);
        tokio::time::timeout(GUARD, async {
            while slots.stats().in_use > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        assert_eq!(search(&s, ACME, "demo:tag").await?.0, StatusCode::OK);
        stop.notify_one();
        drop(slow);
        tokio::time::timeout(GUARD, task).await??;
        Ok(())
    })?
}
