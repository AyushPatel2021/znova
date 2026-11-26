//! The log canary: what egress logs for a request carries its origin, status, bytes, time and error
//! code, never a path, query string, header or body. Its own test binary, so no other test registers
//! the log call sites first and the capturing subscriber sees every event.

mod common;

use common::Capture;
use zn_egress::{Destination, Egress, HeaderValue, Limits, Operator, Request};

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
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G803");
    assert!(!e.to_string().contains("canary"), "{e}");
    assert!(!e.to_string().contains("secret-path"), "{e}");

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
    assert_eq!(e.code(), "ZN-G803");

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
    assert!(
        lines.iter().any(|l| l.contains("code=\"ZN-G803\"")),
        "{lines:#?}"
    );
}
