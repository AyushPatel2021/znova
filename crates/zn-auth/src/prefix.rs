//! The client network a sign-in is counted against: the /32 of an IPv4 address, the /64 of an IPv6
//! one (a single host usually holds a whole /64, so per-address IPv6 limits would be free to dodge).
//! IPv4-mapped IPv6 addresses count as their IPv4 address.

use std::net::{IpAddr, Ipv6Addr};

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

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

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
}
