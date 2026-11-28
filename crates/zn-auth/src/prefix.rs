//! The client network a sign-in is counted against: the /32 of an IPv4 address, the /64 of an IPv6
//! one (a single host usually holds a whole /64, so per-address IPv6 limits would be free to dodge).
//! IPv4-mapped IPv6 addresses count as their IPv4 address.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// A client network, already masked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Prefix(IpAddr);

impl Prefix {
    pub(crate) fn of(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(v4) => Self(IpAddr::V4(v4)),
            IpAddr::V6(v6) => {
                let masked = u128::from(v6) & !u128::from(u64::MAX);
                Self(IpAddr::V6(Ipv6Addr::from(masked)))
            }
        }
    }
}

impl std::fmt::Display for Prefix {
    /// `192.0.2.7/32` or `2001:db8:1:2::/64`, the form stored in `zn_login_failure.prefix`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            IpAddr::V4(v4) => write!(f, "{v4}/32"),
            IpAddr::V6(v6) => write!(f, "{v6}/64"),
        }
    }
}

/// A network the sign-in limiter counts attempts against: the address masked to `len` bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Net {
    addr: IpAddr,
    len: u8,
}

/// The levels of an IPv4 client, finest first: the address, then its /24; each with how many times
/// the per-network rate it allows.
const V4_LEVELS: [(u8, u32); 2] = [(32, 1), (24, 16)];

/// The levels of an IPv6 client, finest first: its /64 (one host), /56 (a usual customer
/// allocation) and /48 (the largest usual end-site allocation, so the most one party plausibly
/// holds). Coarser levels (an ISP's /32) are not capped: one customer could lock out every other.
const V6_LEVELS: [(u8, u32); 3] = [(64, 1), (56, 4), (48, 16)];

impl Net {
    /// The networks `ip` is counted in, finest first, each with its share factor. IPv4-mapped IPv6
    /// addresses count as their IPv4 address.
    pub(crate) fn levels(ip: IpAddr) -> Vec<(Self, u32)> {
        match ip.to_canonical() {
            IpAddr::V4(v4) => V4_LEVELS
                .iter()
                .map(|&(len, factor)| {
                    let masked = u32::from(v4) & mask32(len);
                    (
                        Self {
                            addr: IpAddr::V4(Ipv4Addr::from(masked)),
                            len,
                        },
                        factor,
                    )
                })
                .collect(),
            IpAddr::V6(v6) => V6_LEVELS
                .iter()
                .map(|&(len, factor)| {
                    let masked = u128::from(v6) & mask128(len);
                    (
                        Self {
                            addr: IpAddr::V6(Ipv6Addr::from(masked)),
                            len,
                        },
                        factor,
                    )
                })
                .collect(),
        }
    }
}

impl std::fmt::Display for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.len)
    }
}

/// The leading `len` bits of an IPv4 address (`len` at most 32).
fn mask32(len: u8) -> u32 {
    u32::MAX
        .checked_shl(32 - u32::from(len.min(32)))
        .unwrap_or(0)
}

/// The leading `len` bits of an IPv6 address (`len` at most 128).
fn mask128(len: u8) -> u128 {
    u128::MAX
        .checked_shl(128 - u32::from(len.min(128)))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_is_the_address_and_ipv6_the_64() {
        let v4 = Prefix::of(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)));
        assert_eq!(v4.to_string(), "192.0.2.7/32");
        let a = Prefix::of("2001:db8:1:2:aaaa::1".parse().expect("valid"));
        let b = Prefix::of("2001:db8:1:2:ffff:ffff:ffff:ffff".parse().expect("valid"));
        let other = Prefix::of("2001:db8:1:3::1".parse().expect("valid"));
        assert_eq!(a, b);
        assert_ne!(a, other);
        assert_eq!(a.to_string(), "2001:db8:1:2::/64");
        let mapped = Prefix::of("::ffff:192.0.2.7".parse().expect("valid"));
        assert_eq!(mapped, v4);
        assert!(
            Prefix::of("ffff:ffff:ffff:ffff:1::".parse().expect("valid"))
                .to_string()
                .len()
                <= 64
        );
    }

    #[test]
    fn networks_are_counted_at_every_level_finest_first() {
        let shown = |ip: &str| -> Vec<String> {
            Net::levels(ip.parse().expect("valid"))
                .iter()
                .map(|(n, f)| format!("{n} x{f}"))
                .collect()
        };
        assert_eq!(shown("192.0.2.7"), ["192.0.2.7/32 x1", "192.0.2.0/24 x16"]);
        assert_eq!(
            shown("::ffff:192.0.2.7"),
            ["192.0.2.7/32 x1", "192.0.2.0/24 x16"]
        );
        assert_eq!(
            shown("2001:db8:1:2ff:aaaa::1"),
            [
                "2001:db8:1:2ff::/64 x1",
                "2001:db8:1:200::/56 x4",
                "2001:db8:1::/48 x16"
            ]
        );
    }

    #[test]
    fn masks_cover_their_bounds() {
        assert_eq!(mask32(0), 0);
        assert_eq!(mask32(32), u32::MAX);
        assert_eq!(mask32(24), 0xffff_ff00);
        assert_eq!(mask128(0), 0);
        assert_eq!(mask128(128), u128::MAX);
        assert_eq!(mask128(64), !u128::from(u64::MAX));
    }
}
