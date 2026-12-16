//! The listeners' own accept loop (CLAUDE.md rule 18; docs/decisions.md 8 "Listener limits"): the API
//! listener (`ZN_LISTEN`) and the operator listener (`ZN_METRICS_ADDR`) both serve HTTP/1.1 through
//! [`Listener::serve`], so no client holds a socket or a task without a bound.
//!
//! - **Connections** (`ZN_MAX_CONNECTIONS`, `ZN_METRICS_MAX_CONNECTIONS`): a connection is accepted
//!   only with a slot, held until it closes. With every slot taken the loop stops accepting until one
//!   frees: new connections wait in the kernel's listen backlog (which refuses beyond it), and no task
//!   is spawned above the cap. The slots are a [`zn_fair::Fair`] with one key (rule 18's gate: every
//!   semaphore goes through zn-fair); the tenant is not known before a request is read.
//! - **Request heads** (`ZN_HEADER_READ_TIMEOUT_MS`): a new connection has that long to send its first
//!   complete request head, and a kept-alive one that long from the first byte of its next head; a
//!   slow head (slowloris) is closed without an answer. The body is read inside the request deadline
//!   (`ZN_REQUEST_TIMEOUT_MS`, `harden::layer`).
//! - **Idle keep-alive** (`ZN_IDLE_TIMEOUT_MS`): a connection whose answer was sent and whose next
//!   request has not begun is closed after that long.
//!
//! Both clocks run on hyper's header read timer: hyper arms it whenever it starts reading a head, at
//! the connection's start and again as soon as an answer is written, and closes the connection when it
//! fires. `Clock` gives that timer the right deadline: the header read timeout on a new connection,
//! and on a kept-alive one the idle timeout until a byte arrives, then the header read timeout from
//! that moment. A byte is seen by `Counted`, the socket wrapper, as one relaxed atomic add per read.
//! Bytes a client sent while its previous request was served were read before the wait began, so a
//! head they leave unfinished has the idle timeout: either way a head never waits past the larger of
//! the two.
//!
//! Shutdown is the one `axum::serve` had: the future given to [`Listener::serve`] ends accepting,
//! every connection is asked to close once its request in flight is answered (an idle one closes at
//! once), and `serve` returns when the last one has closed. Dropping the `serve` future (an aborted
//! task) asks the connections the same.
//!
//! [`Connections::stats`] reports the open connections and what the loop and the clocks did (rule 20;
//! `metrics::Sockets`).

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ConnectInfo;
use hyper::body::Incoming;
use hyper::rt::{Sleep, Timer};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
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
}

impl Limits {
    /// The API listener's defaults.
    #[must_use]
    pub const fn api() -> Self {
        Self {
            header_read: HEADER_READ,
            idle: IDLE,
            connections: CONNECTIONS,
        }
    }

    /// The operator listener's defaults.
    #[must_use]
    pub const fn operator() -> Self {
        Self {
            header_read: HEADER_READ,
            idle: IDLE,
            connections: OPERATOR_CONNECTIONS,
        }
    }
}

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
}

struct Shared {
    limits: Limits,
    slots: Fair<()>,
    /// Connections open now (the slots in use also count the one the loop holds for the next).
    open: AtomicU32,
    accepted: AtomicU64,
    full: AtomicU64,
    failed: AtomicU64,
    header_timeouts: AtomicU64,
    idle_closes: AtomicU64,
}

