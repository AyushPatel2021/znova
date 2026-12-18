//! Stored secrets on the wire (docs/decisions.md 7.6 "Opening", 7.2 "Headers"): a header value made
//! from a tenant secret and a template such as `Bearer {{secret}}`, opened only here, right before
//! the hop's connection, once the hop holds its slots.
//!
//! - [`Secret`] is what egress sees of a stored secret: its name, whether an origin is one of its
//!   bound origins, and the open. zn-secret implements it over a fetched, still sealed row, so the
//!   plaintext exists only between the open and the hop's request.
//! - Every hop checks every secret header against the hop's origin before anything is opened or a
//!   connection made: the first hop off the bound origins is `ZN-G870`, a redirect off them (another
//!   host, port or scheme, a downgrade to `http` included) is `ZN-G871`. A redirect to another bound
//!   origin keeps the secret.
//! - The open's own refusals: the secret's uses do not list the call (`ZN-G872`), no usable master
//!   key (`ZN-G873`), a sealed value that does not open (`ZN-G874`). A value that cannot travel in a
//!   header is `ZN-G876`; a bad template `ZN-G875`.
//! - [`SecretStats`]: opens and refusals by reason (rule 20); never a name, origin or value.
//!
//! The opened bytes live in an [`Opened`] and the one buffer the header is assembled in, both wiped
//! when dropped; hyper's header value and the TLS buffers keep a copy we cannot wipe (best effort,
//! docs/decisions.md 7.6 "Memory").

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::EgressError;

/// The placeholder a template holds exactly once.
pub const PLACEHOLDER: &str = "{{secret}}";

/// A stored secret as egress sees it: opened only right before a hop's connection, and only for an
/// origin it allows.
pub trait Secret: Send + Sync {
    /// The secret's name (not secret itself: it names the secret in errors).
    fn name(&self) -> &str;

    /// Whether `origin` is one of the secret's bound origins. `origin` is canonical:
    /// `scheme://host:port`, lower case, the port always written, an IPv6 address in brackets.
    fn allows(&self, origin: &str) -> bool;

    /// The value, for one request.
    ///
    /// # Errors
    /// Why it is not opened ([`Refused`]).
    fn open(&self) -> Result<Opened, Refused>;
}

/// Why a [`Secret`] did not open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The secret's uses do not list the module or call kind that names it.
    Use,
    /// No usable master key; the code says why (`ZN-G840` none, `ZN-G846` a wrong one).
    Key(&'static str),
    /// The sealed value did not open (moved, or its origins or uses edited without the key); the
    /// code is the secret store's.
    Sealed(&'static str),
}

/// An opened value, wiped when dropped. Its `Debug` shows its length only.
pub struct Opened(Vec<u8>);

impl Opened {
    /// Takes `bytes` over; they are wiped when this is dropped.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        wipe_vec(&mut self.0);
    }
}

impl fmt::Debug for Opened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Opened(<{} bytes redacted>)", self.0.len())
    }
}

/// Zeroes the whole allocation of `bytes`, also what a shorter length left behind.
fn wipe_vec(bytes: &mut Vec<u8>) {
    let len = bytes.len();
    bytes.resize(bytes.capacity(), 0);
    bytes.fill(0);
    std::hint::black_box(&*bytes);
    bytes.truncate(len);
}

/// A secret reference with its template: what [`crate::HeaderValue::secret`] holds.
#[derive(Clone)]
pub(crate) struct SecretValue {
    secret: Arc<dyn Secret>,
    prefix: String,
    suffix: String,
}

impl PartialEq for SecretValue {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.secret), Arc::as_ptr(&other.secret))
            && self.prefix == other.prefix
            && self.suffix == other.suffix
    }
}

impl Eq for SecretValue {}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<secret {}>", self.secret.name())
    }
}

/// Text a header value may carry around the placeholder: visible ASCII, space and tab.
fn header_text(text: &str) -> bool {
    text.bytes()
        .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
}

impl SecretValue {
    /// `secret` in `template`, which holds [`PLACEHOLDER`] exactly once in header text.
    pub(crate) fn new(secret: Arc<dyn Secret>, template: &str) -> Result<Self, EgressError> {
        let Some((prefix, suffix)) = template.split_once(PLACEHOLDER) else {
            return Err(EgressError::SecretTemplate);
        };
        if suffix.contains(PLACEHOLDER) || !header_text(prefix) || !header_text(suffix) {
            return Err(EgressError::SecretTemplate);
        }
        Ok(Self {
            secret,
            prefix: prefix.to_owned(),
            suffix: suffix.to_owned(),
        })
    }

