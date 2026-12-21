//! The request body sent in one piece or from a source, and the capped, timed read of a response
//! body, counted against the length it must have.

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};

use crate::error::{EgressError, LengthProblem};
use crate::source::{SourceBody, SourceFault};

/// A body of known length, sent as one frame.
pub(crate) struct Full(Option<Bytes>);

impl Full {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self((!bytes.is_empty()).then(|| Bytes::from(bytes)))
    }
}

impl Body for Full {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(self.0.take().map(|b| Ok(Frame::data(b))))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0.as_ref().map_or(0, |b| b.len() as u64))
    }
}

/// Reads the whole body, refusing it once it passes `cap` bytes and when the server sends nothing for
/// `idle`. `known` is a length already checked against the cap and reserved in the byte budget (a
/// declared `Content-Length`): only such a trusted length is allocated up front, and the buffer never
/// grows past the cap, so what is held stays within what was reserved. `count` holds the length the
/// body must have, if any (`ZN-G829` when it ends early or goes on past it).
pub(crate) async fn read(
    mut body: Incoming,
    cap: usize,
    known: Option<usize>,
    mut count: Count,
    idle: Duration,
    origin: &str,
) -> Result<Vec<u8>, EgressError> {
    let length = |problem| EgressError::Length {
        origin: origin.to_owned(),
        problem,
    };
    let mut out = Vec::with_capacity(known.map_or(0, |n| n.min(cap)));
    loop {
        let frame = tokio::time::timeout(
            idle,
            std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)),
        )
        .await
        .map_err(|_| EgressError::ReadTimeout {
            origin: origin.to_owned(),
        })?;
        let Some(frame) = frame else {
            count.end().map_err(length)?;
            return Ok(out);
        };
        let frame = frame.map_err(|e| match count.broken() {
            Some(problem) => length(problem),
            None => EgressError::Protocol {
                origin: origin.to_owned(),
                detail: e.to_string(),
            },
        })?;
        // Trailers carry no body bytes and are dropped.
        if let Ok(data) = frame.into_data() {
            count.take(data.len()).map_err(length)?;
            if out.len() + data.len() > cap {
                return Err(EgressError::TooLarge {
                    origin: origin.to_owned(),
                    limit: cap,
                });
            }
            append(&mut out, &data, cap);
        }
    }
}

/// Appends `data` (which fits under `cap`), doubling the buffer as usual but never past `cap`: a plain
/// `extend` could reserve up to twice the cap.
fn append(out: &mut Vec<u8>, data: &[u8], cap: usize) {
    let needed = out.len() + data.len();
    if needed > out.capacity() {
        let target = needed.max(out.capacity().saturating_mul(2)).min(cap);
        out.reserve_exact(target - out.len());
    }
    out.extend_from_slice(data);
}

// ── streaming | decisions 7.8 "Egress streaming" ──

/// The request body on the wire: bytes in one frame, or a source read chunk by chunk.
pub(crate) enum Outgoing {
    Full(Full),
    Source(Box<SourceBody>),
}

impl Body for Outgoing {
    type Data = Bytes;
    type Error = SourceFault;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, SourceFault>>> {
        match self.get_mut() {
            Self::Full(full) => Pin::new(full)
                .poll_frame(cx)
                .map(|frame| frame.map(|f| f.map_err(|never| match never {}))),
            Self::Source(source) => Pin::new(source.as_mut()).poll_frame(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Full(full) => full.is_end_stream(),
            Self::Source(source) => source.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Full(full) => full.size_hint(),
            Self::Source(source) => source.size_hint(),
        }
    }
}

/// Bytes received against the length a body must have: its declared `Content-Length`, or the
/// request's exact length for a `2xx` answer. Without one, nothing is checked here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Count {
    expect: Option<u64>,
    received: u64,
}

impl Count {
    pub(crate) fn new(expect: Option<u64>) -> Self {
        Self {
            expect,
            received: 0,
        }
    }

