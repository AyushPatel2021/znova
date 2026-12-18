//! Trusted proxies (docs/decisions.md 8 "Trusted proxies"; CLAUDE.md rules 18 and 19): behind a load
//! balancer the socket's peer is the balancer, so every client would share its sign-in and host
//! lookup allowances. When the peer is in `ZN_TRUSTED_PROXIES`, the client is the rightmost entry of
//! `X-Forwarded-For` that is not itself a trusted proxy: each proxy appends the address it saw, so
//! the entries right of the client were written by trusted hops, and whatever a client writes on the
//! left is never read. From any other peer the header is ignored and the socket decides. An entry
//! that is not an address stops the walk at the last trusted hop seen, so a broken proxy never turns
//! garbage into a client identity. An empty list trusts nobody (the default). A network wider than an
//! IPv4 /8 or an IPv6 /16 is refused at start: a proxy list never needs one, and a few of them together
//! (`0.0.0.0/1,128.0.0.0/1`) would trust every address. At most [`MAX_HOPS`] trusted hops are walked.
//!
//! Every address in the list can set any client identity: a host inside a listed network that sends a
//! request writes the whole header itself. So the list names the proxies only, never whole workload
//! networks, and each proxy must append the address it saw to the header (or replace it), never pass a
//! client's header through untouched.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::HeaderMap;

/// The most networks `ZN_TRUSTED_PROXIES` may list. A fixed bound, not an operator setting: the list
/// is typed by the operator and checked once at start, and a deployment has a handful of proxies.
pub const MAX_TRUSTED: usize = 1024;

/// The most trusted hops one request's walk reads before it stops at the last one, as for an entry
/// that is not an address. Bounds the work of a header written by a host inside a listed network
/// (the head limit allows about 100,000 entries): at most this many entries, each against at most
/// [`MAX_TRUSTED`] networks. A real chain has a few hops.
pub const MAX_HOPS: usize = 64;

/// The shortest prefix a trusted network may have, IPv4 and IPv6.
const MIN_PREFIX_V4: u8 = 8;
const MIN_PREFIX_V6: u8 = 16;

/// The forwarding header read from a trusted peer.
pub const FORWARDED_FOR: &str = "x-forwarded-for";

/// One trusted network: an address and its prefix length, host bits zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    /// Reads `a.b.c.d`, `a.b.c.d/n`, an IPv6 address or `addr/n`. An IPv4-mapped IPv6 address counts as
    /// its IPv4 form, its prefix read as an IPv4 prefix. Refused: not an address, a prefix out of
    /// range, a network wider than a /8 (IPv4) or a /16 (IPv6), and bits set past the prefix (most
    /// likely a typo for another network).
    ///
    /// # Errors
    /// Why `text` is not a trusted network.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (addr, prefix) = match text.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (text, None),
        };
        let addr = addr
            .parse::<IpAddr>()
            .map_err(|_| format!("`{text}` is not an address or a network"))?
            .to_canonical();
        let max: u8 = if addr.is_ipv4() { 32 } else { 128 };
        let prefix =
            match prefix {
                None => max,
                Some(p) => p.parse::<u8>().ok().filter(|n| *n <= max).ok_or_else(|| {
                    format!("`{text}`: the prefix must be a number from 1 to {max}")
                })?,
            };
        let min = if addr.is_ipv4() {
            MIN_PREFIX_V4
        } else {
            MIN_PREFIX_V6
        };
        if prefix < min {
            return Err(format!(
                "`{text}` is wider than a /{min}: list the proxies, not whole networks"
            ));
        }
        if masked(addr, prefix) != addr {
            return Err(format!("`{text}` has address bits set past its prefix"));
        }
        Ok(Self { addr, prefix })
    }

    /// Whether `ip` is in this network.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        ip.is_ipv4() == self.addr.is_ipv4() && masked(ip, self.prefix) == self.addr
    }
}

/// `ip` with every bit past `prefix` cleared; `prefix` is at least 1 and at most the address width.
fn masked(ip: IpAddr, prefix: u8) -> IpAddr {
    let shift = |width: u32| width.saturating_sub(u32::from(prefix));
    match ip {
        IpAddr::V4(v) => {
            let mask = u32::MAX.checked_shl(shift(32)).unwrap_or(0);
            IpAddr::V4(Ipv4Addr::from(u32::from(v) & mask))
        }
        IpAddr::V6(v) => {
            let mask = u128::MAX.checked_shl(shift(128)).unwrap_or(0);
            IpAddr::V6(Ipv6Addr::from(u128::from(v) & mask))
        }
    }
}

/// `ZN_TRUSTED_PROXIES`: the peers whose `X-Forwarded-For` is read. Empty by default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedProxies {
    nets: Vec<Net>,
}

