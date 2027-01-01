//! The listeners' own accept loop (CLAUDE.md rule 18; docs/decisions.md 8 "Listener limits"): the API
//! listener (`ZN_LISTEN`) and the operator listener (`ZN_METRICS_ADDR`) both serve HTTP/1.1 through
//! [`Listener::serve`], so no client holds a socket or a task without a bound.
//!
//! - **Connections** (`ZN_MAX_CONNECTIONS`, `ZN_METRICS_MAX_CONNECTIONS`): a connection is served
//!   only with a slot, held until it closes. With every slot taken the loop accepts one connection
//!   more, holds it unserved and asks the connection idle longest to close (an idle keep-alive one:
//!   its answer written, no byte read and no request begun since, so never one with a request in
//!   flight, a head on its way or a pipelined request already read); the held one is served on the
//!   slot that frees. With none idle it waits for a slot or for a connection to go idle, while the next
//!   connections wait in the kernel's listen backlog (which refuses beyond it). No task is spawned above
//!   the cap. The slots are a [`zn_fair::Fair`] with one key (rule 18's gate: every semaphore goes
//!   through zn-fair); the tenant is not known before a request is read.
//! - **Head size** (`ZN_MAX_HEAD_BYTES`, `ZN_MAX_HEADERS`): hyper's read buffer and header count; a
//!   larger head is answered `431` and closed.
//! - **Writes** (`ZN_WRITE_TIMEOUT_MS`, `ZN_WRITE_MIN_BYTES`): a write the client does not take opens
//!   a window; the client must take `ZN_WRITE_MIN_BYTES` (or all hyper holds, its flush) before the
//!   timeout passes, or the write fails and closes the connection, so a reader that stopped and one
//!   that takes a byte now and then are both cut. [`Delivery`] holds a guard (the
//!   tenant's request slot, `crate::inflight`) until the answer queued before it is written to the
//!   socket, so a client that reads slowly keeps its tenant's slot as long as it keeps the connection.
//! - **Request heads** (`ZN_HEADER_READ_TIMEOUT_MS`): a new connection has that long to send its first
//!   complete request head, and a kept-alive one that long from the first byte of its next head; a
//!   slow head (slowloris) is closed without an answer. The body is read inside the request deadline
//!   (`ZN_REQUEST_TIMEOUT_MS`, `harden::layer`).
//! - **Idle keep-alive** (`ZN_IDLE_TIMEOUT_MS`): a connection whose answer was sent and whose next
//!   request has not begun is closed after that long. The clock runs from the last byte of the answer
//!   the socket took, so a slow reader still taking the tail hyper buffered is not closed as idle
//!   while its bytes move (like the body, a trickle is bounded by progress and its tenant's share).
//!
//! Both clocks run on hyper's header read timer: hyper arms it whenever it starts reading a head, at
//! the connection's start and again as soon as an answer is written, and closes the connection when it
//! fires. `Clock` gives that timer the right deadline: the header read timeout on a new connection,
//! and on a kept-alive one the idle timeout until a byte arrives, then the header read timeout from
//! that moment. A byte is seen by `Counted`, the socket wrapper, as one relaxed atomic add per read;
//! a write that puts bytes on the socket is counted the same way, and while the wait is idle each one
//! restarts the idle timeout, since hyper arms the timer when an answer's body ends, with up to its
//! buffer of that answer still to write.
//! Bytes a client sent while its previous request was served were read before the wait began, so a
//! head they leave unfinished has the idle timeout: either way a head never waits past the larger of
//! the two.
//!
//! Shutdown is the one `axum::serve` had, with a bound: the future given to [`Listener::serve`] ends
//! accepting, every connection is asked to close once its request in flight is answered (an idle one
//! closes at once), and `serve` returns when the last one has closed or, past the shutdown grace
//! (`ZN_SHUTDOWN_GRACE_MS`), once the rest were dropped and counted. Dropping the `serve` future (an
//! aborted task) asks the connections to close the same way.
//!
//! [`Connections::stats`] reports the open connections and what the loop and the clocks did (rule 20;
//! `metrics::Sockets`).

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ConnectInfo;
use hyper::body::Incoming;
use hyper::rt::{Sleep, Timer};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use tower::ServiceExt as _;
use zn_fair::{Fair, FairError, Share};

/// `ZN_HEADER_READ_TIMEOUT_MS` by default: 10 s.
pub const HEADER_READ: Duration = Duration::from_secs(10);
/// `ZN_IDLE_TIMEOUT_MS` by default: 75 s, above the 60 s idle timeout common to reverse proxies and
/// load balancers, so a proxy closes its idle upstream connections before this side does and never
/// sends a request on a connection being closed.
pub const IDLE: Duration = Duration::from_secs(75);
/// `ZN_MAX_CONNECTIONS` by default.
pub const CONNECTIONS: u32 = 4096;
/// `ZN_METRICS_MAX_CONNECTIONS` by default: a few scrapers, one scrape at a time.
pub const OPERATOR_CONNECTIONS: u32 = 16;
/// `ZN_WRITE_TIMEOUT_MS` by default: 30 s for a blocked write to move [`WRITE_MIN_BYTES`].
pub const WRITE: Duration = Duration::from_secs(30);
/// `ZN_WRITE_MIN_BYTES` by default: 16 KiB within each [`WRITE`], about 550 bytes a second.
pub const WRITE_MIN_BYTES: u64 = 16 * 1024;
/// `ZN_MAX_HEAD_BYTES` by default: 64 KiB of request head.
pub const HEAD_BYTES: u32 = 64 * 1024;
/// The least `ZN_MAX_HEAD_BYTES` may be: hyper's smallest read buffer.
pub const MIN_HEAD_BYTES: u32 = 8192;
/// `ZN_MAX_HEADERS` by default: hyper's own default, kept on the stack (any other count costs a heap
/// allocation per request, so it is set only when it differs).
pub const HEADERS: u32 = 100;
/// `ZN_SHUTDOWN_GRACE_MS` by default: 15 s for the requests in flight to finish after the signal.
pub const GRACE: Duration = Duration::from_secs(15);

/// How long the accept loop waits for a free slot before it waits again (it also ends at shutdown).
const SLOT_WAIT: Duration = Duration::from_secs(3600);
/// The pause after an accept error other than a connection the client gave up (file descriptors
/// exhausted, for example), as `axum::serve` had.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

