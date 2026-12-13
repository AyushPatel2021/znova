//! Plain-HTTP egress against a local server: what an operator endpoint reaches and a public
//! destination never does, redirects, limits, timeouts and `connect_checked` (the log canary is in
//! `logs.rs`). No external network: every address is 127.0.0.1 or a name a test resolver maps there.

mod common;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use common::{Fixed, Hit, echoed, egress, operator};
use zn_egress::{Caller, Destination, HeaderValue, Limits, Method, Request};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

// ── destinations ──

#[tokio::test]
async fn an_operator_endpoint_reaches_the_local_server() {
    let server = common::http().await;
    let response = egress()
        .send(Request::get(
            server.url("/json"),
            operator(&server.origin()),
            Caller::Operator,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.body(), br#"{"ok":true}"#);
    assert_eq!(response.content_type(), Some("application/json"));
    assert_eq!(response.origin(), server.origin());
    assert_eq!(response.redirects(), 0);
    let debug = format!("{response:?}");
    assert!(!debug.contains("ok"), "{debug}");
}

#[tokio::test]
async fn a_public_destination_never_reaches_the_local_server() {
    let server = common::http().await;
    let egress = egress();
    // Plain http is refused before anything else.
    let e = egress
        .send(Request::get(
            server.url("/json"),
            Destination::Public,
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G802");
    assert!(e.is_refusal());
    // https to the loopback address, as a literal, a mapped literal and a name.
    let port = server.port();
    for url in [
        format!("https://127.0.0.1:{port}/json"),
        format!("https://[::ffff:127.0.0.1]:{port}/json"),
        format!("https://[::1]:{port}/json"),
        format!("https://localhost:{port}/json"),
    ] {
        let e = egress
            .send(Request::get(&url, Destination::Public, Caller::Operator))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G821", "{url}: {e}");
        assert!(
            !e.is_refusal(),
            "{url}: answered like an unreachable address"
        );
    }
    assert_eq!(server.hits(), Vec::<Hit>::new());
}

#[tokio::test]
async fn a_resolver_cannot_widen_what_public_reaches() {
    let server = common::http().await;
    let url = format!("https://svc.test:{}/json", server.port());
    for answer in [
        vec![LOOPBACK],
        vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))],
        // One public answer next to a private one still refuses the name.
        vec![IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14)), LOOPBACK],
        vec![IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))],
    ] {
        let egress = egress().with_resolver(Arc::new(Fixed::Answer(answer.clone())));
        let e = egress
            .send(Request::get(&url, Destination::Public, Caller::Operator))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G821", "{answer:?}");
    }
    assert_eq!(server.hits(), Vec::<Hit>::new());
}