    /// Counts `n` more bytes; past the expected length is `Long`, and nothing of it is kept.
    pub(crate) fn take(&mut self, n: usize) -> Result<(), LengthProblem> {
        let received = self.received.saturating_add(n as u64);
        if let Some(expected) = self.expect
            && received > expected
        {
            return Err(LengthProblem::Long { expected });
        }
        self.received = received;
        Ok(())
    }

    /// The body ended: short of the expected length is `Short`.
    pub(crate) fn end(&self) -> Result<(), LengthProblem> {
        self.broken().map_or(Ok(()), Err)
    }

    /// The connection broke: when that left the body short, the problem to report.
    pub(crate) fn broken(&self) -> Option<LengthProblem> {
        self.expect
            .filter(|&expected| self.received < expected)
            .map(|expected| LengthProblem::Short {
                expected,
                received: self.received,
            })
    }

    pub(crate) fn received(&self) -> u64 {
        self.received
    }

    /// The length the body must have, if any.
    pub(crate) fn expected(&self) -> Option<u64> {
        self.expect
    }
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use super::*;

    #[test]
    fn full_sends_one_frame() {
        let mut body = Full::new(b"abc".to_vec());
        assert_eq!(body.size_hint().exact(), Some(3));
        assert!(!body.is_end_stream());
        let mut cx = Context::from_waker(Waker::noop());
        let Poll::Ready(Some(Ok(frame))) = Pin::new(&mut body).poll_frame(&mut cx) else {
            panic!("no frame");
        };
        assert_eq!(frame.into_data().unwrap(), Bytes::from_static(b"abc"));
        assert!(body.is_end_stream());
        assert!(matches!(
            Pin::new(&mut body).poll_frame(&mut cx),
            Poll::Ready(None)
        ));
    }

    #[test]
    fn growth_never_passes_the_cap() {
        let cap = 1000;
        let mut out = Vec::new();
        for _ in 0..10 {
            append(&mut out, &[7; 99], cap);
            assert!(out.capacity() <= cap, "{}", out.capacity());
        }
        append(&mut out, &[7; 10], cap);
        assert_eq!(out.len(), cap);
        assert_eq!(out.capacity(), cap);
        // Doubling still applies below the cap.
        let mut small = Vec::new();
        append(&mut small, &[1; 10], cap);
        append(&mut small, &[1; 1], cap);
        assert!(small.capacity() >= 20, "{}", small.capacity());
    }

    #[test]
    fn a_count_refuses_short_and_long_bodies() {
        let mut c = Count::new(Some(10));
        assert_eq!(c.take(4), Ok(()));
        assert_eq!(
            c.end(),
            Err(LengthProblem::Short {
                expected: 10,
                received: 4
            })
        );
        assert_eq!(c.broken(), c.end().err());
        assert_eq!(c.take(7), Err(LengthProblem::Long { expected: 10 }));
        assert_eq!(c.received(), 4, "a refused chunk is not counted");
        assert_eq!(c.expected(), Some(10));
        assert_eq!(c.take(6), Ok(()));
        assert_eq!((c.end(), c.broken()), (Ok(()), None));
        // Without an expected length nothing is refused.
        let mut free = Count::new(None);
        assert_eq!(free.take(usize::MAX), Ok(()));
        assert_eq!((free.end(), free.broken()), (Ok(()), None));
    }

    #[test]
    fn outgoing_passes_its_body_through() {
        let mut body = Outgoing::Full(Full::new(b"ab".to_vec()));
        assert_eq!(body.size_hint().exact(), Some(2));
        assert!(!body.is_end_stream());
        let mut cx = Context::from_waker(Waker::noop());
        let Poll::Ready(Some(Ok(frame))) = Pin::new(&mut body).poll_frame(&mut cx) else {
            panic!("no frame");
        };
        assert_eq!(frame.into_data().unwrap(), Bytes::from_static(b"ab"));
        assert!(body.is_end_stream());
    }

    #[test]
    fn empty_body_is_ended() {
        let body = Full::new(Vec::new());
        assert!(body.is_end_stream());
        assert_eq!(body.size_hint().exact(), Some(0));
    }
}
