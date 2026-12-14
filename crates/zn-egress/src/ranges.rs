//! The address ranges a [`Destination::Public`](crate::Destination::Public) request may never reach
//! (docs/decisions.md "Egress"). Every DNS answer and every address literal is checked here on its parsed
//! form, so `2130706433`, `0x7f.1` or `::ffff:127.0.0.1` cannot slip past a text comparison.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::error::{CidrProblem, EgressError};

/// One blocked block of addresses, named for logs and errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockedRange {
    /// The range in CIDR form, as listed in docs/decisions.md, e.g. `"10.0.0.0/8"`.
    pub cidr: &'static str,
    /// Why it is blocked, e.g. `"private network"`.
    pub why: &'static str,
}

struct V4 {
    net: u32,
    bits: u32,
    range: BlockedRange,
}

struct V6 {
    net: u128,
    bits: u32,
    range: BlockedRange,
}

const fn v4(a: u8, b: u8, c: u8, d: u8, bits: u32, cidr: &'static str, why: &'static str) -> V4 {
    V4 {
        net: u32::from_be_bytes([a, b, c, d]),
        bits,
        range: BlockedRange { cidr, why },
    }
}

const fn v6(net: u128, bits: u32, cidr: &'static str, why: &'static str) -> V6 {
    V6 {
        net,
        bits,
        range: BlockedRange { cidr, why },
    }
}

/// IPv4: this network, private, shared (carrier NAT), loopback, link-local (cloud metadata), protocol
/// assignments, documentation, benchmarking, the deprecated 6to4 relay, multicast, reserved and broadcast.
const BLOCKED_V4: [V4; 15] = [
    v4(0, 0, 0, 0, 8, "0.0.0.0/8", "this network"),
    v4(10, 0, 0, 0, 8, "10.0.0.0/8", "private network"),
    v4(100, 64, 0, 0, 10, "100.64.0.0/10", "shared address space"),
    v4(127, 0, 0, 0, 8, "127.0.0.0/8", "loopback"),
    v4(
        169,
        254,
        0,
        0,
        16,
        "169.254.0.0/16",
        "link-local and cloud metadata",
    ),
    v4(172, 16, 0, 0, 12, "172.16.0.0/12", "private network"),
    v4(192, 0, 0, 0, 24, "192.0.0.0/24", "protocol assignments"),
    v4(192, 0, 2, 0, 24, "192.0.2.0/24", "documentation"),
    v4(
        192,
        88,
        99,
        0,
        24,
        "192.88.99.0/24",
        "6to4 relay (deprecated)",
    ),
    v4(192, 168, 0, 0, 16, "192.168.0.0/16", "private network"),
    v4(198, 18, 0, 0, 15, "198.18.0.0/15", "benchmarking"),
    v4(198, 51, 100, 0, 24, "198.51.100.0/24", "documentation"),
    v4(203, 0, 113, 0, 24, "203.0.113.0/24", "documentation"),
    v4(224, 0, 0, 0, 4, "224.0.0.0/4", "multicast"),
    v4(240, 0, 0, 0, 4, "240.0.0.0/4", "reserved and broadcast"),
];

