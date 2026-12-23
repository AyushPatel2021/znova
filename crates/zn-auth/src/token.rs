//! Session tokens and the session cookie.
//!
//! A token is 32 bytes from the operating system's random source, sent base64url without padding (43
//! characters). Only its SHA-256, as 64 lowercase hex digits, is stored, so a database leak yields no
//! usable session. The cookie is `__Host-zn_session` with `Path=/; Secure; HttpOnly; SameSite=Lax`:
//! the `__Host-` prefix makes browsers refuse it without `Secure`, with a `Domain` or another path, so
//! one tenant's subdomain cannot set or shadow another's.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::error::AuthError;

/// Name of the session cookie.
pub const COOKIE: &str = "__Host-zn_session";

/// Random bytes in a token.
const TOKEN_BYTES: usize = 32;
/// Characters of an encoded token.
pub(crate) const TOKEN_CHARS: usize = 43;

/// A new session token: the value for the cookie and the hash to store.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    pub value: String,
    pub sha256: String,
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Token")
            .field("sha256", &self.sha256)
            .finish_non_exhaustive()
    }
}

impl Token {
    /// # Errors
    /// `ZN-A516` when the random source fails.
    pub fn generate() -> Result<Self, AuthError> {
        let mut bytes = [0_u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| AuthError::Random)?;
        let value = URL_SAFE_NO_PAD.encode(bytes);
        let sha256 = sha256_hex(&value);
        Ok(Self { value, sha256 })
    }
}

/// SHA-256 of `text` as 64 lowercase hex digits.
#[must_use]
pub fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// Lowercase hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
            out
        })
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// The hash of a presented token, or `None` when it cannot be one this crate issued (wrong length
/// or alphabet), so garbage never reaches the database.
#[must_use]
pub fn presented(value: &str) -> Option<String> {
    let well_formed = value.len() == TOKEN_CHARS
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    well_formed.then(|| sha256_hex(value))
}

/// The value of the session cookie in a `Cookie` header (`a=1; b=2`), if present. When the name
/// appears more than once the first one wins, as browsers send the most specific first.
#[must_use]
pub fn from_cookie_header(header: &str) -> Option<&str> {
    header.split(';').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name.trim() == COOKIE).then(|| value.trim().trim_matches('"'))
    })
}

/// `Set-Cookie` value that stores `token` for `max_age_secs` seconds.
#[must_use]
pub fn set_cookie(token: &str, max_age_secs: u64) -> String {
    format!("{COOKIE}={token}; Path=/; Max-Age={max_age_secs}; Secure; HttpOnly; SameSite=Lax")
}

/// `Set-Cookie` value that removes the session cookie.
#[must_use]
pub fn clear_cookie() -> String {
    format!("{COOKIE}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Lax")
}

// ── Digests and random bytes for request keys (the server's `Idempotency-Key`) ──

/// SHA-256 of `parts`, each length-prefixed (8 bytes, big-endian) so no two lists of parts hash
/// alike by moving a byte across a boundary. sha2 stays behind this crate (deny.toml wrappers).
#[must_use]
pub fn sha256_parts(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_be_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// `N` bytes from the operating system's random source.
///
/// # Errors
/// `ZN-A516` when the random source fails.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], AuthError> {
    let mut bytes = [0_u8; N];
    getrandom::fill(&mut bytes).map_err(|_| AuthError::Random)?;
    Ok(bytes)
}

// ── One constant-time compare (docs/decisions.md 7.9 "One constant-time compare") ──

/// Whether `a` and `b` are equal, in time independent of where they differ: aws-lc-rs's
/// `verify_slices_are_equal`, never a compare of our own. Different lengths are unequal at once
/// (a length is never the secret part).
#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    aws_lc_rs::constant_time::verify_slices_are_equal(a, b).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_and_only_the_hash_is_kept() -> Result<(), AuthError> {
        let a = Token::generate()?;
        let b = Token::generate()?;
        assert_ne!(a.value, b.value);
        assert_eq!(a.value.len(), TOKEN_CHARS);
        assert_eq!(a.sha256.len(), 64);
        assert_eq!(presented(&a.value).as_deref(), Some(a.sha256.as_str()));
        let shown = format!("{a:?}");
        assert!(
            !shown.contains(&a.value) && shown.contains(&a.sha256),
            "{shown}"
        );
        Ok(())
    }

    #[test]
    fn sha256_matches_the_standard_vector() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn malformed_tokens_are_refused_before_hashing() {
        assert_eq!(presented(""), None);
        assert_eq!(presented(&"a".repeat(42)), None);
        assert_eq!(presented(&"a".repeat(44)), None);
        assert_eq!(presented(&format!("{}+", "a".repeat(42))), None);
        assert_eq!(presented(&format!("{}=", "a".repeat(42))), None);
        assert_eq!(presented(&format!("{}\u{e9}", "a".repeat(41))), None);
        assert!(presented(&format!("{}-_", "a".repeat(41))).is_some());
    }

    #[test]
    fn cookie_header_parsing() {
        let t = "A".repeat(43);
        assert_eq!(
            from_cookie_header(&format!("{COOKIE}={t}")),
            Some(t.as_str())
        );
        assert_eq!(
            from_cookie_header(&format!("theme=dark; {COOKIE}={t} ; x=1")),
            Some(t.as_str())
        );
        assert_eq!(
            from_cookie_header(&format!("{COOKIE}=\"{t}\"")),
            Some(t.as_str())
        );
        assert_eq!(
            from_cookie_header(&format!("{COOKIE}=first; {COOKIE}=second")),
            Some("first")
        );
        assert_eq!(from_cookie_header("zn_session=x; other"), None);
        assert_eq!(from_cookie_header(""), None);
    }

    #[test]
    fn cookie_attributes() {
        let set = set_cookie("tok", 3600);
        assert_eq!(
            set,
            "__Host-zn_session=tok; Path=/; Max-Age=3600; Secure; HttpOnly; SameSite=Lax"
        );
        let clear = clear_cookie();
        assert!(clear.starts_with("__Host-zn_session=;") && clear.contains("Max-Age=0"));
        assert!(clear.contains("Secure") && clear.contains("HttpOnly") && clear.contains("Path=/"));
    }

    #[test]
    fn parts_are_length_prefixed_and_random_bytes_differ() {
        let ab_c = sha256_parts(&[b"ab", b"c"]);
        assert_ne!(ab_c, sha256_parts(&[b"a", b"bc"]));
        assert_ne!(ab_c, sha256_parts(&[b"abc"]));
        assert_eq!(ab_c, sha256_parts(&[b"ab", b"c"]));
        assert_ne!(sha256_parts(&[]), sha256_parts(&[b""]));
        let (a, b) = (random_bytes::<16>(), random_bytes::<16>());
        assert!(matches!((a, b), (Ok(a), Ok(b)) if a != b));
    }

    #[test]
    fn ct_eq_is_equality() {
        let a = [7_u8; 32];
        assert!(ct_eq(&a, &a));
        assert!(ct_eq(&[], &[]));
        // One byte off at each position.
        for i in 0..a.len() {
            let mut b = a;
            if let Some(x) = b.get_mut(i) {
                *x ^= 1;
            }
            assert!(!ct_eq(&a, &b), "differs at {i}");
        }
        // Different lengths, a prefix included.
        assert!(!ct_eq(&a, a.get(..31).unwrap_or_default()));
        assert!(!ct_eq(&a, &[7_u8; 33]));
        assert!(!ct_eq(&[], &[0]));
    }
}
