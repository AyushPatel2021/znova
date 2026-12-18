//! Redirects are never followed by the HTTP layer: each one is turned into a new request here and goes
//! through every check again (destination, DNS, blocked ranges) as if the caller had sent it.

use std::fmt;

use crate::destination::Destination;
use crate::error::{EgressError, RedirectProblem, RedirectRefusal};
use crate::request::{Body, HeaderValue, Method, Redirects, header_names};
use crate::target::Target;

/// Header names dropped on a redirect to another origin even when the caller sent them as plain
/// values: they carry credentials by definition.
const CREDENTIAL_HEADERS: [&str; 3] = ["authorization", "cookie", "proxy-authorization"];

/// The statuses that redirect.
pub(crate) fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// What the next request of a redirect chain sends.
pub(crate) struct Hop {
    pub(crate) target: Target,
    pub(crate) destination: Destination,
    pub(crate) method: Method,
    pub(crate) headers: Vec<(String, HeaderValue)>,
    pub(crate) body: Option<Body>,
    /// The cross-origin redirects the caller allows; kept for every hop of the chain.
    pub(crate) redirects: Redirects,
}

impl Hop {
    /// The request that answers a redirect `status` with `location` (`None`: no `Location` header,
    /// `Some(Err(()))`: one that is not text).
    ///
    /// 303, and 301 or 302 after a `POST`, continue as a body-less `GET` (a `HEAD` stays a `HEAD`);
    /// 307 and 308 repeat the method and body. Leaving the origin drops every sensitive header and
    /// the credential headers, and is refused (`ZN-G826`) when it would resend the body or leave an
    /// operator endpoint, unless the request allows it. A stored secret's header is never dropped
    /// silently: a redirect to another of its bound origins keeps it, one off them (another host,
    /// port or scheme) is refused (`ZN-G871`) before anything is opened.
    pub(crate) fn redirected(
        self,
        status: u16,
        location: Option<Result<&str, ()>>,
    ) -> Result<Self, EgressError> {
        let origin = self.target.origin.to_string();
        let bad = |problem| EgressError::BadRedirect {
            origin: origin.clone(),
            problem,
        };
        let location = location
            .ok_or_else(|| bad(RedirectProblem::NoLocation))?
            .map_err(|()| bad(RedirectProblem::BadLocation))?;
        let next = self.target.join(location).map_err(|e| match e {
            EgressError::InvalidUrl(_) => bad(RedirectProblem::BadLocation),
            other => other,
        })?;
        let to_get = match status {
            303 => self.method != Method::Head,
            301 | 302 => self.method == Method::Post,
            _ => false,
        };
        let (method, body) = if to_get {
            (Method::Get, None)
        } else {
            (self.method, self.body)
        };
        let mut headers = self.headers;
        if next.origin != self.target.origin {
            let canonical = next.origin.canonical();
            if let Some(secret) = headers
                .iter()
                .filter_map(|(_, value)| value.secret_value())
                .find(|secret| !secret.allows(&canonical))
            {
                return Err(EgressError::SecretOffRedirect {
                    name: secret.name().to_owned(),
                    origin: origin.clone(),
                });
            }
            let refuse = |refusal| EgressError::RedirectRefused {
                origin: origin.clone(),
                refusal,
            };
            if matches!(self.destination, Destination::Operator(_))
                && !self.redirects.leave_operator
            {
                return Err(refuse(RedirectRefusal::LeavesOperator));
            }
            if body.is_some() && !self.redirects.body_across_origins {
                return Err(refuse(RedirectRefusal::BodyAcrossOrigins));
            }
            // A secret left here allows the next origin (checked above).
            headers.retain(|(name, value)| {
                value.secret_value().is_some()
                    || (!value.is_sensitive() && !CREDENTIAL_HEADERS.contains(&name.as_str()))
            });
        }
        let destination = self.destination.after_redirect(&next);
        Ok(Self {
            target: next,
            destination,
            method,
            headers,
            body,
            redirects: self.redirects,
        })
    }
}

