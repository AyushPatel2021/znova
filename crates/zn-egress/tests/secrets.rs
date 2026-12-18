//! Stored secrets on the wire (docs/decisions.md 7.6 "Opening", slice 2) against the local HTTPS
//! server: the secret reaches its bound origin with its value, is opened once per hop and never
//! reaches an origin outside its own, a redirect off them (a downgrade to http included) or a call
//! outside its uses. The log canary is in `secret_logs.rs`. No external network.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{echoed, egress, trusting};
use zn_egress::{
    Caller, Egress, EgressError, HeaderValue, Opened, Refused, Request, Secret, SecretStats, Tenant,
};

const CANARY: &str = "canary-secret-value-7f3a";

/// A stored secret as the tests need it: its bound origins and what its open gives.
struct Stored {
    origins: Vec<String>,
    value: Result<&'static str, Refused>,
    opens: AtomicUsize,
}

impl Stored {
    fn new(origins: &[&str], value: Result<&'static str, Refused>) -> Arc<Self> {
        Arc::new(Self {
            origins: origins.iter().map(|o| (*o).to_owned()).collect(),
            value,
            opens: AtomicUsize::new(0),
        })
    }
}

impl Secret for Stored {
    fn name(&self) -> &'static str {
        "billing-api"
    }

    fn allows(&self, origin: &str) -> bool {
        self.origins.iter().any(|o| o == origin)
    }

    fn open(&self) -> Result<Opened, Refused> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        self.value.map(|v| Opened::new(v.as_bytes().to_vec()))
    }
}

#[allow(
    clippy::unwrap_used,
    reason = "test fixture: a bad template should panic"
)]
fn bearer(secret: &Arc<Stored>) -> HeaderValue {
    let secret: Arc<dyn Secret> = secret.clone();
    HeaderValue::secret(secret, "Bearer {{secret}}").unwrap()
}

/// The canonical origin of the local HTTPS server (the port always written).
fn bound(tls: &common::Tls) -> String {
    format!("https://127.0.0.1:{}", tls.server.port())
}

async fn send(
    egress: &Egress,
    tls: &common::Tls,
    path: &str,
    secret: &Arc<Stored>,
) -> Result<zn_egress::Response, EgressError> {
    let origin = format!("https://127.0.0.1:{}", tls.server.port());
    egress
        .send(
            Request::get(
                tls.server.https_url("127.0.0.1", path),
                trusting(&origin, &tls.ca_pem),
                Caller::Tenant(Tenant(7)),
            )
            .header("Authorization", bearer(secret))
            .leave_operator_on_redirect(),
        )
        .await
}

fn never_shows(text: &str) {
    assert!(!text.contains(CANARY), "{text}");
    assert!(!text.contains("canary-secret"), "{text}");
}

#[tokio::test]
async fn the_secret_reaches_its_bound_origin_with_its_value() {
    let tls = common::https().await;
    let egress = egress();
    let secret = Stored::new(&[&bound(&tls)], Ok(CANARY));
    let response = send(&egress, &tls, "/json", &secret).await.unwrap();
    assert_eq!(response.status(), 200);
    let hits = tls.server.hits();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].authorization_value.as_deref(),
        Some(format!("Bearer {CANARY}").as_str())
    );
    assert_eq!(secret.opens.load(Ordering::SeqCst), 1);
    let stats = egress.stats();
    assert_eq!(
        stats.secrets,
        SecretStats {
            opened: 1,
            ..SecretStats::default()
        }
    );
    never_shows(&format!("{stats:?}"));
    never_shows(&format!("{response:?}"));
}

#[tokio::test]
async fn a_redirect_on_the_same_origin_keeps_the_secret_and_opens_it_again() {
    let tls = common::https().await;
    let egress = egress();
    let secret = Stored::new(&[&bound(&tls)], Ok(CANARY));
    let response = send(&egress, &tls, "/to-echo", &secret).await.unwrap();
    assert_eq!(response.redirects(), 1);
    assert_eq!(echoed(response.body(), "authorization"), "true");
    let values: Vec<_> = tls
        .server
        .hits()
        .into_iter()
        .map(|h| h.authorization_value)
        .collect();
    let want = Some(format!("Bearer {CANARY}"));
    assert_eq!(values, [want.clone(), want]);
    // Opened per hop, just before that hop's request.
    assert_eq!(secret.opens.load(Ordering::SeqCst), 2);
    assert_eq!(egress.stats().secrets.opened, 2);
}

#[tokio::test]
async fn an_origin_outside_the_secret_gets_nothing() {
    let tls = common::https().await;
    let egress = egress();
    // Bound elsewhere, and to this host on another port.
    let other_port = format!("https://127.0.0.1:{}", tls.server.port().wrapping_add(1));
    let secret = Stored::new(&["https://api.example.com:443", &other_port], Ok(CANARY));
    let e = send(&egress, &tls, "/json", &secret).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G870");
    assert!(e.is_refusal());
    never_shows(&e.to_string());
    never_shows(&format!("{e:?}"));
    assert!(tls.server.hits().is_empty(), "no connection was made");
    assert_eq!(secret.opens.load(Ordering::SeqCst), 0, "never opened");
    assert_eq!(
        egress.stats().secrets,
        SecretStats {
            off_origin: 1,
            ..SecretStats::default()
        }
    );
}