/// The bounds of one listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// How long a request head may take to arrive (from the connection's start, or from the first
    /// byte of a kept-alive connection's next head).
    pub header_read: Duration,
    /// How long a kept-alive connection may wait for its next request to begin.
    pub idle: Duration,
    /// Connections open at once.
    pub connections: u32,
    /// How long a blocked write may take to move [`Limits::write_min_bytes`] before the connection
    /// is closed.
    pub write: Duration,
    /// The bytes a client must take within each [`Limits::write`] once a write blocks.
    pub write_min_bytes: u64,
    /// The largest request head, in bytes (at least [`MIN_HEAD_BYTES`]).
    pub head_bytes: u32,
    /// The most header fields of a request head.
    pub headers: u32,
    /// How long the connections may take to close after the shutdown signal before they are dropped.
    pub grace: Duration,
}

impl Limits {
    /// The API listener's defaults.
    #[must_use]
    pub const fn api() -> Self {
        Self {
            header_read: HEADER_READ,
            idle: IDLE,
            connections: CONNECTIONS,
            write: WRITE,
            write_min_bytes: WRITE_MIN_BYTES,
            head_bytes: HEAD_BYTES,
            headers: HEADERS,
            grace: GRACE,
        }
    }

    /// The operator listener's defaults.
    #[must_use]
    pub const fn operator() -> Self {
        Self {
            connections: OPERATOR_CONNECTIONS,
            ..Self::api()
        }
    }
}

/// Limits a listener cannot be built with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitsError {
    /// No connection slot (`connections` of 0).
    NoSlots,
    /// A head size below [`MIN_HEAD_BYTES`].
    HeadBytes(u32),
    /// No header field allowed (`headers` of 0).
    NoHeaders,
}

impl std::fmt::Display for LimitsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSlots => f.write_str("a listener needs at least one connection slot"),
            Self::HeadBytes(n) => write!(
                f,
                "a request head of {n} bytes is below the least of {MIN_HEAD_BYTES}"
            ),
            Self::NoHeaders => f.write_str("a request head needs at least one header field"),
        }
    }
}

impl std::error::Error for LimitsError {}

/// What a listener's connections are doing now, and what happened to them since start (rule 20).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ListenerStats {
    /// Connections it keeps open at most.
    pub slots: u32,
    /// Connections open now.
    pub open: u32,
    /// Connections accepted.
    pub accepted: u64,
    /// Times every slot was taken when the loop went to accept the next connection, so it waited.
    pub full: u64,
    /// Accept errors (a connection the client gave up before it was accepted, or no file descriptor
    /// left).
    pub failed: u64,
    /// Connections closed because a request head did not arrive within the header read timeout.
    pub header_timeouts: u64,
    /// Kept-alive connections closed idle.
    pub idle_closes: u64,
    /// Idle connections asked to close to make room at the cap.
    pub evicted: u64,
    /// Connections closed because the client took fewer than `ZN_WRITE_MIN_BYTES` of a blocked write
    /// within `ZN_WRITE_TIMEOUT_MS`.
    pub write_timeouts: u64,
    /// Connections still open past the shutdown grace, dropped.
    pub dropped: u64,
}

struct Shared {
    limits: Limits,
    slots: Fair<()>,
    /// Connections open now.
    open: AtomicU32,
    accepted: AtomicU64,
    full: AtomicU64,
    failed: AtomicU64,
    header_timeouts: AtomicU64,
    idle_closes: AtomicU64,
    evicted: AtomicU64,
    write_timeouts: AtomicU64,
    dropped: AtomicU64,
    /// The connections that went idle, oldest first (entries go stale once their connection reads a
    /// byte, starts its next head or closes, and are skipped).
    idle: Mutex<VecDeque<IdleSince>>,
    /// Whether the accept loop waits for a connection to go idle, so one that does says so.
    wanting: AtomicBool,
    went_idle: Notify,
}

/// A connection that went idle: its head count and reads then, so a later look tells whether it
/// still is.
struct IdleSince {
    conn: Weak<Conn>,
    heads: u64,
    reads: u64,
    requests: u64,
}

impl IdleSince {
    /// The connection, if it has stayed idle since.
    fn still(&self) -> Option<Arc<Conn>> {
        self.conn.upgrade().filter(|c| {
            c.heads.load(Ordering::Relaxed) == self.heads
                && c.reads.load(Ordering::Relaxed) == self.reads
                && c.requests.load(Ordering::Relaxed) == self.requests
        })
    }
}

impl Shared {
    fn idle(&self) -> std::sync::MutexGuard<'_, VecDeque<IdleSince>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that `conn` went idle at `heads` heads and `reads` reads (and the requests it has begun
    /// now: a pipelined request already read begins with no read). Stale entries are dropped once
    /// the list reaches twice the slots, so it stays within that (and costs O(1) per entry).
    fn went_idle(&self, conn: &Arc<Conn>, heads: u64, reads: u64) {
        {
            let mut idle = self.idle();
            let bound = usize::try_from(self.limits.connections)
                .unwrap_or(usize::MAX)
                .saturating_mul(2);
            if idle.len() >= bound {
                idle.retain(|e| e.still().is_some());
            }
            idle.push_back(IdleSince {
                conn: Arc::downgrade(conn),
                heads,
                reads,
                requests: conn.requests.load(Ordering::Relaxed),
            });
        }
        if self.wanting.load(Ordering::Relaxed) {
            self.went_idle.notify_one();
        }
    }

    /// Asks the connection idle longest to close: whether there was one.
    fn evict(&self) -> bool {
        let found = {
            let mut idle = self.idle();
            std::iter::from_fn(|| idle.pop_front()).find_map(|e| e.still())
        };
        let Some(conn) = found else {
            return false;
        };
        conn.evict.notify_one();
        self.evicted.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// A slot for a connection accepted while every slot was taken: makes room by asking idle
    /// connections to close, and waits for a slot or, with none idle, for one to go idle.
    async fn room(&self) -> Share<()> {
        loop {
            if let Ok(slot) = self.slots.try_acquire(&(), 1) {
                self.wanting.store(false, Ordering::Relaxed);
                return slot;
            }
            // Before looking, so a connection going idle from here on says so.
            self.wanting.store(true, Ordering::Relaxed);
            let got = if self.evict() {
                self.slots.acquire(&(), 1, SLOT_WAIT).await.ok()
            } else {
                tokio::select! {
                    slot = self.slots.acquire(&(), 1, SLOT_WAIT) => slot.ok(),
                    () = self.went_idle.notified() => None,
                }
            };
            if let Some(slot) = got {
                self.wanting.store(false, Ordering::Relaxed);
                return slot;
            }
        }
    }
}

/// A listener's counters, readable while it serves. Cheap to clone.
#[derive(Clone)]
pub struct Connections(Arc<Shared>);

impl std::fmt::Debug for Connections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Connections").field(&self.stats()).finish()
    }
}

