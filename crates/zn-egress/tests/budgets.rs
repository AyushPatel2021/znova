//! The shared bounds of an `Egress` against a local server (audit2 E1, E2, E3): one answer for every
//! unreachable public address, resolver slots under a sleeping resolver, the failed-name cache, fair
//! shares per tenant and per origin, the in-flight byte budget with resident memory measured, and the
//! circuit breaker. No external network: names map to 127.0.0.1 through a test resolver.
//!
//! The tests take one lock in turn, so the memory test measures its own downloads only.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use common::{Counting, Hit};
use zn_egress::{
    Bound, Caller, Destination, Egress, EgressError, Limits, Method, Request, Settings, Tenant,
};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[allow(
    clippy::unwrap_used,
    reason = "test fixture: a broken fixture should panic"
)]
fn with(settings: Settings, resolver: &Counting) -> Egress {
    Egress::with_settings(settings)
        .unwrap()
        .with_resolver(Arc::new(resolver.clone()))
}

fn wide() -> Settings {
    Settings {
        requests: 2000,
        requests_per_tenant: 2000,
        requests_per_origin: 2000,
        ..Settings::default()
    }
}

// ── E1: one answer for every unreachable public address ──

#[tokio::test]
async fn blocked_unknown_and_private_addresses_answer_byte_for_byte_the_same() {
    let _serial = SERIAL.lock().await;
    let server = common::http().await;
    let resolver = Counting::default();
    let egress = with(Settings::default(), &resolver);
    let port = server.port();
    let mut seen = Vec::new();
    for url in [
        // A name resolving to a private address, a name that does not resolve, private literals.
        format!("https://private-db.test:{port}/x"),
        format!("https://bad-name.test:{port}/x"),
        format!("https://127.0.0.1:{port}/x"),
        format!("https://[::ffff:10.0.0.1]:{port}/x"),
        format!("https://localhost-alias.test:{port}/x"),
    ] {
        let e = egress
            .send(Request::get(
                &url,
                Destination::Public,
                Caller::Tenant(Tenant(7)),
            ))
            .await
            .unwrap_err();
        seen.push(format!("{e} | {e:?} | {} | {}", e.code(), e.is_refusal()));
    }
    let first = &seen[0];
    assert_eq!(
        first,
        "ZN-G821: this address cannot be reached | Unreachable | ZN-G821 | false"
    );
    assert!(seen.iter().all(|s| s == first), "{seen:#?}");
    assert_eq!(server.hits(), Vec::<Hit>::new());
    // The same through connect_checked, for the operator's own call and for a tenant.
    let timeout = Duration::from_secs(2);
    for host in ["private-db.test", "bad-name.test", "127.0.0.1", "::1"] {
        let e = egress
            .connect_checked(&Destination::Public, host, port, timeout)
            .await
            .unwrap_err();
        assert_eq!(e, EgressError::Unreachable, "{host}");
        let e = egress
            .connect_checked_for(Tenant(7), &Destination::Public, host, port, timeout)
            .await
            .unwrap_err();
        assert_eq!(e, EgressError::Unreachable, "{host}");
    }
}

#[tokio::test]
async fn a_total_timeout_while_connecting_answers_like_any_unreachable_address() {
    let _serial = SERIAL.lock().await;
    let resolver = Counting::default();
    let egress = with(Settings::default(), &resolver);
    // The total deadline starts first, so it cuts the lookup before the connect timeout does.
    let limits = Limits::default()
        .connect(Duration::from_millis(300))
        .read(Duration::from_millis(300))
        .total(Duration::from_millis(300));
    let request = Request::get(
        "https://slow-total.test/x",
        Destination::Public,
        Caller::Operator,
    )
    .limits(limits);
    let e = egress.send(request).await.unwrap_err();
    assert_eq!(e, EgressError::Unreachable);
    // An operator destination keeps the plain total timeout.
    let origin = "http://slow-total.test:8080";
    let limits = Limits::default()
        .connect(Duration::from_millis(300))
        .read(Duration::from_millis(300))
        .total(Duration::from_millis(300));
    let request = Request::get(
        format!("{origin}/x"),
        common::operator(origin),
        Caller::Operator,
    )
    .limits(limits);
    let e = egress.send(request).await.unwrap_err();
    assert!(matches!(e.code(), "ZN-G813" | "ZN-G806"), "{e}");
}