impl Shared {
    /// A free slot, waiting for one while every slot is taken.
    async fn slot(&self) -> Share<()> {
        if let Ok(slot) = self.slots.try_acquire(&(), 1) {
            return slot;
        }
        self.full.fetch_add(1, Ordering::Relaxed);
        loop {
            if let Ok(slot) = self.slots.acquire(&(), 1, SLOT_WAIT).await {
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
    /// [`FairError::NoPermits`] for `limits.connections` of 0.
    pub fn new(tcp: TcpListener, limits: Limits) -> Result<Self, FairError> {
        let slots = Fair::new(limits.connections, limits.connections)?;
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
    /// their request in flight and returns once the last one has closed.
    pub async fn serve(self, router: Router, shutdown: impl Future<Output = ()>) {
        let Self { tcp, shared } = self;
        // `stop` asks every connection to close; each holds an `open` receiver until it has closed.
        let (stop, stopping) = watch::channel(false);
        let (closed, open) = watch::channel(());
        let mut shutdown = pin!(shutdown);
        loop {
            let slot = tokio::select! {
                biased;
                () = &mut shutdown => break,
                slot = shared.slot() => slot,
            };
            let accepted = tokio::select! {
                biased;
                () = &mut shutdown => break,
                accepted = tcp.accept() => accepted,
            };
            match accepted {
                Ok((stream, peer)) => {
                    shared.accepted.fetch_add(1, Ordering::Relaxed);
                    let slot = Open::new(&shared, slot);
                    tokio::spawn(connection(
                        Arc::clone(&shared),
                        stream,
                        peer,
                        router.clone(),
                        slot,
                        stopping.clone(),
                        open.clone(),
                    ));
                }
                Err(e) => {
                    shared.failed.fetch_add(1, Ordering::Relaxed);
                    if !gave_up(&e) {
                        tracing::warn!(error = %e.kind(), "accepting a connection failed");
                        tokio::select! {
                            biased;
                            () = &mut shutdown => break,
                            () = tokio::time::sleep(ACCEPT_PAUSE) => {}
                        }
                    }
                }
            }
        }
        stop.send_replace(true);
        drop((tcp, open, stopping));
        closed.closed().await;
    }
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
    mut stopping: watch::Receiver<bool>,
    open: watch::Receiver<()>,
) {
    let conn = Arc::new(Conn {
        reads: AtomicU64::new(0),
        heads: AtomicU64::new(0),
        shared: Arc::clone(&shared),
    });
    let io = TokioIo::new(Counted {
        inner: stream,
        conn: Arc::clone(&conn),
    });
    let service = hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
        req.extensions_mut().insert(ConnectInfo(peer));
        router.clone().oneshot(req)
    });
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(Clock(conn))
        .header_read_timeout(shared.limits.header_read);
    let mut served = pin!(builder.serve_connection(io, service));
    let mut closing = false;
    loop {
        tokio::select! {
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
        }
    }
    drop((slot, open));
}

/// What a connection's socket and its clock share.
struct Conn {
    /// Reads that returned bytes.
    reads: AtomicU64,
    /// Heads the clock was armed for.
    heads: AtomicU64,
    shared: Arc<Shared>,
}

/// The socket, counting the reads that return bytes.
struct Counted {
    inner: TcpStream,
    conn: Arc<Conn>,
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
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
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
    fired: bool,
}

impl HeadWait {
    fn new(conn: &Arc<Conn>) -> Self {
        let mut wait = Self {
            conn: Arc::clone(conn),
            sleep: Box::pin(tokio::time::sleep(Duration::ZERO)),
            idle_since: None,
            fired: false,
        };
        wait.arm();
        wait
    }

    fn arm(&mut self) {
        let limits = self.conn.shared.limits;
        let first = self.conn.heads.fetch_add(1, Ordering::Relaxed) == 0;
        let (idle_since, wait) = if first {
            (None, limits.header_read)
        } else {
            (Some(self.conn.reads.load(Ordering::Relaxed)), limits.idle)
        };
        self.idle_since = idle_since;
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

#[cfg(test)]
mod tests {
    use tokio::time::Instant as At;

    use super::*;

    fn limits(header_read: Duration, idle: Duration) -> Limits {
        Limits {
            header_read,
            idle,
            connections: 2,
        }
    }

    async fn conn(limits: Limits) -> io::Result<Arc<Conn>> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let listener = Listener::new(tcp, limits).map_err(io::Error::other)?;
        Ok(Arc::new(Conn {
            reads: AtomicU64::new(0),
            heads: AtomicU64::new(0),
            shared: Arc::clone(&listener.shared),
        }))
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
            }
        );
        assert_eq!(Limits::operator().connections, 16);
        assert_eq!(Limits::operator().header_read, Limits::api().header_read);
        assert_eq!(Limits::operator().idle, Limits::api().idle);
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
    async fn a_listener_needs_a_slot() -> io::Result<()> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let refused = Listener::new(
            tcp,
            Limits {
                connections: 0,
                ..Limits::api()
            },
        );
        assert!(matches!(refused, Err(FairError::NoPermits)), "{refused:?}");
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
}
