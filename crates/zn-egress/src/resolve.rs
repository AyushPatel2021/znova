//! Name resolution, once per connection, and the check of every answer.
//!
//! Lookups are bounded (audit2 E2): at most `resolver_slots` in flight with a fair share per tenant
//! (`ZN-G822` after a short wait). A lookup runs in its own task that holds its slot until the
//! lookup really ends (for the system resolver: until its blocking `getaddrinfo` thread returns), at
//! most `resolve_hold`; the caller waits at most `resolve_timeout` and moves on. So a caller that
//! stops waiting never leaves an uncounted lookup or thread behind, and slow DNS takes slots, not
//! threads. A public name that failed (or timed out for its caller) is answered from the
//! failed-name cache for a while without a lookup.

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use zn_fair::{Fair, FairStats};

use crate::budget::{Key, bound, fair};
use crate::destination::Destination;
use crate::error::{Bound, EgressError};
use crate::negative::{Negative, NegativeStats};
use crate::ranges::{self, Extra};
use crate::settings::Settings;
use crate::target::Host;

/// The future a [`Resolve`] returns.
pub type Answers<'a> = Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>>;

/// Turns a host name into addresses. Whatever it answers is checked against the blocked ranges before
/// any connection, so a resolver cannot widen what a public request reaches. A lookup's future is
/// awaited until it ends, and dropped only at
/// [`Settings::resolve_hold`](crate::Settings::resolve_hold); its slot is held until then.
pub trait Resolve: Send + Sync {
    fn resolve<'a>(&'a self, name: &'a str, port: u16) -> Answers<'a>;
}

/// The operating system's resolver (`getaddrinfo` on a blocking thread). Its future ends when the
/// thread returns, so its slot is held exactly as long as the thread runs (up to `resolve_hold`,
/// which is above the system resolver's own timeouts).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve<'a>(&'a self, name: &'a str, port: u16) -> Answers<'a> {
        Box::pin(async move { Ok(tokio::net::lookup_host((name, port)).await?.collect()) })
    }
}

/// The resolver of an [`Egress`](crate::Egress) with its slots, deadline, failed-name cache and the
/// deployment's blocked ranges.
pub(crate) struct Resolver {
    resolve: Arc<dyn Resolve>,
    slots: Fair<Key>,
    wait: Duration,
    deadline: Duration,
    /// The longest a lookup holds its slot past its caller's wait.
    hold: Duration,
    negative: Arc<Negative>,
    blocked: Arc<Extra>,
}

impl Resolver {
    pub(crate) fn new(
        resolve: Arc<dyn Resolve>,
        settings: &Settings,
        blocked: Arc<Extra>,
    ) -> Result<Self, EgressError> {
        Ok(Self {
            resolve,
            slots: fair(
                settings.resolver_slots,
                settings.resolver_per_tenant,
                "resolver_per_tenant must be 1 to resolver_slots",
            )?,
            wait: settings.resolver_wait,
            deadline: settings.resolve_timeout,
            hold: settings.resolve_hold,
            negative: Arc::new(Negative::new(
                settings.negative_ttl,
                settings.negative_entries,
            )),
            blocked,
        })
    }

    /// The addresses a connection may use: an address literal as is, a name resolved once. For a
    /// public destination every answer must be outside the blocked ranges (built-in and the
    /// deployment's), or the whole host is refused (a name answering one public and one private
    /// address could otherwise be raced to the private one).
    pub(crate) async fn pinned(
        &self,
        tenant: Key,
        host: &Host,
        port: u16,
        destination: &Destination,
    ) -> Result<Vec<SocketAddr>, EgressError> {
        let public = !destination.allows_private();
        let addrs = match host {
            Host::Ip(ip) => vec![SocketAddr::new(*ip, port)],
            Host::Name(name) => {
                let failed = |kind| EgressError::Resolve {
                    host: name.clone(),
                    kind,
                };
                // Operator names are the deployment's own: a passing DNS failure must not refuse
                // them for a minute, and no tenant can fill the cache with them.
                if public && self.negative.failed(name) {
                    return Err(failed(io::ErrorKind::NotFound));
                }
                let answers = self
                    .lookup(tenant, name, port, public)
                    .await?
                    .map_err(|e| failed(e.kind()))?;
                // The port is ours, whatever a resolver put in its answers.
                answers
                    .into_iter()
                    .map(|a| SocketAddr::new(canonical(a.ip()), port))
                    .collect()
            }
        };
        if public {
            for addr in &addrs {
                if let Some((cidr, why)) = ranges::refused(addr.ip(), &self.blocked) {
                    return Err(EgressError::Blocked {
                        host: host.to_string(),
                        cidr,
                        why,
                    });
                }
            }
        }
        Ok(addrs)
    }

