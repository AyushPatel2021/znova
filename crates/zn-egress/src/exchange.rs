//! One HTTP/1.1 exchange over a connection that is already open (and checked): send the request, read
//! the head within the read timeout, check the size and content type, read the body within the cap.

use hyper::client::conn::http1;
use hyper::header::{
    ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderName, LOCATION, USER_AGENT,
};
use hyper::{HeaderMap, Request as HttpRequest};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::body::{self, Full};
use crate::budget::{Budget, Key};
use crate::error::EgressError;
use crate::limits::{Limits, MAX_HEAD, MAX_HEADERS};
use crate::redirect::{self, Hop};
use crate::request::Wire;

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
    pub(crate) body: Vec<u8>,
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
/// A stored secret is checked against the hop's origin and opened here (`ZN-G870`, `ZN-G872` to
/// `ZN-G876`), so it exists in plaintext only in the request about to be sent.
pub(crate) fn build(hop: &Hop) -> Result<HttpRequest<Full>, EgressError> {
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
        let wire = match value.wire() {
            Wire::Text(text) => {
                let mut wire =
                    hyper::header::HeaderValue::from_str(text).map_err(|_| invalid(name))?;
                wire.set_sensitive(value.is_sensitive());
                wire
            }
            Wire::Secret(secret) => secret.wire(&hop.target.origin.canonical())?,
        };
        agent |= header == USER_AGENT;
        encoding |= header == ACCEPT_ENCODING;
        request = request.header(header, wire);
    }
    if !agent {
        request = request.header(USER_AGENT, "znova");
    }
    if !encoding {
        // Nothing here decodes a compressed body, and the cap counts what arrives.
        request = request.header(ACCEPT_ENCODING, "identity");
    }
    let bytes = match &hop.body {
        Some(body) => {
            let value = hyper::header::HeaderValue::from_str(&body.content_type)
                .map_err(|_| invalid("content-type"))?;
            request = request
                .header(CONTENT_TYPE, value)
                .header(CONTENT_LENGTH, body.bytes.len());
            body.bytes.clone()
        }
        None if matches!(hop.method.as_str(), "POST" | "PUT" | "PATCH") => {
            request = request.header(CONTENT_LENGTH, 0);
            Vec::new()
        }
        None => Vec::new(),
    };
    request
        .body(Full::new(bytes))
        .map_err(|e| EgressError::Protocol {
            origin: hop.target.origin.to_string(),
            detail: e.to_string(),
        })
}

/// Sends `request` over `io` and reads the answer within `limits`. A redirect that will be followed
/// is answered without reading its body.
pub(crate) async fn exchange<IO>(
    io: IO,
    request: HttpRequest<Full>,
    limits: &Limits,
    origin: &str,
    follow: bool,
    bytes: &Bytes<'_>,
) -> Result<Answer, EgressError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let protocol = |e: hyper::Error| EgressError::Protocol {
        origin: origin.to_owned(),
        detail: e.to_string(),
    };
    let head = request.method() == hyper::Method::HEAD;
    let (mut sender, connection) = http1::Builder::new()
        .max_header_size(MAX_HEAD)
        .max_headers(MAX_HEADERS)
        .handshake::<_, Full>(TokioIo::new(io))
        .await
        .map_err(protocol)?;
    // The connection task ends with the exchange: dropping the guard aborts it on every path.
    let driver = Abort(tokio::spawn(connection));
    let response = tokio::time::timeout(limits.read_timeout(), sender.send_request(request))
        .await
        .map_err(|_| EgressError::ReadTimeout {
            origin: origin.to_owned(),
        })?
        .map_err(protocol)?;
    let status = response.status().as_u16();
    let (parts, incoming) = response.into_parts();
    let mut answer = Answer {
        status,
        headers: parts.headers,
        body: Vec::new(),
    };
    if follow && redirect::is_redirect(status) {
        drop(driver);
        return Ok(answer);
    }
    let declared = answer
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > limits.body_cap() as u64) {
        return Err(EgressError::TooLarge {
            origin: origin.to_owned(),
            limit: limits.body_cap(),
        });
    }
    let bodiless = head || matches!(status, 204 | 304) || declared == Some(0);
    // Trusted: checked against the cap above, and reserved below before a byte is read.
    let known = declared.and_then(|n| usize::try_from(n).ok());
    if !bodiless && !redirect::is_redirect(status) {
        let found = answer
            .headers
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
    if !head {
        // The bytes this body may take are reserved first (audit2 E3): the declared length, or the
        // cap when none is declared; a body that cannot have one reserves nothing.
        let reserve = if bodiless {
            0
        } else {
            known.unwrap_or(limits.body_cap())
        };
        let _bytes = bytes
            .budget
            .body(bytes.tenant, u64::try_from(reserve).unwrap_or(u64::MAX))
            .await?;
        answer.body = body::read(
            incoming,
            limits.body_cap(),
            known,
            limits.read_timeout(),
            origin,
        )
        .await?;
    }
    drop(driver);
    Ok(answer)
}

/// Where the bytes of a response body are reserved: the egress's budget, under the request's tenant.
pub(crate) struct Bytes<'a> {
    pub(crate) budget: &'a Budget,
    pub(crate) tenant: Key,
}

struct Abort<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Abort<T> {
    fn drop(&mut self) {
        self.0.abort();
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
            Some(Body {
                content_type: "application/json".to_owned(),
                bytes: b"{}".to_vec(),
            }),
            Method::Post,
        ))
        .unwrap();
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
        .unwrap();
        let h = r.headers();
        assert_eq!(h.get_all(USER_AGENT).iter().count(), 1);
        assert_eq!(h[USER_AGENT], "module/1");
        assert_eq!(h[ACCEPT_ENCODING], "gzip");
        assert_eq!(h[CONTENT_LENGTH], "0");
        let get = build(&hop(vec![], None, Method::Get)).unwrap();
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
            Some(Body {
                content_type: "bad\ntype".to_owned(),
                bytes: vec![],
            }),
            Method::Post,
        ))
        .err()
        .unwrap();
        assert_eq!(e.code(), "ZN-G809");
    }
}
