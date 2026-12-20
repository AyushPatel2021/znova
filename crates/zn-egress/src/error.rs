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

/// Which bound of a shared budget refused (`ZN-G822`, `ZN-G823`, `ZN-G824`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// The whole process's bound: every slot, permit or byte was in use for the whole wait.
    Total,
    /// The tenant's share (or the operator's, for a call without a tenant).
    Tenant,
    /// The destination origin's share.
    Origin,
    /// The tenant's (or the operator's) share of one destination origin.
    TenantOrigin,
}

impl Bound {
    fn text(self) -> &'static str {
        match self {
            Self::Total => "every slot is in use",
            Self::Tenant => "the tenant's share is in use",
            Self::Origin => "the destination's share is in use",
            Self::TenantOrigin => "the tenant's share of the destination is in use",
        }
    }
}

/// Why a redirect to another origin is not followed (`ZN-G826`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectRefusal {
    /// A 307 or 308 would resend the body to another origin
    /// ([`Request::resend_body_across_origins`](crate::Request::resend_body_across_origins) allows
    /// it).
    BodyAcrossOrigins,
    /// An operator request would leave its endpoint's origin
    /// ([`Request::leave_operator_on_redirect`](crate::Request::leave_operator_on_redirect) allows
    /// it).
    LeavesOperator,
}

/// Why an operator blocked range is refused (`ZN-G827`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CidrProblem {
    /// Not `address/prefix` with an IPv4 or IPv6 address and a decimal prefix length.
    Syntax,
    /// The prefix length is above 32 (IPv4) or 128 (IPv6).
    Prefix,
    /// The address has bits set past the prefix (`10.0.0.1/8`): the range is ambiguous.
    HostBits,
    /// More ranges than [`MAX_BLOCKED`](crate::ranges::MAX_BLOCKED).
    TooMany,
}

/// How a request body read from a [`BodySource`](crate::BodySource) went wrong (`ZN-G828`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceProblem {
    /// The source ended after `sent` of its `declared` bytes.
    Short { declared: u64, sent: u64 },
    /// The source holds more than its `declared` bytes; the last bytes were never sent.
    Long { declared: u64 },
    /// The source could not be opened or read.
    Read(io::ErrorKind),
}

/// How a response body's length disagrees with the length it must have (`ZN-G829`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthProblem {
    /// The response declared `declared` bytes (`Content-Length`), not the `expected` length the
    /// request set with [`Limits::exact_length`](crate::Limits::exact_length).
    Declared { declared: u64, expected: u64 },
    /// The body ended after `received` of its `expected` bytes.
    Short { expected: u64, received: u64 },
    /// The body went on past its `expected` bytes.
    Long { expected: u64 },
}

