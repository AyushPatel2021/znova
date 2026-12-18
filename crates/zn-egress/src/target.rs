//! A parsed request URL: scheme, host, port and the path with its query. The origin (scheme, host,
//! port) is what logs, errors and redirect checks use; the path and query are sent and never shown.

use std::fmt;
use std::net::IpAddr;

use hyper::Uri;

use crate::error::{EgressError, UrlProblem};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scheme {
    Http,
    Https,
}

impl Scheme {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// A host as written in the URL: a lower-case DNS name, or an address literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Host {
    Name(String),
    Ip(IpAddr),
}

impl Host {
    /// Parses a host given apart from a URL (`connect_checked`): a name, an IPv4 address or an IPv6
    /// address with or without brackets.
    pub(crate) fn parse(text: &str) -> Result<Self, EgressError> {
        let bare = text
            .strip_prefix('[')
            .and_then(|t| t.strip_suffix(']'))
            .unwrap_or(text);
        if let Ok(ip) = bare.parse::<IpAddr>() {
            return Ok(Self::Ip(ip));
        }
        if bare.len() != text.len() {
            return Err(EgressError::InvalidUrl(UrlProblem::Host));
        }
        let name = text.strip_suffix('.').unwrap_or(text).to_ascii_lowercase();
        let valid_label = |l: &str| {
            !l.is_empty()
                && l.len() <= 63
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        if name.is_empty() || name.len() > 253 || !name.split('.').all(valid_label) {
            return Err(EgressError::InvalidUrl(UrlProblem::Host));
        }
        Ok(Self::Name(name))
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => f.write_str(name),
            Self::Ip(IpAddr::V4(ip)) => write!(f, "{ip}"),
            Self::Ip(IpAddr::V6(ip)) => write!(f, "[{ip}]"),
        }
    }
}

/// Scheme, host and port: what decides where a request goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Origin {
    pub(crate) scheme: Scheme,
    pub(crate) host: Host,
    pub(crate) port: u16,
}

impl Origin {
    /// The value of the `Host` request header: the port only when it is not the scheme's default.
    pub(crate) fn host_header(&self) -> String {
        if self.port == self.scheme.default_port() {
            self.host.to_string()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

impl Origin {
    /// `scheme://host:port` with the port always written: the form a stored secret's bound origins
    /// take (docs/decisions.md 7.6 "Origins"), so a secret is compared on one spelling.
    pub(crate) fn canonical(&self) -> String {
        format!("{}://{}:{}", self.scheme.as_str(), self.host, self.port)
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme.as_str(), self.host_header())
    }
}

/// A URL this crate may send to.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) origin: Origin,
    /// The path and query, starting with `/`.
    pub(crate) path: String,
}

impl Target {
    /// Parses an absolute `http` or `https` URL. A fragment is dropped (it is never sent); a user name
    /// or password in the authority is refused.
    pub(crate) fn parse(url: &str) -> Result<Self, EgressError> {
        let url = url.split_once('#').map_or(url, |(before, _)| before);
        let uri: Uri = url
            .parse()
            .map_err(|_| EgressError::InvalidUrl(UrlProblem::Unparsable))?;
        let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
            return Err(EgressError::InvalidUrl(UrlProblem::Unparsable));
        };
        if authority.as_str().contains('@') {
            return Err(EgressError::InvalidUrl(UrlProblem::UserInfo));
        }
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            other => {
                return Err(EgressError::Scheme {
                    scheme: other.to_owned(),
                    destination: "any",
                });
            }
        };
        let host = Host::parse(authority.host())?;
        let port = authority.port_u16().unwrap_or(scheme.default_port());
        if port == 0 {
            return Err(EgressError::InvalidUrl(UrlProblem::Port));
        }
        let path = uri
            .path_and_query()
            .map_or_else(|| "/".to_owned(), |p| p.as_str().to_owned());
        let path = if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        };
        Ok(Self {
            origin: Origin { scheme, host, port },
            path,
        })
    }

    /// Resolves a redirect's `Location` against this URL (RFC 3986 section 5.2, without dot-segment
    /// removal: the server receives the path as given, and the origin is all that the checks use).
    pub(crate) fn join(&self, location: &str) -> Result<Self, EgressError> {
        let location = location.split_once('#').map_or(location, |(l, _)| l);
        let has_scheme = location.split_once(':').is_some_and(|(s, _)| is_scheme(s));
        let absolute = if has_scheme {
            location.to_owned()
        } else if location.starts_with("//") {
            format!("{}:{location}", self.origin.scheme.as_str())
        } else if location.starts_with('/') {
            format!("{}{location}", self.origin)
        } else if location.starts_with('?') {
            let path = self.path.split_once('?').map_or(&*self.path, |(p, _)| p);
            format!("{}{path}{location}", self.origin)
        } else if location.is_empty() {
            format!("{}{}", self.origin, self.path)
        } else {
            let path = self.path.split_once('?').map_or(&*self.path, |(p, _)| p);
            let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
            format!("{}{dir}/{location}", self.origin)
        };
        Self::parse(&absolute)
    }
}