#[tokio::test]
async fn a_redirect_off_the_secret_origins_is_refused() {
    let tls = common::https().await;
    let egress = egress();
    let secret = Stored::new(&[&bound(&tls)], Ok(CANARY));
    // Another host (localhost on the same port), and the same host over plain http.
    for (path, to) in [("/to-other-origin", "localhost"), ("/to-http", "http")] {
        let e = send(&egress, &tls, path, &secret).await.unwrap_err();
        assert_eq!(e.code(), "ZN-G871", "{to}: {e}");
        assert!(e.is_refusal());
        never_shows(&e.to_string());
        never_shows(&format!("{e:?}"));
    }
    // Only the redirecting hops reached the server, each with its legitimate secret; nothing
    // followed them.
    let hits: Vec<_> = tls.server.hits().into_iter().map(|h| h.path).collect();
    assert_eq!(hits, ["/to-other-origin", "/to-http"]);
    assert_eq!(secret.opens.load(Ordering::SeqCst), 2);
    assert_eq!(
        egress.stats().secrets,
        SecretStats {
            opened: 2,
            off_redirect: 2,
            ..SecretStats::default()
        }
    );
}

#[tokio::test]
async fn refused_opens_send_nothing() {
    let tls = common::https().await;
    let egress = egress();
    let o = bound(&tls);
    let cases = [
        (Err(Refused::Use), "ZN-G872"),
        (Err(Refused::Key("ZN-G846")), "ZN-G873"),
        (Err(Refused::Sealed("ZN-G848")), "ZN-G874"),
        (Ok("canary-secret\r\nx-injected: 1"), "ZN-G876"),
    ];
    for (value, code) in cases {
        let secret = Stored::new(&[&o], value);
        let e = send(&egress, &tls, "/json", &secret).await.unwrap_err();
        assert_eq!(e.code(), code, "{e}");
        assert!(e.is_refusal());
        never_shows(&e.to_string());
    }
    assert!(tls.server.hits().is_empty(), "nothing reached the server");
    assert_eq!(
        egress.stats().secrets,
        SecretStats {
            uses: 1,
            key: 1,
            sealed: 1,
            value: 1,
            ..SecretStats::default()
        }
    );
}

#[tokio::test]
async fn request_debug_and_templates() {
    let tls = common::https().await;
    let secret = Stored::new(&[&bound(&tls)], Ok(CANARY));
    let r = Request::get(
        tls.server.https_url("127.0.0.1", "/json"),
        trusting(&bound(&tls), &tls.ca_pem),
        Caller::Tenant(Tenant(7)),
    )
    .header("Authorization", bearer(&secret));
    let debug = format!("{r:?} {:?}", bearer(&secret));
    never_shows(&debug);
    assert!(debug.contains("<secret billing-api>"), "{debug}");
    assert_eq!(
        secret.opens.load(Ordering::SeqCst),
        0,
        "Debug opens nothing"
    );
    let dyn_secret: Arc<dyn Secret> = secret;
    let e = HeaderValue::secret(dyn_secret, "Bearer").unwrap_err();
    assert_eq!(e.code(), "ZN-G875");
}

#[tokio::test]
async fn a_request_that_never_gets_its_slot_opens_nothing() {
    let tls = common::https().await;
    let egress = Egress::with_settings(zn_egress::Settings {
        requests_per_tenant_origin: 1,
        request_wait: std::time::Duration::from_millis(1),
        ..zn_egress::Settings::default()
    })
    .unwrap();
    let origin = bound(&tls);
    let request = |path: &str, secret: &Arc<Stored>| {
        Request::get(
            tls.server.https_url("127.0.0.1", path),
            trusting(&origin, &tls.ca_pem),
            Caller::Tenant(Tenant(7)),
        )
        .header("Authorization", bearer(secret))
    };
    // The first request holds the tenant's one slot at the origin while the server stalls.
    let holding = Stored::new(&[&origin], Ok(CANARY));
    let first = tokio::spawn({
        let egress = egress.clone();
        let r = request("/slow-head", &holding);
        async move { egress.send(r).await }
    });
    let mut reached = false;
    for _ in 0..10_000 {
        if tls.server.hits().iter().any(|h| h.path == "/slow-head") {
            reached = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    assert!(reached, "the first request reached the server");
    // The second waits for the slot, is refused, and never opened its secret.
    let waiting = Stored::new(&[&origin], Ok(CANARY));
    let e = egress.send(request("/json", &waiting)).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G824");
    assert_eq!(waiting.opens.load(Ordering::SeqCst), 0);
    assert_eq!(holding.opens.load(Ordering::SeqCst), 1);
    assert_eq!(egress.stats().secrets.opened, 1);
    first.abort();
}