    /// One lookup in its own task, which holds a resolver slot until the lookup ends (at most
    /// `hold`); the caller waits at most `deadline`. A failed public lookup (an error, no address,
    /// or no answer within the caller's wait) is remembered.
    async fn lookup(
        &self,
        tenant: Key,
        name: &str,
        port: u16,
        public: bool,
    ) -> Result<io::Result<Vec<SocketAddr>>, EgressError> {
        let slot = self
            .slots
            .acquire(&tenant, 1, self.wait)
            .await
            .map_err(|busy| EgressError::ResolverBusy {
                bound: bound(busy, Bound::Tenant),
            })?;
        let resolve = self.resolve.clone();
        let negative = self.negative.clone();
        let hold = self.hold;
        let owned = name.to_owned();
        let task = tokio::spawn(async move {
            // Awaited to its end: a system lookup's future ends when its thread returns, so the
            // slot is free only then. The cap drops a lookup that never ends.
            let answers = match tokio::time::timeout(hold, resolve.resolve(&owned, port)).await {
                Ok(Ok(answers)) if answers.is_empty() => Err(io::ErrorKind::NotFound.into()),
                Ok(answers) => answers,
                Err(_) => Err(io::ErrorKind::TimedOut.into()),
            };
            drop(slot);
            if public && answers.is_err() {
                negative.insert(&owned);
            }
            answers
        });
        if let Ok(joined) = tokio::time::timeout(self.deadline, task).await {
            return Ok(joined.unwrap_or_else(|_| Err(io::ErrorKind::Other.into())));
        }
        // The caller moves on; the task keeps the slot until the lookup ends.
        if public {
            self.negative.insert(name);
        }
        Ok(Err(io::ErrorKind::TimedOut.into()))
    }

    pub(crate) fn slots_stats(&self) -> FairStats {
        self.slots.stats()
    }

    pub(crate) fn negative_stats(&self) -> NegativeStats {
        self.negative.stats()
    }

    /// The same slots and ranges with another resolver; the failed-name cache starts empty, since
    /// another resolver may answer differently.
    pub(crate) fn with(&self, resolve: Arc<dyn Resolve>, settings: &Settings) -> Self {
        Self {
            resolve,
            slots: self.slots.clone(),
            wait: self.wait,
            deadline: self.deadline,
            hold: self.hold,
            negative: Arc::new(Negative::new(
                settings.negative_ttl,
                settings.negative_entries,
            )),
            blocked: self.blocked.clone(),
        }
    }

    /// The same resolver, slots and cache with other blocked ranges.
    pub(crate) fn blocking(&self, blocked: Arc<Extra>) -> Self {
        Self {
            resolve: self.resolve.clone(),
            slots: self.slots.clone(),
            wait: self.wait,
            deadline: self.deadline,
            hold: self.hold,
            negative: self.negative.clone(),
            blocked,
        }
    }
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

    fn resolver(resolve: impl Resolve + 'static, settings: &Settings) -> Resolver {
        Resolver::new(Arc::new(resolve), settings, Arc::default()).unwrap()
    }

    fn pin(host: &str, destination: &Destination) -> Result<Vec<SocketAddr>, EgressError> {
        let r = resolver(fixed(), &Settings::default());
        run(r.pinned(None, &Host::parse(host).unwrap(), 443, destination))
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
                    assert_eq!((c.as_str(), h.as_str()), (cidr, host));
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
        let r = resolver(SystemResolver, &Settings::default());
        let e = run(r.pinned(
            None,
            &Host::parse("localhost").unwrap(),
            443,
            &Destination::Public,
        ))
        .err()
        .unwrap();
        assert_eq!(e.code(), "ZN-G803");
    }

    /// Counts calls and calls in flight; names starting with `slow` never answer, `none` answers
    /// nothing, `bad` fails, anything else answers one public address.
    #[derive(Clone, Default)]
    struct Counting {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        live: Arc<std::sync::atomic::AtomicUsize>,
        peak: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Resolve for Counting {
        fn resolve<'a>(&'a self, name: &'a str, port: u16) -> Answers<'a> {
            use std::sync::atomic::Ordering::SeqCst;
            self.calls.fetch_add(1, SeqCst);
            let live = self.live.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(live, SeqCst);
            let guard = Live(self.live.clone());
            Box::pin(async move {
                let _guard = guard;
                if name.starts_with("slow") {
                    std::future::pending::<()>().await;
                }
                match name {
                    "none.test" => Ok(Vec::new()),
                    "bad.test" => Err(io::Error::other("no")),
                    _ => Ok(vec![SocketAddr::new(ip("93.184.215.14"), port)]),
                }
            })
        }
    }

    struct Live(Arc<std::sync::atomic::AtomicUsize>);

