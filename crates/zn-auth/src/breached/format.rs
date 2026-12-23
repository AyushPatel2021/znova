//! The breached list's file layout (docs/decisions.md 7.9 "Format: a binary fuse filter, our own").
//!
//! The file is the body, then the header, so a build streams each shard's fingerprints out as it
//! goes and writes the header once it knows every shard:
//!
//! - body: every shard's fingerprints back to back, 16-bit little-endian;
//! - header (all integers little-endian): the magic `ZNBREACH`, the format version (`u32`), the
//!   shard count (`u32`), the entry count (`u64`), the build time in Unix seconds (`u64`), the
//!   source's length (`u32`) and 4 zero bytes, the source (UTF-8, at most [`SOURCE_MAX`] bytes),
//!   one 32-byte row per shard (its first key, seed and body offset as `u64`, its segment length
//!   and segment count as `u32`), the body's SHA-256, the SHA-256 of the header up to here, then
//!   the header's length (`u64`) and the magic again.
//!
//! A reader takes the last 16 bytes, then the header before them, and checks every field before
//! trusting one: the header's own checksum, each shard's shape, shards rising and their bodies
//! covering the body exactly, so the file's length matches to the byte. The body's checksum is
//! checked separately ([`crate::breached`]), once per file.

use sha2::{Digest, Sha256};

use super::fuse::Params;

/// The first and last 8 bytes of the header.
pub(crate) const MAGIC: [u8; 8] = *b"ZNBREACH";

/// The only format version written and read.
pub(crate) const VERSION: u32 = 1;

/// Most bytes of the source text kept in the header.
pub(crate) const SOURCE_MAX: usize = 1024;

/// Bytes of the header before the source.
const FIXED: usize = 40;
/// Bytes of one shard row.
pub(crate) const SHARD_ROW: usize = 32;
/// Bytes after the shard rows: the two checksums, the length and the magic.
const TAIL: usize = 32 + 32 + 8 + 8;
/// Bytes a reader takes first: the header's length and the magic.
pub(crate) const TRAILER: usize = 16;

/// One shard: the keys from `start` up to the next shard's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shard {
    pub start: u64,
    /// The seed its filter was built with (public: it is in the header).
    pub salt: u64,
    /// Byte offset of its fingerprints in the file.
    pub offset: u64,
    pub params: Params,
}

impl Shard {
    /// Bytes of its fingerprints.
    pub(crate) fn bytes(&self) -> u64 {
        self.params.slots().map_or(u64::MAX, |n| u64::from(n) * 2)
    }
}

/// What the header says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Header {
    pub entries: u64,
    pub built_at: u64,
    pub source: String,
    pub shards: Vec<Shard>,
    pub body_sha256: [u8; 32],
}

