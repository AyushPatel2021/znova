//! The log canary of stored secrets (CLAUDE.md rules 11 and 19): a secret sent, refused off its
//! origins, refused on a redirect and refused by its open never puts its value in a log line. Its
//! own test binary, so no other test registers the log call sites first and the capturing
//! subscriber sees every event (the happy path's line is asserted, so a silent capture fails).

mod common;

use std::sync::Arc;

use common::{Capture, egress, trusting};
use zn_egress::{Caller, HeaderValue, Opened, Refused, Request, Secret, Tenant};

const CANARY: &str = "canary-logged-secret-91c2";

struct Stored {
    origin: String,
    value: Result<&'static str, Refused>,
}

impl Secret for Stored {
    fn name(&self) -> &'static str {
        "billing-api"
    }

    fn allows(&self, origin: &str) -> bool {
        origin == self.origin
    }

    fn open(&self) -> Result<Opened, Refused> {
        self.value.map(|v| Opened::new(v.as_bytes().to_vec()))
    }
}

#[tokio::test]
async fn no_secret_value_reaches_a_log_line() {
    let tls = common::https().await;
    let capture = Capture::default();
    let _guard = capture.install();
    let egress = egress();
    let origin = format!("https://127.0.0.1:{}", tls.server.port());
    let send = |path: &'static str, bound: &str, value: Result<&'static str, Refused>| {
        let secret: Arc<dyn Secret> = Arc::new(Stored {
            origin: bound.to_owned(),
            value,
        });
        egress.send(
            Request::get(
                tls.server.https_url("127.0.0.1", path),
                trusting(&origin, &tls.ca_pem),
                Caller::Tenant(Tenant(7)),
            )
            .header(
                "Authorization",
                HeaderValue::secret(secret, "Bearer {{secret}}").unwrap(),
            )
            .leave_operator_on_redirect(),
        )
    };
    let ok = send("/to-echo", &origin, Ok(CANARY)).await.unwrap();
    assert_eq!(ok.status(), 200);
    let codes = [
        send("/json", "https://api.example.com:443", Ok(CANARY)).await,
        send("/to-http", &origin, Ok(CANARY)).await,
        send("/json", &origin, Err(Refused::Sealed("ZN-G848"))).await,
        send("/json", &origin, Ok("canary-logged-secret\r\nx: 1")).await,
    ]
    .map(|r| r.unwrap_err().code());
    assert_eq!(codes, ["ZN-G870", "ZN-G871", "ZN-G874", "ZN-G876"]);
    let lines = capture.lines();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("message=egress ") && l.contains(&origin)),
        "the sent request was logged: {lines:?}"
    );
    for code in codes {
        assert!(
            lines.iter().any(|l| l.contains(code)),
            "{code} logged: {lines:?}"
        );
    }
    for line in &lines {
        assert!(!line.contains("canary-logged"), "{line}");
        assert!(!line.contains("Bearer"), "{line}");
    }
}
