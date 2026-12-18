//! The one cipher and its byte format (docs/decisions.md 7.6 "Format"): AES-256-GCM-SIV through
//! aws-lc-rs's `RandomizedNonceKey`, which draws the 96-bit nonce itself (nonce-misuse resistant).
//!
//! Every wrapped key and sealed value is `[algorithm id][nonce][ciphertext][tag]`; the id is
//! [`AES_256_GCM_SIV`] (1). A later algorithm gets its own id beside it, never in its place. The id
//! is bound too: it leads the associated data the cipher authenticates, so a value relabelled with
//! another id fails to open under that algorithm.
//!
//! Key bytes and opened values are wiped by hand ([`wipe`]) once used: the key objects themselves
//! are aws-lc-rs's, whose C context is cleansed when dropped. This is best effort (copies the
//! compiler or a caller makes cannot be reached); docs/decisions.md 7.6 "Memory" says so.

use std::fmt;

use aws_lc_rs::aead::{self, Aad, Nonce, RandomizedNonceKey};

use crate::error::SecretError;

/// The algorithm id of AES-256-GCM-SIV.
pub const AES_256_GCM_SIV: u8 = 1;
/// Bytes of a key: the master key and every data key.
pub const KEY_BYTES: usize = 32;
/// Bytes of a nonce.
pub const NONCE_BYTES: usize = 12;
/// Bytes of a tag.
pub const TAG_BYTES: usize = 16;
/// What the format adds to a plaintext: the id, the nonce and the tag.
pub const OVERHEAD: usize = 1 + NONCE_BYTES + TAG_BYTES;

/// Zeroes `bytes` in a way the optimizer keeps (`black_box` reads them afterwards). Best effort
/// without `unsafe` (CLAUDE.md rule 13): it wipes this buffer, not copies made before.
pub fn wipe(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(&*bytes);
}

/// Bytes of a key, wiped when dropped. Its `Debug` shows nothing of them.
pub(crate) struct KeyBytes(pub(crate) [u8; KEY_BYTES]);

impl KeyBytes {
    /// [`KEY_BYTES`] random bytes from aws-lc-rs.
    pub(crate) fn random() -> Result<Self, SecretError> {
        let mut bytes = Self([0; KEY_BYTES]);
        aws_lc_rs::rand::fill(&mut bytes.0).map_err(|_| SecretError::Crypto)?;
        Ok(bytes)
    }
}

impl Drop for KeyBytes {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

impl fmt::Debug for KeyBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyBytes(<redacted>)")
    }
}

/// An opened value or unwrapped key: its bytes are wiped when it is dropped, and its `Debug` shows
/// only their length.
pub struct Plain(Vec<u8>);

impl Plain {
    /// Takes `bytes` over; they are wiped when this is dropped.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The bytes, for the one use they are opened for.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// How many bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The bytes moved out without a copy, for a holder that wipes them in turn (egress's `Opened`).
    #[must_use]
    pub fn into_bytes(mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

impl Drop for Plain {
    fn drop(&mut self) {
        // The whole allocation, also what a shorter length left behind.
        let len = self.0.len();
        self.0.resize(self.0.capacity(), 0);
        wipe(&mut self.0);
        self.0.truncate(len);
    }
}

impl fmt::Debug for Plain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Plain(<{} bytes redacted>)", self.0.len())
    }
}

/// An AES-256-GCM-SIV key. Its `Debug` shows only the algorithm.
pub(crate) struct Key(RandomizedNonceKey);

impl Key {
    /// The key of `bytes`.
    pub(crate) fn new(bytes: &KeyBytes) -> Result<Self, SecretError> {
        RandomizedNonceKey::new(&aead::AES_256_GCM_SIV, &bytes.0)
            .map(Self)
            .map_err(|_| SecretError::Crypto)
    }

    /// `plain` sealed with `aad` bound: `[1][nonce][ciphertext][tag]`, in one allocation.
    pub(crate) fn seal(&self, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, SecretError> {
        let mut out = Vec::with_capacity(OVERHEAD + plain.len());
        out.push(AES_256_GCM_SIV);
        out.extend_from_slice(&[0; NONCE_BYTES]);
        out.extend_from_slice(plain);
        let body = out.get_mut(1 + NONCE_BYTES..).ok_or(SecretError::Crypto)?;
        let sealed = self
            .0
            .seal_in_place_separate_tag(Aad::from(bound(AES_256_GCM_SIV, aad)), body);
        let Ok((nonce, tag)) = sealed else {
            // The buffer held the plaintext: wiped before it is given back to the allocator.
            wipe(&mut out);
            return Err(SecretError::Crypto);
        };
        let nonce: &[u8; NONCE_BYTES] = nonce.as_ref();
        if let Some(slot) = out.get_mut(1..=NONCE_BYTES) {
            slot.copy_from_slice(nonce);
        }
        out.extend_from_slice(tag.as_ref());
        Ok(out)
    }

    /// The plaintext of `sealed` if it was sealed by this key with `aad`; `what` names it in errors.
    pub(crate) fn open(
        &self,
        aad: &[u8],
        sealed: &[u8],
        what: &'static str,
    ) -> Result<Plain, SecretError> {
        let Some((&id, rest)) = sealed.split_first() else {
            return Err(SecretError::Format { what });
        };
        if id != AES_256_GCM_SIV || rest.len() < NONCE_BYTES + TAG_BYTES {
            return Err(SecretError::Format { what });
        }
        let (nonce, body) = rest.split_at(NONCE_BYTES);
        let nonce =
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| SecretError::Format { what })?;
        let mut buf = Plain::new(body.to_vec());
        let len = self
            .0
            .open_in_place(nonce, Aad::from(bound(id, aad)), &mut buf.0)
            .map_err(|_| SecretError::Open { what })?
            .len();
        buf.0.truncate(len);
        Ok(buf)
    }
}