/// IPv6 blocked outright. `::/96` covers the unspecified address, loopback and the deprecated
/// IPv4-compatible form; the ranges that embed an IPv4 address are checked in [`embedded_v4`] instead.
const BLOCKED_V6: [V6; 15] = [
    v6(0, 96, "::/96", "unspecified, loopback and IPv4-compatible"),
    v6(
        0x0064_ff9b_0001 << 80,
        48,
        "64:ff9b:1::/48",
        "local-use NAT64",
    ),
    v6(0x0100 << 112, 64, "100::/64", "discard only"),
    // The specific blocks inside 2001::/23 come first, so errors name them.
    v6(0x2001 << 112, 32, "2001::/32", "Teredo tunnel"),
    v6(0x2001_0002 << 96, 48, "2001:2::/48", "benchmarking"),
    v6(0x2001_0010 << 96, 28, "2001:10::/28", "ORCHID (deprecated)"),
    v6(0x2001_0020 << 96, 28, "2001:20::/28", "ORCHIDv2"),
    v6(0x2001 << 112, 23, "2001::/23", "IETF protocol assignments"),
    v6(0x2001_0db8 << 96, 32, "2001:db8::/32", "documentation"),
    v6(0x3fff << 112, 20, "3fff::/20", "documentation"),
    v6(
        0x5f00 << 112,
        16,
        "5f00::/16",
        "segment routing (SRv6) SIDs",
    ),
    v6(0xfc00 << 112, 7, "fc00::/7", "unique local"),
    v6(0xfe80 << 112, 10, "fe80::/10", "link-local"),
    v6(0xfec0 << 112, 10, "fec0::/10", "site-local (deprecated)"),
    v6(0xff00 << 112, 8, "ff00::/8", "multicast"),
];

/// The range `ip` falls in, or `None` when it may be reached from a public request.
#[must_use]
pub fn blocked(ip: IpAddr) -> Option<BlockedRange> {
    match ip {
        IpAddr::V4(ip) => blocked_v4(ip),
        IpAddr::V6(ip) => blocked_v6(ip),
    }
}

fn blocked_v4(ip: Ipv4Addr) -> Option<BlockedRange> {
    let ip = u32::from(ip);
    BLOCKED_V4
        .iter()
        .find(|r| ip & mask32(r.bits) == r.net)
        .map(|r| r.range)
}

fn blocked_v6(ip: Ipv6Addr) -> Option<BlockedRange> {
    let bits = u128::from(ip);
    if let Some(r) = BLOCKED_V6.iter().find(|r| bits & mask128(r.bits) == r.net) {
        return Some(r.range);
    }
    // An address that carries an IPv4 address reaches that address: judge it by the IPv4 table.
    embedded_v4(bits).and_then(blocked_v4)
}

/// The IPv4 address inside an IPv4-mapped (`::ffff:0:0/96`), SIIT IPv4-translated
/// (`::ffff:0:0:0/96`), NAT64 (`64:ff9b::/96`) or 6to4 (`2002::/16`) address.
fn embedded_v4(bits: u128) -> Option<Ipv4Addr> {
    const MAPPED: u128 = 0xffff << 32;
    const TRANSLATED: u128 = 0xffff << 48;
    const NAT64: u128 = 0x0064_ff9b << 96;
    const SIX_TO_FOUR: u128 = 0x2002 << 112;
    if matches!(bits & mask128(96), MAPPED | TRANSLATED | NAT64) {
        // Truncation keeps the low 32 bits, which hold the IPv4 address.
        #[allow(clippy::cast_possible_truncation)]
        return Some(Ipv4Addr::from(bits as u32));
    }
    if bits & mask128(16) == SIX_TO_FOUR {
        #[allow(clippy::cast_possible_truncation)]
        return Some(Ipv4Addr::from((bits >> 80) as u32));
    }
    None
}

const fn mask32(bits: u32) -> u32 {
    if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits)
    }
}

const fn mask128(bits: u32) -> u128 {
    if bits == 0 {
        0
    } else {
        u128::MAX << (128 - bits)
    }
}

// ── operator ranges (audit2 E6) ──

/// The most blocked ranges a deployment may add with
/// [`Egress::with_blocked`](crate::Egress::with_blocked).
pub const MAX_BLOCKED: usize = 1024;

/// Blocked ranges from the deployment's configuration (its own services on public addresses), checked
/// like the built-in ranges: after them, on the parsed address, and on the IPv4 address inside a
/// mapped, translated, NAT64 or 6to4 form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Extra {
    v4: Vec<(u32, u32, String)>,
    v6: Vec<(u128, u32, String)>,
}