impl CidrProblem {
    fn text(self) -> &'static str {
        match self {
            Self::Syntax => "not address/prefix",
            Self::Prefix => "a prefix longer than the address",
            Self::HostBits => "bits set past the prefix",
            Self::TooMany => "more ranges than the limit of 1024",
        }
    }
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
        cidr: String,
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
    /// `ZN-G821`: a public destination cannot be reached. One code and one text, without the host,
    /// for a blocked, unresolvable, refusing or silent address, so the answer tells a tenant nothing
    /// about the operator's network; the cause is in the operator's warn log only.
    Unreachable,
    /// `ZN-G822`: no resolver slot came free within the short wait.
    ResolverBusy { bound: Bound },
    /// `ZN-G823`: the response body's bytes did not fit the in-flight byte budget within the wait.
    BodyBudget { bound: Bound },
    /// `ZN-G824`: too many requests in flight, for the process, the tenant or the origin.
    Concurrency { bound: Bound },
    /// `ZN-G825`: the origin's circuit breaker is open after repeated connection failures.
    BreakerOpen { origin: String },
    /// `ZN-G826`: a redirect to another origin that the request did not allow.
    RedirectRefused {
        origin: String,
        refusal: RedirectRefusal,
    },
    /// `ZN-G827`: an operator blocked range is invalid (`index` counts from 0).
    InvalidCidr { index: usize, problem: CidrProblem },
    // ── streaming (docs/decisions.md 7.8 "Egress streaming") ──
    /// `ZN-G828`: the request body read from a source did not match its declared length, or could
    /// not be read; the request was cut and nothing past the declared length was sent.
    BodySource {
        origin: String,
        problem: SourceProblem,
    },
    /// `ZN-G829`: the response body is longer or shorter than its declared or expected length.
    Length {
        origin: String,
        problem: LengthProblem,
    },
    // ── stored secrets (docs/decisions.md 7.6 slice 2); nothing was sent ──
    /// `ZN-G870`: a hop's origin is not one of the secret's bound origins.
    SecretOffOrigin { name: String, origin: String },
    /// `ZN-G871`: `origin` redirected off the secret's bound origins (another host, port or
    /// scheme).
    SecretOffRedirect { name: String, origin: String },
    /// `ZN-G872`: the secret's uses do not list the module or call kind that names it.
    SecretUse { name: String },
    /// `ZN-G873`: no usable master key (`cause`: `ZN-G840` none, `ZN-G846` a wrong one).
    SecretKey { name: String, cause: &'static str },
    /// `ZN-G874`: the sealed value did not open (`cause`: the secret store's code).
    SecretSealed { name: String, cause: &'static str },
    /// `ZN-G875`: a secret header template without `{{secret}}` exactly once in header text.
    SecretTemplate,
    /// `ZN-G876`: the secret's value cannot travel in a header (a control character).
    SecretValue { name: String },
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
            Self::Unreachable => "ZN-G821",
            Self::ResolverBusy { .. } => "ZN-G822",
            Self::BodyBudget { .. } => "ZN-G823",
            Self::Concurrency { .. } => "ZN-G824",
            Self::BreakerOpen { .. } => "ZN-G825",
            Self::RedirectRefused { .. } => "ZN-G826",
            Self::InvalidCidr { .. } => "ZN-G827",
            Self::BodySource { .. } => "ZN-G828",
            Self::Length { .. } => "ZN-G829",
            Self::SecretOffOrigin { .. } => "ZN-G870",
            Self::SecretOffRedirect { .. } => "ZN-G871",
            Self::SecretUse { .. } => "ZN-G872",
            Self::SecretKey { .. } => "ZN-G873",
            Self::SecretSealed { .. } => "ZN-G874",
            Self::SecretTemplate => "ZN-G875",
            Self::SecretValue { .. } => "ZN-G876",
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
                | Self::InvalidCidr { .. }
                | Self::SecretOffOrigin { .. }
                | Self::SecretOffRedirect { .. }
                | Self::SecretUse { .. }
                | Self::SecretKey { .. }
                | Self::SecretSealed { .. }
                | Self::SecretTemplate
                | Self::SecretValue { .. }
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
            Self::Unreachable => "this address cannot be reached".to_owned(),
            Self::ResolverBusy { bound } => {
                format!("no name lookup slot came free in time: {}", bound.text())
            }
            Self::BodyBudget { bound } => format!(
                "the response body does not fit the bytes in flight in time: {}",
                bound.text()
            ),
            Self::Concurrency { bound } => {
                format!("too many outbound requests in flight: {}", bound.text())
            }
            Self::BreakerOpen { origin } => format!(
                "calls to {origin} are paused after repeated connection failures; retry later"
            ),
            Self::RedirectRefused { origin, refusal } => match refusal {
                RedirectRefusal::BodyAcrossOrigins => format!(
                    "{origin} redirected to another origin with the body; the request does not \
                     allow resending it"
                ),
                RedirectRefusal::LeavesOperator => format!(
                    "{origin} redirected off the operator endpoint; the request does not allow it"
                ),
            },
            Self::InvalidCidr { index, problem } => {
                format!(
                    "operator blocked range {index} is invalid: {}",
                    problem.text()
                )
            }
            Self::SecretOffOrigin { .. }
            | Self::SecretOffRedirect { .. }
            | Self::SecretUse { .. }
            | Self::SecretKey { .. }
            | Self::SecretSealed { .. }
            | Self::SecretTemplate
            | Self::SecretValue { .. } => self.secret_detail(),
            Self::BodySource { .. } | Self::Length { .. } => self.stream_detail(),
        }
    }
}