    pub(crate) fn name(&self) -> &str {
        self.secret.name()
    }

    pub(crate) fn allows(&self, origin: &str) -> bool {
        self.secret.allows(origin)
    }

    /// The wire value for a hop to `origin` (canonical): refused off the bound origins, else
    /// opened, assembled in a buffer wiped right after, and marked sensitive.
    pub(crate) fn wire(&self, origin: &str) -> Result<hyper::header::HeaderValue, EgressError> {
        let name = || self.secret.name().to_owned();
        if !self.secret.allows(origin) {
            return Err(EgressError::SecretOffOrigin {
                name: name(),
                origin: origin.to_owned(),
            });
        }
        let opened = self.secret.open().map_err(|refused| match refused {
            Refused::Use => EgressError::SecretUse { name: name() },
            Refused::Key(cause) => EgressError::SecretKey {
                name: name(),
                cause,
            },
            Refused::Sealed(cause) => EgressError::SecretSealed {
                name: name(),
                cause,
            },
        })?;
        let mut buf = Vec::with_capacity(self.prefix.len() + opened.len() + self.suffix.len());
        buf.extend_from_slice(self.prefix.as_bytes());
        buf.extend_from_slice(&opened.0);
        buf.extend_from_slice(self.suffix.as_bytes());
        drop(opened);
        let wire = hyper::header::HeaderValue::from_bytes(&buf);
        wipe_vec(&mut buf);
        let mut wire = wire.map_err(|_| EgressError::SecretValue { name: name() })?;
        wire.set_sensitive(true);
        Ok(wire)
    }
}

/// Opens and refusals of stored secrets (rule 20), by reason. Counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SecretStats {
    /// Secrets opened onto a request.
    pub opened: u64,
    /// `ZN-G870`: a hop to an origin outside the secret's.
    pub off_origin: u64,
    /// `ZN-G871`: a redirect off the secret's origins.
    pub off_redirect: u64,
    /// `ZN-G872`: a call outside the secret's uses.
    pub uses: u64,
    /// `ZN-G873`: no usable master key.
    pub key: u64,
    /// `ZN-G874`: a sealed value that did not open.
    pub sealed: u64,
    /// `ZN-G876`: a value that cannot travel in a header.
    pub value: u64,
}

/// The counters behind [`SecretStats`].
#[derive(Debug, Default)]
pub(crate) struct SecretMeter {
    opened: AtomicU64,
    off_origin: AtomicU64,
    off_redirect: AtomicU64,
    uses: AtomicU64,
    key: AtomicU64,
    sealed: AtomicU64,
    value: AtomicU64,
}

