//! HTTPS egress against a local server whose certificate a test CA made at run time: an operator
//! endpoint that trusts only that CA, certificates that must not verify, the handshake inside the
//! connect timeout, and public HTTPS that never reaches it. No external network.

mod common;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use common::{Hit, egress, trusting};
use zn_egress::{Caller, Destination, Limits, Operator, Request};

#[tokio::test]
async fn an_operator_trusting_its_ca_reaches_the_server_by_name_and_address() {
    let tls = common::https().await;
    let egress = egress();
    for host in ["localhost", "127.0.0.1"] {
        let origin = tls.server.https_url(host, "");
        let response = egress
            .send(Request::get(
                tls.server.https_url(host, "/json"),
                trusting(&origin, &tls.ca_pem),
                Caller::Operator,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{host}");
        assert_eq!(response.body(), br#"{"ok":true}"#);
        assert_eq!(response.origin(), origin);
    }
    let op = Operator::new(&tls.server.https_url("localhost", ""))
        .unwrap()
        .trust_only(&tls.ca_pem)
        .unwrap();
    assert!(format!("{op:?}").contains("own_ca: true"), "{op:?}");
}

#[tokio::test]
async fn certificates_that_do_not_verify_are_refused() {
    let tls = common::https().await;
    let egress = egress();
    let origin = tls.server.https_url("localhost", "");
    let url = tls.server.https_url("localhost", "/json");
    // Signed by a CA the endpoint does not trust.
    let e = egress
        .send(Request::get(
            &url,
            trusting(&origin, &tls.other_ca_pem),
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G807", "{e}");
    assert!(!e.is_refusal());
    // An operator endpoint without its own CA verifies against the system's roots.
    let system = Destination::Operator(Operator::new(&origin).unwrap());
    let e = egress
        .send(Request::get(&url, system, Caller::Operator))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G807", "{e}");
    // Valid for localhost and 127.0.0.1 only, not for another name pointed at the same address.
    let named = format!("https://svc.internal:{}", tls.server.port());
    let pointed = egress.with_resolver(Arc::new(common::Fixed::Answer(vec![IpAddr::V4(
        Ipv4Addr::LOCALHOST,
    )])));
    let e = pointed
        .send(Request::get(
            format!("{named}/json"),
            trusting(&named, &tls.ca_pem),
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G807", "{e}");
    assert_eq!(tls.server.hits(), Vec::<Hit>::new());
}

#[tokio::test]
async fn public_https_never_reaches_the_local_server() {
    let tls = common::https().await;
    let egress = egress();
    for host in ["localhost", "127.0.0.1", "[::ffff:127.0.0.1]"] {
        let e = egress
            .send(Request::get(
                tls.server.https_url(host, "/json"),
                Destination::Public,
                Caller::Operator,
            ))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G821", "{host}: {e}");
    }
    assert_eq!(tls.server.hits(), Vec::<Hit>::new());
}

#[tokio::test]
async fn redirects_out_of_the_operator_origin_are_refused_over_https() {
    let tls = common::https().await;
    let egress = egress();
    let at = |host: &str, path: &str| {
        let origin = tls.server.https_url(host, "");
        Request::get(
            format!("{origin}{path}"),
            trusting(&origin, &tls.ca_pem),
            Caller::Operator,
        )
    };
    // From 127.0.0.1 to localhost, and from localhost to 127.0.0.1: another origin. By default an
    // operator follows no redirect off its origin; allowed, the next hop is public and blocked.
    for (host, path) in [
        ("127.0.0.1", "/to-other-origin"),
        ("localhost", "/to-loopback-https"),
    ] {
        let e = egress.send(at(host, path)).await.unwrap_err();
        assert_eq!(e.code(), "ZN-G826", "{e}");
        let e = egress
            .send(at(host, path).leave_operator_on_redirect())
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G821", "{e}");
    }
    // On its own origin the redirect is followed with the operator's CA.
    let response = egress.send(at("localhost", "/to-echo")).await.unwrap();
    assert_eq!(response.redirects(), 1);
    assert_eq!(response.status(), 200);
    let paths: Vec<_> = tls.server.hits().into_iter().map(|h| h.path).collect();
    assert_eq!(
        paths,
        [
            "/to-other-origin",
            "/to-other-origin",
            "/to-loopback-https",
            "/to-loopback-https",
            "/to-echo",
            "/echo"
        ]
    );
}

#[tokio::test]
async fn the_handshake_counts_against_the_connect_timeout() {
    let silent = common::silent().await;
    let origin = format!("https://127.0.0.1:{}", silent.port());
    let pem = common::https().await.ca_pem;
    let limits = Limits::default().connect(Duration::from_millis(200));
    let e = egress()
        .send(
            Request::get(
                format!("{origin}/json"),
                trusting(&origin, &pem),
                Caller::Operator,
            )
            .limits(limits),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G806", "{e}");
}

#[tokio::test]
async fn plain_http_to_a_tls_port_fails_as_a_protocol_error() {
    let tls = common::https().await;
    let origin = format!("http://127.0.0.1:{}", tls.server.port());
    let e = egress()
        .send(Request::get(
            format!("{origin}/json"),
            Destination::Operator(Operator::new(&origin).unwrap()),
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G811", "{e}");
}