impl Connections {
    /// Open connections, the slots and the counters.
    #[must_use]
    pub fn stats(&self) -> ListenerStats {
        let s = &self.0;
        let slots = s.slots.stats();
        ListenerStats {
            slots: slots.total,
            open: s.open.load(Ordering::Relaxed),
            accepted: s.accepted.load(Ordering::Relaxed),
            full: s.full.load(Ordering::Relaxed),
            failed: s.failed.load(Ordering::Relaxed),
            header_timeouts: s.header_timeouts.load(Ordering::Relaxed),
            idle_closes: s.idle_closes.load(Ordering::Relaxed),
            evicted: s.evicted.load(Ordering::Relaxed),
            write_timeouts: s.write_timeouts.load(Ordering::Relaxed),
            dropped: s.dropped.load(Ordering::Relaxed),
        }
    }
}

/// A bound socket with its limits, ready to serve.
pub struct Listener {
    tcp: TcpListener,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener")
            .field("addr", &self.tcp.local_addr().ok())
            .field("limits", &self.shared.limits)
            .finish()
    }
}

impl Listener {
    /// `tcp` served within `limits`.
    ///
    /// # Errors
    /// [`LimitsError`] for no connection slot, a head size below [`MIN_HEAD_BYTES`] or no header field.
    pub fn new(tcp: TcpListener, limits: Limits) -> Result<Self, LimitsError> {
        if limits.head_bytes < MIN_HEAD_BYTES {
            return Err(LimitsError::HeadBytes(limits.head_bytes));
        }
        if limits.headers == 0 {
            return Err(LimitsError::NoHeaders);
        }
        let slots = Fair::new(limits.connections, limits.connections)
            .map_err(|_: FairError| LimitsError::NoSlots)?;
        Ok(Self {
            tcp,
            shared: Arc::new(Shared {
                limits,
                slots,
                open: AtomicU32::new(0),
                accepted: AtomicU64::new(0),
                full: AtomicU64::new(0),
                failed: AtomicU64::new(0),
                header_timeouts: AtomicU64::new(0),
                idle_closes: AtomicU64::new(0),
                evicted: AtomicU64::new(0),
                write_timeouts: AtomicU64::new(0),
                dropped: AtomicU64::new(0),
                idle: Mutex::new(VecDeque::new()),
                wanting: AtomicBool::new(false),
                went_idle: Notify::new(),
            }),
        })
    }

    /// The address it is bound to.
    ///
    /// # Errors
    /// The socket's own error.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.local_addr()
    }

    /// Its counters, to read while it serves.
    #[must_use]
    pub fn connections(&self) -> Connections {
        Connections(Arc::clone(&self.shared))
    }

    /// Serves `router` on every connection (each request carries the peer as
    /// `ConnectInfo<SocketAddr>`) until `shutdown` completes, then lets the open connections finish
    /// their request in flight and returns once the last one has closed, or once the ones still open
    /// past the shutdown grace were dropped. The socket closes as the shutdown begins, so a new
    /// connection is refused while the others drain. Answers what `shutdown` gave.
    pub async fn serve<T>(self, router: Router, shutdown: impl Future<Output = T>) -> T {
        let (drain, given) = self.accept(router, shutdown).await;
        let Self { tcp, shared } = self;
        drop(tcp);
        drain.finish(&shared).await;
        given
    }

    /// [`Listener::serve`] that keeps the socket bound and returns the listener once its connections
    /// drained, for the next router: a start waiting for `zn migrate` serves its waiting answers this
    /// way, then the application on the same socket (connections arriving between the two wait in
    /// the socket's backlog). The counters carry on. With what `shutdown` gave.
    pub async fn serve_until<T>(
        self,
        router: Router,
        shutdown: impl Future<Output = T>,
    ) -> (Self, T) {
        let (drain, given) = self.accept(router, shutdown).await;
        drain.finish(&self.shared).await;
        (self, given)
    }

    /// The accept loop until `shutdown`; then every connection is asked to close. With what
    /// `shutdown` gave.
    async fn accept<T>(&self, router: Router, shutdown: impl Future<Output = T>) -> (Drain, T) {
        let (tcp, shared) = (&self.tcp, &self.shared);
        // `stop` asks every connection to close, `drop` makes the ones left close at once; each holds
        // an `open` receiver until it has closed.
        let (stop, stopping) = watch::channel(false);
        let (kill, killed) = watch::channel(false);
        let (closed, open) = watch::channel(());
        let mut shutdown = pin!(shutdown);
        let given = loop {
            // A slot taken now, or after the connection is accepted (`room`): at the cap the loop
            // holds one accepted connection unserved while it makes room for it.
            let slot = shared.slots.try_acquire(&(), 1).ok();
            let accepted = tokio::select! {
                biased;
                given = &mut shutdown => break given,
                accepted = tcp.accept() => accepted,
            };
            let (stream, peer) = match accepted {
                Ok(accepted) => accepted,
                Err(e) => {
                    shared.failed.fetch_add(1, Ordering::Relaxed);
                    if !gave_up(&e) {
                        tracing::warn!(error = %e.kind(), "accepting a connection failed");
                        tokio::select! {
                            biased;
                            given = &mut shutdown => break given,
                            () = tokio::time::sleep(ACCEPT_PAUSE) => {}
                        }
                    }
                    continue;
                }
            };
            let slot = if let Some(slot) = slot {
                slot
            } else {
                shared.full.fetch_add(1, Ordering::Relaxed);
                tokio::select! {
                    biased;
                    given = &mut shutdown => break given,
                    slot = shared.room() => slot,
                }
            };
            shared.accepted.fetch_add(1, Ordering::Relaxed);
            let slot = Open::new(shared, slot);
            tokio::spawn(connection(
                Arc::clone(shared),
                stream,
                peer,
                router.clone(),
                slot,
                Signals {
                    stopping: stopping.clone(),
                    killed: killed.clone(),
                },
                open.clone(),
            ));
        };
        stop.send_replace(true);
        drop((open, stopping, killed));
        (Drain { stop, kill, closed }, given)
    }
}

