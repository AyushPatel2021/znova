//! The request body sent in one piece, and the capped, timed read of a response body.

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};

use crate::error::EgressError;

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
/// `idle`.
pub(crate) async fn read(
    mut body: Incoming,
    cap: usize,
    idle: Duration,
    origin: &str,
) -> Result<Vec<u8>, EgressError> {
    let mut out = Vec::new();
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
            return Ok(out);
        };
        let frame = frame.map_err(|e| EgressError::Protocol {
            origin: origin.to_owned(),
            detail: e.to_string(),
        })?;
        // Trailers carry no body bytes and are dropped.
        if let Ok(data) = frame.into_data() {
            if out.len() + data.len() > cap {
                return Err(EgressError::TooLarge {
                    origin: origin.to_owned(),
                    limit: cap,
                });
            }
            out.extend_from_slice(&data);
        }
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
    fn empty_body_is_ended() {
        let body = Full::new(Vec::new());
        assert!(body.is_end_stream());
        assert_eq!(body.size_hint().exact(), Some(0));
    }
}
