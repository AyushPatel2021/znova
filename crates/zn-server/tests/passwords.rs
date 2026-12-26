//! The password rules at the record password route and at sign-in (docs/decisions.md 7.9, item 3),
//! against Postgres 18 with a real breached list built from a fixture: a guessable value is
//! `422 ZN-A621` and a breached one `422 ZN-A620`, both pointing at `/password`; while the list is
//! not verified every set is `503 ZN-A622` and nothing is written; a held tenant is `503 ZN-H426`
//! and a suspended one is an unknown host before any check; a sign-in with a breached password is
//! served and marked (`password_breached` in `/auth/me`); a refused value never reaches an answer,
//! a log line or `Debug` output (rule 19).
mod common;

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::shop::shop_breached;
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_obs::queue::Memory;
use zn_server::logging::{self, Format};

const LOGIN: &str = "/api/v1/auth/login";
const ME: &str = "/api/v1/auth/me";
const USER: &str = "/api/v1/models/base:user/records";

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

/// Everything logged so far, flushed first.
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

/// A value drawn at run time, so no credential-shaped literal sits in the source.
fn phrase(who: &str) -> String {
    [
        "canary",
        who,
        &std::process::id().to_string(),
        "opaque",
        "words",
    ]
    .join("-")
}

/// A value made of the tenant's host label and the product name: refused as guessable.
fn guessable() -> String {
    ["acme", "znova", "acme", "znova", "12"].concat()
}

/// The upper-case hex of `value`'s SHA-1, as the corpus writes it.
fn hex_sha1(value: &str) -> String {
    zn_auth::breached::sha1(value)
        .iter()
        .fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02X}");
            s
        })
}

/// A scratch folder removed on drop.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A breached list holding `leaked` among 500 filler hashes, in a fresh folder.
fn list_with(leaked: &[String]) -> Result<(Dir, PathBuf)> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = Dir(std::env::temp_dir().join(format!(
        "zn-server-passwords-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0)?;
    let mut hashes: Vec<String> = (0..500)
        .map(|i| hex_sha1(&format!("filler-{i}")))
        .chain(leaked.iter().map(|l| hex_sha1(l)))
        .collect();
    hashes.sort();
    let text = hashes.iter().fold(String::new(), |mut s, h| {
        let _ = writeln!(s, "{h}:3");
        s
    });
    let input = dir.0.join("hashes.txt");
    std::fs::write(&input, text)?;
    let out = dir.0.join("list.bin");
    zn_auth::breached::build(&input, &out, &zn_auth::breached::BuildOptions::default())?;
    Ok((dir, out))
}

/// A same-origin request from a client socket; the status, the session cookie and the body.
async fn call(
    s: &Server,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<&Json>,
) -> Result<(StatusCode, Option<String>, Json)> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin");
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    let mut req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))?,
        None => req.body(Body::empty())?,
    };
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

/// Signs `login` in with `value`; the session cookie.
async fn sign_in(s: &Server, login: &str, value: &str) -> Result<String> {
    let body = json!({ "login": login, "password": value });
    let (status, cookie, answer) = call(s, Method::POST, LOGIN, None, Some(&body)).await?;
    match (status, cookie) {
        (StatusCode::OK, Some(c)) => Ok(c),
        _ => Err(format!("sign-in refused: {status} {answer}").into()),
    }
}

/// Sets user 1's password through the route as `cookie`.
async fn set(s: &Server, cookie: &str, value: &str) -> Result<(StatusCode, Json)> {
    let (status, _, body) = call(
        s,
        Method::POST,
        &format!("{USER}/1/password"),
        Some(cookie),
        Some(&json!({ "password": value })),
    )
    .await?;
    Ok((status, body))
}

/// Fails unless user 1 has a credential exactly when `expected`, as the owner reads it.
async fn credential(s: &Server, expected: bool) -> Result {
    let not = if expected { "NOT " } else { "" };
    s.owner(&format!(
        "DO $$ BEGIN IF {not}EXISTS (SELECT 1 FROM zn_credential WHERE tenant_id = {} AND \"user\" = 1) \
         THEN RAISE EXCEPTION 'user 1 credential: expected {expected}'; END IF; END $$",
        s.acme.0
    ))
    .await
}

