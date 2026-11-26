//! Typed errors of this crate. Every variant carries a stable `ZN-G8xx` code listed in
//! `docs/error-codes.md`. Messages name an origin (`scheme://host:port`) or a host at most: never a path, a
//! query string, a header value or a body, which may hold tokens, so they are safe to log.

use std::fmt;
use std::io;

/// Why a URL is refused (`ZN-G801`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlProblem {
    /// Not an absolute URL with a scheme and a host.
    Unparsable,
    /// The authority holds a user name or password (`user:pass@host`).
    UserInfo,
    /// The host is empty or not a valid name or address.
    Host,
    /// The port is 0.
    Port,
    /// An operator endpoint is more than an origin (it has a path, query or fragment).
    NotAnOrigin,
}

impl UrlProblem {
    fn text(self) -> &'static str {
        match self {
            Self::Unparsable => "not an absolute URL with a scheme and a host",
            Self::UserInfo => "a user name or password in the URL",
            Self::Host => "an empty or invalid host",
            Self::Port => "port 0",
            Self::NotAnOrigin => "an operator endpoint must be an origin only (scheme, host, port)",
        }
    }
}

/// Why a redirect is not followed (`ZN-G817`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectProblem {
    /// A redirect status without a `Location` header.
    NoLocation,
    /// The `Location` is not valid text or not a URL reference.
    BadLocation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EgressError {
    /// `ZN-G801`: the URL cannot be used.
    InvalidUrl(UrlProblem),
    /// `ZN-G802`: the scheme is not allowed for the destination (public: `https` only).
    Scheme {
        scheme: String,
        destination: &'static str,
    },
    /// `ZN-G803`: the host is, or resolves to, an address in a blocked range; nothing was sent.
    Blocked {
        host: String,
        cidr: &'static str,
        why: &'static str,
    },
    /// `ZN-G804`: the name did not resolve, or resolved to no address.
    Resolve { host: String, kind: io::ErrorKind },
    /// `ZN-G805`: no checked address accepted the connection.
    Connect { origin: String, kind: io::ErrorKind },
    /// `ZN-G806`: resolving and connecting (TCP and TLS) took longer than the connect timeout.
    ConnectTimeout { origin: String },
    /// `ZN-G807`: the TLS handshake failed, for example a certificate not valid for the name.
    Tls { origin: String, detail: String },
    /// `ZN-G808`: the host is not a name or address TLS can verify a certificate for.
    ServerName { host: String },
    /// `ZN-G809`: a request header name or value is invalid (the value is never shown).
    InvalidHeader { name: String },
    /// `ZN-G810`: a request header that only this crate sets (`host`, `content-length`, ...).
    ReservedHeader { name: String },
    /// `ZN-G811`: the HTTP exchange failed (connection closed, malformed response, oversized head).
    Protocol { origin: String, detail: String },
    /// `ZN-G812`: the server sent nothing for longer than the read timeout.
    ReadTimeout { origin: String },
    /// `ZN-G813`: the whole request, redirects included, took longer than the total timeout.
    TotalTimeout { origin: String },
    /// `ZN-G814`: the response body is larger than the cap.
    TooLarge { origin: String, limit: usize },
    /// `ZN-G815`: the response's content type is not in the allowed list (or is missing).
    ContentType {
        origin: String,
        status: u16,
        found: Option<String>,
    },
    /// `ZN-G816`: more redirects than the limit.
    TooManyRedirects { origin: String, limit: u8 },
    /// `ZN-G817`: a redirect that cannot be followed.
    BadRedirect {
        origin: String,
        problem: RedirectProblem,
    },
    /// `ZN-G818`: an operator request whose URL is not on the operator endpoint's origin.
    OutsideOperator { origin: String, endpoint: String },
    /// `ZN-G819`: a limit is out of range (`what` names it).
    Limits(&'static str),
    /// `ZN-G820`: TLS could not be set up: no usable system root certificates, or an invalid operator
    /// CA certificate.
    TlsSetup(String),
}

impl EgressError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "ZN-G801",
            Self::Scheme { .. } => "ZN-G802",
            Self::Blocked { .. } => "ZN-G803",
            Self::Resolve { .. } => "ZN-G804",
            Self::Connect { .. } => "ZN-G805",
            Self::ConnectTimeout { .. } => "ZN-G806",
            Self::Tls { .. } => "ZN-G807",
            Self::ServerName { .. } => "ZN-G808",
            Self::InvalidHeader { .. } => "ZN-G809",
            Self::ReservedHeader { .. } => "ZN-G810",
            Self::Protocol { .. } => "ZN-G811",
            Self::ReadTimeout { .. } => "ZN-G812",
            Self::TotalTimeout { .. } => "ZN-G813",
            Self::TooLarge { .. } => "ZN-G814",
            Self::ContentType { .. } => "ZN-G815",
            Self::TooManyRedirects { .. } => "ZN-G816",
            Self::BadRedirect { .. } => "ZN-G817",
            Self::OutsideOperator { .. } => "ZN-G818",
            Self::Limits(_) => "ZN-G819",
            Self::TlsSetup(_) => "ZN-G820",
        }
    }

    /// True when the request was refused before anything left the process: the caller's input or the
    /// configuration is wrong, and retrying the same request cannot succeed.
    #[must_use]
    pub fn is_refusal(&self) -> bool {
        matches!(
            self,
            Self::InvalidUrl(_)
                | Self::Scheme { .. }
                | Self::Blocked { .. }
                | Self::ServerName { .. }
                | Self::InvalidHeader { .. }
                | Self::ReservedHeader { .. }
                | Self::OutsideOperator { .. }
                | Self::Limits(_)
                | Self::TlsSetup(_)
        )
    }

    fn detail(&self) -> String {
        match self {
            Self::InvalidUrl(problem) => format!("invalid URL: {}", problem.text()),
            Self::Scheme {
                scheme,
                destination,
            } => format!("scheme {scheme:?} is not allowed for a {destination} destination"),
            Self::Blocked { host, cidr, why } => {
                format!("{host} is or resolves to a blocked address ({cidr}, {why})")
            }
            Self::Resolve { host, kind } => format!("{host} did not resolve ({kind})"),
            Self::Connect { origin, kind } => format!("could not connect to {origin} ({kind})"),
            Self::ConnectTimeout { origin } => format!("connecting to {origin} timed out"),
            Self::Tls { origin, detail } => format!("TLS with {origin} failed: {detail}"),
            Self::ServerName { host } => format!("{host} is not a valid TLS server name"),
            Self::InvalidHeader { name } => format!("request header {name:?} is invalid"),
            Self::ReservedHeader { name } => {
                format!("request header {name:?} is set by the egress layer only")
            }
            Self::Protocol { origin, detail } => format!("HTTP with {origin} failed: {detail}"),
            Self::ReadTimeout { origin } => {
                format!("{origin} sent nothing within the read timeout")
            }
            Self::TotalTimeout { origin } => {
                format!("the request to {origin} took longer than the total timeout")
            }
            Self::TooLarge { origin, limit } => {
                format!("the response from {origin} is larger than {limit} bytes")
            }
            Self::ContentType {
                origin,
                status,
                found,
            } => match found {
                Some(found) => format!(
                    "the response from {origin} (status {status}) has content type {found:?}, \
                     which is not allowed"
                ),
                None => format!("the response from {origin} (status {status}) has no content type"),
            },
            Self::TooManyRedirects { origin, limit } => {
                format!("{origin} redirected more than {limit} times")
            }
            Self::BadRedirect { origin, problem } => match problem {
                RedirectProblem::NoLocation => {
                    format!("{origin} answered a redirect without a Location")
                }
                RedirectProblem::BadLocation => {
                    format!("{origin} answered a redirect with an invalid Location")
                }
            },
            Self::OutsideOperator { origin, endpoint } => {
                format!("{origin} is not the operator endpoint {endpoint}")
            }
            Self::Limits(what) => format!("egress limit out of range: {what}"),
            Self::TlsSetup(detail) => format!("TLS setup failed: {detail}"),
        }
    }
}

