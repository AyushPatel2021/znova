//! A streamed response (docs/decisions.md 7.8 "Egress streaming"): the head is checked like any
//! answer, then the body is handed out chunk by chunk, never held whole. It reserves one window of
//! the body budget (`Settings::stream_window`) instead of its whole length, each chunk waits at most
//! the read timeout, the whole stream ends by the request's total timeout, and its length is checked
//! against the declared or exact length (`ZN-G829`), and a request body read from a source that
//! failed meanwhile fails the stream (`ZN-G828`). The request's slots and its window are given back
//! when the body ends, fails or the stream is dropped; the connection also closes at the total
//! deadline, so a stream nobody reads keeps no socket past it.

use std::fmt;
use std::pin::Pin;
use std::time::{Duration, Instant};

use hyper::HeaderMap;
use hyper::body::{Body, Bytes, Incoming};
use tokio::task::AbortHandle;
use zn_fair::Share;

use crate::body::Count;
use crate::budget::{Key, OriginSlots};
use crate::error::EgressError;
use crate::exchange::cut;
use crate::response;
use crate::source::Upload;

/// Aborts the connection's task when dropped, so it ends with the exchange on every path.
pub(crate) struct Driver(pub(crate) AbortHandle);

impl Drop for Driver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What a streamed body keeps until it ends: the request's slots, its byte reservations and its
/// connection.
#[derive(Default)]
#[expect(
    dead_code,
    reason = "guards kept for their drop: the slots, the windows and the connection go with them"
)]
pub(crate) struct Held {
    pub(crate) request: Option<Share<Key>>,
    pub(crate) origin: Option<OriginSlots>,
    /// The response's window of the body budget.
    pub(crate) window: Option<Share<Key>>,
    /// The request body's window, when it was read from a source.
    pub(crate) upload: Option<Share<Key>>,
    pub(crate) driver: Option<Driver>,
}

enum End {
    Done,
    Failed(EgressError),
}

/// The body side of a streamed response, generic over the body so it is tested without a network.
pub(crate) struct Chunks<B = Incoming> {
    body: B,
    count: Count,
    idle: Duration,
    deadline: tokio::time::Instant,
    origin: String,
    current: Bytes,
    /// What is left of a frame larger than `max`, handed out next.
    rest: Bytes,
    /// The largest chunk handed out: the stream window (the connection's buffer may hold more).
    max: usize,
    end: Option<End>,
    /// What the request's source body reports, when it had one: its failure wins.
    upload: Option<Upload>,
    pub(crate) held: Held,
}