impl Header {
    /// The header's bytes, as written after the body.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let source = self.source.as_bytes();
        let source = source.get(..SOURCE_MAX).unwrap_or(source);
        let len = FIXED + source.len() + SHARD_ROW * self.shards.len() + TAIL;
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(self.shards.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(&self.entries.to_le_bytes());
        out.extend_from_slice(&self.built_at.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(source.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(source);
        for s in &self.shards {
            out.extend_from_slice(&s.start.to_le_bytes());
            out.extend_from_slice(&s.salt.to_le_bytes());
            out.extend_from_slice(&s.offset.to_le_bytes());
            out.extend_from_slice(&s.params.segment_length.to_le_bytes());
            out.extend_from_slice(&s.params.segment_count.to_le_bytes());
        }
        out.extend_from_slice(&self.body_sha256);
        let own: [u8; 32] = Sha256::digest(&out).into();
        out.extend_from_slice(&own);
        out.extend_from_slice(&u64::try_from(len).unwrap_or(u64::MAX).to_le_bytes());
        out.extend_from_slice(&MAGIC);
        out
    }

    /// Bytes of the body the shards cover.
    pub(crate) fn body_len(&self) -> u64 {
        self.shards
            .iter()
            .fold(0_u64, |sum, s| sum.saturating_add(s.bytes()))
    }

    /// The shard whose range holds `key`: the last one starting at or below it.
    pub(crate) fn shard_of(&self, key: u64) -> Option<&Shard> {
        let after = self.shards.partition_point(|s| s.start <= key);
        after.checked_sub(1).and_then(|i| self.shards.get(i))
    }
}

/// Why a header was refused (the text of `ZN-A622`).
pub(crate) type Refusal = &'static str;

/// The header's length from the last [`TRAILER`] bytes of a file, checked to be at most
/// `max_shards` shards' worth and to fit `file_len`.
///
/// # Errors
/// What is wrong, for `ZN-A622`.
pub(crate) fn header_len(trailer: &[u8], file_len: u64, max_shards: usize) -> Result<u64, Refusal> {
    let (len, magic) = trailer.split_at_checked(8).ok_or("the file is too short")?;
    if magic != MAGIC {
        return Err("the file does not end with the breached list's magic");
    }
    let len = u64::from_le_bytes(len.try_into().map_err(|_| "the file is too short")?);
    let most = FIXED + SOURCE_MAX + SHARD_ROW.saturating_mul(max_shards) + TAIL;
    if len < (FIXED + TAIL) as u64 || len > most as u64 {
        return Err(
            "the header length is out of range (or more shards than ZN_BREACHED_MAX_SHARDS)",
        );
    }
    if len > file_len {
        return Err("the header is longer than the file");
    }
    Ok(len)
}

/// Reads `n` little-endian bytes at `at` of `bytes`.
fn field<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], Refusal> {
    bytes
        .get(at..at + N)
        .and_then(|b| b.try_into().ok())
        .ok_or("the header is truncated")
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, Refusal> {
    field(bytes, at).map(u32::from_le_bytes)
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64, Refusal> {
    field(bytes, at).map(u64::from_le_bytes)
}

/// The header in `bytes` (exactly the header, trailer included) of a file `file_len` bytes long.
///
/// # Errors
/// What is wrong, for `ZN-A622`: a field out of range, a checksum, the shards or the length.
pub(crate) fn parse(bytes: &[u8], file_len: u64, max_shards: usize) -> Result<Header, Refusal> {
    if field::<8>(bytes, 0)? != MAGIC {
        return Err("the header does not start with the breached list's magic");
    }
    if u32_at(bytes, 8)? != VERSION {
        return Err("the format version is not one this server reads");
    }
    let count = usize::try_from(u32_at(bytes, 12)?).unwrap_or(usize::MAX);
    if count > max_shards {
        return Err("the file has more shards than ZN_BREACHED_MAX_SHARDS");
    }
    let entries = u64_at(bytes, 16)?;
    let built_at = u64_at(bytes, 24)?;
    let source_len = usize::try_from(u32_at(bytes, 32)?).unwrap_or(usize::MAX);
    if source_len > SOURCE_MAX || field::<4>(bytes, 36)? != [0; 4] {
        return Err("the source field is out of range");
    }
    let expected = FIXED + source_len + SHARD_ROW * count + TAIL;
    if bytes.len() != expected {
        return Err("the header length does not match its shard count");
    }
    let source = std::str::from_utf8(bytes.get(FIXED..FIXED + source_len).unwrap_or_default())
        .map_err(|_| "the source is not UTF-8")?
        .to_owned();
    let rows = FIXED + source_len;
    let sums = rows + SHARD_ROW * count;
    let body_sha256 = field::<32>(bytes, sums)?;
    let own = field::<32>(bytes, sums + 32)?;
    let computed: [u8; 32] = Sha256::digest(bytes.get(..sums + 32).unwrap_or_default()).into();
    if computed != own {
        return Err("the header's checksum does not match");
    }
    let mut shards = Vec::with_capacity(count);
    let mut offset = 0_u64;
    for i in 0..count {
        let at = rows + SHARD_ROW * i;
        let params = Params {
            segment_length: u32_at(bytes, at + 24)?,
            segment_count: u32_at(bytes, at + 28)?,
        }
        .checked()
        .ok_or("a shard's shape is out of range")?;
        let shard = Shard {
            start: u64_at(bytes, at)?,
            salt: u64_at(bytes, at + 8)?,
            offset: u64_at(bytes, at + 16)?,
            params,
        };
        if shards
            .last()
            .is_some_and(|p: &Shard| p.start >= shard.start)
        {
            return Err("the shards do not rise");
        }
        if shard.offset != offset {
            return Err("a shard's body is not where the one before it ends");
        }
        offset = offset.saturating_add(shard.bytes());
        shards.push(shard);
    }
    let header = Header {
        entries,
        built_at,
        source,
        shards,
        body_sha256,
    };
    let total = header.body_len().saturating_add(bytes.len() as u64);
    if total != file_len {
        return Err("the file's length does not match its header");
    }
    Ok(header)
}
