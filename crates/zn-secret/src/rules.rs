//! What a secret is made of, checked and in canonical form (docs/decisions.md 7.6 "Binding",
//! "Origins", "Who may use a secret"): its name, its origins and its uses. The canonical forms are
//! what the associated data binds, so the same list always seals the same way and an edit made in
//! the database without the key never opens.
//!
//! - **Name:** 1 to `ZN_SECRET_NAME_BYTES` bytes of `a-z`, `0-9`, `_`, `.`, `-`, starting with a
//!   letter or digit.
//! - **Origin:** `scheme://host[:port]` (one trailing `/` allowed, nothing else after the host):
//!   `https` for HTTP (tenant calls are `https` only, docs/decisions.md 7.2), `smtp`, `smtps`,
//!   `imap` or `imaps` for mail. The canonical form is lowercase with the port always written
//!   (`https://api.example.com:443`); an IP address is written as Rust prints it, IPv6 in brackets.
//! - **Use:** 1 to 128 bytes of `a-z`, `0-9`, `_`, `.`, `:`, `-`: a module name or a call kind.
//! - Both lists are sorted and deduplicated, hold at least one entry and at most their setting.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::error::SecretError;
use crate::limits::Limits;

/// The longest use.
pub const USE_BYTES_MAX: usize = 128;
/// The longest host (RFC 1035).
const HOST_BYTES_MAX: usize = 253;

/// A checked secret name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(String);