    impl Drop for Live {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn calls(c: &Counting) -> usize {
        c.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn quick() -> Settings {
        Settings {
            resolver_slots: 4,
            resolver_per_tenant: 2,
            resolver_wait: Duration::from_millis(20),
            resolve_timeout: Duration::from_millis(200),
            resolve_hold: Duration::from_millis(400),
            ..Settings::default()
        }
    }

    fn name(s: &str) -> Host {
        Host::parse(s).unwrap()
    }

    #[test]
    fn a_failed_public_name_costs_one_lookup() {
        run(async {
            let counting = Counting::default();
            let r = resolver(counting.clone(), &quick());
            for host in ["bad.test", "none.test"] {
                for _ in 0..3 {
                    let e = r
                        .pinned(None, &name(host), 443, &Destination::Public)
                        .await
                        .unwrap_err();
                    assert_eq!(e.code(), "ZN-G804", "{host}");
                }
            }
            assert_eq!(calls(&counting), 2, "one lookup per failed name");
            let stats = r.negative_stats();
            assert_eq!((stats.entries, stats.hits, stats.misses), (2, 4, 2));
            // A name that resolves is never cached.
            for _ in 0..2 {
                r.pinned(None, &name("ok.test"), 443, &Destination::Public)
                    .await
                    .unwrap();
            }
            assert_eq!(calls(&counting), 4);
            // A new resolver starts with an empty cache.
            let fresh = r.with(Arc::new(counting.clone()), &quick());
            assert_eq!(fresh.negative_stats().entries, 0);
            assert_eq!(fresh.slots_stats().total, 4);
        });
    }

    #[test]
    fn operator_names_are_never_cached() {
        run(async {
            let counting = Counting::default();
            let r = resolver(counting.clone(), &quick());
            let op = Destination::Operator(Operator::new("https://bad.test").unwrap());
            for _ in 0..3 {
                let e = r
                    .pinned(None, &name("bad.test"), 443, &op)
                    .await
                    .unwrap_err();
                assert_eq!(e.code(), "ZN-G804");
            }
            assert_eq!(calls(&counting), 3);
            assert_eq!(r.negative_stats().entries, 0);
        });
    }

    #[test]
    fn a_lookup_holds_its_slot_past_the_callers_wait_until_its_hold() {
        run(async {
            let counting = Counting::default();
            let r = resolver(counting.clone(), &quick());
            let started = std::time::Instant::now();
            let e = r
                .pinned(None, &name("slow.test"), 443, &Destination::Public)
                .await
                .unwrap_err();
            assert_eq!(
                e,
                EgressError::Resolve {
                    host: "slow.test".to_owned(),
                    kind: io::ErrorKind::TimedOut
                }
            );
            assert!(started.elapsed() < Duration::from_millis(350));
            // The caller moved on at 200 ms and remembered the name; the lookup still runs.
            assert_eq!(r.negative_stats().entries, 1);
            assert_eq!(r.slots_stats().in_use, 1);
            assert_eq!(counting.live.load(std::sync::atomic::Ordering::SeqCst), 1);
            // At the 400 ms hold the lookup is dropped and its slot freed.
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(r.slots_stats().in_use, 0);
            assert_eq!(counting.live.load(std::sync::atomic::Ordering::SeqCst), 0);
        });
    }

    #[test]
    fn a_caller_that_stops_waiting_leaves_the_slot_held_until_the_hold() {
        run(async {
            let counting = Counting::default();
            let r = resolver(counting.clone(), &quick());
            let host = name("slow.test");
            let gave_up = tokio::time::timeout(
                Duration::from_millis(20),
                r.pinned(None, &host, 443, &Destination::Public),
            )
            .await;
            assert!(gave_up.is_err());
            // The lookup still runs in its task and is counted.
            assert_eq!(r.slots_stats().in_use, 1);
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(r.slots_stats().in_use, 0);
            assert_eq!(r.negative_stats().entries, 1);
        });
    }