/// Where a request's client address came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The socket's peer: not a trusted proxy, or a trusted one that forwarded no client.
    Socket,
    /// The forwarding header of a trusted peer.
    Forwarded,
    /// A trusted peer's header held an entry that is not an address; the last trusted hop decided.
    Malformed,
    /// The walk read [`MAX_HOPS`] trusted hops and stopped; the last of them decided.
    TooLong,
}

impl TrustedProxies {
    /// Reads a comma-separated list of networks ([`Net::parse`]); blanks around entries and empty
    /// entries are skipped, so an empty or blank value trusts nobody.
    ///
    /// # Errors
    /// The first entry that is not a trusted network, or more than [`MAX_TRUSTED`] entries.
    pub fn parse(list: &str) -> Result<Self, String> {
        let mut nets = Vec::new();
        for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            if nets.len() == MAX_TRUSTED {
                return Err(format!("at most {MAX_TRUSTED} networks"));
            }
            nets.push(Net::parse(entry)?);
        }
        Ok(Self { nets })
    }

    /// Whether no proxy is trusted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nets.is_empty()
    }

    /// Whether `ip` is a trusted proxy.
    #[must_use]
    pub fn trusts(&self, ip: IpAddr) -> bool {
        self.nets.iter().any(|n| n.contains(ip))
    }

    /// The client of a request whose socket peer is `peer`. The walk goes right to left over every
    /// `X-Forwarded-For` line, last line first; its length is bounded by the head limit
    /// (`ZN_MAX_HEAD_BYTES`).
    #[must_use]
    pub fn client(&self, peer: IpAddr, headers: &HeaderMap) -> (IpAddr, Source) {
        let peer = peer.to_canonical();
        if !self.trusts(peer) {
            return (peer, Source::Socket);
        }
        let mut last = peer;
        let mut seen = false;
        let mut hops = 0;
        for line in headers.get_all(FORWARDED_FOR).iter().rev() {
            let Ok(line) = line.to_str() else {
                return (last, Source::Malformed);
            };
            for entry in line.rsplit(',') {
                let entry = entry.trim();
                if entry.is_empty() {
                    continue;
                }
                let Some(ip) = entry_ip(entry) else {
                    return (last, Source::Malformed);
                };
                seen = true;
                if !self.trusts(ip) {
                    return (ip, Source::Forwarded);
                }
                last = ip;
                hops += 1;
                if hops == MAX_HOPS {
                    return (last, Source::TooLong);
                }
            }
        }
        if seen {
            // Every hop was trusted: the leftmost is the client (a request from inside).
            (last, Source::Forwarded)
        } else {
            (peer, Source::Socket)
        }
    }
}

/// One `X-Forwarded-For` entry as an address: `1.2.3.4`, `1.2.3.4:port`, an IPv6 address, or
/// `[v6]` with an optional `:port`. Anything else (`unknown`, an obfuscated name) is `None`.
fn entry_ip(entry: &str) -> Option<IpAddr> {
    if let Some(rest) = entry.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        if !(after.is_empty() || after.strip_prefix(':').is_some_and(is_port)) {
            return None;
        }
        return addr
            .parse::<Ipv6Addr>()
            .ok()
            .map(|v| IpAddr::V6(v).to_canonical());
    }
    if let Ok(ip) = entry.parse::<IpAddr>() {
        return Some(ip.to_canonical());
    }
    let (addr, port) = entry.split_once(':')?;
    if !is_port(port) {
        return None;
    }
    addr.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
}

fn is_port(text: &str) -> bool {
    !text.is_empty() && text.len() <= 5 && text.parse::<u16>().is_ok()
}

/// How requests' client addresses were found, for the operator listener (rule 20).
#[derive(Debug, Default)]
pub struct ProxyCounts {
    forwarded: AtomicU64,
    malformed: AtomicU64,
    too_long: AtomicU64,
}

/// A snapshot of [`ProxyCounts`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProxyStats {
    /// Requests whose client came from a trusted proxy's header.
    pub forwarded: u64,
    /// Requests whose trusted proxy sent an entry that is not an address.
    pub malformed: u64,
    /// Requests whose walk stopped after [`MAX_HOPS`] trusted hops.
    pub too_long: u64,
}

impl ProxyCounts {
    /// Counts one request's [`Source`]; a socket address is not counted (it is every other request).
    pub(crate) fn count(&self, source: Source) {
        match source {
            Source::Socket => {}
            Source::Forwarded => {
                self.forwarded.fetch_add(1, Ordering::Relaxed);
            }
            Source::Malformed => {
                self.malformed.fetch_add(1, Ordering::Relaxed);
            }
            Source::TooLong => {
                self.too_long.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The counts now.
    #[must_use]
    pub(crate) fn snapshot(&self) -> ProxyStats {
        ProxyStats {
            forwarded: self.forwarded.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            too_long: self.too_long.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests;
