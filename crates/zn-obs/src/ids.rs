//! Trace and span ids (W3C trace context): a trace id is 16 bytes, a span id 8, both written as
//! lowercase hex. The request id a caller sees (`zn-request-id`, the `request` field of an error) is
//! the trace id.
//!
//! Ids are unique, not secret: nothing authorises with them. They come from `SipHash` keyed once per
//! process by [`RandomState`] (seeded from the operating system) over a process counter, so two ids of
//! one process never repeat their input and two processes never share a key. No new crate.

use std::fmt;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// A 16-byte trace id, never all zero.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TraceId([u8; 16]);

/// An 8-byte span id, never all zero.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpanId([u8; 8]);

/// The ids of one unit of work: its trace, its own span, and whether the trace was sampled upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ids {
    pub trace: TraceId,
    pub span: SpanId,
    pub sampled: bool,
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Length of a `traceparent` header of version `00`.
pub const TRACEPARENT_LEN: usize = 55;

fn hex_into(bytes: &[u8], out: &mut [u8]) {
    for (i, b) in bytes.iter().enumerate() {
        out[2 * i] = HEX[usize::from(b >> 4)];
        out[2 * i + 1] = HEX[usize::from(b & 0x0f)];
    }
}

impl TraceId {
    /// The id from its bytes, `None` when all zero.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 16]) -> Option<Self> {
        (bytes != [0; 16]).then_some(Self(bytes))
    }

    #[must_use]
    pub fn bytes(&self) -> [u8; 16] {
        self.0
    }

    /// The 32 lowercase hex characters.
    #[must_use]
    pub fn hex(&self) -> [u8; 32] {
        let mut out = [0; 32];
        hex_into(&self.0, &mut out);
        out
    }
}

impl SpanId {
    /// The id from its bytes, `None` when all zero.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 8]) -> Option<Self> {
        (bytes != [0; 8]).then_some(Self(bytes))
    }

    #[must_use]
    pub fn bytes(&self) -> [u8; 8] {
        self.0
    }

    /// The 16 lowercase hex characters.
    #[must_use]
    pub fn hex(&self) -> [u8; 16] {
        let mut out = [0; 16];
        hex_into(&self.0, &mut out);
        out
    }
}

fn write_hex(f: &mut fmt::Formatter<'_>, hex: &[u8]) -> fmt::Result {
    // Always ASCII: built from `HEX` only.
    f.write_str(std::str::from_utf8(hex).map_err(|_| fmt::Error)?)
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.hex())
    }
}

impl fmt::Debug for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.hex())
    }
}

impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.hex())
    }
}

impl fmt::Debug for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.hex())
    }
}

/// The per-process key, and the counter every id hashes.
static KEYS: OnceLock<RandomState> = OnceLock::new();
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn hash(tag: u8, n: u64) -> u64 {
    let mut h = KEYS.get_or_init(RandomState::new).build_hasher();
    h.write_u8(tag);
    h.write_u64(n);
    h.finish()
}

/// A new trace id.
#[must_use]
pub fn new_trace() -> TraceId {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&hash(1, n).to_be_bytes());
    bytes[8..].copy_from_slice(&hash(2, n).to_be_bytes());
    if bytes == [0; 16] {
        bytes[15] = 1;
    }
    TraceId(bytes)
}

/// A new span id.
#[must_use]
pub fn new_span() -> SpanId {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut bytes = hash(3, n).to_be_bytes();
    if bytes == [0; 8] {
        bytes[7] = 1;
    }
    SpanId(bytes)
}

fn unhex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

fn parse_hex<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    if text.len() != 2 * N {
        return None;
    }
    let mut out = [0; N];
    for (i, pair) in text.as_chunks::<2>().0.iter().enumerate() {
        out[i] = (unhex(pair[0])? << 4) | unhex(pair[1])?;
    }
    Some(out)
}

/// The ids of a `traceparent` header (`00-<32 hex>-<16 hex>-<2 hex>`), strictly: version `00` only,
/// lowercase hex, exactly 55 bytes, neither id all zero. `None` for anything else (never logged: the
/// header is caller input).
#[must_use]
pub fn parse_traceparent(header: &[u8]) -> Option<Ids> {
    if header.len() != TRACEPARENT_LEN
        || &header[..3] != b"00-"
        || header[35] != b'-'
        || header[52] != b'-'
    {
        return None;
    }
    let trace = TraceId::from_bytes(parse_hex::<16>(&header[3..35])?)?;
    let span = SpanId::from_bytes(parse_hex::<8>(&header[36..52])?)?;
    let [flags] = parse_hex::<1>(&header[53..55])?;
    Some(Ids {
        trace,
        span,
        sampled: flags & 1 == 1,
    })
}

/// The `traceparent` header of `ids` (version `00`).
#[must_use]
pub fn traceparent(ids: &Ids) -> [u8; TRACEPARENT_LEN] {
    let mut out = [b'-'; TRACEPARENT_LEN];
    out[..2].copy_from_slice(b"00");
    out[3..35].copy_from_slice(&ids.trace.hex());
    out[36..52].copy_from_slice(&ids.span.hex());
    out[53..55].copy_from_slice(if ids.sampled { b"01" } else { b"00" });
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const GOOD: &[u8] = b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    #[test]
    fn a_valid_header_round_trips() {
        let ids = parse_traceparent(GOOD);
        assert_eq!(
            ids.map(|i| (i.trace.to_string(), i.span.to_string(), i.sampled)),
            Some((
                "4bf92f3577b34da6a3ce929d0e0e4736".to_owned(),
                "00f067aa0ba902b7".to_owned(),
                true
            ))
        );
        let ids = ids.map(|i| traceparent(&i));
        assert_eq!(ids.as_ref().map(|t| &t[..]), Some(GOOD));
        let unsampled =
            parse_traceparent(b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00");
        assert_eq!(unsampled.map(|i| i.sampled), Some(false));
    }

    #[test]
    fn every_other_header_is_refused() {
        let cases: [&[u8]; 11] = [
            b"01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            b"00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            b"00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            b"00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-",
            b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-0",
            b"00-4bf92f3577b34da6a3ce929d0e0e473-600f067aa0ba902b7-01",
            b"00_4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-zz",
            b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902g7-01",
            b"",
        ];
        for c in cases {
            assert_eq!(parse_traceparent(c), None, "{}", String::from_utf8_lossy(c));
        }
    }

    #[test]
    fn ids_are_unique_and_never_zero() {
        let mut seen = HashSet::with_capacity(1_000_000);
        for _ in 0..1_000_000 {
            assert!(seen.insert(new_trace()));
        }
        let spans: HashSet<SpanId> = (0..10_000).map(|_| new_span()).collect();
        assert_eq!(spans.len(), 10_000);
        assert!(TraceId::from_bytes([0; 16]).is_none());
        assert!(SpanId::from_bytes([0; 8]).is_none());
    }

    #[test]
    fn debug_and_display_are_the_hex() {
        let t = TraceId([0xab; 16]);
        assert_eq!(format!("{t:?}"), "ab".repeat(16));
        assert_eq!(t.to_string(), "ab".repeat(16));
        let s = SpanId([1; 8]);
        assert_eq!(format!("{s:?}"), "01".repeat(8));
        assert_eq!(t.bytes(), [0xab; 16]);
        assert_eq!(s.bytes(), [1; 8]);
    }
}