impl Extra {
    /// Parses `address/prefix` ranges (`203.0.113.0/24`, `2001:db8:5::/48`); the address must have no
    /// bits set past the prefix.
    pub(crate) fn parse(cidrs: &[&str]) -> Result<Self, EgressError> {
        if cidrs.len() > MAX_BLOCKED {
            return Err(EgressError::InvalidCidr {
                index: MAX_BLOCKED,
                problem: CidrProblem::TooMany,
            });
        }
        let mut extra = Self::default();
        for (index, text) in cidrs.iter().enumerate() {
            let invalid = |problem| EgressError::InvalidCidr { index, problem };
            let (address, prefix) = text
                .split_once('/')
                .ok_or_else(|| invalid(CidrProblem::Syntax))?;
            // Canonical decimal only: no sign, no space, no leading zero ("08").
            let digits = !prefix.is_empty()
                && prefix.len() <= 3
                && prefix.bytes().all(|b| b.is_ascii_digit())
                && (prefix == "0" || !prefix.starts_with('0'));
            let address: IpAddr = address.parse().map_err(|_| invalid(CidrProblem::Syntax))?;
            let bits: u32 = if digits {
                prefix.parse().map_err(|_| invalid(CidrProblem::Syntax))?
            } else {
                return Err(invalid(CidrProblem::Syntax));
            };
            match address {
                IpAddr::V4(v4) => {
                    if bits > 32 {
                        return Err(invalid(CidrProblem::Prefix));
                    }
                    let net = u32::from(v4);
                    if net & !mask32(bits) != 0 {
                        return Err(invalid(CidrProblem::HostBits));
                    }
                    extra.v4.push((net, bits, format!("{v4}/{bits}")));
                }
                IpAddr::V6(v6) => {
                    if bits > 128 {
                        return Err(invalid(CidrProblem::Prefix));
                    }
                    let net = u128::from(v6);
                    if net & !mask128(bits) != 0 {
                        return Err(invalid(CidrProblem::HostBits));
                    }
                    extra.v6.push((net, bits, format!("{v6}/{bits}")));
                }
            }
        }
        Ok(extra)
    }

    /// How many ranges the deployment added.
    pub(crate) fn len(&self) -> usize {
        self.v4.len() + self.v6.len()
    }

    /// The operator range `ip` falls in, as written in canonical form.
    fn find(&self, ip: IpAddr) -> Option<&str> {
        let in_v4 = |ip: Ipv4Addr| {
            let ip = u32::from(ip);
            self.v4
                .iter()
                .find(|(net, bits, _)| ip & mask32(*bits) == *net)
                .map(|(_, _, cidr)| cidr.as_str())
        };
        match ip {
            IpAddr::V4(v4) => in_v4(v4),
            IpAddr::V6(v6) => {
                let bits = u128::from(v6);
                self.v6
                    .iter()
                    .find(|(net, prefix, _)| bits & mask128(*prefix) == *net)
                    .map(|(_, _, cidr)| cidr.as_str())
                    .or_else(|| embedded_v4(bits).and_then(in_v4))
            }
        }
    }
}