// ── stored secrets | decisions 7.6 slice 2 ──
impl EgressError {
    /// The text of a stored secret's refusal: its name and the origin at most, never its value.
    fn secret_detail(&self) -> String {
        match self {
            Self::SecretOffOrigin { name, origin } => {
                format!("the secret {name:?} is not bound to {origin}; nothing was sent")
            }
            Self::SecretOffRedirect { name, origin } => format!(
                "{origin} redirected off the origins the secret {name:?} is bound to; nothing more \
             was sent"
            ),
            Self::SecretUse { name } => {
                format!("the secret {name:?} does not list this call among its uses")
            }
            Self::SecretKey { name, cause } => {
                format!("the secret {name:?} cannot be opened: no usable master key ({cause})")
            }
            Self::SecretSealed { name, cause } => {
                format!("the stored secret {name:?} did not open ({cause})")
            }
            Self::SecretTemplate => {
                "a secret header template must hold {{secret}} exactly once in header text"
                    .to_owned()
            }
            Self::SecretValue { name } => {
                format!("the value of the secret {name:?} cannot travel in a header")
            }
            _ => String::new(),
        }
    }
}

// ── streaming | decisions 7.8 "Egress streaming" ──
impl EgressError {
    /// The text of a streaming error: the origin and the lengths, never a byte of the body.
    fn stream_detail(&self) -> String {
        match self {
            Self::BodySource { origin, problem } => match problem {
                SourceProblem::Short { declared, sent } => format!(
                    "the request body for {origin} ended after {sent} of its {declared} bytes; \
                     the request was cut"
                ),
                SourceProblem::Long { declared } => format!(
                    "the request body for {origin} holds more than its {declared} bytes; the \
                     request was cut"
                ),
                SourceProblem::Read(kind) => {
                    format!("the request body for {origin} could not be read ({kind})")
                }
            },
            Self::Length { origin, problem } => match problem {
                LengthProblem::Declared { declared, expected } => format!(
                    "the response from {origin} declares {declared} bytes, not the {expected} \
                     expected"
                ),
                LengthProblem::Short { expected, received } => format!(
                    "the response from {origin} ended after {received} of its {expected} bytes"
                ),
                LengthProblem::Long { expected } => {
                    format!("the response from {origin} is longer than its {expected} bytes")
                }
            },
            _ => String::new(),
        }
    }
}

impl fmt::Display for EgressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.detail())
    }
}

impl std::error::Error for EgressError {}

