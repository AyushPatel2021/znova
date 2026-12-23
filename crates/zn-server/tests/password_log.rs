//! The record password route's log lines (CLAUDE.md rule 19, docs/decisions.md 7.9): a set writes
//! one line and a refused set one warning, each naming the tenant, the actor and the target, and the
//! password never reaches any line, also when the set is refused or its audit record is (7.7).
mod common;

use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_obs::queue::Memory;
use zn_server::logging::{self, Format};

/// The log lines of this test binary, captured once.
fn capture() -> &'static (Memory, Option<logging::Logs>) {
    static LOGS: OnceLock<(Memory, Option<logging::Logs>)> = OnceLock::new();
    LOGS.get_or_init(|| {
        let memory = Memory::default();
        let started = logging::start(
            Some("info"),
            tracing::Level::INFO,
            Format::Json,
            1 << 16,
            64 << 20,
            Box::new(memory.clone()),
        );
        assert!(started.is_ok(), "{started:?}");
        (memory, started.ok())
    })
}

/// Everything written so far, flushed first.
fn log_text() -> String {
    let (memory, logs) = capture();
    if let Some(l) = logs {
        assert!(
            l.flush(Duration::from_secs(5)),
            "the log queue did not drain"
        );
    }
    memory.text()
}

/// A same-origin request; the status, the session cookie it sets and the body.
async fn call(
    s: &Server,
    path: &str,
    cookie: Option<&str>,
    body: &Json,
) -> Result<(StatusCode, Option<String>, Json)> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    let mut req = req.body(Body::from(body.to_string()))?;
    let addr: SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut().insert(ConnectInfo(addr));
    let (status, headers, body) = s.send(req).await?;
    let cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|c| c.trim().to_owned());
    Ok((status, cookie, body))
}

#[test]
fn a_password_set_logs_who_and_whom_and_never_the_password() -> Result {
    capture();
    zn_sql::block_on(async {
        let (s, auth) = common::shop::shop(true).await?;
        let auth = auth.ok_or("no auth")?;
        let mia_secret = ["fixture", "mia", "opaque", "value"].join("-");
        auth.set_password(
            s.acme,
            3,
            "mia@example.org",
            &mia_secret,
            false,
            &common::by()?,
        )
        .await?;
        let login = json!({ "login": "mia@example.org", "password": mia_secret });
        let (status, mia, body) = call(&s, "/api/v1/auth/login", None, &login).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mia = mia.ok_or("no session cookie")?;
        let canary = format!("canary-{}-value", s.acme.0 * 7919 + 104_729);
        let body = json!({ "password": canary });
        // A set of Bob's password, then a refused set of her own (past the setup one).
        let users = "/api/v1/models/base:user/records";
        let (status, _, answer) =
            call(&s, &format!("{users}/2/password"), Some(&mia), &body).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        let (status, _, answer) =
            call(&s, &format!("{users}/3/password"), Some(&mia), &body).await?;
        assert_eq!(
            (status, &answer["code"]),
            (StatusCode::FORBIDDEN, &json!("ZN-A617")),
            "{answer}"
        );
        // The happy path: the set took (Bob signs in with the canary).
        let bob = json!({ "login": "bob@example.org", "password": canary });
        let (status, _, answer) = call(&s, "/api/v1/auth/login", None, &bob).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        // After the operator's setup her own set lands, logged on a line of its own.
        auth.set_setup_password(s.acme, 3, "mia@example.org", &mia_secret, &common::by()?)
            .await?;
        let (status, mia, answer) = call(&s, "/api/v1/auth/login", None, &login).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let mia = mia.ok_or("no session cookie")?;
        let own = format!("canary-{}-own", s.acme.0 * 7919 + 104_729);
        let (status, _, answer) = call(
            &s,
            &format!("{users}/3/password"),
            Some(&mia),
            &json!({ "password": own }),
        )
        .await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        let text = log_text();
        assert!(!text.contains(&canary), "the password reached a log line");
        assert!(!text.contains(&own), "the own password reached a log line");
        let lines: Vec<Json> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let tenant = json!(s.acme.0);
        let set = lines
            .iter()
            .find(|l| l["msg"] == "an administrator set a user's password")
            .ok_or("no line for the set")?;
        assert_eq!(
            (&set["tenant"], &set["actor"], &set["target"]),
            (&tenant, &json!(3), &json!(2)),
            "{set}"
        );
        let refused = lines
            .iter()
            .find(|l| l["msg"] == "a password set was refused")
            .ok_or("no warning for the refusal")?;
        assert_eq!(
            (
                &refused["tenant"],
                &refused["actor"],
                &refused["target"],
                &refused["code"]
            ),
            (&tenant, &json!(3), &json!(3), &json!("ZN-A617")),
            "{refused}"
        );
        let first = lines
            .iter()
            .find(|l| l["msg"] == "a user replaced the setup password with their own")
            .ok_or("no line for the own set")?;
        assert_eq!(
            (&first["tenant"], &first["actor"], &first["target"]),
            (&tenant, &json!(3), &json!(3)),
            "{first}"
        );
        Ok(())
    })?
}

// ── a refused audit record | AUDIT-1 part 2 (docs/decisions.md 7.7) ──

/// The tenant's audit head gone, an administrator's set is refused whole: `500`, the password stays,
/// and neither the answer nor any log line holds the new password, while a line names the code.
#[test]
fn a_refused_audit_record_changes_nothing_and_logs_no_password() -> Result {
    capture();
    zn_sql::block_on(async {
        let (s, auth) = common::shop::shop(true).await?;
        let (auth, by) = (auth.ok_or("no auth")?, common::by()?);
        let (mia_secret, bob_secret) = (
            ["fixture", "mia", "opaque", "value"].join("-"),
            ["fixture", "bob", "opaque", "value"].join("-"),
        );
        auth.set_password(s.acme, 3, "mia@example.org", &mia_secret, false, &by)
            .await?;
        auth.set_password(s.acme, 2, "bob@example.org", &bob_secret, false, &by)
            .await?;
        let login = json!({ "login": "mia@example.org", "password": mia_secret });
        let (status, mia, body) = call(&s, "/api/v1/auth/login", None, &login).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mia = mia.ok_or("no session cookie")?;
        zn_sql::admin::Admin::connect(s.db.owner_url())
            .await?
            .script(&format!(
                "DELETE FROM zn_audit_head WHERE tenant_id = {}",
                s.acme.0
            ))
            .await?;
        let canary = format!("canary-{}-unrecorded", s.acme.0 * 7919 + 104_729);
        let path = "/api/v1/models/base:user/records/2/password";
        let (status, _, answer) =
            call(&s, path, Some(&mia), &json!({ "password": canary })).await?;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
        assert!(!answer.to_string().contains(&canary), "{answer}");
        // The happy path still holds: Bob signs in with the password he had.
        let bob = json!({ "login": "bob@example.org", "password": bob_secret });
        let (status, _, answer) = call(&s, "/api/v1/auth/login", None, &bob).await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "the refused record changed it: {answer}"
        );
        let text = log_text();
        assert!(!text.contains(&canary), "the password reached a log line");
        assert!(text.contains("ZN-A561"), "no line names the refusal's code");
        Ok(())
    })?
}