impl Name {
    /// `text` as a name of at most `limits.name_bytes` bytes.
    ///
    /// # Errors
    /// `ZN-G850`.
    pub fn new(text: &str, limits: &Limits) -> Result<Self, SecretError> {
        let bad = |reason: String| Err(SecretError::Name { reason });
        if text.is_empty() {
            return bad("is empty".to_owned());
        }
        if text.len() > limits.name_bytes {
            return bad(format!(
                "is {} bytes; at most {} (ZN_SECRET_NAME_BYTES)",
                text.len(),
                limits.name_bytes
            ));
        }
        let allowed =
            |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-');
        let first_ok = text
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if !first_ok || !text.bytes().all(allowed) {
            return bad(
                "must start with a-z or 0-9 and hold only a-z, 0-9, '_', '.' and '-'".to_owned(),
            );
        }
        Ok(Self(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A stored name as it is (it was checked when it was set; the binding decides the rest).
    pub(crate) fn stored(name: String) -> Self {
        Self(name)
    }
}

/// The schemes a secret may travel over, with their default ports.
const SCHEMES: [(&str, u16); 5] = [
    ("https", 443),
    ("smtp", 25),
    ("smtps", 465),
    ("imap", 143),
    ("imaps", 993),
];

/// One origin in canonical form: `scheme://host:port`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Origin(String);

impl Origin {
    /// `text` as an origin.
    ///
    /// # Errors
    /// `ZN-G851` naming what is wrong (never echoing more than the scheme).
    pub fn parse(text: &str) -> Result<Self, SecretError> {
        let bad = |reason: &str| {
            Err(SecretError::Origin {
                reason: reason.to_owned(),
            })
        };
        let Some((scheme, rest)) = text.split_once("://") else {
            return bad("is not scheme://host[:port]");
        };
        let scheme = scheme.to_ascii_lowercase();
        let Some(&(scheme, default_port)) = SCHEMES.iter().find(|(s, _)| *s == scheme) else {
            return bad(
                "has a scheme a secret may not travel over: use https, smtp, smtps, imap or imaps",
            );
        };
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        if authority.is_empty() {
            return bad("has no host");
        }
        if authority.contains(['/', '?', '#', '@', '\\'])
            || authority.bytes().any(|b| b.is_ascii_control() || b == b' ')
        {
            return bad("is more than scheme://host[:port]: no user, path, query or fragment");
        }
        let (host, port) = split_port(authority)?;
        let port = match port {
            None => default_port,
            Some(p) => match p.parse::<u16>() {
                Ok(n) if n > 0 && p.bytes().all(|b| b.is_ascii_digit()) => n,
                _ => return bad("has a port that is not 1 to 65535"),
            },
        };
        let host = canonical_host(host)?;
        Ok(Self(format!("{scheme}://{host}:{port}")))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The host and the port text of `authority` (`[v6]:port`, `host:port`, `host`).
fn split_port(authority: &str) -> Result<(&str, Option<&str>), SecretError> {
    let bad = || SecretError::Origin {
        reason: "has a malformed host or port".to_owned(),
    };
    if authority.starts_with('[') {
        let end = authority.find(']').ok_or_else(bad)?;
        let (host, after) = authority.split_at(end + 1);
        return match after {
            "" => Ok((host, None)),
            _ => after
                .strip_prefix(':')
                .map(|p| (host, Some(p)))
                .ok_or_else(bad),
        };
    }
    match authority.split_once(':') {
        Some((h, p)) if !p.contains(':') => Ok((h, Some(p))),
        Some(_) => Err(bad()),
        None => Ok((authority, None)),
    }
}

/// `host` lowercase without a trailing dot; an IP address as Rust prints it (IPv6 in brackets).
fn canonical_host(host: &str) -> Result<String, SecretError> {
    let bad = |reason: &str| SecretError::Origin {
        reason: reason.to_owned(),
    };
    if let Some(inside) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        let ip: Ipv6Addr = inside
            .parse()
            .map_err(|_| bad("has an invalid IPv6 address"))?;
        return Ok(format!("[{ip}]"));
    }
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    if host.is_empty() || host.len() > HOST_BYTES_MAX {
        return Err(bad("has an empty or too long host"));
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        let ip: Ipv4Addr = host
            .parse()
            .map_err(|_| bad("has an invalid IPv4 address"))?;
        return Ok(ip.to_string());
    }
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if !host.split('.').all(label_ok) {
        return Err(bad(
            "has a host that is not a DNS name (letters, digits and '-' per label; an \
             internationalised name in its xn-- form)",
        ));
    }
    Ok(host)
}

/// A secret's origins: canonical, sorted, deduplicated, 1 to `ZN_SECRET_ORIGINS`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origins(Vec<Origin>);

impl Origins {
    /// `items` checked and in canonical form.
    ///
    /// # Errors
    /// `ZN-G851` for an invalid origin, `ZN-G852` for none or too many (counted after
    /// deduplication).
    pub fn new<S: AsRef<str>>(items: &[S], limits: &Limits) -> Result<Self, SecretError> {
        let mut out = items
            .iter()
            .map(|i| Origin::parse(i.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        out.sort();
        out.dedup();
        if out.is_empty() || out.len() > limits.origins {
            return Err(SecretError::Origins {
                count: out.len(),
                max: limits.origins,
            });
        }
        Ok(Self(out))
    }

    /// The canonical strings, in order.
    #[must_use]
    pub fn as_strings(&self) -> Vec<String> {
        self.0.iter().map(|o| o.0.clone()).collect()
    }

    /// Whether `origin` (canonical) is one of them.
    #[must_use]
    pub fn contains(&self, origin: &Origin) -> bool {
        self.0.binary_search(origin).is_ok()
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = &str> {
        self.0.iter().map(Origin::as_str)
    }

    /// The stored list as it is, without the limits (a stored secret was checked when it was set;
    /// the binding decides whether it is intact).
    pub(crate) fn stored(items: Vec<String>) -> Self {
        Self(items.into_iter().map(Origin).collect())
    }
}

/// A secret's uses: sorted, deduplicated, 1 to `ZN_SECRET_USES`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Uses(Vec<String>);

impl Uses {
    /// `items` checked, sorted and deduplicated.
    ///
    /// # Errors
    /// `ZN-G853` for an invalid use, `ZN-G854` for none or too many.
    pub fn new<S: AsRef<str>>(items: &[S], limits: &Limits) -> Result<Self, SecretError> {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let item = item.as_ref();
            let allowed = |b: u8| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'_' | b'.' | b':' | b'-')
            };
            if item.is_empty() || item.len() > USE_BYTES_MAX || !item.bytes().all(allowed) {
                return Err(SecretError::Use {
                    reason: format!(
                        "is 1 to {USE_BYTES_MAX} bytes of a-z, 0-9, '_', '.', ':' and '-' (a module \
                         name or a call kind)"
                    ),
                });
            }
            out.push(item.to_owned());
        }
        out.sort();
        out.dedup();
        if out.is_empty() || out.len() > limits.uses {
            return Err(SecretError::Uses {
                count: out.len(),
                max: limits.uses,
            });
        }
        Ok(Self(out))
    }

    /// The uses, in order.
    #[must_use]
    pub fn as_strings(&self) -> Vec<String> {
        self.0.clone()
    }

    /// Whether `item` is one of them.
    #[must_use]
    pub fn contains(&self, item: &str) -> bool {
        self.0.binary_search_by(|u| u.as_str().cmp(item)).is_ok()
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// The stored list as it is (see [`Origins::stored`]).
    pub(crate) fn stored(items: Vec<String>) -> Self {
        Self(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Limits = Limits::DEFAULT;

    fn origin(text: &str) -> Result<String, SecretError> {
        Origin::parse(text).map(|o| o.0)
    }

    #[test]
    fn origins_are_canonical() -> Result<(), SecretError> {
        let cases = [
            ("https://API.Example.COM", "https://api.example.com:443"),
            ("HTTPS://api.example.com/", "https://api.example.com:443"),
            (
                "https://api.example.com.:8443",
                "https://api.example.com:8443",
            ),
            ("smtp://mail.example.com", "smtp://mail.example.com:25"),
            ("smtps://mail.example.com", "smtps://mail.example.com:465"),
            ("imap://mail.example.com", "imap://mail.example.com:143"),
            (
                "imaps://mail.example.com:993",
                "imaps://mail.example.com:993",
            ),
            ("https://192.0.2.10", "https://192.0.2.10:443"),
            ("https://[2001:DB8::0:1]:444", "https://[2001:db8::1]:444"),
            ("https://[2001:db8::1]", "https://[2001:db8::1]:443"),
            (
                "https://xn--bcher-kva.example",
                "https://xn--bcher-kva.example:443",
            ),
        ];
        for (given, want) in cases {
            assert_eq!(origin(given)?, want, "{given}");
        }
        Ok(())
    }

    #[test]
    fn anything_more_or_less_than_an_origin_is_refused() {
        let bad = [
            "api.example.com",
            "http://api.example.com",
            "ftp://api.example.com",
            "https://",
            "https:///",
            "https://api.example.com/path",
            "https://api.example.com?q=1",
            "https://api.example.com#f",
            "https://user@api.example.com",
            "https://api.example.com:0",
            "https://api.example.com:65536",
            "https://api.example.com:+1",
            "https://api.example.com:",
            "https://api.example.com:1:2",
            "https://api example.com",
            "https://-api.example.com",
            "https://api..example.com",
            "https://bücher.example",
            "https://999.1.1.1",
            "https://[::g]",
            "https://[::1",
            "https://[::1]x",
            "https://a\\b",
            &format!("https://{}.com", "a".repeat(254)),
            &format!("https://{}.com", "a".repeat(64)),
        ];
        for text in bad {
            match Origin::parse(text) {
                Err(e) => assert_eq!(e.code(), "ZN-G851", "{text}"),
                Ok(o) => panic!("{text} gave {o:?}"),
            }
        }
    }

    #[test]
    fn origin_lists_are_sorted_deduplicated_and_bounded() -> Result<(), SecretError> {
        let o = Origins::new(
            &[
                "https://b.example",
                "https://A.example",
                "https://a.example:443",
            ],
            &L,
        )?;
        assert_eq!(
            o.as_strings(),
            ["https://a.example:443", "https://b.example:443"]
        );
        assert!(o.contains(&Origin::parse("https://b.example/")?));
        assert!(!o.contains(&Origin::parse("https://c.example")?));
        assert_eq!(o.iter().len(), 2);
        let none: [&str; 0] = [];
        assert_eq!(
            Origins::new(&none, &L).err(),
            Some(SecretError::Origins { count: 0, max: 16 })
        );
        let at: Vec<String> = (0..16).map(|i| format!("https://h{i}.example")).collect();
        assert_eq!(Origins::new(&at, &L)?.as_strings().len(), 16);
        let over: Vec<String> = (0..17).map(|i| format!("https://h{i}.example")).collect();
        assert_eq!(
            Origins::new(&over, &L).err(),
            Some(SecretError::Origins { count: 17, max: 16 })
        );
        // Duplicates count once.
        let mut dup = at.clone();
        dup.push("https://h0.example:443".into());
        assert!(Origins::new(&dup, &L).is_ok());
        Ok(())
    }

    #[test]
    fn uses_are_sorted_deduplicated_and_bounded() -> Result<(), SecretError> {
        let u = Uses::new(&["zn.call", "contacts", "contacts"], &L)?;
        assert_eq!(u.as_strings(), ["contacts", "zn.call"]);
        assert!(u.contains("zn.call"));
        assert!(!u.contains("billing"));
        assert_eq!(u.iter().len(), 2);
        for bad in ["", "Contacts", "a b", "a/b", &"a".repeat(129)] {
            assert_eq!(
                Uses::new(&[bad], &L).err().map(|e| e.code()),
                Some("ZN-G853"),
                "{bad:?}"
            );
        }
        assert!(Uses::new(&["a".repeat(128)], &L).is_ok());
        let at: Vec<String> = (0..64).map(|i| format!("m{i}")).collect();
        assert!(Uses::new(&at, &L).is_ok());
        let over: Vec<String> = (0..65).map(|i| format!("m{i}")).collect();
        assert_eq!(
            Uses::new(&over, &L).err(),
            Some(SecretError::Uses { count: 65, max: 64 })
        );
        let none: [&str; 0] = [];
        assert_eq!(
            Uses::new(&none, &L).err(),
            Some(SecretError::Uses { count: 0, max: 64 })
        );
        Ok(())
    }

    #[test]
    fn names_are_checked_at_the_limit() -> Result<(), SecretError> {
        assert_eq!(Name::new("api-token.v2_x", &L)?.as_str(), "api-token.v2_x");
        assert!(Name::new("9lives", &L).is_ok());
        assert!(Name::new(&"a".repeat(128), &L).is_ok());
        for bad in [
            "",
            "Api",
            "-x",
            ".x",
            "_x",
            "a b",
            "a/b",
            "ä",
            &"a".repeat(129),
        ] {
            assert_eq!(
                Name::new(bad, &L).err().map(|e| e.code()),
                Some("ZN-G850"),
                "{bad:?}"
            );
        }
        let small = Limits { name_bytes: 3, ..L };
        assert!(Name::new("abc", &small).is_ok());
        assert!(Name::new("abcd", &small).is_err());
        Ok(())
    }
}
