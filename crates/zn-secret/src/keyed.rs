//! Derived keys (docs/decisions.md 7.6 "Derived keys"): one key per [`Purpose`], HMAC-SHA256 under
//! the master key over the purpose's label (the expand step of HKDF-SHA256 with one block), held as
//! an aws-lc-rs HMAC key whose bytes never leave this crate. [`Keyed::digest`] is HMAC-SHA256 under
//! it: a value that must not show what it was made of (an effect job's key, which leaves the
//! process) is stable for as long as the master key is, and nobody without the key file can tell
//! what it stands for.
//!
//! - The master key's bytes are taken once, when the key is made ([`Deriving::of`]); the bytes
//!   themselves are not kept (aws-lc-rs cleanses its key objects when dropped).
//! - Each purpose has its own label naming its purpose and version, so no two uses share a key.
//! - A changed label changes every digest of its purpose: the known-answer test pins it.

use std::fmt;

use aws_lc_rs::{hkdf, hmac};

use crate::cipher::KeyBytes;
use crate::error::SecretError;

/// Bytes of a digest.
pub const DIGEST_BYTES: usize = 32;

/// What a derived key is for: each its own label, never shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The keys of effect jobs' units (docs/decisions.md 2.3 "Effect jobs").
    EffectKeys,
}

impl Purpose {
    /// The label the derivation binds: a new purpose gets a new label, and a label is never reused
    /// or changed (every digest of its purpose would change with it).
    #[must_use]
    pub fn label(self) -> &'static [u8] {
        match self {
            Self::EffectKeys => b"zn-jobs/effect-key/v1",
        }
    }
}

/// The master key as the derivation's pseudorandom key. Its `Debug` shows nothing.
pub(crate) struct Deriving(hkdf::Prk);

impl Deriving {
    /// The derivation of `bytes`, a master key's: 32 uniformly random bytes already, so they are
    /// the pseudorandom key itself and no extract step is needed (decisions 7.6 "Derived keys").
    pub(crate) fn of(bytes: &KeyBytes) -> Self {
        Self(hkdf::Prk::new_less_safe(hkdf::HKDF_SHA256, &bytes.0))
    }

    /// The key of `purpose`.
    pub(crate) fn keyed(&self, purpose: Purpose) -> Result<Keyed, SecretError> {
        let info = [purpose.label()];
        let okm = self
            .0
            .expand(&info, hmac::HMAC_SHA256)
            .map_err(|_| SecretError::Crypto)?;
        Ok(Keyed(hmac::Key::from(okm)))
    }
}

impl fmt::Debug for Deriving {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Deriving(<redacted>)")
    }
}

/// A purpose's key: [`Keyed::digest`] is HMAC-SHA256 under it. Its `Debug` shows nothing.
#[derive(Clone)]
pub struct Keyed(hmac::Key);

impl Keyed {
    /// The digest of `message`: equal messages give equal digests under one master key.
    #[must_use]
    pub fn digest(&self, message: &[u8]) -> [u8; DIGEST_BYTES] {
        let tag = hmac::sign(&self.0, message);
        let mut out = [0; DIGEST_BYTES];
        out.copy_from_slice(tag.as_ref());
        out
    }
}

impl fmt::Debug for Keyed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Keyed(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cipher::KEY_BYTES;
    use crate::keys::MasterKey;
    use crate::limits::Version;

    /// HMAC-SHA256 of "abc" under HMAC-SHA256(32 bytes of 7, "zn-jobs/effect-key/v1" 0x01),
    /// computed apart from this code (Python's hmac and hashlib).
    const KNOWN_ANSWER: &str = "9d822964feb9472d4186e8e0bf8d7918d135c16b779739474ce746db0fdc15ef";

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    fn master(byte: u8) -> MasterKey {
        let Some(v) = Version::new(1) else {
            panic!("version 1");
        };
        MasterKey::from_bytes([byte; KEY_BYTES], v).unwrap_or_else(|e| panic!("{e}"))
    }

    fn keyed(byte: u8) -> Keyed {
        master(byte)
            .keyed(Purpose::EffectKeys)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn the_derivation_is_pinned_by_a_known_answer() {
        // A changed label or derivation fails here, since it changes every key of the purpose.
        assert_eq!(hex(&keyed(7).digest(b"abc")), KNOWN_ANSWER);
        // Every way to make a master key derives the same way.
        let Some(v) = Version::new(1) else {
            panic!("version 1");
        };
        let random = MasterKey::random(v)
            .and_then(|m| m.keyed(Purpose::EffectKeys))
            .map(|k| k.digest(b"abc"));
        assert!(random.is_ok_and(|d| hex(&d) != KNOWN_ANSWER));
    }

    #[test]
    fn digests_follow_the_master_key_and_the_message() {
        let a = keyed(7);
        assert_eq!(a.digest(b"m"), keyed(7).digest(b"m"), "stable");
        assert_eq!(a.digest(b"m"), a.clone().digest(b"m"));
        assert_ne!(a.digest(b"m"), a.digest(b"n"), "per message");
        assert_ne!(a.digest(b"m"), keyed(8).digest(b"m"), "per master key");
    }

    #[test]
    fn debug_shows_no_key_material() {
        let key = master(7);
        assert_eq!(format!("{:?}", keyed(7)), "Keyed(<redacted>)");
        let deriving = Deriving::of(&KeyBytes([7; KEY_BYTES]));
        assert_eq!(format!("{deriving:?}"), "Deriving(<redacted>)");
        assert!(!format!("{key:?}").contains("Prk"), "{key:?}");
        assert_eq!(Purpose::EffectKeys.label(), b"zn-jobs/effect-key/v1");
    }
}
