//! The log canary: what egress logs for a request carries its origin, status, bytes, time and error
//! code, never a path, query string, header or body. Its own test binary, so no other test registers
//! the log call sites first and the capturing subscriber sees every event.

mod common;

use common::Capture;
use zn_egress::{
    Caller, Destination, Egress, EgressError, HeaderValue, Limits, Operator, Request, Settings,
    Tenant,
};

#[tokio::test]
async fn logs_carry_no_path_query_header_or_body() {
    let server = common::http().await;
    let capture = Capture::default();
    let _guard = capture.install();
    let egress = Egress::new().unwrap();
    let origin = server.origin();
    let request = || {
        Request::post(
            server.url("/to-echo?token=canary-query"),
            Destination::Operator(Operator::new(&origin).unwrap()),
            Caller::Operator,
        )
        .header(
            "Authorization",
            HeaderValue::sensitive("Bearer canary-header"),
        )
        .header("X-Note", HeaderValue::plain("canary-plain"))
        .body("application/json", b"{\"canary-body\":1}".to_vec())
    };
    egress.send(request()).await.unwrap();
    let e = egress
        .send(request().limits(Limits::default().max_body(1)))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G814");
    let e = egress
        .send(Request::get(
            format!(
                "https://127.0.0.1:{}/secret-path?token=canary-query",
                server.port()
            ),
            Destination::Public,
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G821");
    assert!(!e.to_string().contains("canary"), "{e}");
    assert!(!e.to_string().contains("secret-path"), "{e}");
    assert!(!e.to_string().contains("127.0.0.1"), "{e}");

    let op = Destination::Operator(Operator::new(&origin).unwrap());
    let timeout = std::time::Duration::from_secs(2);
    egress
        .connect_checked(&op, "127.0.0.1", server.port(), timeout)
        .await
        .unwrap();
    let e = egress
        .connect_checked(&Destination::Public, "localhost", 25, timeout)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G821");

    tenant_refusals(&egress, &server, &origin).await;
    streams(&egress, &server, &origin).await;

    let lines = capture.lines();
    assert!(lines.len() >= 4, "{lines:#?}");
    for line in &lines {
        for leak in [
            "canary",
            "token",
            "to-echo",
            "/echo",
            "secret-path",
            "Bearer",
        ] {
            assert!(!line.contains(leak), "{leak} in {line}");
        }
    }
    let origin_field = format!("origin={origin}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains(&origin_field) && l.contains("status=302")),
        "{lines:#?}"
    );
    assert!(lines.iter().any(|l| l.contains("status=200")), "{lines:#?}");
    let plain = format!("message=egress sensitive header over plain http origin={origin} ");
    assert!(lines.iter().any(|l| l.contains(&plain)), "{lines:#?}");
    let connects: Vec<_> = lines
        .iter()
        .filter(|l| l.contains("egress connect"))
        .collect();
    assert_eq!(connects.len(), 2, "{lines:#?}");
    assert!(connects[0].contains(&format!("origin=tcp://127.0.0.1:{}", server.port())));
    assert!(connects[1].contains("origin=tcp://localhost:25"));
    assert!(
        lines.iter().any(|l| l.contains("code=\"ZN-G814\"")),
        "{lines:#?}"
    );
    assert_tenant_causes(&lines);
    assert_stream_ends(&lines, &origin);
}

// ── streaming | decisions 7.8 "Egress streaming" ──

/// A stream read to its end and one dropped after its first chunk, on a canary path.
#[allow(
    clippy::unwrap_used,
    reason = "part of the test: a failure should panic"
)]
async fn streams(egress: &Egress, server: &common::Server, origin: &str) {
    let request = || {
        Request::get(
            server.url("/mib?token=canary-query"),
            Destination::Operator(Operator::new(origin).unwrap()),
            Caller::Tenant(Tenant(7)),
        )
        .header("X-Api-Key", HeaderValue::sensitive("canary-header"))
        .limits(Limits::default().any_content_type())
    };
    let mut whole = egress.stream(request()).await.unwrap();
    while whole.chunk().await.unwrap().is_some() {}
    assert!(!format!("{whole:?}").contains("canary"), "{whole:?}");
    drop(whole);
    let mut dropped = egress.stream(request()).await.unwrap();
    assert!(dropped.chunk().await.unwrap().is_some());
    drop(dropped);
}