impl<B> Chunks<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: fmt::Display,
{
    #[expect(
        clippy::too_many_arguments,
        reason = "one constructor, called once by the exchange and by the tests"
    )]
    pub(crate) fn new(
        body: B,
        count: Count,
        idle: Duration,
        deadline: tokio::time::Instant,
        origin: &str,
        max: usize,
        upload: Option<Upload>,
        held: Held,
    ) -> Self {
        Self {
            body,
            count,
            idle,
            deadline,
            origin: origin.to_owned(),
            current: Bytes::new(),
            rest: Bytes::new(),
            max: max.max(1),
            end: None,
            upload,
            held,
        }
    }

    /// The next chunk, `None` at the end. The previous chunk is let go first, so at most one chunk
    /// and the connection's buffer are held. After an error every call answers the same error.
    pub(crate) async fn next(&mut self) -> Result<Option<&[u8]>, EgressError> {
        match &self.end {
            Some(End::Done) => return Ok(None),
            Some(End::Failed(e)) => return Err(e.clone()),
            None => {}
        }
        self.current = Bytes::new();
        if !self.rest.is_empty() {
            self.current = self.rest.split_to(self.max.min(self.rest.len()));
            return Ok(Some(&self.current));
        }
        loop {
            let now = tokio::time::Instant::now();
            if now >= self.deadline {
                return Err(self.total_timeout());
            }
            let wait = self.idle.min(self.deadline - now);
            let polled = tokio::time::timeout(
                wait,
                std::future::poll_fn(|cx| Pin::new(&mut self.body).poll_frame(cx)),
            )
            .await;
            let Ok(frame) = polled else {
                if tokio::time::Instant::now() >= self.deadline {
                    return Err(self.total_timeout());
                }
                return Err(self.fail(EgressError::ReadTimeout {
                    origin: self.origin.clone(),
                }));
            };
            match frame {
                None => {
                    if let Err(problem) = self.count.end() {
                        return Err(self.too_long_or_short(problem));
                    }
                    // A source that failed after the server answered still cut the request.
                    if let Some(problem) = self.upload.as_ref().and_then(Upload::problem) {
                        return Err(self.fail(EgressError::BodySource {
                            origin: self.origin.clone(),
                            problem,
                        }));
                    }
                    self.end = Some(End::Done);
                    self.held = Held::default();
                    return Ok(None);
                }
                Some(Err(e)) => {
                    // The connection's task ends at the same deadline: a break there is the total
                    // timeout, not a broken or short body.
                    if tokio::time::Instant::now() >= self.deadline {
                        return Err(self.total_timeout());
                    }
                    let error = match self.count.broken() {
                        Some(problem) => EgressError::Length {
                            origin: self.origin.clone(),
                            problem,
                        },
                        None => EgressError::Protocol {
                            origin: self.origin.clone(),
                            detail: e.to_string(),
                        },
                    };
                    return Err(self.fail(error));
                }
                Some(Ok(frame)) => {
                    // Trailers carry no body bytes and are dropped; so are empty chunks.
                    let Ok(data) = frame.into_data() else {
                        continue;
                    };
                    if data.is_empty() {
                        continue;
                    }
                    if let Err(problem) = self.count.take(data.len()) {
                        return Err(self.too_long_or_short(problem));
                    }
                    let mut data = data;
                    self.current = data.split_to(self.max.min(data.len()));
                    self.rest = data;
                    return Ok(Some(&self.current));
                }
            }
        }
    }

    pub(crate) fn received(&self) -> u64 {
        self.count.received()
    }

    /// The length the body must have, if any.
    pub(crate) fn length(&self) -> Option<u64> {
        self.count.expected()
    }

    /// Whether the body was read to its end.
    fn complete(&self) -> bool {
        matches!(self.end, Some(End::Done))
    }

    fn failure(&self) -> Option<&EgressError> {
        match &self.end {
            Some(End::Failed(e)) => Some(e),
            _ => None,
        }
    }

    fn total_timeout(&mut self) -> EgressError {
        self.fail(EgressError::TotalTimeout {
            origin: self.origin.clone(),
        })
    }

    fn too_long_or_short(&mut self, problem: crate::error::LengthProblem) -> EgressError {
        self.fail(EgressError::Length {
            origin: self.origin.clone(),
            problem,
        })
    }

    /// Ends the stream with `e`, or with what the request's source body reported, which wins: the
    /// chunk, the slots, the window and the connection go at once.
    fn fail(&mut self, e: EgressError) -> EgressError {
        let e = cut(self.upload.as_ref(), &self.origin, e);
        self.current = Bytes::new();
        self.rest = Bytes::new();
        self.held = Held::default();
        self.end = Some(End::Failed(e.clone()));
        e
    }
}

/// Who a stream's end line is logged for.
pub(crate) struct Log {
    pub(crate) tenant: Key,
    pub(crate) destination: &'static str,
    pub(crate) started: Instant,
}