impl fmt::Display for EgressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.detail())
    }
}

impl std::error::Error for EgressError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<EgressError> {
        let origin = || "https://a.test:443".to_owned();
        vec![
            EgressError::InvalidUrl(UrlProblem::Unparsable),
            EgressError::InvalidUrl(UrlProblem::UserInfo),
            EgressError::InvalidUrl(UrlProblem::Host),
            EgressError::InvalidUrl(UrlProblem::Port),
            EgressError::InvalidUrl(UrlProblem::NotAnOrigin),
            EgressError::Scheme {
                scheme: "http".to_owned(),
                destination: "public",
            },
            EgressError::Blocked {
                host: "a.test".to_owned(),
                cidr: "10.0.0.0/8",
                why: "private network",
            },
            EgressError::Resolve {
                host: "a.test".to_owned(),
                kind: io::ErrorKind::NotFound,
            },
            EgressError::Connect {
                origin: origin(),
                kind: io::ErrorKind::ConnectionRefused,
            },
            EgressError::ConnectTimeout { origin: origin() },
            EgressError::Tls {
                origin: origin(),
                detail: "bad certificate".to_owned(),
            },
            EgressError::ServerName {
                host: "a b".to_owned(),
            },
            EgressError::InvalidHeader {
                name: "x".to_owned(),
            },
            EgressError::ReservedHeader {
                name: "host".to_owned(),
            },
            EgressError::Protocol {
                origin: origin(),
                detail: "closed".to_owned(),
            },
            EgressError::ReadTimeout { origin: origin() },
            EgressError::TotalTimeout { origin: origin() },
            EgressError::TooLarge {
                origin: origin(),
                limit: 10,
            },
            EgressError::ContentType {
                origin: origin(),
                status: 200,
                found: Some("text/html".to_owned()),
            },
            EgressError::ContentType {
                origin: origin(),
                status: 200,
                found: None,
            },
            EgressError::TooManyRedirects {
                origin: origin(),
                limit: 3,
            },
            EgressError::BadRedirect {
                origin: origin(),
                problem: RedirectProblem::NoLocation,
            },
            EgressError::BadRedirect {
                origin: origin(),
                problem: RedirectProblem::BadLocation,
            },
            EgressError::OutsideOperator {
                origin: origin(),
                endpoint: "http://s3.internal:9000".to_owned(),
            },
            EgressError::Limits("total"),
            EgressError::TlsSetup("no roots".to_owned()),
        ]
    }

    #[test]
    fn every_variant_has_a_g8_code_and_its_message_starts_with_it() {
        let mut codes = Vec::new();
        for e in all() {
            let text = e.to_string();
            assert!(text.starts_with(&format!("{}: ", e.code())), "{text}");
            assert!(e.code().starts_with("ZN-G8"), "{text}");
            assert!(text.len() > e.code().len() + 10, "{text}");
            codes.push(e.code());
        }
        codes.dedup();
        assert_eq!(codes.len(), 20, "one code per variant");
    }

    #[test]
    fn refusals_are_the_errors_raised_before_sending() {
        let refusals: Vec<_> = all()
            .into_iter()
            .filter(EgressError::is_refusal)
            .map(|e| e.code())
            .collect();
        assert_eq!(
            refusals,
            [
                "ZN-G801", "ZN-G801", "ZN-G801", "ZN-G801", "ZN-G801", "ZN-G802", "ZN-G803",
                "ZN-G808", "ZN-G809", "ZN-G810", "ZN-G818", "ZN-G819", "ZN-G820"
            ]
        );
    }
}