#[test]
fn the_route_refuses_guessable_and_breached_values_and_never_sets_one_unchecked() -> Result {
    capture();
    zn_sql::block_on(async {
        let leaked = phrase("leaked");
        let (_dir, file) = list_with(std::slice::from_ref(&leaked))?;
        let (s, auth) = shop_breached(zn_auth::BreachedFile::Path(file)).await?;
        // Mia's own password is set from outside the API before the list is verified: refused.
        let mia_value = phrase("mia");
        let early = auth
            .set_password(
                s.acme,
                3,
                "mia@example.org",
                &mia_value,
                false,
                &common::by()?,
            )
            .await;
        assert!(
            early.as_ref().is_err_and(|e| e.code() == "ZN-A622"),
            "{early:?}"
        );
        assert!(auth.verify_breached(Duration::from_secs(30)).await?);
        auth.set_password(
            s.acme,
            3,
            "mia@example.org",
            &mia_value,
            false,
            &common::by()?,
        )
        .await?;
        let mia = sign_in(&s, "mia@example.org", &mia_value).await?;
        credential(&s, false).await?;

        // Guessable: the host's first label and the product name do not count.
        let (status, body) = set(&s, &mia, &guessable()).await?;
        assert_eq!(
            (status, &body["code"], &body["pointer"]),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                &json!("ZN-A621"),
                &json!("/password")
            ),
            "{body}"
        );
        // Breached.
        let (status, body) = set(&s, &mia, &leaked).await?;
        assert_eq!(
            (status, &body["code"], &body["pointer"]),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                &json!("ZN-A620"),
                &json!("/password")
            ),
            "{body}"
        );
        assert!(!body.to_string().contains(&leaked));
        credential(&s, false).await?;

        // A clean value is set.
        let (status, body) = set(&s, &mia, &phrase("clean")).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        credential(&s, true).await?;
        let counted = auth.breached_stats();
        assert!(
            counted.on && counted.verified == 1 && counted.rejected == 0,
            "{counted:?}"
        );
        assert!(counted.breached >= 1 && counted.clean >= 2, "{counted:?}");
        assert!(counted.age_seconds.is_some());

        // Nothing refused reaches a log line, an error's text or its Debug output: neither the value
        // nor its SHA-1. The capture works: the list's verification line is in it.
        let logged = log_text();
        assert!(logged.contains(VERIFIED), "{logged}");
        assert!(!logged.contains(&leaked) && !logged.contains(&guessable()));
        assert!(!leaks_sha1(&logged, &leaked));
        let refused = zn_auth::AuthError::BreachedPassword;
        assert!(!format!("{refused:?} {refused}").contains(&leaked));
        Ok(())
    })?
}

#[test]
fn an_unverified_list_answers_503_and_writes_nothing() -> Result {
    capture();
    zn_sql::block_on(async {
        let (dir, file) = list_with(&[])?;
        // One body byte flipped: the header's cheap checks pass, the body's SHA-256 never does.
        let mut bytes = std::fs::read(&file)?;
        *bytes.get_mut(10).ok_or("a short list")? ^= 1;
        std::fs::write(&file, &bytes)?;
        let (s, auth) = shop_breached(zn_auth::BreachedFile::Path(file.clone())).await?;
        let failed = auth.verify_breached(Duration::from_secs(30)).await;
        assert!(failed.is_err_and(|e| e.code() == "ZN-A622"));
        // Mia's password comes in through a second service with the list off, over the same tables.
        let plain = zn_auth::Auth::new(
            s.db.db().clone(),
            zn_server::principal::Principals::new(s.state.clone())
                .ok_or("no principal declared")?,
            zn_auth::AuthConfig {
                breached: zn_auth::BreachedFile::Off,
                ..zn_auth::AuthConfig::default()
            },
        )?;
        let mia_value = phrase("mia");
        plain
            .set_password(
                s.acme,
                3,
                "mia@example.org",
                &mia_value,
                false,
                &common::by()?,
            )
            .await?;
        let mia = sign_in(&s, "mia@example.org", &mia_value).await?;
        let (status, body) = set(&s, &mia, &phrase("clean")).await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::SERVICE_UNAVAILABLE, &json!("ZN-A622")),
            "{body}"
        );
        // The answer names no path of the server.
        assert!(!body.to_string().contains(&dir.0.display().to_string()));
        credential(&s, false).await?;
        // A good list renamed in is verified once, then the same request is served.
        let (_good_dir, good) = list_with(&[])?;
        std::fs::rename(&good, &file)?;
        assert!(auth.verify_breached(Duration::from_secs(30)).await?);
        let (status, body) = set(&s, &mia, &phrase("clean")).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        credential(&s, true).await?;
        let counted = auth.breached_stats();
        assert_eq!((counted.verified, counted.rejected), (1, 1), "{counted:?}");
        Ok(())
    })?
}