impl fmt::Debug for Hop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Like `Request`: the origin, header names and body size only.
        f.debug_struct("Hop")
            .field("target", &self.target)
            .field("destination", &self.destination)
            .field("method", &self.method)
            .field("headers", &header_names(&self.headers))
            .field("body", &self.body)
            .field("redirects", &self.redirects)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::destination::Operator;

    fn hop(url: &str, method: Method, destination: Destination) -> Hop {
        Hop {
            target: Target::parse(url).unwrap(),
            destination,
            method,
            headers: vec![
                ("authorization".to_owned(), HeaderValue::plain("Basic x")),
                ("x-api-key".to_owned(), HeaderValue::sensitive("k")),
                ("cookie".to_owned(), HeaderValue::plain("c=1")),
                ("accept".to_owned(), HeaderValue::plain("application/json")),
            ],
            body: Some(Body {
                content_type: "application/json".to_owned(),
                bytes: b"{}".to_vec(),
            }),
            redirects: Redirects::default(),
        }
    }

    fn allowing(mut h: Hop, body_across_origins: bool, leave_operator: bool) -> Hop {
        h.redirects = Redirects {
            body_across_origins,
            leave_operator,
        };
        h
    }

    fn names(h: &Hop) -> Vec<&str> {
        h.headers.iter().map(|(n, _)| n.as_str()).collect()
    }

    #[test]
    fn redirect_statuses() {
        for s in [301, 302, 303, 307, 308] {
            assert!(is_redirect(s));
        }
        for s in [200, 300, 304, 305, 306, 309, 400] {
            assert!(!is_redirect(s));
        }
    }

    #[test]
    fn same_origin_keeps_every_header() {
        let h = hop("https://a.test/x", Method::Get, Destination::Public);
        let next = h.redirected(302, Some(Ok("/y"))).unwrap();
        assert_eq!(
            names(&next),
            ["authorization", "x-api-key", "cookie", "accept"]
        );
        assert_eq!(next.target.path, "/y");
    }

    #[test]
    fn another_origin_drops_secrets_and_credentials() {
        let h = allowing(
            hop("https://a.test/x", Method::Get, Destination::Public),
            true,
            false,
        );
        let next = h.redirected(307, Some(Ok("https://b.test/y"))).unwrap();
        assert_eq!(names(&next), ["accept"]);
        assert!(next.redirects.body_across_origins, "kept for the next hop");
        // Another port is another origin too.
        let h = allowing(
            hop("https://a.test/x", Method::Get, Destination::Public),
            true,
            false,
        );
        let next = h
            .redirected(308, Some(Ok("https://a.test:8443/y")))
            .unwrap();
        assert_eq!(names(&next), ["accept"]);
    }

    #[test]
    fn methods_follow_the_status() {
        let cases = [
            (301, Method::Post, Method::Get, false),
            (302, Method::Post, Method::Get, false),
            (301, Method::Put, Method::Put, true),
            (303, Method::Put, Method::Get, false),
            (303, Method::Head, Method::Head, true),
            (307, Method::Post, Method::Post, true),
            (308, Method::Delete, Method::Delete, true),
        ];
        for (status, from, to, keeps_body) in cases {
            let next = hop("https://a.test/x", from, Destination::Public)
                .redirected(status, Some(Ok("/y")))
                .unwrap();
            assert_eq!(next.method, to, "{status} {from:?}");
            assert_eq!(next.body.is_some(), keeps_body, "{status} {from:?}");
        }
    }

    #[test]
    fn bad_locations_are_refused() {
        let code = |loc: Option<Result<&str, ()>>| {
            hop("https://a.test/x", Method::Get, Destination::Public)
                .redirected(302, loc)
                .err()
                .unwrap()
                .to_string()
        };
        assert!(code(None).starts_with("ZN-G817"));
        assert!(code(Some(Err(()))).starts_with("ZN-G817"));
        assert!(code(Some(Ok("https://u:p@b.test/"))).starts_with("ZN-G817"));
        assert!(code(Some(Ok("gopher://b.test/"))).starts_with("ZN-G802"));
    }

    #[test]
    fn leaving_an_operator_makes_the_next_hop_public() {
        let op = Destination::Operator(Operator::new("http://s3.internal:9000").unwrap());
        let next = hop("http://s3.internal:9000/a", Method::Get, op.clone())
            .redirected(302, Some(Ok("/b")))
            .unwrap();
        assert_eq!(next.destination.label(), "operator");
        let next = allowing(
            hop("http://s3.internal:9000/a", Method::Get, op),
            true,
            true,
        )
        .redirected(302, Some(Ok("http://127.0.0.1/")))
        .unwrap();
        assert_eq!(next.destination.label(), "public");
        // The public destination then refuses plain HTTP before anything is resolved.
        assert_eq!(
            next.destination.admit(&next.target).err().unwrap().code(),
            "ZN-G802"
        );
    }

    #[test]
    fn debug_shows_the_origin_and_header_names_only() {
        let h = hop(
            "https://a.test/hook?token=canary-q",
            Method::Post,
            Destination::Public,
        );
        let debug = format!("{h:?}");
        for hidden in ["canary-q", "token", "/hook", "Basic", "c=1"] {
            assert!(!debug.contains(hidden), "{hidden} in {debug}");
        }
        assert!(
            debug.contains(r#"Target { origin: "https://a.test", .. }"#),
            "{debug}"
        );
        assert!(
            debug.contains(r#"headers: ["authorization", "x-api-key", "cookie", "accept"]"#),
            "{debug}"
        );
        assert!(debug.contains("len: 2"), "{debug}");
    }

    fn refusal(h: Hop, status: u16, location: &str) -> Option<RedirectRefusal> {
        match h.redirected(status, Some(Ok(location))) {
            Err(EgressError::RedirectRefused { origin, refusal }) => {
                assert!(origin.starts_with("http"), "{origin}");
                Some(refusal)
            }
            Err(other) => panic!("{other}"),
            Ok(_) => None,
        }
    }

    #[test]
    fn a_body_never_follows_to_another_origin_unless_allowed() {
        let public = |m| hop("https://a.test/x", m, Destination::Public);
        let body = Some(RedirectRefusal::BodyAcrossOrigins);
        for status in [307, 308] {
            assert_eq!(
                refusal(public(Method::Post), status, "https://b.test/"),
                body
            );
            assert_eq!(refusal(public(Method::Post), status, "/same-origin"), None);
            assert_eq!(
                refusal(
                    allowing(public(Method::Post), true, false),
                    status,
                    "https://b.test/"
                ),
                None
            );
            // Without a body there is nothing to resend.
            let mut bare = public(Method::Get);
            bare.body = None;
            assert_eq!(refusal(bare, status, "https://b.test/"), None);
        }
        // 301 keeps a PUT's body: refused across origins too. 303 drops it: followed.
        assert_eq!(refusal(public(Method::Put), 301, "https://b.test/"), body);
        assert_eq!(refusal(public(Method::Put), 303, "https://b.test/"), None);
        assert_eq!(refusal(public(Method::Post), 302, "https://b.test/"), None);
    }

    #[test]
    fn an_operator_follows_no_redirect_off_its_origin_unless_allowed() {
        let op = || Destination::Operator(Operator::new("http://s3.internal:9000").unwrap());
        let get = || {
            let mut h = hop("http://s3.internal:9000/a", Method::Get, op());
            h.body = None;
            h
        };
        let leaves = Some(RedirectRefusal::LeavesOperator);
        assert_eq!(refusal(get(), 302, "https://cdn.test/a"), leaves);
        assert_eq!(refusal(get(), 307, "http://s3.internal:9001/a"), leaves);
        assert_eq!(refusal(get(), 302, "/b"), None);
        assert_eq!(
            refusal(allowing(get(), false, true), 302, "https://cdn.test/a"),
            None
        );
        // Allowed to leave, a body still does not follow unless that is allowed too.
        let post = || hop("http://s3.internal:9000/a", Method::Put, op());
        assert_eq!(
            refusal(allowing(post(), false, true), 307, "https://cdn.test/a"),
            Some(RedirectRefusal::BodyAcrossOrigins)
        );
        assert_eq!(
            refusal(allowing(post(), true, true), 307, "https://cdn.test/a"),
            None
        );
        assert_eq!(
            refusal(allowing(post(), true, false), 307, "https://cdn.test/a"),
            leaves
        );
    }

    // ── stored secrets | decisions 7.6 slice 2 ──

    struct Bound(&'static [&'static str]);

    impl crate::Secret for Bound {
        fn name(&self) -> &'static str {
            "billing-api"
        }
        fn allows(&self, origin: &str) -> bool {
            self.0.contains(&origin)
        }
        fn open(&self) -> Result<crate::Opened, crate::Refused> {
            Ok(crate::Opened::new(b"v".to_vec()))
        }
    }

    fn with_secret(url: &str, origins: &'static [&'static str]) -> Hop {
        let secret = std::sync::Arc::new(Bound(origins));
        // The body may follow to another origin: only the secret rule is under test here.
        let mut h = allowing(hop(url, Method::Get, Destination::Public), true, false);
        h.headers.push((
            "authorization".to_owned(),
            HeaderValue::secret(secret, "Bearer {{secret}}").unwrap(),
        ));
        h
    }

    #[test]
    fn a_redirect_to_another_bound_origin_keeps_the_secret_only() {
        let origins = &["https://a.test:443", "https://b.test:443"];
        let next = with_secret("https://a.test/x", origins)
            .redirected(302, Some(Ok("https://b.test/y")))
            .unwrap();
        // The plain credential headers and the sensitive one are dropped; the secret stays.
        assert_eq!(names(&next), ["accept", "authorization"]);
        assert!(next.headers[1].1.secret_value().is_some());
        // The same origin keeps everything.
        let next = with_secret("https://a.test/x", origins)
            .redirected(302, Some(Ok("/y")))
            .unwrap();
        assert_eq!(names(&next).len(), 5);
    }

    #[test]
    fn a_redirect_off_the_bound_origins_is_refused() {
        let origins = &["https://a.test:443"];
        for to in [
            "https://b.test/y",
            "https://a.test:8443/y",
            // A downgrade: the host is bound, the scheme is not.
            "http://a.test/y",
            "http://a.test:443/y",
        ] {
            let e = with_secret("https://a.test/x", origins)
                .redirected(302, Some(Ok(to)))
                .err();
            assert_eq!(
                e,
                Some(EgressError::SecretOffRedirect {
                    name: "billing-api".to_owned(),
                    origin: "https://a.test".to_owned(),
                }),
                "{to}"
            );
        }
    }
}