/// What the accept loop tells every connection: close once the request in flight is answered
/// (`stopping`), or close now (`killed`, past the shutdown grace).
struct Signals {
    stopping: watch::Receiver<bool>,
    killed: watch::Receiver<bool>,
}

/// An accept error for a connection the client already gave up: nothing to wait for.
fn gave_up(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    )
}

/// Serves one connection until it closes, then gives its slot back.
async fn connection(
    shared: Arc<Shared>,
    stream: TcpStream,
    peer: SocketAddr,
    router: Router,
    slot: Open,
    signals: Signals,
    open: watch::Receiver<()>,
) {
    let Signals {
        mut stopping,
        mut killed,
    } = signals;
    let conn = Conn::new(&shared);
    let io = TokioIo::new(Counted {
        inner: stream,
        conn: Arc::clone(&conn),
        stall: None,
        stalled: false,
        window: 0,
        timed_out: false,
    });
    let begun = Arc::clone(&conn);
    let service = hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
        begun.requests.fetch_add(1, Ordering::Relaxed);
        req.extensions_mut().insert(ConnectInfo(peer));
        router.clone().oneshot(req)
    });
    let limits = shared.limits;
    let mut builder = hyper::server::conn::http1::Builder::new();
    // `pipeline_flush` stays off: the write window relies on it (`Counted::poll_flush`).
    builder
        .timer(Clock(Arc::clone(&conn)))
        .header_read_timeout(limits.header_read)
        .max_buf_size(usize::try_from(limits.head_bytes).unwrap_or(usize::MAX));
    if limits.headers != HEADERS {
        builder.max_headers(usize::try_from(limits.headers).unwrap_or(usize::MAX));
    }
    let mut served = pin!(builder.serve_connection(io, service));
    // The request's [`Delivery`] is this connection, for every request it serves.
    let driven = async {
        let mut closing = false;
        loop {
            tokio::select! {
                // The connection first: a head already in its buffer is parsed (the connection
                // is busy) before a request to close can find it idle.
                biased;
                ended = served.as_mut() => {
                    if let Err(e) = ended {
                        tracing::trace!(error = %e, "a connection ended with an error");
                    }
                    break;
                }
                asked = stopping.wait_for(|stop| *stop), if !closing => {
                    drop(asked);
                    closing = true;
                    served.as_mut().graceful_shutdown();
                }
                () = conn.evict.notified(), if !closing => {
                    closing = true;
                    served.as_mut().graceful_shutdown();
                }
                // A dropped sender (an aborted `serve`) is no order to drop: the branch is disabled.
                Ok(now) = killed.wait_for(|kill| *kill) => {
                    drop(now);
                    shared.dropped.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
        }
    };
    DELIVERY.scope(Delivery(Arc::clone(&conn)), driven).await;
    drop((served, slot, open));
}

/// What a connection's socket and its clock share.
struct Conn {
    /// Reads that returned bytes.
    reads: AtomicU64,
    /// Writes that put bytes on the socket.
    writes: AtomicU64,
    /// Heads the clock was armed for.
    heads: AtomicU64,
    /// Requests handed to the router.
    requests: AtomicU64,
    /// Asks the connection to close (it was idle longest when every slot was taken).
    evict: Notify,
    /// Guards held until the answer bytes queued before them are written ([`Delivery::hold`]).
    held: Mutex<Vec<Box<dyn Send>>>,
    /// Whether `held` has any, so a flush with none takes no lock.
    holding: AtomicBool,
    shared: Arc<Shared>,
}

impl Conn {
    fn new(shared: &Arc<Shared>) -> Arc<Self> {
        Arc::new(Self {
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            heads: AtomicU64::new(0),
            requests: AtomicU64::new(0),
            evict: Notify::new(),
            held: Mutex::new(Vec::new()),
            holding: AtomicBool::new(false),
            shared: Arc::clone(shared),
        })
    }

    /// Drops the guards held: everything queued before them was written.
    fn written(&self) {
        if self.holding.load(Ordering::Relaxed) && self.holding.swap(false, Ordering::Acquire) {
            // Drained in place, so the list keeps its room for the connection's next answers.
            self.held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .drain(..)
                .for_each(drop);
        }
    }

    /// Counts a write that put bytes on the socket, so an idle wait restarts its clock.
    fn wrote(&self, polled: &Poll<io::Result<usize>>) {
        if matches!(polled, Poll::Ready(Ok(n)) if *n > 0) {
            self.writes.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The socket, counting the reads that return bytes and timing the writes that cannot progress.
struct Counted {
    inner: TcpStream,
    conn: Arc<Conn>,
    /// The write deadline, made at the first write that could not progress and reused after.
    stall: Option<Pin<Box<tokio::time::Sleep>>>,
    /// Whether `stall` runs: a write blocked, and the client has not taken
    /// [`Limits::write_min_bytes`] since.
    stalled: bool,
    /// The bytes the client took since `stall` was set.
    window: u64,
    /// Whether the write timeout passed: every write fails from then on, counted once.
    timed_out: bool,
}

impl Counted {
    /// `polled`, a write that took `took` bytes: ready as it is; pending, a window opens at the
    /// first pending poll (unless one is open) and the write timeout runs from then. The window
    /// closes once the client has taken `write_min_bytes` in it (a flush that ends passes
    /// `u64::MAX`: all hyper held is in the kernel); a pending poll past the timeout with the window
    /// still open fails the write as `TimedOut` (hyper then closes the connection), so a reader
    /// that takes a byte now and then is cut like one that stopped.
    fn progress<T>(
        &mut self,
        cx: &mut Context<'_>,
        polled: Poll<io::Result<T>>,
        took: u64,
    ) -> Poll<io::Result<T>> {
        if self.timed_out {
            return Poll::Ready(Err(write_timed_out()));
        }
        if polled.is_ready() {
            if self.stalled {
                self.window = self.window.saturating_add(took);
                if self.window >= self.conn.shared.limits.write_min_bytes {
                    self.stalled = false;
                }
            }
            return polled;
        }
        let deadline = tokio::time::Instant::now() + self.conn.shared.limits.write;
        let stall = self
            .stall
            .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(deadline)));
        if !self.stalled {
            self.stalled = true;
            self.window = 0;
            stall.as_mut().reset(deadline);
        }
        if stall.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.timed_out = true;
        self.conn
            .shared
            .write_timeouts
            .fetch_add(1, Ordering::Relaxed);
        Poll::Ready(Err(write_timed_out()))
    }
}

/// The error of a write the client did not take enough of within the write timeout.
fn write_timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "the client took too few bytes within the write timeout",
    )
}