    #[test]
    fn slots_per_tenant_and_in_total_at_the_limit_and_one_past() {
        run(async {
            let counting = Counting::default();
            let r = Arc::new(resolver(counting.clone(), &quick()));
            let spawn = |tenant: i64, n: usize| {
                let r = r.clone();
                tokio::spawn(async move {
                    let host = name(&format!("slow{n}.test"));
                    r.pinned(
                        Some(crate::Tenant(tenant)),
                        &host,
                        443,
                        &Destination::Public,
                    )
                    .await
                })
            };
            // Tenant 1 fills its share of 2; its third lookup is refused by its share.
            let held: Vec<_> = (0..2).map(|n| spawn(1, n)).collect();
            tokio::task::yield_now().await;
            let e = spawn(1, 2).await.unwrap().unwrap_err();
            assert_eq!(
                e,
                EgressError::ResolverBusy {
                    bound: Bound::Tenant
                }
            );
            // Tenant 2 takes the last two slots; then the total refuses tenant 3.
            let more: Vec<_> = (3..5).map(|n| spawn(2, n)).collect();
            tokio::task::yield_now().await;
            let e = spawn(3, 5).await.unwrap().unwrap_err();
            assert_eq!(
                e,
                EgressError::ResolverBusy {
                    bound: Bound::Total
                }
            );
            assert_eq!(counting.peak.load(std::sync::atomic::Ordering::SeqCst), 4);
            assert_eq!(calls(&counting), 4);
            let stats = r.slots_stats();
            assert_eq!((stats.in_use, stats.busy_key, stats.busy_total), (4, 1, 1));
            for h in held.into_iter().chain(more) {
                assert_eq!(h.await.unwrap().unwrap_err().code(), "ZN-G804");
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(r.slots_stats().in_use, 0);
        });
    }

    #[test]
    fn operator_ranges_refuse_public_answers_only() {
        run(async {
            let extra = Arc::new(Extra::parse(&["93.184.215.0/24"]).unwrap());
            let r = resolver(Counting::default(), &quick()).blocking(extra);
            let e = r
                .pinned(None, &name("ok.test"), 443, &Destination::Public)
                .await
                .unwrap_err();
            assert_eq!(
                e,
                EgressError::Blocked {
                    host: "ok.test".to_owned(),
                    cidr: "93.184.215.0/24".to_owned(),
                    why: "operator blocked range"
                }
            );
            let e = r
                .pinned(None, &name("93.184.215.9"), 443, &Destination::Public)
                .await
                .unwrap_err();
            assert_eq!(e.code(), "ZN-G803");
            let op = Destination::Operator(Operator::new("https://ok.test").unwrap());
            assert_eq!(
                r.pinned(None, &name("ok.test"), 443, &op)
                    .await
                    .unwrap()
                    .len(),
                1
            );
        });
    }

    /// A resolver that blocks a real thread for 600 ms per lookup, like `getaddrinfo` on a slow DNS
    /// server, and counts the threads running.
    #[derive(Clone, Default)]
    struct Blocking {
        live: Arc<std::sync::atomic::AtomicUsize>,
        peak: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Resolve for Blocking {
        fn resolve<'a>(&'a self, _name: &'a str, port: u16) -> Answers<'a> {
            let (live, peak) = (self.live.clone(), self.peak.clone());
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    use std::sync::atomic::Ordering::SeqCst;
                    let now = live.fetch_add(1, SeqCst) + 1;
                    peak.fetch_max(now, SeqCst);
                    std::thread::sleep(Duration::from_millis(600));
                    live.fetch_sub(1, SeqCst);
                    Ok(vec![SocketAddr::new(ip("93.184.215.14"), port)])
                })
                .await
                .map_err(io::Error::other)?
            })
        }
    }

    #[test]
    fn blocked_threads_keep_their_slots_after_the_callers_give_up() {
        run(async {
            use std::sync::atomic::Ordering::SeqCst;
            let blocking = Blocking::default();
            let settings = Settings {
                resolver_slots: 2,
                resolver_per_tenant: 2,
                resolver_wait: Duration::from_millis(10),
                resolve_timeout: Duration::from_millis(50),
                ..Settings::default()
            };
            let r = resolver(blocking.clone(), &settings);
            // Two callers give up after 50 ms while their threads sleep on.
            for n in 0..2 {
                let e = r
                    .pinned(
                        None,
                        &name(&format!("slow{n}.test")),
                        443,
                        &Destination::Public,
                    )
                    .await
                    .unwrap_err();
                assert_eq!(e.code(), "ZN-G804");
            }
            // Their slots are still held: further lookups are refused instead of starting threads.
            for n in 2..10 {
                let e = r
                    .pinned(
                        None,
                        &name(&format!("slow{n}.test")),
                        443,
                        &Destination::Public,
                    )
                    .await
                    .unwrap_err();
                assert_eq!(e.code(), "ZN-G822");
            }
            assert_eq!(blocking.live.load(SeqCst), 2);
            // Once the threads return, the slots are free again.
            tokio::time::sleep(Duration::from_millis(700)).await;
            assert_eq!(r.slots_stats().in_use, 0);
            assert_eq!(blocking.live.load(SeqCst), 0);
            assert!(
                blocking.peak.load(SeqCst) <= 2,
                "{}",
                blocking.peak.load(SeqCst)
            );
            let fresh = r
                .pinned(None, &name("other.test"), 443, &Destination::Public)
                .await;
            assert_eq!(
                fresh.unwrap_err().code(),
                "ZN-G804",
                "a 600 ms lookup over a 50 ms wait"
            );
            assert_eq!(r.slots_stats().in_use, 1);
        });
    }
}
