//! A request body read from a source with a declared length (a spool file, one part of it), sent
//! chunk by chunk without holding it in memory (docs/decisions.md 7.8 "Egress streaming").
//!
//! The source is opened by the hop that sends it, so a retry or a same-origin `307` reads it again
//! from the start. What it yields is checked against its declared length: a source that ends early
//! cuts the request, and one that holds more is cut before its last chunk is sent, so the server
//! never receives a body that looks complete but is not (`ZN-G828`).

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, SizeHint};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::Notify;

use crate::error::SourceProblem;

/// The bytes asked of a source at a time.
pub(crate) const CHUNK: usize = 64 * 1024;

/// A reader the source opened: it must yield exactly the source's [`BodySource::len`] bytes.
pub type SourceReader = Box<dyn AsyncRead + Send + Unpin>;

/// Opening a source: a future that owns what it needs (a path, an offset), so the hop can poll it
/// on the connection's task.
pub type Opening = Pin<Box<dyn Future<Output = io::Result<SourceReader>> + Send>>;

/// A request body read from somewhere else than memory: a spool file, or one part of it for a
/// multipart upload. Egress never touches the filesystem: the caller (`zn-files`) implements this
/// over its own files.
pub trait BodySource: Send + Sync {
    /// The body's length in bytes, sent as its `Content-Length`.
    fn len(&self) -> u64;

    /// Whether the body is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Opens a reader positioned at the body's first byte, yielding exactly [`BodySource::len`]
    /// bytes. Called once per hop that sends the body.
    fn open(&self) -> Opening;
}

/// What a source body tells the exchange: bytes handed to the connection (its progress, so a
/// long upload is not taken for a silent server) and how it failed, if it did.
#[derive(Clone, Default)]
pub(crate) struct Upload {
    pub(crate) progress: Arc<AtomicU64>,
    pub(crate) fault: Arc<OnceLock<SourceProblem>>,
    /// Woken on each step of progress and on a failure (a stored permit, so none is missed).
    pub(crate) moved: Arc<Notify>,
}

impl Upload {
    pub(crate) fn sent(&self) -> u64 {
        self.progress.load(Ordering::Relaxed)
    }

    pub(crate) fn problem(&self) -> Option<SourceProblem> {
        self.fault.get().copied()
    }

    /// Whether all `len` bytes were handed on to the connection (the last chunk only once the
    /// source was shown to end there).
    pub(crate) fn done(&self, len: u64) -> bool {
        self.sent() >= len
    }

    /// Waits until all `len` bytes are handed on: `false` when the source failed, or nothing moved
    /// for `idle` (the server stopped reading, or the connection ended).
    pub(crate) async fn finished(&self, len: u64, idle: Duration) -> bool {
        loop {
            if self.problem().is_some() {
                return false;
            }
            let seen = self.sent();
            if seen >= len {
                return true;
            }
            if tokio::time::timeout(idle, self.moved.notified())
                .await
                .is_err()
                && self.sent() == seen
            {
                return false;
            }
        }
    }

    /// `n` more bytes handed on to the connection.
    fn handed(&self, n: usize) {
        self.progress.fetch_add(n as u64, Ordering::Relaxed);
        self.moved.notify_one();
    }
}

/// The error a source body gives the connection when it fails; the exchange reads the problem from
/// [`Upload`], so how the HTTP layer wraps this never matters.
#[derive(Debug)]
pub(crate) struct SourceFault(pub(crate) SourceProblem);

impl fmt::Display for SourceFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the request body source failed: {:?}", self.0)
    }
}

impl std::error::Error for SourceFault {}

enum State {
    Opening(Opening),
    Reading(SourceReader),
    Done,
}

/// The request body over a [`BodySource`]: 64 KiB chunks, counted against the declared length.
pub(crate) struct SourceBody {
    state: State,
    declared: u64,
    sent: u64,
    buf: Vec<u8>,
    /// The last chunk, held until the source is shown to end there.
    last: Option<Bytes>,
    upload: Upload,
}

impl SourceBody {
    pub(crate) fn new(source: &dyn BodySource, upload: Upload) -> Self {
        let declared = source.len();
        let chunk = usize::try_from(declared).map_or(CHUNK, |n| n.min(CHUNK));
        Self {
            state: State::Opening(source.open()),
            declared,
            sent: 0,
            buf: vec![0; chunk.max(1)],
            last: None,
            upload,
        }
    }

    fn fail(&mut self, problem: SourceProblem) -> Poll<Option<Result<Frame<Bytes>, SourceFault>>> {
        // The first problem is the one reported; the body is never polled again after it.
        let _ = self.upload.fault.set(problem);
        self.upload.moved.notify_one();
        self.state = State::Done;
        self.last = None;
        Poll::Ready(Some(Err(SourceFault(problem))))
    }
}