impl AsyncRead for Counted {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let read = Pin::new(&mut this.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            this.conn.reads.fetch_add(1, Ordering::Relaxed);
        }
        read
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_write(cx, buf);
        this.conn.wrote(&polled);
        let took = taken(&polled);
        this.progress(cx, polled, took)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        this.conn.wrote(&polled);
        let took = taken(&polled);
        this.progress(cx, polled, took)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    /// hyper flushes the socket only once its own buffer is written to it, so the guards held then
    /// ([`Delivery::hold`]) have their answer bytes in the kernel, and a flush that ends closes the
    /// write window (`u64::MAX`). That holds while the server leaves hyper's `pipeline_flush` off
    /// (its default): with it on, hyper answers a flush ready with bytes still held whenever a
    /// pipelined request is buffered (`Buffered::poll_flush`), so a trickler could close its window.
    /// Never turn it on without moving the window's end elsewhere.
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_flush(cx);
        if matches!(polled, Poll::Ready(Ok(()))) {
            this.conn.written();
        }
        this.progress(cx, polled, u64::MAX)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_shutdown(cx);
        this.progress(cx, polled, u64::MAX)
    }
}

/// hyper's header read timer for one connection. hyper uses it for nothing else on an HTTP/1
/// server; the deadline it asks for is always the header read timeout from now.
struct Clock(Arc<Conn>);

impl Timer for Clock {
    fn sleep(&self, _: Duration) -> Pin<Box<dyn Sleep>> {
        Box::pin(HeadWait::new(&self.0))
    }

    fn sleep_until(&self, _: Instant) -> Pin<Box<dyn Sleep>> {
        Box::pin(HeadWait::new(&self.0))
    }

    fn reset(&self, sleep: &mut Pin<Box<dyn Sleep>>, _: Instant) {
        match sleep.as_mut().downcast_mut_pin::<HeadWait>() {
            Some(wait) => wait.get_mut().arm(),
            None => *sleep = Box::pin(HeadWait::new(&self.0)),
        }
    }
}

/// The wait for one request head: the header read timeout on a new connection; on a kept-alive one
/// the idle timeout until a byte arrives, then the header read timeout from then. Firing counts the
/// close as a header timeout or an idle close.
struct HeadWait {
    conn: Arc<Conn>,
    sleep: Pin<Box<tokio::time::Sleep>>,
    /// The connection's reads when the wait began, while it waits idle.
    idle_since: Option<u64>,
    /// The connection's writes when the idle clock last (re)started.
    writes_seen: u64,
    fired: bool,
}

impl HeadWait {
    fn new(conn: &Arc<Conn>) -> Self {
        let mut wait = Self {
            conn: Arc::clone(conn),
            sleep: Box::pin(tokio::time::sleep(Duration::ZERO)),
            idle_since: None,
            writes_seen: 0,
            fired: false,
        };
        wait.arm();
        wait
    }

    fn arm(&mut self) {
        let limits = self.conn.shared.limits;
        let before = self.conn.heads.fetch_add(1, Ordering::Relaxed);
        let (idle_since, wait) = if before == 0 {
            (None, limits.header_read)
        } else {
            let reads = self.conn.reads.load(Ordering::Relaxed);
            self.conn
                .shared
                .went_idle(&self.conn, before.wrapping_add(1), reads);
            (Some(reads), limits.idle)
        };
        self.idle_since = idle_since;
        self.writes_seen = self.conn.writes.load(Ordering::Relaxed);
        self.fired = false;
        self.sleep
            .as_mut()
            .reset(tokio::time::Instant::now() + wait);
    }
}

impl Future for HeadWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if let Some(since) = this.idle_since
            && this.conn.reads.load(Ordering::Relaxed) != since
        {
            // The next head began: it has the header read timeout from now.
            this.idle_since = None;
            let header = this.conn.shared.limits.header_read;
            this.sleep
                .as_mut()
                .reset(tokio::time::Instant::now() + header);
        } else if this.idle_since.is_some() {
            let writes = this.conn.writes.load(Ordering::Relaxed);
            if writes != this.writes_seen {
                // The client took more of the previous answer: idle only from now.
                this.writes_seen = writes;
                let idle = this.conn.shared.limits.idle;
                this.sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + idle);
            }
        }
        if this.sleep.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        if !this.fired {
            this.fired = true;
            let counter = match this.idle_since {
                Some(_) => &this.conn.shared.idle_closes,
                None => &this.conn.shared.header_timeouts,
            };
            counter.fetch_add(1, Ordering::Relaxed);
        }
        Poll::Ready(())
    }
}

impl Sleep for HeadWait {}

/// An open connection's slot: counted open until dropped (also when its task is aborted).
struct Open {
    shared: Arc<Shared>,
    _slot: Share<()>,
}

impl Open {
    fn new(shared: &Arc<Shared>, slot: Share<()>) -> Self {
        shared.open.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: Arc::clone(shared),
            _slot: slot,
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.shared.open.fetch_sub(1, Ordering::Relaxed);
    }
}

tokio::task_local! {
    static DELIVERY: Delivery;
}

/// The connection a request came on, to hold a guard until the answer bytes queued before it are
/// written to the socket. Cheap to clone.
#[derive(Clone)]
pub struct Delivery(Arc<Conn>);

impl std::fmt::Debug for Delivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Delivery")
    }
}

impl Delivery {
    /// The connection of the request being served, inside [`Listener::serve`]; `None` elsewhere
    /// (an in-process call, a test through the router).
    #[must_use]
    pub fn current() -> Option<Self> {
        DELIVERY.try_with(Clone::clone).ok()
    }

    /// Keeps `guard` until hyper's buffer, with everything queued before now, is written to the
    /// socket, or until the connection closes (a write timeout, the client gone, shutdown).
    pub fn hold(&self, guard: impl Send + 'static) {
        self.0
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Box::new(guard));
        self.0.holding.store(true, Ordering::Release);
    }
}

/// The open connections of an ended accept loop, asked to close.
struct Drain {
    /// Kept until the connections closed, so none reads a closed channel as a signal.
    stop: watch::Sender<bool>,
    kill: watch::Sender<bool>,
    closed: watch::Sender<()>,
}