#[tokio::test]
async fn operator_ranges_refuse_public_addresses_like_the_built_in_ones() {
    let _serial = SERIAL.lock().await;
    let server = common::http().await;
    let egress = Egress::new()
        .unwrap()
        .with_blocked(&["8.8.8.0/24"])
        .unwrap();
    let e = egress
        .send(Request::get(
            "https://8.8.8.8/x",
            Destination::Public,
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e, EgressError::Unreachable);
    // An operator destination is the deployment's own: its ranges do not apply to it.
    let op = common::operator(&server.origin());
    let ok = Egress::new()
        .unwrap()
        .with_blocked(&["127.0.0.0/8"])
        .unwrap();
    assert_eq!(
        ok.send(Request::get(server.url("/json"), op, Caller::Operator))
            .await
            .unwrap()
            .status(),
        200
    );
    let e = Egress::new()
        .unwrap()
        .with_blocked(&["8.8.8.0/24", "8.8.8.1/24"])
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G827");
    assert!(e.to_string().contains("range 1"), "{e}");
    assert!(e.is_refusal());
}

// ── E2: resolver slots, shares and the failed-name cache ──

#[tokio::test]
async fn a_sleeping_resolver_holds_at_most_its_slots_and_the_excess_fails_fast() {
    let _serial = SERIAL.lock().await;
    let resolver = Counting::default();
    let settings = Settings {
        resolve_timeout: Duration::from_secs(1),
        ..wide()
    };
    let egress = with(settings, &resolver);
    let started = Instant::now();
    let mut sends = Vec::new();
    for i in 0..1000 {
        let egress = egress.clone();
        sends.push(tokio::spawn(async move {
            let at = Instant::now();
            let request = Request::get(
                format!("https://slow{i}.test/x"),
                Destination::Public,
                Caller::Tenant(Tenant(i / 8)),
            )
            .limits(Limits::default().connect(Duration::from_secs(3)));
            let e = egress.send(request).await.unwrap_err();
            (e, at.elapsed())
        }));
    }
    let (mut busy, mut unreachable) = (0, 0);
    for send in sends {
        let (e, took) = send.await.unwrap();
        match e {
            EgressError::ResolverBusy { .. } => {
                busy += 1;
                assert!(took < Duration::from_secs(1), "busy after {took:?}");
            }
            EgressError::Unreachable => unreachable += 1,
            other => panic!("{other}"),
        }
    }
    // 32 slots: 32 lookups ran (their callers gave up at the 1 s wait), the other 968 failed fast.
    assert_eq!(resolver.peak(), 32);
    assert_eq!(resolver.calls(), 32);
    assert_eq!((busy, unreachable), (968, 32));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    // The 32 lookups still run and still hold their slots: nothing runs uncounted.
    let stats = egress.stats().resolver;
    assert_eq!(stats.in_use, 32);
    assert_eq!(resolver.live.load(Ordering::SeqCst), 32);
    assert_eq!(stats.busy_total + stats.busy_key, 968);
}

#[tokio::test]
async fn one_tenant_at_its_resolver_share_does_not_delay_another() {
    let _serial = SERIAL.lock().await;
    let server = common::http().await;
    let resolver = Counting::default();
    let egress = with(wide(), &resolver);
    let hold: Vec<_> = (0..8)
        .map(|i| {
            let egress = egress.clone();
            tokio::spawn(async move {
                egress
                    .send(
                        Request::get(
                            format!("https://slow{i}.test/x"),
                            Destination::Public,
                            Caller::Tenant(Tenant(1)),
                        )
                        .limits(Limits::default().connect(Duration::from_millis(300))),
                    )
                    .await
            })
        })
        .collect();
    while egress.stats().resolver.in_use < 8 {
        tokio::task::yield_now().await;
    }
    // Tenant 1 is at its share of 8: its next lookup is refused fast.
    let at = Instant::now();
    let e = egress
        .send(Request::get(
            "https://slow9.test/x",
            Destination::Public,
            Caller::Tenant(Tenant(1)),
        ))
        .await
        .unwrap_err();
    assert_eq!(
        e,
        EgressError::ResolverBusy {
            bound: Bound::Tenant
        }
    );
    assert!(at.elapsed() < Duration::from_millis(500));
    // Tenant 2 resolves and is answered at once.
    let origin = format!("http://fast.test:{}", server.port());
    let at = Instant::now();
    let response = egress
        .send(Request::get(
            format!("{origin}/json"),
            common::operator(&origin),
            Caller::Tenant(Tenant(2)),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        at.elapsed() < Duration::from_millis(500),
        "{:?}",
        at.elapsed()
    );
    for h in hold {
        assert_eq!(h.await.unwrap().unwrap_err(), EgressError::Unreachable);
    }
}

#[tokio::test]
async fn a_failed_name_costs_one_lookup_while_cached() {
    let _serial = SERIAL.lock().await;
    let resolver = Counting::default();
    let egress = with(Settings::default(), &resolver);
    for _ in 0..5 {
        let e = egress
            .send(Request::get(
                "https://bad-x.test/x",
                Destination::Public,
                Caller::Operator,
            ))
            .await
            .unwrap_err();
        assert_eq!(e, EgressError::Unreachable);
    }
    assert_eq!(resolver.calls(), 1, "a cache hit costs no lookup");
    let stats = egress.stats().failed_names;
    assert_eq!((stats.entries, stats.hits, stats.misses), (1, 4, 1));
    // Past the time to live the name is looked up again.
    let short = with(
        Settings {
            negative_ttl: Duration::from_millis(50),
            ..Settings::default()
        },
        &resolver,
    );
    for _ in 0..2 {
        short
            .send(Request::get(
                "https://bad-y.test/x",
                Destination::Public,
                Caller::Operator,
            ))
            .await
            .unwrap_err();
    }
    assert_eq!(resolver.calls(), 2);
    tokio::time::sleep(Duration::from_millis(80)).await;
    short
        .send(Request::get(
            "https://bad-y.test/x",
            Destination::Public,
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(resolver.calls(), 3);
}

// ── E3: requests in flight per tenant and per origin ──

#[tokio::test]
async fn requests_per_tenant_and_per_origin_at_the_limit_and_one_past() {
    let _serial = SERIAL.lock().await;
    let server = common::http().await;
    let egress = Egress::with_settings(Settings {
        requests: 3,
        requests_per_tenant: 2,
        requests_per_origin: 2,
        origin_operator_reserve: 0,
        requests_per_tenant_origin: 2,
        request_wait: Duration::from_millis(20),
        ..Settings::default()
    })
    .unwrap();
    let slow = |tenant: i64| {
        let egress = egress.clone();
        let url = server.url("/slow-head");
        let op = common::operator(&server.origin());
        tokio::spawn(async move {
            egress
                .send(
                    Request::get(url, op, Caller::Tenant(Tenant(tenant)))
                        .limits(Limits::default().read(Duration::from_millis(500))),
                )
                .await
        })
    };
    let a = [slow(1), slow(1)];
    while egress.stats().requests.in_use < 2 || egress.stats().origins.in_use < 2 {
        tokio::task::yield_now().await;
    }
    // Tenant 1 at its share of 2.
    let e = slow(1).await.unwrap().unwrap_err();
    assert_eq!(
        e,
        EgressError::Concurrency {
            bound: Bound::Tenant
        }
    );
    // Tenant 2 gets a request slot, but the origin holds its share of 2.
    let e = slow(2).await.unwrap().unwrap_err();
    assert_eq!(
        e,
        EgressError::Concurrency {
            bound: Bound::Origin
        }
    );
    for h in a {
        assert_eq!(h.await.unwrap().unwrap_err().code(), "ZN-G812");
    }
    // Free again: a request goes through.
    let ok = egress
        .send(Request::get(
            server.url("/json"),
            common::operator(&server.origin()),
            Caller::Operator,
        ))
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let stats = egress.stats();
    assert_eq!(stats.requests.in_use, 0);
    assert_eq!(stats.origins.in_use, 0);
    assert_eq!(stats.requests.busy_key, 1);
    // Tenant 2 was refused by the tenants' pool of the origin (reserve 0: the same 2 slots).
    assert_eq!(stats.tenants_at_origin.busy_key, 1);
}

// ── E3: the in-flight byte budget ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_large_downloads_stay_within_the_byte_budget() {
    const MIB: u64 = 1024 * 1024;
    let _serial = SERIAL.lock().await;
    let server = common::http().await;
    let budget = 16 * MIB;
    let egress = Egress::with_settings(Settings {
        body_bytes: budget,
        body_bytes_per_tenant: budget,
        body_wait: Duration::from_secs(30),
        ..Settings::default()
    })
    .unwrap();
    let get = |tenant: i64| {
        Request::get(
            server.url("/large"),
            common::operator(&server.origin()),
            Caller::Tenant(Tenant(tenant)),
        )
        .limits(
            Limits::default()
                .max_body(8 * 1024 * 1024)
                .any_content_type(),
        )
    };
    // Warm up (allocator arenas, TLS-free connection path), then measure from here.
    assert_eq!(
        egress.send(get(0)).await.unwrap().body().len(),
        8 * 1024 * 1024
    );
    let before = common::rss_kib();
    let peak_kib = Arc::new(AtomicU32::new(0));
    let peak_rss = Arc::new(std::sync::atomic::AtomicU64::new(before));
    let sampler = {
        let (egress, peak_kib, peak_rss) = (egress.clone(), peak_kib.clone(), peak_rss.clone());
        tokio::spawn(async move {
            loop {
                peak_kib.fetch_max(egress.stats().body_kib.in_use, Ordering::SeqCst);
                peak_rss.fetch_max(common::rss_kib(), Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };
    // 16 downloads of 8 MiB (128 MiB unbounded, up to twice that with doubling buffers) through a
    // 16 MiB budget: two at a time, the rest wait their turn. Each body is dropped once checked.
    let downloads: Vec<_> = (1..=16)
        .map(|t| {
            let egress = egress.clone();
            let request = get(t);
            tokio::spawn(async move { egress.send(request).await.map(|r| r.body().len()) })
        })
        .collect();
    for d in downloads {
        assert_eq!(d.await.unwrap().unwrap(), 8 * 1024 * 1024);
    }
    sampler.abort();
    let peak_kib = peak_kib.load(Ordering::SeqCst);
    let grew_kib = peak_rss.load(Ordering::SeqCst).saturating_sub(before);
    assert!(peak_kib <= 16 * 1024, "{peak_kib} KiB reserved");
    assert_eq!(peak_kib, 16 * 1024, "two bodies of 8 MiB at a time");
    // Budget plus the bodies the tasks have read and not yet dropped, and allocator slack; far under
    // the 128 MiB an unbounded read would hold.
    assert!(
        grew_kib < 64 * 1024,
        "resident memory grew by {grew_kib} KiB"
    );
    assert_eq!(egress.stats().body_kib.in_use, 0);

    // With a short wait the excess is refused with the budget's code instead.
    let impatient = Egress::with_settings(Settings {
        body_bytes: budget,
        body_bytes_per_tenant: budget,
        body_wait: Duration::from_millis(1),
        ..Settings::default()
    })
    .unwrap();
    let results: Vec<_> = (1..=16)
        .map(|t| {
            let egress = impatient.clone();
            let request = get(t);
            tokio::spawn(async move { egress.send(request).await.map(|r| r.body().len()) })
        })
        .collect();
    let mut refused = 0;
    for r in results {
        match r.await.unwrap() {
            Ok(len) => assert_eq!(len, 8 * 1024 * 1024),
            Err(e) => {
                assert_eq!(e.code(), "ZN-G823", "{e}");
                assert!(e.is_busy());
                refused += 1;
            }
        }
    }
    assert!(
        refused >= 1,
        "sixteen downloads cannot all fit a budget of two"
    );
    assert!(impatient.stats().body_kib.busy_total + impatient.stats().body_kib.busy_key >= 1);
}

#[tokio::test]
async fn a_body_cap_above_the_tenant_share_reads_only_declared_lengths() {
    let _serial = SERIAL.lock().await;
    let server = common::http().await;
    let egress = Egress::with_settings(Settings {
        body_bytes: 4 * 1024 * 1024,
        body_bytes_per_tenant: 2 * 1024 * 1024,
        ..Settings::default()
    })
    .unwrap();
    let get = |path: &str| {
        Request::get(
            server.url(path),
            common::operator(&server.origin()),
            Caller::Operator,
        )
        .limits(
            Limits::default()
                .max_body(8 * 1024 * 1024)
                .any_content_type(),
        )
    };
    // 1 MiB declared: reserved as declared, read.
    assert_eq!(
        egress.send(get("/mib")).await.unwrap().body().len(),
        1024 * 1024
    );
    // No length declared: the 8 MiB cap is reserved, which can never fit the 2 MiB share.
    let e = egress.send(get("/large")).await.unwrap_err();
    assert_eq!(
        e,
        EgressError::BodyBudget {
            bound: Bound::Tenant
        }
    );
}

// ── E3: the circuit breaker ──

#[tokio::test]
async fn the_breaker_opens_after_five_failures_and_closes_after_a_good_trial() {
    let _serial = SERIAL.lock().await;
    let port = common::closed_port().await;
    let cooldown = Duration::from_millis(200);
    let egress = Egress::with_settings(Settings {
        breaker_cooldown: cooldown,
        ..Settings::default()
    })
    .unwrap();
    let origin = format!("http://127.0.0.1:{port}");
    let send = |caller: Caller| {
        egress.send(Request::get(
            format!("{origin}/json"),
            common::operator(&origin),
            caller,
        ))
    };
    let seven = Caller::Tenant(Tenant(7));
    for n in 1..=5 {
        let e = send(seven).await.unwrap_err();
        assert_eq!(e.code(), "ZN-G805", "failure {n}");
        assert_eq!(egress.stats().breaker.open, usize::from(n == 5));
    }
    // Open for tenant 7: refused at once, without connecting.
    let at = Instant::now();
    let e = send(seven).await.unwrap_err();
    assert_eq!(
        e,
        EgressError::BreakerOpen {
            origin: origin.clone()
        }
    );
    assert!(e.is_busy());
    assert!(at.elapsed() < Duration::from_millis(100));
    // Tenant 8 and the operator are still admitted: they connect (and are refused by the port).
    assert_eq!(
        send(Caller::Tenant(Tenant(8))).await.unwrap_err().code(),
        "ZN-G805"
    );
    assert_eq!(send(Caller::Operator).await.unwrap_err().code(), "ZN-G805");
    // After the cooldown (and its jitter, at most a fifth): a failed trial opens it again.
    tokio::time::sleep(cooldown + cooldown / 5 + Duration::from_millis(30)).await;
    assert_eq!(send(seven).await.unwrap_err().code(), "ZN-G805");
    assert_eq!(send(seven).await.unwrap_err().code(), "ZN-G825");
    // The origin comes up; after the cooldown a good trial closes the breaker.
    let server = common::http_on(port).await;
    tokio::time::sleep(cooldown + cooldown / 5 + Duration::from_millis(30)).await;
    assert_eq!(send(seven).await.unwrap().status(), 200);
    assert_eq!(send(seven).await.unwrap().status(), 200);
    let stats = egress.stats().breaker;
    assert_eq!((stats.open, stats.half_open), (0, 0));
    assert_eq!((stats.trips, stats.refusals), (2, 2));
    assert_eq!(server.hits().len(), 2);
}

#[tokio::test]
async fn failures_a_caller_can_cause_never_open_a_breaker() {
    let _serial = SERIAL.lock().await;
    let flaky = common::flaky().await;
    let server = common::http().await;
    let egress = Egress::with_settings(Settings {
        breaker_failures: 1,
        ..Settings::default()
    })
    .unwrap();
    let seven = Caller::Tenant(Tenant(7));
    // A server that drops the connection (protocol), one that never answers in time (read
    // timeout) and a connect timeout below the floor: none of them count.
    let origin = flaky.server.origin();
    for _ in 0..3 {
        let e = egress
            .send(Request::get(
                flaky.server.url("/json"),
                common::operator(&origin),
                seven,
            ))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G811");
    }
    let slow = Request::get(
        server.url("/slow-head"),
        common::operator(&server.origin()),
        seven,
    )
    .limits(Limits::default().read(Duration::from_millis(100)));
    assert_eq!(egress.send(slow).await.unwrap_err().code(), "ZN-G812");
    let silent = common::silent().await;
    let https = format!("https://127.0.0.1:{}", silent.port());
    let tight = Request::get(format!("{https}/json"), common::operator(&https), seven)
        .limits(Limits::default().connect(Duration::from_millis(50)));
    assert_eq!(egress.send(tight).await.unwrap_err().code(), "ZN-G806");
    assert_eq!(egress.stats().breaker.entries, 0);
    assert_eq!(egress.stats().breaker.trips, 0);
    // Above the floor the same silent server counts.
    let patient = Request::get(format!("{https}/json"), common::operator(&https), seven)
        .limits(Limits::default().connect(Duration::from_secs(1)));
    assert_eq!(egress.send(patient).await.unwrap_err().code(), "ZN-G806");
    assert_eq!(egress.stats().breaker.trips, 1);
}

// ── one clock per request | rev143 ──

/// A request body of `.0` bytes that is never opened: the request ends before its connection.
struct Unopened(u64);

impl zn_egress::BodySource for Unopened {
    fn len(&self) -> u64 {
        self.0
    }

    fn open(&self) -> zn_egress::Opening {
        Box::pin(async { Err(std::io::ErrorKind::NotFound.into()) })
    }
}

#[tokio::test]
async fn the_wait_for_a_request_slot_counts_against_the_total_timeout() {
    let _serial = SERIAL.lock().await;
    let server = common::http().await;
    let mib = 1024 * 1024;
    let egress = Egress::with_settings(Settings {
        requests_per_tenant: 1,
        request_wait: Duration::from_secs(30),
        body_bytes: mib,
        body_bytes_per_tenant: mib,
        body_wait: Duration::from_millis(100),
        stream_window: mib / 2,
        ..Settings::default()
    })
    .unwrap();
    let op = common::operator(&server.origin());
    let stream = |caller: Caller, method: Method| {
        egress.stream(Request::new(
            method,
            server.url("/stall-body"),
            op.clone(),
            caller,
        ))
    };
    // Tenant 7's one request slot is held by a bodiless stream; the operator and tenant 8 fill
    // the body budget with a window each.
    let holder = stream(Caller::Tenant(Tenant(7)), Method::Head)
        .await
        .unwrap();
    let full = [
        stream(Caller::Operator, Method::Get).await.unwrap(),
        stream(Caller::Tenant(Tenant(8)), Method::Get)
            .await
            .unwrap(),
    ];
    assert_eq!(egress.stats().body_kib.in_use, 1024);
    // The late request goes to a listener that counts the connections it is offered, with a
    // stored secret that counts its opens.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let elsewhere = format!("http://{}", listener.local_addr().unwrap());
    let offered = Arc::new(AtomicU32::new(0));
    let counter = offered.clone();
    let _accepts = tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    let secret = Arc::new(Counted::new(&elsewhere));
    let total = Duration::from_millis(300);
    let late = {
        let egress = egress.clone();
        let (url, to) = (format!("{elsewhere}/upload"), common::operator(&elsewhere));
        let bearer = secret_header(&secret);
        tokio::spawn(async move {
            let limits = Limits::default().connect(total).read(total).total(total);
            let request = Request::new(Method::Put, url, to, Caller::Tenant(Tenant(7)))
                .header("authorization", bearer)
                .body_from("application/octet-stream", Arc::new(Unopened(1024)))
                .limits(limits);
            egress.send(request).await
        })
    };
    // Its deadline passes while it waits for the slot (at least a second, whatever the runner
    // does); then the slot comes free, and its body would wait for the full budget.
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(holder);
    // One clock: past its deadline it answers the total timeout at once. A total timer started
    // after the slot would have let the body's wait run out first (ZN-G823).
    let e = late.await.unwrap().unwrap_err();
    assert_eq!(e.code(), "ZN-G813", "{e}");
    // Ended as soon as its slot came: no secret opened, no connection tried (a connection would
    // have been offered long before this wait ends).
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(secret.opens.load(Ordering::SeqCst), 0, "secret opened");
    assert_eq!(offered.load(Ordering::SeqCst), 0, "connection tried");
    drop(full);
    assert_eq!(egress.stats().body_kib.in_use, 0);
}

/// A stored secret for one origin that counts its opens.
struct Counted {
    origin: String,
    opens: std::sync::atomic::AtomicUsize,
}

impl Counted {
    fn new(origin: &str) -> Self {
        Self {
            origin: origin.to_owned(),
            opens: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl zn_egress::Secret for Counted {
    fn name(&self) -> &'static str {
        "late-call"
    }

    fn allows(&self, origin: &str) -> bool {
        origin == self.origin
    }

    fn open(&self) -> Result<zn_egress::Opened, zn_egress::Refused> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        Ok(zn_egress::Opened::new(b"canary-late".to_vec()))
    }
}

#[allow(
    clippy::unwrap_used,
    reason = "test fixture: a bad template should panic"
)]
fn secret_header(secret: &Arc<Counted>) -> zn_egress::HeaderValue {
    let secret: Arc<dyn zn_egress::Secret> = secret.clone();
    zn_egress::HeaderValue::secret(secret, "Bearer {{secret}}").unwrap()
}