#[test]
fn a_held_or_suspended_tenant_is_refused_before_any_check() -> Result {
    capture();
    zn_sql::block_on(async {
        let (_dir, file) = list_with(&[])?;
        let (s, auth) = shop_breached(zn_auth::BreachedFile::Path(file)).await?;
        assert!(auth.verify_breached(Duration::from_secs(30)).await?);
        let mia_value = phrase("mia");
        auth.set_password(
            s.acme,
            3,
            "mia@example.org",
            &mia_value,
            false,
            &common::by()?,
        )
        .await?;
        let mia = sign_in(&s, "mia@example.org", &mia_value).await?;
        let checks = auth.breached_stats().clean;

        let hold = zn_install::Hold {
            tenant: s.acme,
            code: "ZN-M089".to_owned(),
            message: "held for the test".to_owned(),
        };
        s.state
            .replace_holds(zn_server::admission::Holds::new(vec![hold], 2));
        let (status, body) = set(&s, &mia, &phrase("clean")).await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::SERVICE_UNAVAILABLE, &json!("ZN-H426")),
            "{body}"
        );
        s.state.replace_holds(zn_server::admission::Holds::none());

        s.state
            .replace_suspended(zn_server::suspended::Suspended::new([s.acme]));
        let (status, body) = set(&s, &mia, &phrase("clean")).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(auth.breached_stats().clean, checks, "no check ran");
        Ok(())
    })?
}