fn is_scheme(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The path and query may hold tokens: only the origin is shown.
        f.debug_struct("Target")
            .field("origin", &self.origin.to_string())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(url: &str) -> Target {
        Target::parse(url).unwrap_or_else(|e| panic!("{url}: {e}"))
    }

    fn code(url: &str) -> &'static str {
        match Target::parse(url) {
            Ok(t) => panic!("{url} parsed as {t:?}"),
            Err(e) => e.code(),
        }
    }

    #[test]
    fn parses_origin_and_path() {
        let t = parse("https://API.Example.com/v1/items?q=1#frag");
        assert_eq!(t.origin.to_string(), "https://api.example.com");
        assert_eq!(t.origin.port, 443);
        assert_eq!(t.path, "/v1/items?q=1");
        let t = parse("http://example.com:8080");
        assert_eq!(t.origin.to_string(), "http://example.com:8080");
        assert_eq!(t.origin.host_header(), "example.com:8080");
        assert_eq!(t.path, "/");
        let t = parse("https://example.com.:443/a");
        assert_eq!(t.origin.host, Host::Name("example.com".to_owned()));
        assert_eq!(t.origin.host_header(), "example.com");
    }

    #[test]
    fn parses_address_literals() {
        let t = parse("https://[::1]:8443/x");
        assert_eq!(t.origin.host, Host::Ip("::1".parse().unwrap()));
        assert_eq!(t.origin.to_string(), "https://[::1]:8443");
        let t = parse("http://127.0.0.1/");
        assert_eq!(t.origin.host, Host::Ip([127, 0, 0, 1].into()));
        assert_eq!(t.origin.to_string(), "http://127.0.0.1");
    }

    #[test]
    fn refuses_bad_urls() {
        assert_eq!(code("example.com/x"), "ZN-G801");
        assert_eq!(code("/relative"), "ZN-G801");
        assert_eq!(
            code(&format!("https://{}:{}@example.com/", "u", "p")),
            "ZN-G801"
        );
        assert_eq!(code("https://user@example.com/"), "ZN-G801");
        assert_eq!(code("https://example.com:0/"), "ZN-G801");
        assert_eq!(code("https://exa mple.com/"), "ZN-G801");
        assert_eq!(code("https://a..b/"), "ZN-G801");
        assert_eq!(code(&format!("https://{}.com/", "a".repeat(64))), "ZN-G801");
        assert_eq!(code("ftp://example.com/"), "ZN-G802");
        assert_eq!(code("file:///srv/data.json"), "ZN-G801");
    }

    #[test]
    fn host_parse_covers_names_and_brackets() {
        assert_eq!(
            Host::parse("Mail.Example.com"),
            Ok(Host::Name("mail.example.com".to_owned()))
        );
        assert_eq!(Host::parse("[::1]"), Ok(Host::Ip("::1".parse().unwrap())));
        assert_eq!(Host::parse("::1"), Ok(Host::Ip("::1".parse().unwrap())));
        assert!(Host::parse("[example.com]").is_err());
        assert!(Host::parse("").is_err());
        assert!(Host::parse(".").is_err());
        assert!(Host::parse("bücher.example").is_err());
        assert!(Host::parse(&"a.".repeat(128)).is_err());
    }

    #[test]
    fn joins_every_reference_form() {
        let base = parse("https://a.test/dir/page?x=1");
        let join = |l: &str| {
            base.join(l)
                .map_or_else(|e| e.to_string(), |t| format!("{}{}", t.origin, t.path))
        };
        assert_eq!(join("https://b.test/y"), "https://b.test/y");
        assert_eq!(join("HTTP://b.test/y"), "http://b.test/y");
        assert_eq!(join("//c.test/z"), "https://c.test/z");
        assert_eq!(join("/root?q"), "https://a.test/root?q");
        assert_eq!(join("?y=2"), "https://a.test/dir/page?y=2");
        assert_eq!(join("other"), "https://a.test/dir/other");
        assert_eq!(join("sub/other#f"), "https://a.test/dir/sub/other");
        assert_eq!(join(""), "https://a.test/dir/page?x=1");
        assert_eq!(join("https://127.0.0.1:9/"), "https://127.0.0.1:9/");
        assert!(join("ftp://x.test/").starts_with("ZN-G802"));
        assert!(join("https://u:p@x.test/").starts_with("ZN-G801"));
    }

    #[test]
    fn scheme_detection() {
        assert!(is_scheme("https"));
        assert!(is_scheme("a+b-c.d"));
        assert!(!is_scheme(""));
        assert!(!is_scheme("1abc"));
        assert!(!is_scheme("a/b"));
    }

    #[test]
    fn debug_hides_the_path_and_query() {
        let debug = format!(
            "{:?}",
            parse("https://a.test:8443/reset/canary-p?token=canary-q")
        );
        assert_eq!(debug, r#"Target { origin: "https://a.test:8443", .. }"#);
    }

    // ── stored secrets | decisions 7.6 slice 2 ──

    /// The same spelling zn-secret's `Origin::parse` gives (its `origins_are_canonical`), for the
    /// https cases: lower case, no trailing dot, the port always written, addresses as Rust prints
    /// them. zn-secret's `tests/attach.rs` runs one list through both.
    #[test]
    fn canonical_origins_match_the_secret_store() {
        let cases = [
            ("https://API.Example.COM", "https://api.example.com:443"),
            ("HTTPS://api.example.com/", "https://api.example.com:443"),
            (
                "https://api.example.com.:8443/x",
                "https://api.example.com:8443",
            ),
            ("https://api.example.com:443", "https://api.example.com:443"),
            ("https://192.0.2.10", "https://192.0.2.10:443"),
            ("https://[2001:DB8::0:1]:444", "https://[2001:db8::1]:444"),
            ("https://[2001:db8::1]", "https://[2001:db8::1]:443"),
            (
                "https://xn--bcher-kva.example",
                "https://xn--bcher-kva.example:443",
            ),
            ("http://127.0.0.1/", "http://127.0.0.1:80"),
        ];
        for (given, want) in cases {
            assert_eq!(parse(given).origin.canonical(), want, "{given}");
        }
    }
}