/// A response whose body is read chunk by chunk ([`Egress::stream`](crate::Egress::stream)). It
/// holds its request's slots and one window of the body budget until the body ends, fails or the
/// stream is dropped: a stream not read to its end should be dropped, not kept. Its connection
/// closes at the request's total deadline in any case, and the next [`Streamed::chunk`] then
/// answers `ZN-G813`. `Send`, so it can be handed to another task.
pub struct Streamed {
    pub(crate) status: u16,
    pub(crate) headers: HeaderMap,
    pub(crate) origin: String,
    pub(crate) redirects: u8,
    pub(crate) length: Option<u64>,
    pub(crate) chunks: Box<Chunks>,
    pub(crate) log: Log,
}

impl Streamed {
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The first value of a header (name case-insensitive), when it is visible ASCII text.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        response::first(&self.headers, name)
    }

    /// Every value of a header that is visible ASCII text, in order.
    #[must_use]
    pub fn headers(&self, name: &str) -> Vec<&str> {
        response::all(&self.headers, name)
    }

    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    /// The origin that answered (after redirects).
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// How many redirects were followed.
    #[must_use]
    pub fn redirects(&self) -> u8 {
        self.redirects
    }

    /// The length the body must have, when known: the request's exact length for a `2xx` answer, or
    /// the declared `Content-Length`. The stream refuses a body of any other length (`ZN-G829`).
    #[must_use]
    pub fn length(&self) -> Option<u64> {
        self.length
    }

    /// Body bytes handed out so far.
    #[must_use]
    pub fn received(&self) -> u64 {
        self.chunks.received()
    }

    /// The next chunk of the body, `None` at its end; a chunk is at most the stream window. The
    /// previous chunk is let go first.
    ///
    /// # Errors
    ///
    /// `ZN-G812` when the server sends nothing for the read timeout, `ZN-G813` past the request's
    /// total timeout, `ZN-G829` when the body ends before or goes on past its length, `ZN-G811` when
    /// the connection breaks. The stream then ends and every later call answers the same error.
    pub async fn chunk(&mut self) -> Result<Option<&[u8]>, EgressError> {
        self.chunks.next().await
    }
}

impl Drop for Streamed {
    fn drop(&mut self) {
        let ms = u64::try_from(self.log.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let outcome = match self.chunks.failure() {
            Some(e) => e.code(),
            None if self.chunks.complete() => "complete",
            None => "dropped",
        };
        tracing::info!(
            target: "zn_egress",
            origin = %self.origin,
            destination = self.log.destination,
            tenant = self.log.tenant.map(|t| t.0),
            status = self.status,
            bytes = self.chunks.received(),
            outcome,
            ms,
            "egress stream end"
        );
    }
}

impl fmt::Debug for Streamed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Headers and body may carry tokens or personal data: only their shape is shown.
        f.debug_struct("Streamed")
            .field("status", &self.status)
            .field("origin", &self.origin)
            .field("headers", &self.headers.len())
            .field("length", &self.length)
            .field("received", &self.chunks.received())
            .field("redirects", &self.redirects)
            .finish_non_exhaustive()
    }
}