impl EgressError {
    /// True when a shared budget or a breaker refused: the destination may be fine and the same
    /// request can succeed later (a job finishes it later rather than spending an attempt).
    #[must_use]
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::ResolverBusy { .. }
                | Self::BodyBudget { .. }
                | Self::Concurrency { .. }
                | Self::BreakerOpen { .. }
        )
    }

    /// True for the errors a public destination answers as [`EgressError::Unreachable`]: blocked,
    /// unresolvable, refused and timed out (E1: the difference would map the operator's network).
    pub(crate) fn hidden_from_public(&self) -> bool {
        matches!(
            self,
            Self::Blocked { .. }
                | Self::Resolve { .. }
                | Self::Connect { .. }
                | Self::ConnectTimeout { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<EgressError> {
        let origin = || "https://a.test:443".to_owned();
        let mut errors = vec![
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
                cidr: "10.0.0.0/8".to_owned(),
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
        ];
        errors.extend(gates());
        errors
    }

    /// The errors of the shared bounds, redirects and operator ranges (audit2 E1-E4, E6).
    fn gates() -> Vec<EgressError> {
        let origin = || "https://a.test:443".to_owned();
        vec![
            EgressError::Unreachable,
            EgressError::ResolverBusy {
                bound: Bound::Total,
            },
            EgressError::BodyBudget {
                bound: Bound::Tenant,
            },
            EgressError::Concurrency {
                bound: Bound::Origin,
            },
            EgressError::BreakerOpen { origin: origin() },
            EgressError::RedirectRefused {
                origin: origin(),
                refusal: RedirectRefusal::BodyAcrossOrigins,
            },
            EgressError::RedirectRefused {
                origin: origin(),
                refusal: RedirectRefusal::LeavesOperator,
            },
            EgressError::InvalidCidr {
                index: 0,
                problem: CidrProblem::Syntax,
            },
            EgressError::InvalidCidr {
                index: 1,
                problem: CidrProblem::Prefix,
            },
            EgressError::InvalidCidr {
                index: 2,
                problem: CidrProblem::HostBits,
            },
            EgressError::InvalidCidr {
                index: 1024,
                problem: CidrProblem::TooMany,
            },
        ]
        .into_iter()
        .chain(streaming())
        .chain(secrets())
        .collect()
    }

    /// The streaming errors (docs/decisions.md 7.8 "Egress streaming").
    fn streaming() -> Vec<EgressError> {
        let origin = || "https://a.test:443".to_owned();
        let body = |problem| EgressError::BodySource {
            origin: origin(),
            problem,
        };
        let length = |problem| EgressError::Length {
            origin: origin(),
            problem,
        };
        vec![
            body(SourceProblem::Short {
                declared: 10,
                sent: 4,
            }),
            body(SourceProblem::Long { declared: 10 }),
            body(SourceProblem::Read(io::ErrorKind::NotFound)),
            length(LengthProblem::Declared {
                declared: 9,
                expected: 10,
            }),
            length(LengthProblem::Short {
                expected: 10,
                received: 4,
            }),
            length(LengthProblem::Long { expected: 10 }),
        ]
    }

    /// The stored secrets' refusals (docs/decisions.md 7.6 slice 2).
    fn secrets() -> Vec<EgressError> {
        let name = || "billing-api".to_owned();
        vec![
            EgressError::SecretOffOrigin {
                name: name(),
                origin: "https://a.test:443".to_owned(),
            },
            EgressError::SecretOffRedirect {
                name: name(),
                origin: "https://a.test:443".to_owned(),
            },
            EgressError::SecretUse { name: name() },
            EgressError::SecretKey {
                name: name(),
                cause: "ZN-G846",
            },
            EgressError::SecretSealed {
                name: name(),
                cause: "ZN-G848",
            },
            EgressError::SecretTemplate,
            EgressError::SecretValue { name: name() },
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
        assert_eq!(codes.len(), 36, "one code per variant");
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
                "ZN-G808", "ZN-G809", "ZN-G810", "ZN-G818", "ZN-G819", "ZN-G820", "ZN-G827",
                "ZN-G827", "ZN-G827", "ZN-G827", "ZN-G870", "ZN-G871", "ZN-G872", "ZN-G873",
                "ZN-G874", "ZN-G875", "ZN-G876"
            ]
        );
    }

    #[test]
    fn busy_and_hidden_from_public() {
        let codes = |f: fn(&EgressError) -> bool| -> Vec<&'static str> {
            let mut c: Vec<_> = all()
                .iter()
                .filter(|e| f(e))
                .map(EgressError::code)
                .collect();
            c.dedup();
            c
        };
        assert_eq!(
            codes(EgressError::is_busy),
            ["ZN-G822", "ZN-G823", "ZN-G824", "ZN-G825"]
        );
        assert_eq!(
            codes(EgressError::hidden_from_public),
            ["ZN-G803", "ZN-G804", "ZN-G805", "ZN-G806"]
        );
    }

    #[test]
    fn the_public_text_names_nothing() {
        assert_eq!(
            EgressError::Unreachable.to_string(),
            "ZN-G821: this address cannot be reached"
        );
        let texts: Vec<_> = all()
            .iter()
            .filter(|e| e.code() >= "ZN-G821")
            .map(ToString::to_string)
            .collect();
        for text in &texts {
            assert!(
                !text.contains("a.test") || text.contains("https://a.test:443"),
                "{text}"
            );
        }
        assert!(texts.iter().any(|t| t.contains("tenant's share")));
        assert!(texts.iter().any(|t| t.contains("destination's share")));
        assert!(texts.iter().any(|t| t.contains("every slot")));
        assert!(
            texts
                .iter()
                .any(|t| t.contains("off the operator endpoint"))
        );
        assert!(texts.iter().any(|t| t.contains("bits set past the prefix")));
        assert!(texts.iter().any(|t| t.contains("limit of 1024")));
    }

    #[test]
    fn streaming_errors_name_lengths_and_are_neither_refusals_nor_busy() {
        let texts: Vec<_> = streaming().iter().map(ToString::to_string).collect();
        assert_eq!(
            texts,
            [
                "ZN-G828: the request body for https://a.test:443 ended after 4 of its 10 bytes; \
                 the request was cut",
                "ZN-G828: the request body for https://a.test:443 holds more than its 10 bytes; \
                 the request was cut",
                "ZN-G828: the request body for https://a.test:443 could not be read (entity not \
                 found)",
                "ZN-G829: the response from https://a.test:443 declares 9 bytes, not the 10 \
                 expected",
                "ZN-G829: the response from https://a.test:443 ended after 4 of its 10 bytes",
                "ZN-G829: the response from https://a.test:443 is longer than its 10 bytes",
            ]
        );
        for e in streaming() {
            assert!(
                !e.is_refusal() && !e.is_busy() && !e.hidden_from_public(),
                "{e}"
            );
        }
    }
}