impl Drain {
    /// Waits for the last connection to close, at most the shutdown grace; then drops the ones left.
    async fn finish(self, shared: &Shared) {
        let Self { stop, kill, closed } = self;
        if tokio::time::timeout(shared.limits.grace, closed.closed())
            .await
            .is_err()
        {
            let left = shared.open.load(Ordering::Relaxed);
            tracing::warn!(
                connections = left,
                "connections still open past the shutdown grace are dropped"
            );
            kill.send_replace(true);
            closed.closed().await;
        }
        drop(stop);
    }
}

/// The bytes a write took: none unless it is ready with some.
fn taken(polled: &Poll<io::Result<usize>>) -> u64 {
    match polled {
        Poll::Ready(Ok(n)) => u64::try_from(*n).unwrap_or(u64::MAX),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::Instant as At;

    use super::*;

    fn limits(header_read: Duration, idle: Duration) -> Limits {
        Limits {
            header_read,
            idle,
            connections: 2,
            ..Limits::api()
        }
    }

    async fn conn(limits: Limits) -> io::Result<Arc<Conn>> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let listener = Listener::new(tcp, limits).map_err(io::Error::other)?;
        Ok(Conn::new(&listener.shared))
    }

    fn stats(conn: &Arc<Conn>) -> (u64, u64) {
        let s = Connections(Arc::clone(&conn.shared)).stats();
        (s.header_timeouts, s.idle_closes)
    }

    /// Whether `wait` ends `after` from a moment within `before..=now`.
    fn ends_after(wait: &HeadWait, before: At, after: Duration) -> bool {
        let end = wait.sleep.deadline();
        end >= before + after && end <= At::now() + after
    }

    /// Polls `f` once with a no-op waker: whether it is still pending.
    fn pending<F: Future + ?Sized>(f: Pin<&mut F>) -> bool {
        let mut cx = Context::from_waker(std::task::Waker::noop());
        f.poll(&mut cx).is_pending()
    }

    #[test]
    fn the_defaults_are_the_documented_ones() {
        assert_eq!(
            Limits::api(),
            Limits {
                header_read: Duration::from_secs(10),
                idle: Duration::from_secs(75),
                connections: 4096,
                write: Duration::from_secs(30),
                write_min_bytes: 16384,
                head_bytes: 65536,
                headers: 100,
                grace: Duration::from_secs(15),
            }
        );
        assert_eq!(
            Limits::operator(),
            Limits {
                connections: 16,
                ..Limits::api()
            }
        );
    }

    #[tokio::test]
    async fn a_new_connection_has_the_header_read_timeout() -> io::Result<()> {
        let conn = conn(limits(Duration::from_secs(5), Duration::from_secs(50))).await?;
        let before = At::now();
        let wait = HeadWait::new(&conn);
        assert_eq!(wait.idle_since, None, "a new connection is never idle");
        assert!(ends_after(&wait, before, Duration::from_secs(5)));
        Ok(())
    }

    #[tokio::test]
    async fn a_kept_alive_connection_waits_idle_then_for_its_head() -> io::Result<()> {
        let conn = conn(limits(Duration::from_secs(5), Duration::from_secs(50))).await?;
        drop(HeadWait::new(&conn));
        // The second head: idle until a byte comes.
        let before = At::now();
        let mut wait = Box::pin(HeadWait::new(&conn));
        assert!(wait.idle_since.is_some());
        assert!(ends_after(&wait, before, Duration::from_secs(50)));
        assert!(pending(wait.as_mut()), "no byte yet: still idle");
        assert!(wait.idle_since.is_some());
        // A byte: the head has the header read timeout from the poll that sees it.
        conn.reads.fetch_add(1, Ordering::Relaxed);
        let before = At::now();
        assert!(pending(wait.as_mut()));
        assert_eq!(wait.idle_since, None);
        assert!(ends_after(&wait, before, Duration::from_secs(5)));
        assert_eq!(stats(&conn), (0, 0), "nothing fired");
        Ok(())
    }

    #[tokio::test]
    async fn a_wait_that_fires_counts_its_close_once() -> io::Result<()> {
        let conn = conn(limits(Duration::from_millis(1), Duration::from_millis(1))).await?;
        let guard = Duration::from_secs(30);
        let mut head = Box::pin(HeadWait::new(&conn));
        tokio::time::timeout(guard, head.as_mut()).await?;
        assert_eq!(stats(&conn), (1, 0), "a new connection's head timed out");
        assert!(!pending(head.as_mut()), "still fired");
        assert_eq!(stats(&conn), (1, 0), "counted once");
        let idle = HeadWait::new(&conn);
        tokio::time::timeout(guard, idle).await?;
        assert_eq!(stats(&conn), (1, 1), "a kept-alive connection closed idle");
        Ok(())
    }

    #[tokio::test]
    async fn the_clock_rearms_its_own_wait_and_replaces_another() -> io::Result<()> {
        let conn = conn(limits(Duration::from_secs(5), Duration::from_secs(50))).await?;
        let clock = Clock(Arc::clone(&conn));
        let mut sleep = clock.sleep_until(Instant::now());
        assert_eq!(conn.heads.load(Ordering::Relaxed), 1);
        // A reset re-arms the same wait, for the next head: idle.
        let before = At::now();
        clock.reset(&mut sleep, Instant::now());
        assert_eq!(conn.heads.load(Ordering::Relaxed), 2);
        let rearmed = sleep.as_mut().downcast_mut_pin::<HeadWait>();
        assert!(rearmed.is_some_and(
            |w| w.idle_since.is_some() && ends_after(&w, before, Duration::from_secs(50))
        ));
        // A reset of a sleep it did not make replaces it with its own.
        let mut foreign: Pin<Box<dyn Sleep>> = Box::pin(Foreign);
        clock.reset(&mut foreign, Instant::now());
        assert!(foreign.as_mut().downcast_mut_pin::<HeadWait>().is_some());
        let mut other = clock.sleep(Duration::from_secs(1));
        assert!(other.as_mut().downcast_mut_pin::<HeadWait>().is_some());
        assert_eq!(conn.heads.load(Ordering::Relaxed), 4);
        Ok(())
    }

    struct Foreign;

    impl Future for Foreign {
        type Output = ();
        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
            Poll::Pending
        }
    }

    impl Sleep for Foreign {}

    #[tokio::test]
    async fn a_listener_needs_a_slot_a_head_buffer_and_a_header() -> io::Result<()> {
        for (limits, want) in [
            (
                Limits {
                    connections: 0,
                    ..Limits::api()
                },
                LimitsError::NoSlots,
            ),
            (
                Limits {
                    head_bytes: MIN_HEAD_BYTES - 1,
                    ..Limits::api()
                },
                LimitsError::HeadBytes(MIN_HEAD_BYTES - 1),
            ),
            (
                Limits {
                    headers: 0,
                    ..Limits::api()
                },
                LimitsError::NoHeaders,
            ),
        ] {
            let tcp = TcpListener::bind("127.0.0.1:0").await?;
            let refused = Listener::new(tcp, limits).map(|_| ());
            assert_eq!(refused, Err(want));
            assert!(want.to_string().contains("least"), "{want}");
        }
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let least = Limits {
            connections: 1,
            head_bytes: MIN_HEAD_BYTES,
            headers: 1,
            ..Limits::api()
        };
        assert!(Listener::new(tcp, least).is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn the_idle_longest_is_evicted_and_stale_entries_are_skipped() -> io::Result<()> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let listener = Listener::new(tcp, limits(Duration::from_secs(5), Duration::from_secs(50)))
            .map_err(io::Error::other)?;
        let shared = &listener.shared;
        let make = || Conn::new(shared);
        assert!(!shared.evict(), "nothing idle");
        let (older, newer, gone) = (make(), make(), make());
        // Each one's first head is no idle wait; the second is.
        for c in [&gone, &older, &newer] {
            drop(HeadWait::new(c));
            drop(HeadWait::new(c));
        }
        drop(gone);
        // `older` read a byte since: no longer idle, skipped like the closed one.
        older.reads.fetch_add(1, Ordering::Relaxed);
        assert!(shared.evict());
        assert!(
            !pending(pin!(newer.evict.notified())),
            "the one still idle was asked to close"
        );
        assert!(pending(pin!(older.evict.notified())));
        assert_eq!(Connections(Arc::clone(shared)).stats().evicted, 1);
        assert!(!shared.evict(), "every entry was used or stale");
        // The list stays within twice the slots: stale entries go when it reaches that.
        for _ in 0..10 {
            drop(HeadWait::new(&newer));
        }
        assert!(shared.idle().len() <= 4, "{}", shared.idle().len());
        Ok(())
    }

    #[tokio::test]
    async fn a_write_that_cannot_progress_times_out_once_counted() -> io::Result<()> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let listener = Listener::new(
            tcp,
            Limits {
                write: Duration::from_millis(1),
                ..limits(Duration::from_secs(5), Duration::from_secs(50))
            },
        )
        .map_err(io::Error::other)?;
        let shared = Arc::clone(&listener.shared);
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move { listener.tcp.accept().await });
        let egress = zn_egress::Egress::new().map_err(io::Error::other)?;
        let op = zn_egress::Destination::Operator(
            zn_egress::Operator::new(&format!("http://{addr}")).map_err(io::Error::other)?,
        );
        let client = egress
            .connect_checked(&op, "127.0.0.1", addr.port(), Duration::from_secs(5))
            .await
            .map_err(io::Error::other)?
            .into_stream();
        let (stream, _) = server.await.map_err(io::Error::other)??;
        let mut counted = Counted {
            inner: stream,
            conn: Conn::new(&shared),
            stall: None,
            stalled: false,
            window: 0,
            timed_out: false,
        };
        // A ready poll is progress: nothing runs.
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(counted.progress(&mut cx, Poll::Ready(Ok(1)), 1).is_ready());
        assert!(!counted.stalled);
        // The client reads nothing: writes fill the socket buffers, then stay pending until the
        // deadline fails them.
        let chunk = vec![0_u8; 64 * 1024];
        let failed = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Err(e) = tokio::io::AsyncWriteExt::write(&mut counted, &chunk).await {
                    return e;
                }
            }
        })
        .await?;
        assert_eq!(failed.kind(), io::ErrorKind::TimedOut);
        assert_eq!(Connections(Arc::clone(&shared)).stats().write_timeouts, 1);
        // Once timed out, every write fails at once, counted once.
        let again = counted.progress(&mut cx, Poll::Ready(Ok(1)), 1);
        assert!(matches!(again, Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::TimedOut));
        assert_eq!(Connections(Arc::clone(&shared)).stats().write_timeouts, 1);
        // Taking the floor after a stall stops the clock; a byte short of it does not.
        counted.timed_out = false;
        assert!(counted.stalled);
        let floor = counted.conn.shared.limits.write_min_bytes;
        assert!(
            counted
                .progress(&mut cx, Poll::Ready(Ok(1)), floor - 1 - counted.window)
                .is_ready()
        );
        assert!(counted.stalled, "a byte short of the floor");
        assert!(counted.progress(&mut cx, Poll::Ready(Ok(1)), 1).is_ready());
        assert!(!counted.stalled);
        drop(client);
        Ok(())
    }

    #[test]
    fn only_accepts_the_client_gave_up_go_on_at_once() {
        for kind in [
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
        ] {
            assert!(gave_up(&io::Error::from(kind)));
        }
        assert!(!gave_up(&io::Error::other("no file descriptor left")));
    }

    #[tokio::test]
    async fn a_pipelined_request_read_with_no_byte_is_not_idle() -> io::Result<()> {
        let conn = conn(limits(Duration::from_secs(5), Duration::from_secs(50))).await?;
        drop(HeadWait::new(&conn));
        // The answer is written and the next head waited for: idle.
        drop(HeadWait::new(&conn));
        let shared = Arc::clone(&conn.shared);
        // The next request was already in hyper's buffer: it begins with no read.
        conn.requests.fetch_add(1, Ordering::Relaxed);
        assert!(!shared.evict(), "busy, not idle");
        assert!(pending(pin!(conn.evict.notified())));
        Ok(())
    }

    #[tokio::test]
    async fn a_delivery_holds_its_guards_until_the_socket_is_flushed() -> io::Result<()> {
        let conn = conn(limits(Duration::from_secs(5), Duration::from_secs(50))).await?;
        let delivery = Delivery(Arc::clone(&conn));
        assert!(Delivery::current().is_none(), "outside a served connection");
        let inside = DELIVERY
            .scope(delivery.clone(), async { Delivery::current().is_some() })
            .await;
        assert!(inside, "the connection's own, inside it");
        let guard = Arc::new(());
        delivery.hold(Arc::clone(&guard));
        delivery.hold(Arc::clone(&guard));
        assert_eq!(Arc::strong_count(&guard), 3, "held");
        conn.written();
        assert_eq!(Arc::strong_count(&guard), 1, "dropped once written");
        conn.written();
        // A connection that closes drops what it holds.
        delivery.hold(Arc::clone(&guard));
        drop((delivery, conn));
        assert_eq!(Arc::strong_count(&guard), 1, "dropped with the connection");
        assert_eq!(format!("{:?}", Delivery::current()), "None");
        Ok(())
    }

    #[tokio::test]
    async fn an_idle_wait_restarts_while_the_client_takes_the_answer_tail() -> io::Result<()> {
        let conn = conn(limits(Duration::from_secs(5), Duration::from_secs(50))).await?;
        drop(HeadWait::new(&conn));
        let mut wait = Box::pin(HeadWait::new(&conn));
        assert!(wait.idle_since.is_some());
        // As if most of the idle timeout had passed while hyper wrote the answer's tail.
        wait.sleep
            .as_mut()
            .reset(At::now() + Duration::from_secs(1));
        assert!(pending(wait.as_mut()), "no write yet: the clock stays");
        assert!(wait.sleep.deadline() <= At::now() + Duration::from_secs(1));
        // A write that took bytes: still idle, and idle only from this poll.
        conn.wrote(&Poll::Ready(Ok(4096)));
        let before = At::now();
        assert!(pending(wait.as_mut()));
        assert!(wait.idle_since.is_some(), "a write is no next head");
        assert!(
            ends_after(&wait, before, Duration::from_secs(50)),
            "the clock moved on"
        );
        // A write of nothing, a pending one and a failed one are no progress.
        let moved = wait.sleep.deadline();
        conn.wrote(&Poll::Ready(Ok(0)));
        conn.wrote(&Poll::Pending);
        conn.wrote(&Poll::Ready(Err(write_timed_out())));
        assert!(pending(wait.as_mut()));
        assert_eq!(wait.sleep.deadline(), moved);
        // The next head's byte still switches to the header read timeout.
        conn.reads.fetch_add(1, Ordering::Relaxed);
        let before = At::now();
        assert!(pending(wait.as_mut()));
        assert_eq!(wait.idle_since, None);
        assert!(ends_after(&wait, before, Duration::from_secs(5)));
        assert_eq!(stats(&conn), (0, 0), "nothing fired");
        Ok(())
    }

    /// A [`Counted`] over a loopback socket with `limits`, and the client end.
    async fn counted(limits: Limits) -> io::Result<(Counted, TcpStream)> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let listener = Listener::new(tcp, limits).map_err(io::Error::other)?;
        let shared = Arc::clone(&listener.shared);
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move { listener.tcp.accept().await });
        let egress = zn_egress::Egress::new().map_err(io::Error::other)?;
        let op = zn_egress::Destination::Operator(
            zn_egress::Operator::new(&format!("http://{addr}")).map_err(io::Error::other)?,
        );
        let client = egress
            .connect_checked(&op, "127.0.0.1", addr.port(), Duration::from_secs(5))
            .await
            .map_err(io::Error::other)?
            .into_stream();
        let (stream, _) = server.await.map_err(io::Error::other)??;
        let counted = Counted {
            inner: stream,
            conn: Conn::new(&shared),
            stall: None,
            stalled: false,
            window: 0,
            timed_out: false,
        };
        Ok((counted, client))
    }

    #[tokio::test]
    async fn a_reader_taking_less_than_the_floor_per_window_is_cut() -> io::Result<()> {
        let (mut counted, client) = counted(Limits {
            write: Duration::from_secs(1),
            write_min_bytes: 1000,
            ..limits(Duration::from_secs(5), Duration::from_secs(50))
        })
        .await?;
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let blocked = || Poll::<io::Result<usize>>::Pending;
        // A write blocks: the window opens. The client takes a byte now and then, short of the floor.
        assert!(counted.progress(&mut cx, blocked(), 0).is_pending());
        for _ in 0..3 {
            assert!(counted.progress(&mut cx, Poll::Ready(Ok(1)), 1).is_ready());
            assert!(counted.stalled, "a byte is not the floor");
        }
        assert_eq!(counted.window, 3);
        // A sleep only ever lasts at least this long, so the timeout has passed (no upper bound).
        tokio::time::sleep(Duration::from_millis(1100)).await;
        // Past the timeout with the window open: the next blocked write fails, counted once.
        let cut = counted.progress(&mut cx, blocked(), 0);
        assert!(matches!(cut, Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::TimedOut));
        assert_eq!(
            Connections(Arc::clone(&counted.conn.shared))
                .stats()
                .write_timeouts,
            1
        );
        drop(client);
        Ok(())
    }

    #[tokio::test]
    async fn the_floor_or_a_flush_closes_the_window_and_the_next_block_opens_a_fresh_one()
    -> io::Result<()> {
        let (mut counted, client) = counted(Limits {
            write: Duration::from_secs(50),
            write_min_bytes: 1000,
            ..limits(Duration::from_secs(5), Duration::from_secs(50))
        })
        .await?;
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let blocked = || Poll::<io::Result<usize>>::Pending;
        // Ready writes with no window open count nothing.
        assert!(counted.progress(&mut cx, Poll::Ready(Ok(5)), 5).is_ready());
        assert_eq!((counted.stalled, counted.window), (false, 0));
        // The floor, taken in two writes, closes the window.
        assert!(counted.progress(&mut cx, blocked(), 0).is_pending());
        let first = counted.stall.as_ref().map(|s| s.deadline());
        assert!(
            counted
                .progress(&mut cx, Poll::Ready(Ok(600)), 600)
                .is_ready()
        );
        assert!(counted.stalled);
        assert!(
            counted
                .progress(&mut cx, Poll::Ready(Ok(400)), 400)
                .is_ready()
        );
        assert!(!counted.stalled, "the floor was taken");
        // The next block opens a fresh window: counted from nothing, with a new deadline.
        tokio::time::sleep(Duration::from_millis(2)).await;
        assert!(counted.progress(&mut cx, blocked(), 0).is_pending());
        assert_eq!((counted.stalled, counted.window), (true, 0));
        assert!(counted.stall.as_ref().map(|s| s.deadline()) > first);
        // A flush that ends (all hyper held is in the kernel) closes it whatever was taken.
        assert!(
            counted
                .progress(&mut cx, Poll::Ready(Ok(())), u64::MAX)
                .is_ready()
        );
        assert!(!counted.stalled);
        assert_eq!(
            Connections(Arc::clone(&counted.conn.shared))
                .stats()
                .write_timeouts,
            0
        );
        drop(client);
        Ok(())
    }
}