/// Each stream logs its end once: origin, tenant, status, bytes and how it ended.
fn assert_stream_ends(lines: &[String], origin: &str) {
    let ends: Vec<_> = lines
        .iter()
        .filter(|l| l.contains("message=egress stream end"))
        .collect();
    assert_eq!(ends.len(), 2, "{lines:#?}");
    for end in &ends {
        assert!(end.contains(&format!("origin={origin}")), "{end}");
        assert!(
            end.contains("tenant=7") && end.contains("status=200"),
            "{end}"
        );
    }
    assert!(
        ends[0].contains("outcome=\"complete\"") && ends[0].contains("bytes=1048576"),
        "{}",
        ends[0]
    );
    assert!(ends[1].contains("outcome=\"dropped\""), "{}", ends[1]);
}

// ── tenant requests | audit2 E1, E3, E4 ──

/// A tenant's requests that the budgets and the redirect rules refuse, and a public name that does
/// not resolve: the canaries stay out of every error (and, checked by the caller, every log line).
#[allow(
    clippy::unwrap_used,
    reason = "part of the test: a failure should panic"
)]
async fn tenant_refusals(egress: &Egress, server: &common::Server, origin: &str) {
    let operator = || Destination::Operator(Operator::new(origin).unwrap());
    let request = |url: String, destination: Destination| {
        Request::post(url, destination, Caller::Tenant(Tenant(7)))
            .header("X-Api-Key", HeaderValue::sensitive("canary-header"))
            .body("application/json", b"{\"canary-body\":1}".to_vec())
    };
    let unknown = Egress::new()
        .unwrap()
        .with_resolver(std::sync::Arc::new(common::Fixed::Fail));
    let public = request(
        "https://nothing.internal/hook?token=canary-query".to_owned(),
        Destination::Public,
    );
    let unreachable = unknown.send(public).await.unwrap_err();
    assert_eq!(unreachable, EgressError::Unreachable);
    let leaves = request(
        server.url("/post-to-other-origin?token=canary-query"),
        operator(),
    );
    let redirect = egress.send(leaves).await.unwrap_err();
    assert_eq!(redirect.code(), "ZN-G826");
    let tight = Egress::with_settings(Settings {
        body_bytes: 1024 * 1024,
        body_bytes_per_tenant: 1024 * 1024,
        ..Settings::default()
    })
    .unwrap();
    let big = request(server.url("/chunked?token=canary-query"), operator())
        .limits(Limits::default().max_body(2 * 1024 * 1024));
    let budget = tight.send(big).await.unwrap_err();
    assert_eq!(budget.code(), "ZN-G823");
    for e in [unreachable, redirect, budget] {
        assert!(!format!("{e} {e:?}").contains("canary"), "{e}");
    }
}

/// The operator's log keeps the cause of a public ZN-G821 (code, host, range) and the tenant.
fn assert_tenant_causes(lines: &[String]) {
    assert!(
        lines.iter().any(|l| l.contains("code=\"ZN-G821\"")
            && l.contains("cause=\"ZN-G803\"")
            && l.contains("127.0.0.0/8")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("cause=\"ZN-G804\"")
            && l.contains("nothing.internal")
            && l.contains("tenant=7")),
        "{lines:#?}"
    );
    for code in ["ZN-G826", "ZN-G823"] {
        assert!(
            lines
                .iter()
                .any(|l| l.contains(&format!("code=\"{code}\"")) && l.contains("tenant=7")),
            "{code}: {lines:#?}"
        );
    }
}