#[test]
fn a_breached_sign_in_is_served_and_marked() -> Result {
    capture();
    zn_sql::block_on(async {
        let leaked = phrase("leaked-at-sign-in");
        let (_dir, file) = list_with(std::slice::from_ref(&leaked))?;
        let (s, auth) = shop_breached(zn_auth::BreachedFile::Path(file)).await?;
        assert!(auth.verify_breached(Duration::from_secs(30)).await?);
        // Set before the list knew it: through a service with the list off.
        let plain = zn_auth::Auth::new(
            s.db.db().clone(),
            zn_server::principal::Principals::new(s.state.clone())
                .ok_or("no principal declared")?,
            zn_auth::AuthConfig {
                breached: zn_auth::BreachedFile::Off,
                ..zn_auth::AuthConfig::default()
            },
        )?;
        plain
            .set_password(s.acme, 3, "mia@example.org", &leaked, false, &common::by()?)
            .await?;
        let bob_value = phrase("bob");
        auth.set_password(
            s.acme,
            2,
            "bob@example.org",
            &bob_value,
            false,
            &common::by()?,
        )
        .await?;

        let mia = sign_in(&s, "mia@example.org", &leaked).await?;
        let (status, _, me) = call(&s, Method::GET, ME, Some(&mia), None).await?;
        assert_eq!(
            (status, &me["password_breached"]),
            (StatusCode::OK, &json!(true)),
            "{me}"
        );
        // Served like any session: it reads records.
        let (status, _, body) =
            call(&s, Method::GET, &format!("{USER}/3"), Some(&mia), None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");

        let bob = sign_in(&s, "bob@example.org", &bob_value).await?;
        let (_, _, me) = call(&s, Method::GET, ME, Some(&bob), None).await?;
        assert_eq!(me["password_breached"], json!(false), "{me}");
        let logged = log_text();
        assert!(logged.contains(VERIFIED), "{logged}");
        assert!(!logged.contains(&leaked));
        assert!(!leaks_sha1(&logged, &leaked));
        Ok(())
    })?
}

// ── Canary helpers | review of PR #403, S4 ──

/// The line the list logs once its body is verified: the capture saw the list's own lines.
const VERIFIED: &str = "breached password list verified and in use";

/// Whether `logged` holds `value`'s SHA-1 in hex, upper or lower case.
fn leaks_sha1(logged: &str, value: &str) -> bool {
    let upper = hex_sha1(value);
    logged.contains(&upper) || logged.contains(&upper.to_lowercase())
}

// ── password sets per signed-in user | docs/decisions.md 7.9 "Password sets per user" ──

/// A password set of `target` as `cookie`: the status, the `Retry-After` header and the body.
async fn set_target(
    s: &Server,
    cookie: &str,
    target: i64,
    value: &str,
) -> Result<(StatusCode, Option<String>, Json)> {
    let body = json!({ "password": value });
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(format!("{USER}/{target}/password"))
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?;
    let addr: SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut().insert(ConnectInfo(addr));
    let (status, headers, answer) = s.send(req).await?;
    let retry = headers
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Ok((status, retry, answer))
}

#[test]
fn a_user_past_their_password_sets_is_refused_before_any_check_whoever_the_target() -> Result {
    capture();
    zn_sql::block_on(async {
        let (s, auth) = shop_breached(zn_auth::BreachedFile::Off).await?;
        let allowed = auth.config().password_sets_per_actor.burst;
        assert_eq!(allowed, 30, "the default allowance");
        // An operator's sets (no actor) are not counted.
        let mia_value = phrase("mia-sets");
        for _ in 0..2 {
            auth.set_password(
                s.acme,
                3,
                "mia@example.org",
                &mia_value,
                false,
                &common::by()?,
            )
            .await?;
        }
        let mia = sign_in(&s, "mia@example.org", &mia_value).await?;
        // Each set takes from the allowance before its checks: a too-short value is refused after
        // it counted, without a hash, so the allowance is spent quickly.
        for n in 0..allowed {
            let (status, retry, body) = set_target(&s, &mia, 1, "x").await?;
            assert_eq!(
                (status, &body["code"], retry),
                (StatusCode::UNPROCESSABLE_ENTITY, &json!("ZN-A509"), None),
                "set {n}: {body}"
            );
        }
        credential(&s, false).await?;
        // At the limit: a clean value is refused the same way for another user and for her own
        // record, with the code a sign-in past its limit answers, and nothing is set.
        for target in [1, 3] {
            let (status, retry, body) = set_target(&s, &mia, target, &phrase("clean")).await?;
            assert_eq!(
                (status, &body["code"]),
                (StatusCode::TOO_MANY_REQUESTS, &json!("ZN-A504")),
                "target {target}: {body}"
            );
            let secs: u64 = retry.as_deref().ok_or("no Retry-After")?.parse()?;
            assert!((1..=2).contains(&secs), "{secs}");
            assert!(
                body["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("password changes")),
                "{body}"
            );
        }
        credential(&s, false).await?;
        // Each refusal is logged with integers and its code only.
        let logged = log_text();
        assert!(
            logged.contains("a password set was refused") && logged.contains("ZN-A504"),
            "{logged}"
        );
        assert!(!logged.contains(&phrase("clean")));
        // The operator still sets: the allowance is the signed-in user's alone.
        auth.set_password(
            s.acme,
            1,
            "alice@example.org",
            &phrase("operator"),
            false,
            &common::by()?,
        )
        .await?;
        credential(&s, true).await?;
        Ok(())
    })?
}