// zn-files hands a stream to the task that writes it out: it must stay `Send` (rev143).
const _: fn() = || {
    fn send<T: Send>() {}
    send::<Streamed>();
};

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::task::{Context, Poll};

    use hyper::body::Frame;

    use super::*;
    use crate::error::{LengthProblem, SourceProblem};

    /// A body of scripted steps: a chunk, a stall (pending forever), an error, or the end.
    enum Step {
        Data(&'static [u8]),
        Trailers,
        Stall,
        Fail,
        /// Fails once the timer ends (the connection's task cut at the deadline).
        FailWhen(Pin<Box<tokio::time::Sleep>>),
    }

    struct Scripted(VecDeque<Step>);

    impl Body for Scripted {
        type Data = Bytes;
        type Error = &'static str;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, &'static str>>> {
            match self.0.pop_front() {
                None => Poll::Ready(None),
                Some(Step::Data(d)) => Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(d))))),
                Some(Step::Trailers) => {
                    Poll::Ready(Some(Ok(Frame::trailers(hyper::HeaderMap::new()))))
                }
                Some(Step::Stall) => {
                    self.0.push_front(Step::Stall);
                    Poll::Pending
                }
                Some(Step::Fail) => Poll::Ready(Some(Err("connection reset"))),
                Some(Step::FailWhen(mut timer)) => {
                    if timer.as_mut().poll(cx).is_pending() {
                        self.0.push_front(Step::FailWhen(timer));
                        return Poll::Pending;
                    }
                    Poll::Ready(Some(Err("connection reset")))
                }
            }
        }
    }

    fn chunks(steps: Vec<Step>, expect: Option<u64>, total: Duration) -> Chunks<Scripted> {
        Chunks::new(
            Scripted(steps.into()),
            Count::new(expect),
            Duration::from_millis(50),
            tokio::time::Instant::now() + total,
            "https://a.test:443",
            4,
            None,
            Held::default(),
        )
    }

    async fn all(c: &mut Chunks<Scripted>) -> Result<Vec<u8>, EgressError> {
        let mut out = Vec::new();
        while let Some(chunk) = c.next().await? {
            out.extend_from_slice(chunk);
        }
        Ok(out)
    }

    const LONG: Duration = Duration::from_secs(60);

    #[tokio::test(start_paused = true)]
    async fn chunks_come_in_order_and_the_end_repeats() {
        let mut c = chunks(
            vec![
                Step::Data(b"ab"),
                Step::Data(b""),
                Step::Trailers,
                Step::Data(b"c"),
            ],
            Some(3),
            LONG,
        );
        assert_eq!(all(&mut c).await.unwrap(), b"abc");
        assert!(c.complete());
        assert_eq!(c.received(), 3);
        assert_eq!(c.next().await.unwrap(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_larger_than_the_window_is_handed_out_in_window_sized_chunks() {
        let mut c = chunks(
            vec![Step::Data(b"abcdefghij"), Step::Data(b"k")],
            Some(11),
            LONG,
        );
        let mut sizes = Vec::new();
        let mut out = Vec::new();
        while let Some(chunk) = c.next().await.unwrap() {
            sizes.push(chunk.len());
            out.extend_from_slice(chunk);
        }
        assert_eq!(sizes, [4, 4, 2, 1]);
        assert_eq!(out, b"abcdefghijk");
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_or_long_body_is_cut() {
        let short = all(&mut chunks(vec![Step::Data(b"ab")], Some(3), LONG)).await;
        assert_eq!(
            short.unwrap_err(),
            EgressError::Length {
                origin: "https://a.test:443".to_owned(),
                problem: LengthProblem::Short {
                    expected: 3,
                    received: 2
                }
            }
        );
        // The chunk that passes the length is never handed out.
        let mut long = chunks(vec![Step::Data(b"ab"), Step::Data(b"cd")], Some(3), LONG);
        assert_eq!(long.next().await.unwrap(), Some(&b"ab"[..]));
        let e = long.next().await.unwrap_err();
        assert_eq!(e.code(), "ZN-G829");
        assert!(e.to_string().contains("longer than its 3 bytes"), "{e}");
        assert_eq!(long.received(), 2);
        // Every later call answers the same error.
        assert_eq!(long.next().await.unwrap_err(), e);
        assert_eq!(long.failure(), Some(&e));
        // Without a length, any length passes.
        let free = all(&mut chunks(vec![Step::Data(b"abcd")], None, LONG)).await;
        assert_eq!(free.unwrap(), b"abcd");
    }

    #[tokio::test(start_paused = true)]
    async fn a_broken_connection_is_short_when_a_length_was_due() {
        let e = all(&mut chunks(
            vec![Step::Data(b"a"), Step::Fail],
            Some(3),
            LONG,
        ))
        .await
        .unwrap_err();
        assert_eq!(e.code(), "ZN-G829");
        let e = all(&mut chunks(vec![Step::Data(b"a"), Step::Fail], None, LONG))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G811");
        assert!(e.to_string().contains("connection reset"), "{e}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_chunk_fails_after_the_read_timeout() {
        let mut c = chunks(vec![Step::Data(b"a"), Step::Stall], None, LONG);
        assert_eq!(c.next().await.unwrap(), Some(&b"a"[..]));
        let started = tokio::time::Instant::now();
        let e = c.next().await.unwrap_err();
        assert_eq!(e.code(), "ZN-G812");
        assert_eq!(started.elapsed(), Duration::from_millis(50));
    }

    #[tokio::test(start_paused = true)]
    async fn the_total_timeout_ends_the_stream() {
        // A drip that never pauses for the read timeout still ends at the total deadline.
        let mut c = chunks(vec![Step::Stall], None, Duration::from_millis(20));
        let e = c.next().await.unwrap_err();
        assert_eq!(e.code(), "ZN-G813");
        // Already past it: refused before waiting.
        let mut c = chunks(vec![Step::Data(b"a")], None, Duration::ZERO);
        assert_eq!(c.next().await.unwrap_err().code(), "ZN-G813");
    }

    /// `chunks` over a request body that failed with `problem` (or did not) once the head was in.
    fn uploading(steps: Vec<Step>, problem: Option<SourceProblem>) -> Chunks<Scripted> {
        let upload = Upload::default();
        if let Some(problem) = problem {
            upload.fault.set(problem).unwrap();
        }
        let mut c = chunks(steps, None, LONG);
        c.upload = Some(upload);
        c
    }

    #[tokio::test(start_paused = true)]
    async fn a_source_that_failed_after_the_head_fails_the_stream() {
        let problem = SourceProblem::Short {
            declared: 10,
            sent: 4,
        };
        let source = EgressError::BodySource {
            origin: "https://a.test:443".to_owned(),
            problem,
        };
        // A body that ends whole is no success when the request it answers was cut.
        let mut c = uploading(vec![Step::Data(b"ab")], Some(problem));
        assert_eq!(c.next().await.unwrap(), Some(&b"ab"[..]));
        assert_eq!(c.next().await.unwrap_err(), source);
        assert!(!c.complete());
        assert_eq!(c.failure(), Some(&source));
        // The broken connection, the stall and the total timeout all answer what the source said.
        for steps in [vec![Step::Fail], vec![Step::Stall]] {
            let e = all(&mut uploading(steps, Some(problem))).await.unwrap_err();
            assert_eq!(e, source);
        }
        let mut c = chunks(vec![Step::Stall], None, Duration::from_millis(20));
        c.upload = uploading(vec![], Some(problem)).upload;
        assert_eq!(c.next().await.unwrap_err(), source);
        // A source that did not fail changes nothing.
        let mut c = uploading(vec![Step::Data(b"ab")], None);
        assert_eq!(all(&mut c).await.unwrap(), b"ab");
        assert!(c.complete());
        let e = all(&mut uploading(vec![Step::Fail], None))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G811");
    }

    #[tokio::test(start_paused = true)]
    async fn a_break_at_the_deadline_is_the_total_timeout() {
        // The connection's task is cut at the deadline as the chunk's wait ends there too: with or
        // without a length due, the answer is the total timeout.
        for expect in [None, Some(3)] {
            let total = Duration::from_millis(20);
            let timer = Box::pin(tokio::time::sleep(total));
            let mut c = chunks(vec![Step::Data(b"a"), Step::FailWhen(timer)], expect, total);
            assert_eq!(c.next().await.unwrap(), Some(&b"a"[..]));
            let e = c.next().await.unwrap_err();
            assert_eq!(e.code(), "ZN-G813", "{expect:?}: {e}");
        }
        // Before the deadline a break is still a break.
        let timer = Box::pin(tokio::time::sleep(Duration::from_millis(10)));
        let mut c = chunks(vec![Step::FailWhen(timer)], None, Duration::from_millis(20));
        assert_eq!(c.next().await.unwrap_err().code(), "ZN-G811");
    }
}