impl Body for SourceBody {
    type Data = Bytes;
    type Error = SourceFault;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, SourceFault>>> {
        let this = &mut *self;
        loop {
            match &mut this.state {
                State::Done => return Poll::Ready(None),
                State::Opening(opening) => match ready!(opening.as_mut().poll(cx)) {
                    Ok(reader) => this.state = State::Reading(reader),
                    Err(e) => return this.fail(SourceProblem::Read(e.kind())),
                },
                State::Reading(reader) => {
                    let left = this.declared - this.sent;
                    if left == 0 {
                        // Every declared byte is read: the source must end here before the last
                        // chunk goes out, or the server would take a cut body for a whole one.
                        let mut one = [0u8; 1];
                        let mut probe = ReadBuf::new(&mut one);
                        match ready!(Pin::new(reader).poll_read(cx, &mut probe)) {
                            Err(e) => return this.fail(SourceProblem::Read(e.kind())),
                            Ok(()) if !probe.filled().is_empty() => {
                                return this.fail(SourceProblem::Long {
                                    declared: this.declared,
                                });
                            }
                            Ok(()) => {
                                this.state = State::Done;
                                let last = this.last.take();
                                // The last chunk counts as progress only now that it is handed on.
                                if let Some(chunk) = &last {
                                    this.upload.handed(chunk.len());
                                }
                                return Poll::Ready(last.map(|b| Ok(Frame::data(b))));
                            }
                        }
                    }
                    let want =
                        usize::try_from(left).map_or(this.buf.len(), |n| n.min(this.buf.len()));
                    let mut read = ReadBuf::new(&mut this.buf[..want]);
                    if let Err(e) = ready!(Pin::new(reader).poll_read(cx, &mut read)) {
                        return this.fail(SourceProblem::Read(e.kind()));
                    }
                    let n = read.filled().len();
                    if n == 0 {
                        return this.fail(SourceProblem::Short {
                            declared: this.declared,
                            sent: this.sent,
                        });
                    }
                    let chunk = Bytes::copy_from_slice(read.filled());
                    this.sent += n as u64;
                    if this.sent < this.declared {
                        this.upload.handed(n);
                        return Poll::Ready(Some(Ok(Frame::data(chunk))));
                    }
                    // Held back until the end probe: not progress yet, so the body's window is
                    // never given back while it still waits here.
                    this.last = Some(chunk);
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(self.state, State::Done)
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.declared)
    }
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use super::*;

    /// A source of `actual` pattern bytes declaring `declared`, read `step` bytes at a time; `fail`
    /// makes its open or its reads fail.
    struct Fake {
        declared: u64,
        actual: usize,
        step: usize,
        fail: Option<Fail>,
    }

    #[derive(Clone, Copy)]
    enum Fail {
        Open,
        Read,
        /// Reads well, then fails where it should end.
        ReadAtEnd,
        Pending,
    }

    struct Reader {
        left: usize,
        step: usize,
        fail: Option<Fail>,
    }

    impl AsyncRead for Reader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match self.fail {
                Some(Fail::Read) => return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
                Some(Fail::ReadAtEnd) if self.left == 0 => {
                    return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
                }
                Some(Fail::Pending) => return Poll::Pending,
                _ => {}
            }
            let n = self.left.min(self.step).min(buf.remaining());
            buf.put_slice(&vec![b'z'; n]);
            self.left -= n;
            Poll::Ready(Ok(()))
        }
    }

    impl BodySource for Fake {
        fn len(&self) -> u64 {
            self.declared
        }

        fn open(&self) -> Opening {
            let reader = Reader {
                left: self.actual,
                step: self.step,
                fail: self.fail,
            };
            let open_fails = matches!(self.fail, Some(Fail::Open));
            Box::pin(async move {
                if open_fails {
                    return Err(io::ErrorKind::NotFound.into());
                }
                Ok(Box::new(reader) as SourceReader)
            })
        }
    }

    fn fake(declared: u64, actual: usize) -> Fake {
        Fake {
            declared,
            actual,
            step: usize::MAX,
            fail: None,
        }
    }