impl SecretMeter {
    pub(crate) fn opened(&self, n: u64) {
        if n > 0 {
            self.opened.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Counts `error` when it is a secret's refusal.
    pub(crate) fn refused(&self, error: &EgressError) {
        let counter = match error {
            EgressError::SecretOffOrigin { .. } => &self.off_origin,
            EgressError::SecretOffRedirect { .. } => &self.off_redirect,
            EgressError::SecretUse { .. } => &self.uses,
            EgressError::SecretKey { .. } => &self.key,
            EgressError::SecretSealed { .. } => &self.sealed,
            EgressError::SecretValue { .. } => &self.value,
            _ => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn stats(&self) -> SecretStats {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        SecretStats {
            opened: get(&self.opened),
            off_origin: get(&self.off_origin),
            off_redirect: get(&self.off_redirect),
            uses: get(&self.uses),
            key: get(&self.key),
            sealed: get(&self.sealed),
            value: get(&self.value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed {
        allowed: &'static str,
        value: Result<&'static [u8], Refused>,
    }

    impl Secret for Fixed {
        fn name(&self) -> &'static str {
            "billing-api"
        }
        fn allows(&self, origin: &str) -> bool {
            origin == self.allowed
        }
        fn open(&self) -> Result<Opened, Refused> {
            self.value.map(|v| Opened::new(v.to_vec()))
        }
    }

    fn value(v: Result<&'static [u8], Refused>, template: &str) -> SecretValue {
        let secret = Arc::new(Fixed {
            allowed: "https://a.test:443",
            value: v,
        });
        let Ok(s) = SecretValue::new(secret, template) else {
            panic!("a valid template");
        };
        s
    }

    #[test]
    fn templates_hold_the_placeholder_once_in_header_text() {
        let secret: Arc<dyn Secret> = Arc::new(Fixed {
            allowed: "",
            value: Ok(b"x"),
        });
        for bad in [
            "Bearer",
            "{{secret}}{{secret}}",
            "a\r\n{{secret}}",
            "{{secret}}\u{7f}",
            "é {{secret}}",
        ] {
            let e = SecretValue::new(secret.clone(), bad).err();
            assert_eq!(e, Some(EgressError::SecretTemplate), "{bad:?}");
        }
        for good in ["{{secret}}", "Bearer {{secret}}", "k={{secret}};\tv=1"] {
            assert!(SecretValue::new(secret.clone(), good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn the_wire_value_is_assembled_sensitive_and_only_for_a_bound_origin() {
        let v = value(Ok(b"canary-s"), "Bearer {{secret}}!");
        let Ok(wire) = v.wire("https://a.test:443") else {
            panic!("opened for its origin");
        };
        assert_eq!(wire.as_bytes(), b"Bearer canary-s!");
        assert!(wire.is_sensitive());
        assert!(!format!("{wire:?}").contains("canary-s"));
        assert_eq!(
            v.wire("https://b.test:443").err(),
            Some(EgressError::SecretOffOrigin {
                name: "billing-api".to_owned(),
                origin: "https://b.test:443".to_owned(),
            })
        );
        assert_eq!(format!("{v:?}"), "<secret billing-api>");
        assert_eq!(v.name(), "billing-api");
        assert!(v.allows("https://a.test:443"));
    }

    #[test]
    fn each_refusal_of_the_open_has_its_code() {
        let o = "https://a.test:443";
        let cases = [
            (Err(Refused::Use), "ZN-G872"),
            (Err(Refused::Key("ZN-G846")), "ZN-G873"),
            (Err(Refused::Sealed("ZN-G848")), "ZN-G874"),
            (Ok(b"line\r\nx: y".as_slice()), "ZN-G876"),
            (Ok(b"nul\0".as_slice()), "ZN-G876"),
        ];
        let meter = SecretMeter::default();
        for (v, code) in cases {
            let e = value(v, "{{secret}}").wire(o).err();
            assert_eq!(e.as_ref().map(EgressError::code), Some(code));
            let text = e.as_ref().map_or_else(String::new, ToString::to_string);
            assert!(!text.contains("line") && !text.contains("nul"), "{text}");
            if let Some(e) = &e {
                meter.refused(e);
            }
        }
        meter.refused(&EgressError::SecretOffOrigin {
            name: "n".to_owned(),
            origin: o.to_owned(),
        });
        meter.refused(&EgressError::SecretOffRedirect {
            name: "n".to_owned(),
            origin: o.to_owned(),
        });
        meter.refused(&EgressError::Unreachable);
        meter.opened(0);
        meter.opened(3);
        assert_eq!(
            meter.stats(),
            SecretStats {
                opened: 3,
                off_origin: 1,
                off_redirect: 1,
                uses: 1,
                key: 1,
                sealed: 1,
                value: 2,
            }
        );
    }

    #[test]
    fn opened_values_are_redacted_and_wiped() {
        let o = Opened::new(b"canary-o".to_vec());
        assert_eq!(format!("{o:?}"), "Opened(<8 bytes redacted>)");
        assert_eq!((o.len(), o.is_empty()), (8, false));
        let mut v = Vec::with_capacity(16);
        v.extend_from_slice(b"canary");
        wipe_vec(&mut v);
        assert_eq!(v, [0; 6]);
        assert!(Opened::new(Vec::new()).is_empty());
    }

    #[test]
    fn equality_is_by_reference_and_template() {
        let secret: Arc<dyn Secret> = Arc::new(Fixed {
            allowed: "",
            value: Ok(b"x"),
        });
        let other: Arc<dyn Secret> = Arc::new(Fixed {
            allowed: "",
            value: Ok(b"x"),
        });
        let a = SecretValue::new(secret.clone(), "A {{secret}}").ok();
        let b = SecretValue::new(secret.clone(), "A {{secret}}").ok();
        let c = SecretValue::new(secret, "B {{secret}}").ok();
        let d = SecretValue::new(other, "A {{secret}}").ok();
        assert!(a.is_some());
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }
}
