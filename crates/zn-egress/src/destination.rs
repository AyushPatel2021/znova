//! Who chose where a request goes, which decides what it may reach.

use std::fmt;
use std::sync::Arc;

use rustls::ClientConfig;

use crate::error::{EgressError, UrlProblem};
use crate::target::{Origin, Scheme, Target};
use crate::tls;

/// Where a request may go.
#[derive(Clone)]
pub enum Destination {
    /// A URL a tenant, a module or a user supplied (webhooks, AI providers, feeds): HTTPS only, every
    /// DNS answer checked against the blocked ranges, the connection pinned to a checked address.
    Public,
    /// An endpoint from the deployment's own configuration (object storage, an SMTP relay): it may be
    /// private or plain HTTP, but requests stay on its origin. Never build one from tenant input.
    Operator(Operator),
}

impl Destination {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Operator(_) => "operator",
        }
    }

    /// Refuses a target this destination may not reach by its URL alone (the address check follows
    /// DNS).
    pub(crate) fn admit(&self, target: &Target) -> Result<(), EgressError> {
        match self {
            Self::Public if target.origin.scheme != Scheme::Https => Err(EgressError::Scheme {
                scheme: target.origin.scheme.as_str().to_owned(),
                destination: "public",
            }),
            Self::Operator(op) if op.origin != target.origin => Err(EgressError::OutsideOperator {
                origin: target.origin.to_string(),
                endpoint: op.origin.to_string(),
            }),
            Self::Public | Self::Operator(_) => Ok(()),
        }
    }

    /// The destination a redirect to `next` gets: an operator's own origin stays the operator's; any
    /// other origin is public, since the deployment configured one endpoint, not where it points.
    pub(crate) fn after_redirect(&self, next: &Target) -> Self {
        match self {
            Self::Operator(op) if op.origin == next.origin => self.clone(),
            _ => Self::Public,
        }
    }

    /// The operator's own TLS configuration, when it trusts only its own CA certificates.
    pub(crate) fn tls(&self) -> Option<&Arc<ClientConfig>> {
        match self {
            Self::Operator(op) => op.tls.as_ref(),
            Self::Public => None,
        }
    }

    pub(crate) fn allows_private(&self) -> bool {
        matches!(self, Self::Operator(_))
    }
}

impl fmt::Debug for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Public => f.write_str("Public"),
            Self::Operator(op) => f.debug_tuple("Operator").field(op).finish(),
        }
    }
}

/// An endpoint the deployment configured: its origin, and the CA certificates it is trusted by.
#[derive(Clone)]
pub struct Operator {
    origin: Origin,
    /// `None`: the system's root certificates.
    tls: Option<Arc<ClientConfig>>,
}

impl Operator {
    /// An endpoint from deployment configuration, given as an origin: `https://s3.internal:9000` or
    /// `http://relay.internal:8025`. A path, query or fragment is refused, so the configured value
    /// cannot be mistaken for a URL prefix it does not enforce.
    ///
    /// # Errors
    ///
    /// `ZN-G801` for an unparsable URL or one that is more than an origin, `ZN-G802` for a scheme
    /// other than `http` and `https`.
    pub fn new(endpoint: &str) -> Result<Self, EgressError> {
        let trimmed = endpoint.strip_suffix('/').unwrap_or(endpoint);
        if trimmed.contains(['?', '#']) {
            return Err(EgressError::InvalidUrl(UrlProblem::NotAnOrigin));
        }
        let target = Target::parse(trimmed)?;
        if target.path != "/" {
            return Err(EgressError::InvalidUrl(UrlProblem::NotAnOrigin));
        }
        Ok(Self {
            origin: target.origin,
            tls: None,
        })
    }

    /// Trusts only the CA certificates in `pem` for this endpoint, instead of the system's roots (an
    /// internal CA).
    ///
    /// # Errors
    ///
    /// `ZN-G820` when `pem` holds no certificate or an invalid one.
    pub fn trust_only(mut self, pem: &[u8]) -> Result<Self, EgressError> {
        self.tls = Some(tls::only(pem)?);
        Ok(self)
    }

    /// The endpoint's origin, e.g. `https://s3.internal:9000`.
    #[must_use]
    pub fn origin(&self) -> String {
        self.origin.to_string()
    }

    pub(crate) fn origin_ref(&self) -> &Origin {
        &self.origin
    }
}

impl fmt::Debug for Operator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Operator")
            .field("origin", &self.origin.to_string())
            .field("own_ca", &self.tls.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(url: &str) -> Target {
        Target::parse(url).unwrap()
    }

    #[test]
    fn operator_endpoints_are_origins() {
        let op = Operator::new("http://S3.internal:9000/").unwrap();
        assert_eq!(op.origin(), "http://s3.internal:9000");
        assert_eq!(
            format!("{op:?}"),
            r#"Operator { origin: "http://s3.internal:9000", own_ca: false }"#
        );
        assert_eq!(
            Operator::new("https://relay.internal").unwrap().origin(),
            "https://relay.internal"
        );
        for bad in [
            "http://s3.internal:9000/bucket",
            "http://s3.internal:9000/?x=1",
            "http://s3.internal:9000#f",
            "s3.internal",
        ] {
            assert_eq!(Operator::new(bad).err().unwrap().code(), "ZN-G801", "{bad}");
        }
        assert_eq!(
            Operator::new("ftp://x.internal").err().unwrap().code(),
            "ZN-G802"
        );
    }

    #[test]
    fn public_admits_https_only() {
        assert!(
            Destination::Public
                .admit(&target("https://a.test/x"))
                .is_ok()
        );
        let e = Destination::Public
            .admit(&target("http://a.test/x"))
            .err()
            .unwrap();
        assert_eq!(e.code(), "ZN-G802");
        assert_eq!(Destination::Public.label(), "public");
        assert!(!Destination::Public.allows_private());
        assert!(Destination::Public.tls().is_none());
        assert_eq!(format!("{:?}", Destination::Public), "Public");
    }

    #[test]
    fn operator_admits_its_origin_only() {
        let op = Destination::Operator(Operator::new("http://s3.internal:9000").unwrap());
        assert!(
            op.admit(&target("http://s3.internal:9000/bucket/key?x"))
                .is_ok()
        );
        for other in [
            "https://s3.internal:9000/",
            "http://s3.internal:9001/",
            "http://other.internal:9000/",
        ] {
            assert_eq!(
                op.admit(&target(other)).err().unwrap().code(),
                "ZN-G818",
                "{other}"
            );
        }
        assert_eq!(op.label(), "operator");
        assert!(op.allows_private());
        assert!(op.tls().is_none());
        assert!(format!("{op:?}").starts_with("Operator(Operator {"));
    }

    #[test]
    fn redirects_leave_the_operator_only_on_its_origin() {
        let op = Destination::Operator(Operator::new("http://s3.internal:9000").unwrap());
        assert_eq!(
            op.after_redirect(&target("http://s3.internal:9000/next"))
                .label(),
            "operator"
        );
        assert_eq!(
            op.after_redirect(&target("http://127.0.0.1:9000/")).label(),
            "public"
        );
        assert_eq!(
            Destination::Public
                .after_redirect(&target("https://a.test/"))
                .label(),
            "public"
        );
    }

    #[test]
    fn trust_only_refuses_bad_pem() {
        let op = Operator::new("https://s3.internal").unwrap();
        assert_eq!(op.trust_only(b"nothing").err().unwrap().code(), "ZN-G820");
    }
}