#[tokio::test]
async fn an_operator_name_connects_on_the_url_port_whatever_the_resolver_says() {
    let server = common::http().await;
    let origin = format!("http://svc.internal:{}", server.port());
    let egress = egress().with_resolver(Arc::new(Fixed::Answer(vec![LOOPBACK])));
    let response = egress
        .send(Request::get(
            format!("{origin}/echo"),
            operator(&origin),
            Caller::Operator,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        echoed(response.body(), "host"),
        format!("svc.internal:{}", server.port())
    );
}

#[tokio::test]
async fn an_operator_destination_takes_only_its_own_origin() {
    let server = common::http().await;
    let egress = egress();
    let other_port = common::closed_port().await;
    for url in [
        format!("http://127.0.0.1:{other_port}/json"),
        format!("http://localhost:{}/json", server.port()),
        server.https_url("127.0.0.1", "/json"),
    ] {
        let e = egress
            .send(Request::get(
                &url,
                operator(&server.origin()),
                Caller::Operator,
            ))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G818", "{url}");
        assert!(e.is_refusal());
    }
    assert_eq!(server.hits(), Vec::<Hit>::new());
}

#[tokio::test]
async fn lookups_and_connections_that_fail() {
    let egress = egress();
    let port = common::closed_port().await;
    let origin = format!("http://127.0.0.1:{port}");
    let e = egress
        .send(Request::get(
            format!("{origin}/json"),
            operator(&origin),
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G805");
    assert!(!e.is_refusal());

    let named = format!("http://svc.internal:{port}");
    let failing = egress.clone().with_resolver(Arc::new(Fixed::Fail));
    let e = failing
        .send(Request::get(
            format!("{named}/json"),
            operator(&named),
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G804");
    let empty = egress
        .clone()
        .with_resolver(Arc::new(Fixed::Answer(Vec::new())));
    let e = empty
        .send(Request::get(
            format!("{named}/json"),
            operator(&named),
            Caller::Operator,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G804");

    let never = egress.with_resolver(Arc::new(Fixed::Never));
    let limits = Limits::default().connect(Duration::from_millis(200));
    let e = never
        .send(
            Request::get(format!("{named}/json"), operator(&named), Caller::Operator)
                .limits(limits),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G806");
}

#[tokio::test]
async fn bad_headers_and_limits_send_nothing() {
    let server = common::http().await;
    let egress = egress();
    let send = |request: Request| egress.send(request);
    let get = || {
        Request::get(
            server.url("/json"),
            operator(&server.origin()),
            Caller::Operator,
        )
    };
    let e = send(get().header("Host", HeaderValue::plain("other.test")))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G810");
    let e = send(get().header("Transfer-Encoding", HeaderValue::plain("chunked")))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G810");
    let e = send(get().header("x-note", HeaderValue::sensitive("a\r\nx-smuggled: 1")))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G809");
    assert!(!e.to_string().contains("smuggled"), "{e}");
    let e = send(get().limits(Limits::default().max_body(0)))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G819");
    let e = send(Request::get(
        "not a url",
        operator(&server.origin()),
        Caller::Operator,
    ))
    .await
    .unwrap_err();
    assert_eq!(e.code(), "ZN-G801");
    assert_eq!(server.hits(), Vec::<Hit>::new());
}

#[tokio::test]
async fn the_wire_request_carries_our_defaults_and_the_body() {
    let server = common::http().await;
    let origin = server.origin();
    let response = egress()
        .send(
            Request::post(
                server.url("/echo?page=2"),
                operator(&origin),
                Caller::Operator,
            )
            .body("application/json", b"{}".to_vec()),
        )
        .await
        .unwrap();
    let echo = response.into_body();
    assert_eq!(echoed(&echo, "method"), "POST");
    assert_eq!(echoed(&echo, "agent"), "znova");
    assert_eq!(echoed(&echo, "encoding"), "identity");
    assert_eq!(echoed(&echo, "query"), "page=2");
    assert_eq!(
        echoed(&echo, "host"),
        format!("127.0.0.1:{}", server.port())
    );
    let response = egress()
        .send(
            Request::new(
                Method::Put,
                server.url("/echo"),
                operator(&origin),
                Caller::Operator,
            )
            .header("User-Agent", HeaderValue::plain("caller"))
            .header("Accept-Encoding", HeaderValue::plain("gzip")),
        )
        .await
        .unwrap();
    let echo = response.into_body();
    assert_eq!(echoed(&echo, "method"), "PUT");
    assert_eq!(echoed(&echo, "agent"), "caller");
    assert_eq!(echoed(&echo, "encoding"), "gzip");
}

// ── redirects ──

fn with_secrets(request: Request) -> Request {
    request
        .header(
            "Authorization",
            HeaderValue::plain("Bearer plain-but-a-credential"),
        )
        .header("X-Api-Key", HeaderValue::sensitive("k"))
}

#[tokio::test]
async fn a_redirect_on_the_same_origin_keeps_every_header() {
    let server = common::http().await;
    let origin = server.origin();
    let response = egress()
        .send(with_secrets(Request::get(
            server.url("/to-echo"),
            operator(&origin),
            Caller::Operator,
        )))
        .await
        .unwrap();
    assert_eq!(response.redirects(), 1);
    let echo = response.into_body();
    assert_eq!(echoed(&echo, "authorization"), "true");
    assert_eq!(echoed(&echo, "x_api_key"), "true");
    assert_eq!(echoed(&echo, "method"), "GET");

    // 302 after a POST continues as a GET; 307 repeats the POST.
    let post = || {
        Request::post(server.url("/to-echo"), operator(&origin), Caller::Operator)
            .body("application/json", b"{}".to_vec())
    };
    let echo = egress().send(post()).await.unwrap().into_body();
    assert_eq!(echoed(&echo, "method"), "GET");
    let response = egress()
        .send(
            Request::post(
                server.url("/post-to-echo"),
                operator(&origin),
                Caller::Operator,
            )
            .body("application/json", b"{}".to_vec()),
        )
        .await
        .unwrap();
    assert_eq!(echoed(response.body(), "method"), "POST");
}

#[tokio::test]
async fn a_redirect_to_another_origin_is_public_and_carries_no_secret() {
    let server = common::http().await;
    let egress = egress();
    let get = |path: &str| {
        with_secrets(Request::get(
            server.url(path),
            operator(&server.origin()),
            Caller::Operator,
        ))
        .leave_operator_on_redirect()
    };
    // To localhost over http: the new origin is public, so plain http is refused.
    let e = egress.send(get("/to-other-origin")).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G802");
    // To 127.0.0.1, its mapped form and the metadata address over https: unreachable.
    for path in ["/to-loopback-https", "/to-mapped", "/to-metadata"] {
        let e = egress.send(get(path)).await.unwrap_err();
        assert_eq!(e.code(), "ZN-G821", "{path}: {e}");
    }
    // Only the redirecting routes were reached; no request with a secret got past the origin.
    let paths: Vec<_> = server.hits().into_iter().map(|h| h.path).collect();
    assert_eq!(
        paths,
        [
            "/to-other-origin",
            "/to-loopback-https",
            "/to-mapped",
            "/to-metadata"
        ]
    );
}

#[tokio::test]
async fn an_operator_follows_no_redirect_off_its_origin_by_default() {
    let server = common::http().await;
    let egress = egress();
    let get = |path: &str| {
        Request::get(
            server.url(path),
            operator(&server.origin()),
            Caller::Operator,
        )
    };
    for path in ["/to-other-origin", "/to-loopback-https", "/to-metadata"] {
        let e = egress.send(get(path)).await.unwrap_err();
        assert_eq!(e.code(), "ZN-G826", "{path}: {e}");
        assert!(e.to_string().contains("off the operator endpoint"), "{e}");
    }
    // A body never follows a 307 to another origin, even when leaving is allowed.
    let post = || {
        Request::post(
            server.url("/post-to-other-origin"),
            operator(&server.origin()),
            Caller::Operator,
        )
        .body("application/json", b"{\"canary-body\":1}".to_vec())
        .leave_operator_on_redirect()
    };
    let e = egress.send(post()).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G826");
    assert!(e.to_string().contains("with the body"), "{e}");
    assert!(!e.to_string().contains("canary"), "{e}");
    // Allowed both ways, the next hop is public: plain http to localhost is refused before sending.
    let e = egress
        .send(post().resend_body_across_origins())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G802");
    // The same-origin 307 keeps the body as before.
    let response = egress
        .send(
            Request::post(
                server.url("/post-to-echo"),
                operator(&server.origin()),
                Caller::Operator,
            )
            .body("application/json", b"{}".to_vec()),
        )
        .await
        .unwrap();
    assert_eq!(echoed(response.body(), "method"), "POST");
    let paths: Vec<_> = server.hits().into_iter().map(|h| h.path).collect();
    assert_eq!(
        paths,
        [
            "/to-other-origin",
            "/to-loopback-https",
            "/to-metadata",
            "/post-to-other-origin",
            "/post-to-other-origin",
            "/post-to-echo",
            "/echo"
        ]
    );
}

#[tokio::test]
async fn redirects_that_cannot_be_followed() {
    let server = common::http().await;
    let egress = egress();
    let get = |path: &str| {
        Request::get(
            server.url(path),
            operator(&server.origin()),
            Caller::Operator,
        )
    };
    let e = egress.send(get("/loop")).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G816");
    assert_eq!(
        server.hits().len(),
        4,
        "the first request and three redirects"
    );
    let e = egress
        .send(get("/loop").limits(Limits::default().redirects(1)))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G816");
    let e = egress.send(get("/no-location")).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G817");
    // With redirects off the redirect itself is the answer, whatever its content type.
    let response = egress
        .send(get("/loop").limits(Limits::default().redirects(0)))
        .await
        .unwrap();
    assert_eq!(response.status(), 302);
    assert_eq!(response.header("Location"), Some("/loop"));
    assert_eq!(response.headers("location"), ["/loop"]);
    assert_eq!(response.redirects(), 0);
}

// ── limits ──

#[tokio::test]
async fn bodies_over_the_cap_are_refused() {
    let server = common::http().await;
    let egress = egress();
    let get = |path: &str, cap: usize| {
        Request::get(
            server.url(path),
            operator(&server.origin()),
            Caller::Operator,
        )
        .limits(Limits::default().max_body(cap))
    };
    // Declared by Content-Length.
    let e = egress.send(get("/big", 1024)).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G814");
    assert_eq!(
        egress.send(get("/big", 2048)).await.unwrap().body().len(),
        2048
    );
    // Counted as it arrives.
    let e = egress.send(get("/chunked", 2048)).await.unwrap_err();
    assert_eq!(e.code(), "ZN-G814");
    let body = egress
        .send(get("/chunked", 4096))
        .await
        .unwrap()
        .into_body();
    assert_eq!(body.len(), 4096);
}

#[tokio::test]
async fn content_types_must_be_allowed() {
    let server = common::http().await;
    let egress = egress();
    let get = |path: &str| {
        Request::get(
            server.url(path),
            operator(&server.origin()),
            Caller::Operator,
        )
    };
    for path in ["/html", "/untyped", "/error-html"] {
        let e = egress.send(get(path)).await.unwrap_err();
        assert_eq!(e.code(), "ZN-G815", "{path}");
    }
    let e = egress.send(get("/error-html")).await.unwrap_err();
    assert!(e.to_string().contains("(status 500)"), "{e}");
    let response = egress.send(get("/json-charset")).await.unwrap();
    assert_eq!(
        response.content_type(),
        Some("application/json; charset=utf-8")
    );
    let response = egress.send(get("/empty")).await.unwrap();
    assert_eq!(response.status(), 204);
    assert_eq!(response.body(), b"");
    let html = Limits::default().content_types(&["text/html"]);
    let response = egress.send(get("/html").limits(html)).await.unwrap();
    assert_eq!(response.body(), b"<p>hi</p>");
    let any = Limits::default().any_content_type();
    let response = egress.send(get("/untyped").limits(any)).await.unwrap();
    assert_eq!(response.body(), b"data");
    // A HEAD reads no body, so its type is not checked.
    let head = Request::new(
        Method::Head,
        server.url("/html"),
        operator(&server.origin()),
        Caller::Operator,
    );
    assert_eq!(egress.send(head).await.unwrap().status(), 200);
}

#[tokio::test]
async fn a_silent_server_hits_the_read_timeout() {
    let server = common::http().await;
    let egress = egress();
    let limits = Limits::default().read(Duration::from_millis(200));
    for path in ["/slow-head", "/stall-body"] {
        let e = egress
            .send(
                Request::get(
                    server.url(path),
                    operator(&server.origin()),
                    Caller::Operator,
                )
                .limits(limits.clone()),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G812", "{path}");
    }
}

#[tokio::test]
async fn a_slow_trickle_hits_the_total_timeout() {
    let server = common::http().await;
    let limits = Limits::default()
        .connect(Duration::from_millis(300))
        .read(Duration::from_millis(300))
        .total(Duration::from_millis(500));
    let e = egress()
        .send(
            Request::get(
                server.url("/drip"),
                operator(&server.origin()),
                Caller::Operator,
            )
            .limits(limits),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G813");
}

// ── connect_checked ──

#[tokio::test]
async fn connect_checked_follows_the_same_rules() {
    let server = common::http().await;
    let egress = egress();
    let timeout = Duration::from_secs(2);
    let op = operator(&server.origin());
    let connected = egress
        .connect_checked(&op, "127.0.0.1", server.port(), timeout)
        .await
        .unwrap();
    assert_eq!(connected.peer(), server.addr);
    assert_eq!(connected.host(), "127.0.0.1");
    drop(connected.into_stream());

    let e = egress
        .connect_checked(&op, "127.0.0.1", server.port() ^ 1, timeout)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G818");
    let e = egress
        .connect_checked(&op, "localhost", server.port(), timeout)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G818");
    let e = egress
        .connect_checked(&op, "127.0.0.1", 0, timeout)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G801");
    for host in ["127.0.0.1", "localhost", "::1"] {
        let e = egress
            .connect_checked(&Destination::Public, host, server.port(), timeout)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G821", "{host}");
    }

    let named = format!("http://smtp.internal:{}", server.port());
    let pointed = egress
        .clone()
        .with_resolver(Arc::new(Fixed::Answer(vec![LOOPBACK])));
    let connected = pointed
        .connect_checked(&operator(&named), "SMTP.internal", server.port(), timeout)
        .await
        .unwrap();
    assert_eq!(connected.host(), "smtp.internal");
    assert_eq!(connected.peer(), server.addr);
    let never = egress.with_resolver(Arc::new(Fixed::Never));
    let e = never
        .connect_checked(
            &operator(&named),
            "smtp.internal",
            server.port(),
            Duration::from_millis(100),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G806");
}