/// The associated data the cipher authenticates: the algorithm id, then `aad`.
fn bound(id: u8, aad: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + aad.len());
    out.push(id);
    out.extend_from_slice(aad);
    out
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(AES-256-GCM-SIV, <redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Result<Key, SecretError> {
        Key::new(&KeyBytes::random()?)
    }

    #[test]
    fn a_sealed_value_opens_with_its_key_and_binding_only() -> Result<(), SecretError> {
        let k = key()?;
        let sealed = k.seal(b"aad", b"canary-value")?;
        assert_eq!(sealed.len(), OVERHEAD + 12);
        assert_eq!(sealed.first(), Some(&AES_256_GCM_SIV));
        assert!(
            !sealed.windows(6).any(|w| w == b"canary"),
            "the plaintext never shows in the sealed bytes"
        );
        assert_eq!(k.open(b"aad", &sealed, "v")?.expose(), b"canary-value");
        // Another binding, another key, a flipped bit: never opens.
        assert_eq!(
            k.open(b"other", &sealed, "v").err(),
            Some(SecretError::Open { what: "v" })
        );
        assert_eq!(
            key()?.open(b"aad", &sealed, "v").err(),
            Some(SecretError::Open { what: "v" })
        );
        for i in 1..sealed.len() {
            let mut bad = sealed.clone();
            if let Some(b) = bad.get_mut(i) {
                *b ^= 1;
            }
            assert!(k.open(b"aad", &bad, "v").is_err(), "byte {i}");
        }
        Ok(())
    }

    #[test]
    fn each_seal_draws_its_own_nonce() -> Result<(), SecretError> {
        let k = key()?;
        let a = k.seal(b"x", b"same")?;
        let b = k.seal(b"x", b"same")?;
        assert_ne!(a, b);
        assert_eq!(
            k.open(b"x", &a, "v")?.expose(),
            k.open(b"x", &b, "v")?.expose()
        );
        Ok(())
    }

    #[test]
    fn unknown_ids_and_short_inputs_are_refused_as_format() -> Result<(), SecretError> {
        let k = key()?;
        let format = Some(SecretError::Format { what: "v" });
        assert_eq!(k.open(b"", &[], "v").err(), format);
        assert_eq!(k.open(b"", &[1; OVERHEAD - 1], "v").err(), format);
        let mut sealed = k.seal(b"", b"x")?;
        if let Some(id) = sealed.first_mut() {
            *id = 2;
        }
        assert_eq!(k.open(b"", &sealed, "v").err(), format);
        // An empty plaintext is a valid seal of exactly the overhead.
        let empty = k.seal(b"", b"")?;
        assert_eq!(empty.len(), OVERHEAD);
        assert!(k.open(b"", &empty, "v")?.is_empty());
        Ok(())
    }

    #[test]
    fn the_algorithm_id_is_bound_in_the_associated_data() -> Result<(), SecretError> {
        let k = key()?;
        let sealed = k.seal(b"aad", b"canary-value")?;
        let (nonce, body) = sealed
            .get(1..)
            .ok_or(SecretError::Crypto)?
            .split_at(NONCE_BYTES);
        let open = |aad: Vec<u8>| -> Result<bool, SecretError> {
            let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| SecretError::Crypto)?;
            let mut buf = body.to_vec();
            Ok(k.0.open_in_place(nonce, Aad::from(aad), &mut buf).is_ok())
        };
        // Only the id followed by the binding opens it: the binding alone, or another id, does not.
        assert!(open(bound(AES_256_GCM_SIV, b"aad"))?);
        assert!(!open(b"aad".to_vec())?);
        assert!(!open(bound(2, b"aad"))?);
        Ok(())
    }

    #[test]
    fn debug_shows_no_bytes_and_wipe_zeroes() -> Result<(), SecretError> {
        let bytes = KeyBytes::random()?;
        assert_eq!(format!("{bytes:?}"), "KeyBytes(<redacted>)");
        assert_eq!(
            format!("{:?}", Key::new(&bytes)?),
            "Key(AES-256-GCM-SIV, <redacted>)"
        );
        let plain = Plain::new(b"canary".to_vec());
        assert_eq!(format!("{plain:?}"), "Plain(<6 bytes redacted>)");
        assert_eq!((plain.len(), plain.is_empty()), (6, false));
        assert_eq!(Plain::new(b"moved".to_vec()).into_bytes(), b"moved");
        let mut buf = *b"canary";
        wipe(&mut buf);
        assert_eq!(buf, [0; 6]);
        Ok(())
    }
}