/// The range `ip` falls in, built-in or the deployment's: its CIDR and why it is blocked.
pub(crate) fn refused(ip: IpAddr, extra: &Extra) -> Option<(String, &'static str)> {
    if let Some(range) = blocked(ip) {
        return Some((range.cidr.to_owned(), range.why));
    }
    extra
        .find(ip)
        .map(|cidr| (cidr.to_owned(), "operator blocked range"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn cidr(s: &str) -> Option<&'static str> {
        blocked(ip(s)).map(|r| r.cidr)
    }

    #[test]
    fn every_ipv4_range_is_blocked_at_both_ends() {
        let table = [
            ("0.0.0.0", "0.255.255.255", "0.0.0.0/8"),
            ("10.0.0.0", "10.255.255.255", "10.0.0.0/8"),
            ("100.64.0.0", "100.127.255.255", "100.64.0.0/10"),
            ("127.0.0.0", "127.255.255.255", "127.0.0.0/8"),
            ("169.254.0.0", "169.254.255.255", "169.254.0.0/16"),
            ("172.16.0.0", "172.31.255.255", "172.16.0.0/12"),
            ("192.0.0.0", "192.0.0.255", "192.0.0.0/24"),
            ("192.0.2.0", "192.0.2.255", "192.0.2.0/24"),
            ("192.88.99.0", "192.88.99.255", "192.88.99.0/24"),
            ("192.168.0.0", "192.168.255.255", "192.168.0.0/16"),
            ("198.18.0.0", "198.19.255.255", "198.18.0.0/15"),
            ("198.51.100.0", "198.51.100.255", "198.51.100.0/24"),
            ("203.0.113.0", "203.0.113.255", "203.0.113.0/24"),
            ("224.0.0.0", "239.255.255.255", "224.0.0.0/4"),
            ("240.0.0.0", "255.255.255.255", "240.0.0.0/4"),
        ];
        assert_eq!(table.len(), BLOCKED_V4.len());
        for (first, last, range) in table {
            assert_eq!(cidr(first), Some(range), "{first}");
            assert_eq!(cidr(last), Some(range), "{last}");
        }
    }

    #[test]
    fn ipv4_neighbours_of_the_ranges_are_public() {
        for s in [
            "1.0.0.0",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "126.255.255.255",
            "128.0.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.0",
            "192.0.3.0",
            "192.88.98.255",
            "192.88.100.0",
            "192.167.255.255",
            "192.169.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "198.51.99.255",
            "198.51.101.0",
            "203.0.112.255",
            "203.0.114.0",
            "223.255.255.255",
            "8.8.8.8",
            "93.184.215.14",
        ] {
            assert_eq!(cidr(s), None, "{s}");
        }
    }

    #[test]
    fn every_ipv6_range_is_blocked_at_both_ends() {
        let table = [
            ("::", "::ffff:ffff", "::/96"),
            ("::1", "::1", "::/96"),
            ("::127.0.0.1", "::8.8.8.8", "::/96"),
            (
                "64:ff9b:1::",
                "64:ff9b:1:ffff:ffff:ffff:ffff:ffff",
                "64:ff9b:1::/48",
            ),
            ("100::", "100::ffff:ffff:ffff:ffff", "100::/64"),
            (
                "2001::",
                "2001:0:ffff:ffff:ffff:ffff:ffff:ffff",
                "2001::/32",
            ),
            (
                "2001:2::",
                "2001:2:0:ffff:ffff:ffff:ffff:ffff",
                "2001:2::/48",
            ),
            (
                "2001:10::",
                "2001:1f:ffff:ffff:ffff:ffff:ffff:ffff",
                "2001:10::/28",
            ),
            (
                "2001:20::",
                "2001:2f:ffff:ffff:ffff:ffff:ffff:ffff",
                "2001:20::/28",
            ),
            (
                "2001:1::",
                "2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff",
                "2001::/23",
            ),
            ("2001:2:1::", "2001:f:ffff::", "2001::/23"),
            ("2001:30::", "2001:30::1", "2001::/23"),
            (
                "3fff::",
                "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff",
                "3fff::/20",
            ),
            (
                "5f00::",
                "5f00:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
                "5f00::/16",
            ),
            (
                "2001:db8::",
                "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff",
                "2001:db8::/32",
            ),
            (
                "fc00::",
                "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
                "fc00::/7",
            ),
            (
                "fe80::",
                "febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
                "fe80::/10",
            ),
            (
                "fec0::",
                "feff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
                "fec0::/10",
            ),
            (
                "ff00::",
                "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
                "ff00::/8",
            ),
        ];
        for (first, last, range) in table {
            assert_eq!(cidr(first), Some(range), "{first}");
            assert_eq!(cidr(last), Some(range), "{last}");
        }
        let listed: std::collections::BTreeSet<_> = table.iter().map(|(_, _, r)| *r).collect();
        assert_eq!(listed.len(), BLOCKED_V6.len());
    }

    #[test]
    fn ipv6_neighbours_and_public_addresses_pass() {
        for s in [
            "::1:0:0",
            "64:ff9b:2::",
            "100:0:0:1::",
            "2001:200::",
            "2001:db7:ffff::",
            "3ffe:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "3fff:1000::",
            "5eff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "5f01::",
            "::fffe:0:0:0",
            "::1:0:0:0:0",
            "2001:db9::",
            "fbff:ffff::",
            "fe7f:ffff::",
            "2606:4700:4700::1111",
            "2a00:1450:4001:80b::200e",
        ] {
            assert_eq!(cidr(s), None, "{s}");
        }
    }

    #[test]
    fn mapped_nat64_and_6to4_forms_are_judged_by_their_ipv4() {
        // IPv4-mapped.
        assert_eq!(cidr("::ffff:127.0.0.1"), Some("127.0.0.0/8"));
        assert_eq!(cidr("::ffff:7f00:1"), Some("127.0.0.0/8"));
        assert_eq!(cidr("::ffff:169.254.169.254"), Some("169.254.0.0/16"));
        assert_eq!(cidr("::ffff:10.1.2.3"), Some("10.0.0.0/8"));
        assert_eq!(cidr("::ffff:0.0.0.0"), Some("0.0.0.0/8"));
        assert_eq!(cidr("::ffff:8.8.8.8"), None);
        // SIIT IPv4-translated (::ffff:0:0:0/96), at both ends.
        assert_eq!(cidr("::ffff:0:0.0.0.0"), Some("0.0.0.0/8"));
        assert_eq!(cidr("::ffff:0:255.255.255.255"), Some("240.0.0.0/4"));
        assert_eq!(cidr("::ffff:0:127.0.0.1"), Some("127.0.0.0/8"));
        assert_eq!(cidr("::ffff:0:a9fe:a9fe"), Some("169.254.0.0/16"));
        assert_eq!(cidr("::ffff:0:8.8.8.8"), None);
        // NAT64 well-known prefix.
        assert_eq!(cidr("64:ff9b::127.0.0.1"), Some("127.0.0.0/8"));
        assert_eq!(cidr("64:ff9b::c0a8:101"), Some("192.168.0.0/16"));
        assert_eq!(cidr("64:ff9b::8.8.8.8"), None);
        // 6to4: the IPv4 address sits in bits 16..48.
        assert_eq!(cidr("2002:7f00:1::"), Some("127.0.0.0/8"));
        assert_eq!(cidr("2002:a9fe:a9fe::1"), Some("169.254.0.0/16"));
        assert_eq!(cidr("2002:ac10:0001:ffff::"), Some("172.16.0.0/12"));
        assert_eq!(cidr("2002:0808:0808::"), None);
    }

    #[test]
    fn std_parsing_only_accepts_canonical_text() {
        // Odd forms never parse as addresses, so they go to DNS, whose answers are checked here.
        for s in ["2130706433", "0x7f.1", "127.1", "0177.0.0.1"] {
            assert!(s.parse::<IpAddr>().is_err(), "{s}");
        }
    }

    #[test]
    fn masks_cover_the_edges() {
        assert_eq!(mask32(0), 0);
        assert_eq!(mask32(32), u32::MAX);
        assert_eq!(mask128(0), 0);
        assert_eq!(mask128(128), u128::MAX);
        assert_eq!(embedded_v4(u128::from(ip_v6("2003::"))), None);
    }

    fn ip_v6(s: &str) -> Ipv6Addr {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn problem(cidrs: &[&str]) -> (usize, CidrProblem) {
        match Extra::parse(cidrs) {
            Err(EgressError::InvalidCidr { index, problem }) => (index, problem),
            other => panic!("{cidrs:?}: {other:?}"),
        }
    }

    #[test]
    fn operator_ranges_parse_strictly() {
        let extra = Extra::parse(&[
            "203.0.114.0/24",
            "2a00:1450::/32",
            "8.8.8.8/32",
            "0.0.0.0/0",
        ])
        .unwrap();
        assert_eq!(extra.len(), 4);
        assert_eq!(Extra::parse(&[]).unwrap(), Extra::default());
        assert_eq!(Extra::parse(&["::/0", "::1/128"]).unwrap().len(), 2);
        for (bad, at, want) in [
            ("10.0.0.0", 0, CidrProblem::Syntax),
            ("10.0.0.0/", 0, CidrProblem::Syntax),
            ("10.0.0.0/+8", 0, CidrProblem::Syntax),
            ("10.0.0.0/ 8", 0, CidrProblem::Syntax),
            ("10.0.0.0/1000", 0, CidrProblem::Syntax),
            ("10.0.0.0/08", 0, CidrProblem::Syntax),
            ("10.0.0.0/00", 0, CidrProblem::Syntax),
            ("10.0.0/8", 0, CidrProblem::Syntax),
            ("example.com/8", 0, CidrProblem::Syntax),
            ("10.0.0.0/33", 0, CidrProblem::Prefix),
            ("2a00::/129", 0, CidrProblem::Prefix),
            ("10.0.0.1/8", 0, CidrProblem::HostBits),
            ("2a00::1/64", 0, CidrProblem::HostBits),
        ] {
            assert_eq!(problem(&["8.8.8.0/24", bad]), (at + 1, want), "{bad}");
        }
    }

    #[test]
    fn operator_ranges_are_capped_at_the_limit() {
        let texts: Vec<String> = (0..=MAX_BLOCKED)
            .map(|i| format!("{}.{}.0.0/16", 11 + i / 256, i % 256))
            .collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        assert_eq!(
            Extra::parse(&refs[..MAX_BLOCKED]).unwrap().len(),
            MAX_BLOCKED
        );
        assert_eq!(problem(&refs), (MAX_BLOCKED, CidrProblem::TooMany));
    }

    #[test]
    fn operator_ranges_block_like_the_built_in_ones() {
        let extra = Extra::parse(&["203.0.114.0/24", "2a00:1450::/32"]).unwrap();
        let hit = |s: &str| refused(ip(s), &extra);
        let op = |cidr: &str| Some((cidr.to_owned(), "operator blocked range"));
        assert_eq!(hit("203.0.114.0"), op("203.0.114.0/24"));
        assert_eq!(hit("203.0.114.255"), op("203.0.114.0/24"));
        assert_eq!(hit("203.0.115.0"), None);
        assert_eq!(
            hit("203.0.113.255"),
            Some(("203.0.113.0/24".to_owned(), "documentation"))
        );
        assert_eq!(hit("2a00:1450:ffff::1"), op("2a00:1450::/32"));
        assert_eq!(hit("2a00:1451::"), None);
        // The IPv4 inside a mapped, NAT64 or 6to4 form is judged by the operator's IPv4 ranges too.
        assert_eq!(hit("::ffff:203.0.114.9"), op("203.0.114.0/24"));
        assert_eq!(hit("64:ff9b::203.0.114.9"), op("203.0.114.0/24"));
        assert_eq!(hit("2002:cb00:7209::"), op("203.0.114.0/24"));
        assert_eq!(hit("2002:cb00:7309::"), None);
        // Built-in ranges come first and keep their names.
        assert_eq!(
            hit("10.1.2.3"),
            Some(("10.0.0.0/8".to_owned(), "private network"))
        );
        assert_eq!(refused(ip("8.8.8.8"), &Extra::default()), None);
    }
}