    /// Polls `source` to its end: the data frames' sizes, then the problem (if any).
    fn drain(source: &Fake) -> (Vec<usize>, Option<SourceProblem>, Upload) {
        let upload = Upload::default();
        let mut body = SourceBody::new(source, upload.clone());
        assert_eq!(body.size_hint().exact(), Some(source.declared));
        let mut cx = Context::from_waker(Waker::noop());
        let mut sizes = Vec::new();
        for _ in 0..10_000 {
            match Pin::new(&mut body).poll_frame(&mut cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    sizes.push(frame.into_data().map_or(0, |d| d.len()));
                }
                Poll::Ready(Some(Err(SourceFault(problem)))) => {
                    assert!(body.is_end_stream());
                    assert!(matches!(
                        Pin::new(&mut body).poll_frame(&mut cx),
                        Poll::Ready(None)
                    ));
                    return (sizes, Some(problem), upload);
                }
                Poll::Ready(None) => return (sizes, None, upload),
                Poll::Pending => panic!("a fake source never waits"),
            }
        }
        panic!("the body never ended");
    }

    #[test]
    fn an_exact_source_is_sent_in_chunks_and_ends_with_its_last() {
        let (sizes, problem, upload) = drain(&fake(150_000, 150_000));
        assert_eq!(sizes, [CHUNK, CHUNK, 150_000 - 2 * CHUNK]);
        assert_eq!(problem, None);
        assert_eq!(upload.sent(), 150_000);
        assert_eq!(upload.problem(), None);
        // Partial reads give smaller frames, never a wrong total.
        let (sizes, problem, _) = drain(&Fake {
            step: 1000,
            ..fake(2500, 2500)
        });
        assert_eq!((sizes, problem), (vec![1000, 1000, 500], None));
    }

    #[test]
    fn an_empty_source_sends_nothing_and_ends() {
        let (sizes, problem, _) = drain(&fake(0, 0));
        assert_eq!((sizes, problem), (vec![], None));
        let (sizes, problem, _) = drain(&fake(0, 1));
        assert_eq!(
            (sizes, problem),
            (vec![], Some(SourceProblem::Long { declared: 0 }))
        );
    }

    #[test]
    fn a_short_source_is_cut_after_what_it_had() {
        let (sizes, problem, upload) = drain(&fake(100_000, 70_000));
        assert_eq!(sizes, [CHUNK, 70_000 - CHUNK]);
        assert_eq!(
            problem,
            Some(SourceProblem::Short {
                declared: 100_000,
                sent: 70_000
            })
        );
        assert_eq!(upload.problem(), problem);
    }

    #[test]
    fn a_long_source_is_cut_before_its_last_chunk() {
        // The declared 100,000 bytes are there, but so is one more: the frame holding the last
        // declared bytes is never handed out, so the server never sees a complete body.
        let (sizes, problem, upload) = drain(&fake(100_000, 100_001));
        assert_eq!(sizes, [CHUNK]);
        assert_eq!(problem, Some(SourceProblem::Long { declared: 100_000 }));
        assert_eq!(
            upload.sent(),
            CHUNK as u64,
            "the held-back chunk never counts"
        );
        // Read one byte at a time too.
        let (sizes, problem, _) = drain(&Fake {
            step: 1,
            ..fake(3, 4)
        });
        assert_eq!(
            (sizes, problem),
            (vec![1, 1], Some(SourceProblem::Long { declared: 3 }))
        );
    }

    #[test]
    fn open_and_read_failures_name_the_io_kind() {
        let (_, problem, _) = drain(&Fake {
            fail: Some(Fail::Open),
            ..fake(10, 10)
        });
        assert_eq!(problem, Some(SourceProblem::Read(io::ErrorKind::NotFound)));
        let (_, problem, _) = drain(&Fake {
            fail: Some(Fail::Read),
            ..fake(10, 10)
        });
        assert_eq!(
            problem,
            Some(SourceProblem::Read(io::ErrorKind::BrokenPipe))
        );
        // A read that fails on the end probe is a read failure too, and the last chunk stays back.
        let (sizes, problem, _) = drain(&Fake {
            fail: Some(Fail::ReadAtEnd),
            ..fake(4, 4)
        });
        assert_eq!(
            (sizes, problem),
            (
                vec![],
                Some(SourceProblem::Read(io::ErrorKind::UnexpectedEof))
            )
        );
    }

    #[test]
    fn a_stalled_source_makes_no_progress() {
        let upload = Upload::default();
        let source = Fake {
            fail: Some(Fail::Pending),
            ..fake(10, 10)
        };
        let mut body = SourceBody::new(&source, upload.clone());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(Pin::new(&mut body).poll_frame(&mut cx).is_pending());
        assert!(!body.is_end_stream());
        assert_eq!(upload.sent(), 0);
        assert!(!source.is_empty());
        assert!(fake(0, 0).is_empty());
    }

    #[test]
    fn the_fault_says_nothing_of_the_body() {
        let fault = SourceFault(SourceProblem::Long { declared: 3 });
        assert_eq!(
            fault.to_string(),
            "the request body source failed: Long { declared: 3 }"
        );
    }

    #[tokio::test]
    async fn finished_waits_while_the_body_moves_and_stops_when_it_does_not() {
        let idle = Duration::from_millis(250);
        // Already sent: at once.
        let upload = Upload::default();
        upload.progress.store(10, Ordering::Relaxed);
        assert!(upload.done(10));
        assert!(!upload.done(11));
        assert!(at_once(upload.finished(10, idle)));
        // Moving one byte per step for ten steps of 40 ms each, longer than the idle wait in all,
        // but never idle for it. The test makes each step itself before it polls again, so a pause
        // of the runner between steps only finds the progress already there: no timer race.
        let started = tokio::time::Instant::now();
        let mut finished = std::pin::pin!(upload.finished(20, idle));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(finished.as_mut().poll(&mut cx).is_pending());
        for step in 1..=10 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            upload.progress.fetch_add(1, Ordering::Relaxed);
            upload.moved.notify_one();
            match finished.as_mut().poll(&mut cx) {
                Poll::Pending => assert!(step < 10, "still waiting once all was sent"),
                Poll::Ready(done) => {
                    assert!(done && step == 10, "ended at step {step}: {done}");
                }
            }
        }
        assert!(
            started.elapsed() > idle,
            "the steps took longer than the idle wait"
        );
        // Still for the idle wait: stopped.
        let started = tokio::time::Instant::now();
        assert!(!upload.finished(21, idle).await);
        assert!(started.elapsed() >= idle);
        // A wake without progress is no progress.
        upload.moved.notify_one();
        let started = tokio::time::Instant::now();
        assert!(!upload.finished(21, idle).await);
        assert!(started.elapsed() >= idle);
        // Failed: at once, though it had moved.
        upload
            .fault
            .set(SourceProblem::Short {
                declared: 21,
                sent: 20,
            })
            .unwrap();
        assert!(!at_once(upload.finished(21, idle)));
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

    #[test]
    fn progress_and_a_failure_wake_the_watch() {
        let upload = Upload::default();
        let mut body = SourceBody::new(&fake(10, 4), upload.clone());
        let mut cx = Context::from_waker(Waker::noop());
        // Each read wakes it once (the stored permit), the failure once more.
        let mut woken = 0;
        for _ in 0..3 {
            if Pin::new(&mut body).poll_frame(&mut cx).is_ready() {
                let mut wake = std::pin::pin!(upload.moved.notified());
                if wake.as_mut().poll(&mut cx).is_ready() {
                    woken += 1;
                }
            }
        }
        assert_eq!(woken, 2);
        assert_eq!(
            upload.problem(),
            Some(SourceProblem::Short {
                declared: 10,
                sent: 4
            })
        );
    }

    /// A source of `len` bytes whose end probe waits until `end` is set.
    struct Ending {
        len: usize,
        end: Arc<std::sync::atomic::AtomicBool>,
    }

    struct EndingReader {
        left: usize,
        end: Arc<std::sync::atomic::AtomicBool>,
    }

    impl AsyncRead for EndingReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.left == 0 {
                if self.end.load(Ordering::SeqCst) {
                    return Poll::Ready(Ok(()));
                }
                return Poll::Pending;
            }
            let n = self.left.min(buf.remaining());
            buf.put_slice(&vec![b'z'; n]);
            self.left -= n;
            Poll::Ready(Ok(()))
        }
    }

    impl BodySource for Ending {
        fn len(&self) -> u64 {
            self.len as u64
        }

        fn open(&self) -> Opening {
            let reader = EndingReader {
                left: self.len,
                end: self.end.clone(),
            };
            Box::pin(async move { Ok(Box::new(reader) as SourceReader) })
        }
    }

    #[tokio::test]
    async fn the_last_chunk_counts_only_once_it_is_handed_on() {
        let end = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let source = Ending {
            len: CHUNK + 100,
            end: end.clone(),
        };
        let upload = Upload::default();
        let mut body = SourceBody::new(&source, upload.clone());
        let mut cx = Context::from_waker(Waker::noop());
        let first = Pin::new(&mut body).poll_frame(&mut cx);
        assert!(matches!(first, Poll::Ready(Some(Ok(_)))));
        // Every byte is read, but the last 100 wait on the end probe: not handed on, not done, and
        // a wait for the body to finish does not end.
        assert!(Pin::new(&mut body).poll_frame(&mut cx).is_pending());
        assert_eq!(upload.sent(), CHUNK as u64);
        assert!(!upload.done(source.len()));
        assert!(
            !upload
                .finished(source.len(), Duration::from_millis(100))
                .await
        );
        // The source ends there: the last chunk goes out and only then counts.
        end.store(true, Ordering::SeqCst);
        match Pin::new(&mut body).poll_frame(&mut cx) {
            Poll::Ready(Some(Ok(frame))) => {
                assert_eq!(frame.into_data().map(|d| d.len()).ok(), Some(100));
            }
            _ => panic!("the last chunk was not handed on"),
        }
        assert!(upload.done(source.len()));
        assert!(
            upload
                .finished(source.len(), Duration::from_millis(100))
                .await
        );
        assert!(matches!(
            Pin::new(&mut body).poll_frame(&mut cx),
            Poll::Ready(None)
        ));
    }
}
