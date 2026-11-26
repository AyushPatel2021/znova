//! Name resolution, once per connection, and the check of every answer.

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;

use crate::destination::Destination;
use crate::error::EgressError;
use crate::ranges;
use crate::target::Host;

/// The future a [`Resolve`] returns.
pub type Answers<'a> = Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>>;

/// Turns a host name into addresses. Whatever it answers is checked against the blocked ranges before
/// any connection, so a resolver cannot widen what a public request reaches.
pub trait Resolve: Send + Sync {
    fn resolve<'a>(&'a self, name: &'a str, port: u16) -> Answers<'a>;
}

/// The operating system's resolver (`getaddrinfo` on a blocking thread).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve<'a>(&'a self, name: &'a str, port: u16) -> Answers<'a> {
        Box::pin(async move { Ok(tokio::net::lookup_host((name, port)).await?.collect()) })
    }
}

/// The addresses a connection may use: an address literal as is, a name resolved once. For a public
/// destination every answer must be outside the blocked ranges, or the whole host is refused (a name
/// answering one public and one private address could otherwise be raced to the private one).
pub(crate) async fn pinned(
    resolver: &dyn Resolve,
    host: &Host,
    port: u16,
    destination: &Destination,
) -> Result<Vec<SocketAddr>, EgressError> {
    let addrs = match host {
        Host::Ip(ip) => vec![SocketAddr::new(*ip, port)],
        Host::Name(name) => {
            let answers = resolver
                .resolve(name, port)
                .await
                .map_err(|e| EgressError::Resolve {
                    host: name.clone(),
                    kind: e.kind(),
                })?;
            if answers.is_empty() {
                return Err(EgressError::Resolve {
                    host: name.clone(),
                    kind: io::ErrorKind::NotFound,
                });
            }
            // The port is ours, whatever a resolver put in its answers.
            answers
                .into_iter()
                .map(|a| SocketAddr::new(canonical(a.ip()), port))
                .collect()
        }
    };
    if !destination.allows_private() {
        for addr in &addrs {
            if let Some(range) = ranges::blocked(addr.ip()) {
                return Err(EgressError::Blocked {
                    host: host.to_string(),
                    cidr: range.cidr,
                    why: range.why,
                });
            }
        }
    }
    Ok(addrs)
}

/// An IPv4-mapped IPv6 answer connects as the IPv4 address it carries.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::destination::Operator;

    /// A resolver with fixed answers; a name it does not know fails as not found.
    pub(crate) struct Fixed(pub(crate) HashMap<&'static str, Vec<IpAddr>>);

    impl Resolve for Fixed {
        fn resolve<'a>(&'a self, name: &'a str, port: u16) -> Answers<'a> {
            let answer = self.0.get(name).map(|ips| {
                ips.iter()
                    .map(|ip| SocketAddr::new(*ip, port.wrapping_add(1)))
                    .collect()
            });
            Box::pin(async move { answer.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound)) })
        }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn fixed() -> Fixed {
        Fixed(HashMap::from([
            ("public.test", vec![ip("93.184.215.14"), ip("2606:4700::1")]),
            ("mixed.test", vec![ip("93.184.215.14"), ip("10.0.0.7")]),
            (
                "mixed6.test",
                vec![ip("2606:4700::1"), ip("::ffff:127.0.0.1")],
            ),
            ("metadata.test", vec![ip("169.254.169.254")]),
            ("mapped.test", vec![ip("::ffff:93.184.215.14")]),
            ("empty.test", vec![]),
        ]))
    }

    fn run<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn pin(host: &str, destination: &Destination) -> Result<Vec<SocketAddr>, EgressError> {
        run(pinned(
            &fixed(),
            &Host::parse(host).unwrap(),
            443,
            destination,
        ))
    }

    #[test]
    fn public_answers_are_pinned_with_our_port() {
        let addrs = pin("public.test", &Destination::Public).unwrap();
        assert_eq!(
            addrs,
            [
                SocketAddr::new(ip("93.184.215.14"), 443),
                SocketAddr::new(ip("2606:4700::1"), 443)
            ]
        );
        let mapped = pin("mapped.test", &Destination::Public).unwrap();
        assert_eq!(mapped, [SocketAddr::new(ip("93.184.215.14"), 443)]);
    }

    #[test]
    fn one_private_answer_refuses_the_whole_name() {
        for (host, cidr) in [
            ("mixed.test", "10.0.0.0/8"),
            ("mixed6.test", "127.0.0.0/8"),
            ("metadata.test", "169.254.0.0/16"),
        ] {
            match pin(host, &Destination::Public) {
                Err(EgressError::Blocked {
                    cidr: c, host: h, ..
                }) => {
                    assert_eq!((c, h.as_str()), (cidr, host));
                }
                other => panic!("{host}: {other:?}"),
            }
        }
    }

    #[test]
    fn literals_are_checked_without_dns() {
        for literal in [
            "127.0.0.1",
            "[::1]",
            "[::ffff:10.0.0.1]",
            "0.0.0.0",
            "[fe80::1]",
        ] {
            let e = pin(literal, &Destination::Public).err().unwrap();
            assert_eq!(e.code(), "ZN-G803", "{literal}");
        }
        assert_eq!(
            pin("8.8.8.8", &Destination::Public).unwrap(),
            [SocketAddr::new(ip("8.8.8.8"), 443)]
        );
    }

    #[test]
    fn operator_may_reach_private_addresses() {
        let op = Destination::Operator(Operator::new("https://mixed.test").unwrap());
        assert_eq!(pin("mixed.test", &op).unwrap().len(), 2);
        assert_eq!(pin("127.0.0.1", &op).unwrap().len(), 1);
    }

    #[test]
    fn failed_and_empty_lookups_are_resolve_errors() {
        for host in ["unknown.test", "empty.test"] {
            match pin(host, &Destination::Public) {
                Err(EgressError::Resolve { kind, .. }) => assert_eq!(kind, io::ErrorKind::NotFound),
                other => panic!("{host}: {other:?}"),
            }
        }
    }

    #[test]
    fn system_resolver_answers_localhost() {
        let addrs = run(SystemResolver.resolve("localhost", 80)).unwrap();
        assert!(addrs.iter().all(|a| a.ip().is_loopback()), "{addrs:?}");
        let e = run(pinned(
            &SystemResolver,
            &Host::parse("localhost").unwrap(),
            443,
            &Destination::Public,
        ))
        .err()
        .unwrap();
        assert_eq!(e.code(), "ZN-G803");
    }
}
