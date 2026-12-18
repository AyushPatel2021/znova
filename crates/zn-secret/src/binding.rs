//! The associated data every seal binds (docs/decisions.md 7.6 "Binding"): a length-prefixed
//! encoding that starts with a domain label per purpose, so no two encodings collide.
//!
//! Each part is its length as 4 bytes big-endian, then its bytes; a list is its count as 4 bytes,
//! then each entry as a part. Numbers are 8 bytes big-endian.
//!
//! - wrap: `zn-secret/wrap`, the tenant, the data key version, the master key version;
//! - seal: `zn-secret/seal`, the tenant, the name, the data key version, the canonical origins and
//!   the canonical uses;
//! - check: `zn-secret/check`, the master key version.

use crate::limits::Version;
use crate::rules::{Name, Origins, Uses};

/// The label of a wrapped data key.
pub const WRAP: &str = "zn-secret/wrap";
/// The label of a sealed value.
pub const SEAL: &str = "zn-secret/seal";
/// The label of the key check value.
pub const CHECK: &str = "zn-secret/check";

struct Encoder(Vec<u8>);

impl Encoder {
    fn new(label: &str) -> Self {
        let mut e = Self(Vec::with_capacity(128));
        e.part(label.as_bytes());
        e
    }

    fn len(&mut self, n: usize) {
        // Every part is bounded far below 4 GiB (names, origins, uses, labels).
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        self.0.extend_from_slice(&n.to_be_bytes());
    }

    fn part(&mut self, bytes: &[u8]) {
        self.len(bytes.len());
        self.0.extend_from_slice(bytes);
    }

    fn number(&mut self, n: i64) {
        self.part(&n.to_be_bytes());
    }

    fn list<'a>(&mut self, items: impl ExactSizeIterator<Item = &'a str>) {
        self.len(items.len());
        for item in items {
            self.part(item.as_bytes());
        }
    }
}

/// What a wrapped data key binds.
pub(crate) fn wrap(tenant: i64, data_version: Version, master_version: Version) -> Vec<u8> {
    let mut e = Encoder::new(WRAP);
    e.number(tenant);
    e.number(data_version.get().into());
    e.number(master_version.get().into());
    e.0
}

/// What a sealed value binds.
pub(crate) fn seal(
    tenant: i64,
    name: &Name,
    data_version: Version,
    origins: &Origins,
    uses: &Uses,
) -> Vec<u8> {
    let mut e = Encoder::new(SEAL);
    e.number(tenant);
    e.part(name.as_str().as_bytes());
    e.number(data_version.get().into());
    e.list(origins.iter());
    e.list(uses.iter());
    e.0
}

/// What the key check value binds.
pub(crate) fn check(master_version: Version) -> Vec<u8> {
    let mut e = Encoder::new(CHECK);
    e.number(master_version.get().into());
    e.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::SecretError;
    use crate::limits::Limits;

    fn v(n: u32) -> Result<Version, SecretError> {
        Version::new(n).ok_or(SecretError::Crypto)
    }

    #[test]
    fn the_encoding_is_labelled_and_length_prefixed() -> Result<(), SecretError> {
        let w = wrap(7, v(1)?, v(2)?);
        let mut want = Vec::new();
        want.extend_from_slice(&14_u32.to_be_bytes());
        want.extend_from_slice(b"zn-secret/wrap");
        for n in [7_i64, 1, 2] {
            want.extend_from_slice(&8_u32.to_be_bytes());
            want.extend_from_slice(&n.to_be_bytes());
        }
        assert_eq!(w, want);
        let c = check(v(1)?);
        assert!(c.starts_with(&15_u32.to_be_bytes()));
        assert_eq!(c.get(4..19), Some(b"zn-secret/check".as_slice()));
        Ok(())
    }

    #[test]
    fn every_bound_part_changes_the_encoding() -> Result<(), SecretError> {
        let l = Limits::DEFAULT;
        let name = Name::new("api", &l)?;
        let origins = Origins::new(&["https://a.example"], &l)?;
        let uses = Uses::new(&["contacts"], &l)?;
        let base = seal(1, &name, v(1)?, &origins, &uses);
        let variants = [
            seal(2, &name, v(1)?, &origins, &uses),
            seal(1, &Name::new("apj", &l)?, v(1)?, &origins, &uses),
            seal(1, &name, v(2)?, &origins, &uses),
            seal(
                1,
                &name,
                v(1)?,
                &Origins::new(&["https://b.example"], &l)?,
                &uses,
            ),
            seal(
                1,
                &name,
                v(1)?,
                &Origins::new(&["https://a.example", "https://b.example"], &l)?,
                &uses,
            ),
            seal(
                1,
                &name,
                v(1)?,
                &origins,
                &Uses::new(&["contacts", "zn.call"], &l)?,
            ),
        ];
        for (i, other) in variants.iter().enumerate() {
            assert_ne!(&base, other, "variant {i}");
        }
        // Moving an entry from one list to the other, or splitting one, never collides.
        let a = seal(1, &name, v(1)?, &origins, &Uses::new(&["ab"], &l)?);
        let b = seal(1, &name, v(1)?, &origins, &Uses::new(&["a", "b"], &l)?);
        assert_ne!(a, b);
        // The purposes never collide either, even over the same numbers.
        assert_ne!(wrap(1, v(1)?, v(1)?), check(v(1)?));
        Ok(())
    }
}
