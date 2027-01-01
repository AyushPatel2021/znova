//! A password set beside another request that renames or deletes the same user (#1006;
//! docs/decisions.md 7.1 "Sign-in and the credential link"), on the spec examples with the real
//! principal source:
//!
//! - the user gets another login while the password is hashed: `503 ZN-A515`, and the credential
//!   keeps the new login and the old password;
//! - the user is deleted meanwhile: `ZN-A515`, no credential for nobody, and a new user with that
//!   login gets a password;
//! - whichever of the two holds the user's record first, the other waits and then sees what it did,
//!   never a deadlock: both take the record, then the credential.

mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::shop::shop;
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_auth::{Auth, AuthError, SetBy};
use zn_server::principal::Principals;
use zn_sql::admin::Admin;

const LOGIN: &str = "/api/v1/auth/login";
const USER: &str = "/api/v1/models/base:user/records";

/// Alice's login as her record stores it, in sign-in's form, and the one she is renamed to.
const STORED: &str = "Alice@Example.org";
const OLD: &str = "alice@example.org";
const NEW: &str = "alice.new@example.org";

/// A same-origin request from a client socket: its status, the session cookie it sets and its body.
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

fn secret(who: &str) -> String {
    ["fixture", who, "opaque", "value"].join("-")
}

/// Signs in with `login` and the password of `who`: the session cookie, `None` when refused.
async fn sign_in(s: &Server, login: &str, who: &str) -> Result<Option<String>> {
    let body = json!({ "login": login, "password": secret(who) });
    match call(s, Method::POST, LOGIN, None, Some(&body)).await? {
        (StatusCode::OK, Some(c), _) => Ok(Some(c)),
        (StatusCode::UNAUTHORIZED, _, _) => Ok(None),
        (status, _, answer) => Err(format!("{login} signs in: {status} {answer}").into()),
    }
}

/// The shop signed in, Mia (an administrator, 3) and Alice (1) with the password `old`: the server,
/// its auth service and Mia's cookie.
async fn signed_shop() -> Result<(Server, Auth<Principals>, String)> {
    let (s, auth) = shop(true).await?;
    let auth = auth.ok_or("no auth")?;
    let by = common::by()?;
    auth.set_password(s.acme, 3, "mia@example.org", &secret("mia"), false, &by)
        .await?;
    auth.set_password(s.acme, 1, STORED, &secret("old"), false, &by)
        .await?;
    let mia = sign_in(&s, "mia@example.org", "mia")
        .await?
        .ok_or("Mia does not sign in")?;
    Ok((s, auth, mia))
}

/// Mia sets the password of user `id` to `who`'s through the route: the status and the code.
async fn set(s: &Server, mia: &str, id: i64, who: &str) -> Result<(StatusCode, Json)> {
    let path = format!("{USER}/{id}/password");
    let body = json!({ "password": secret(who) });
    let (status, _, answer) = call(s, Method::POST, &path, Some(mia), Some(&body)).await?;
    Ok((status, answer["code"].clone()))
}

/// What Mia does to Alice's record beside the set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Rename,
    Delete,
}

/// Mia renames Alice to [`NEW`], or deletes her: the status.
async fn change(s: &Server, mia: &str, how: Change) -> Result<StatusCode> {
    let path = format!("{USER}/1");
    let (status, _, answer) = match how {
        Change::Rename => {
            let body = json!({ "version": 1, "values": { "login": NEW } });
            call(s, Method::PATCH, &path, Some(mia), Some(&body)).await?
        }
        Change::Delete => call(s, Method::DELETE, &path, Some(mia), None).await?,
    };
    if status.is_success() {
        Ok(status)
    } else {
        Err(format!("{how:?}: {status} {answer}").into())
    }
}

/// Fails unless the tenant holds `count` credentials of user `id`, as the owner reads them.
async fn credentials(s: &Server, id: i64, count: u32) -> Result {
    s.owner(&format!(
        "DO $$ BEGIN IF (SELECT count(*) FROM zn_credential WHERE tenant_id = {} AND \"user\" = {id}) \
         <> {count} THEN RAISE EXCEPTION 'user {id}: not {count} credentials'; END IF; END $$",
        s.acme.0
    ))
    .await
}

/// Waits until `n` sessions of this test's database wait for a row: the first waiter of a row waits
/// for its holder's transaction, the next one for the row itself. Each check opens a connection of
/// its own, at most 100,000 times.
async fn waiting(s: &Server, n: u32) -> Result {
    let check = format!(
        "DO $zn$ BEGIN IF (SELECT count(DISTINCT l.pid) FROM pg_locks l \
           JOIN pg_stat_activity a ON a.pid = l.pid \
           WHERE NOT l.granted AND l.locktype IN ('transactionid', 'tuple') \
             AND a.datname = current_database()) < {n} \
         THEN RAISE EXCEPTION 'fewer wait'; END IF; END $zn$"
    );
    for _ in 0..100_000 {
        if s.owner(&check).await.is_ok() {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
    Err(format!("{n} sessions never waited for a row").into())
}

#[test]
fn a_login_changed_during_a_set_is_not_undone() -> Result {
    zn_sql::block_on(async {
        let (s, auth, mia) = signed_shop().await?;
        // Another request has renamed Alice and her credential, not committed yet: the set reads the
        // old login, hashes, and then waits for her record.
        let holder = Admin::connect(s.db.owner_url()).await?;
        let t = s.acme.0;
        holder
            .script(&format!(
                "BEGIN; UPDATE base_user SET login = '{NEW}' WHERE tenant_id = {t} AND id = 1; \
                 UPDATE zn_credential SET login = '{NEW}' WHERE tenant_id = {t} AND \"user\" = 1"
            ))
            .await?;
        let (answer, renamed) = tokio::join!(set(&s, &mia, 1, "late"), async {
            waiting(&s, 1).await?;
            holder.script("COMMIT").await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });
        renamed?;
        assert_eq!(answer?, (StatusCode::SERVICE_UNAVAILABLE, json!("ZN-A515")));
        // The rename stands, with the password from before.
        assert!(sign_in(&s, NEW, "old").await?.is_some());
        assert!(sign_in(&s, OLD, "late").await?.is_none());
        assert!(sign_in(&s, NEW, "late").await?.is_none());

        // A service call with the login read before answers the same, in every form of it.
        for read in [STORED, OLD] {
            let late = auth
                .set_password(s.acme, 1, read, &secret("late"), false, &common::by()?)
                .await;
            assert_eq!(late, Err(AuthError::Contention), "{read}");
        }
        // Retried with a fresh read, the set lands.
        assert_eq!(set(&s, &mia, 1, "next").await?.0, StatusCode::NO_CONTENT);
        assert!(sign_in(&s, NEW, "next").await?.is_some());
        Ok(())
    })?
}

/// A user's own first set after the operator's setup meets the same check: `ZN-A515`, not the
/// `false` of a credential that is no longer the setup one.
#[test]
fn an_own_set_with_a_login_changed_meanwhile_is_refused_too() -> Result {
    zn_sql::block_on(async {
        let (s, auth, _) = signed_shop().await?;
        auth.set_setup_password(s.acme, 1, STORED, &secret("setup"), &common::by()?)
            .await?;
        s.owner(&format!(
            "UPDATE base_user SET login = '{NEW}' WHERE tenant_id = {} AND id = 1",
            s.acme.0
        ))
        .await?;
        let own = SetBy {
            actor: Some(1),
            via: zn_sql::audit::Via::named("api")?,
            ..common::by()?
        };
        let late = auth
            .set_own_password(s.acme, 1, STORED, &secret("own"), &own)
            .await;
        assert_eq!(late, Err(AuthError::Contention));
        assert!(sign_in(&s, OLD, "setup").await?.is_some());
        assert!(sign_in(&s, OLD, "own").await?.is_none());
        // With the login as stored now it lands, once, and the credential follows the record.
        for lands in [true, false] {
            let set = auth
                .set_own_password(s.acme, 1, NEW, &secret("own"), &own)
                .await;
            assert_eq!(set, Ok(lands));
        }
        assert!(sign_in(&s, NEW, "own").await?.is_some());
        Ok(())
    })?
}

/// Bob has no credential. His record goes after the set read it: the set creates none, so a new
/// user with his login gets a password (`409 ZN-A517` for ever before).
#[test]
fn a_user_deleted_during_a_set_leaves_no_credential() -> Result {
    zn_sql::block_on(async {
        let (s, auth, mia) = signed_shop().await?;
        let path = format!("{USER}/2");
        let (status, _, answer) = call(&s, Method::DELETE, &path, Some(&mia), None).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        let bob = "bob@example.org";
        let late = auth
            .set_password(s.acme, 2, bob, &secret("late"), false, &common::by()?)
            .await;
        assert_eq!(late, Err(AuthError::Contention));
        credentials(&s, 2, 0).await?;

        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO base_user (tenant_id, name, login, active, company) \
               VALUES ({t}, 'Bob', '{bob}', true, 1); \
             INSERT INTO base_user__companies (tenant_id, source, target) \
               SELECT {t}, id, 1 FROM base_user WHERE tenant_id = {t} AND login = '{bob}'"
        ))
        .await?;
        let find = json!({ "filter": ["login", "=", bob], "fields": ["login"] });
        let search = "/api/v1/models/base:user/search";
        let (status, _, found) = call(&s, Method::POST, search, Some(&mia), Some(&find)).await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        let id = found["records"][0]["id"].as_i64().ok_or("no new Bob")?;
        assert_ne!(id, 2);
        assert_eq!(set(&s, &mia, id, "bob").await?.0, StatusCode::NO_CONTENT);
        assert!(sign_in(&s, bob, "bob").await?.is_some());
        Ok(())
    })?
}

/// Runs the set and `how` at once while another session holds Alice's row of `table` (`base_user`
/// or `zn_credential`), the one named by `set_first` waiting before the other starts. Answers
/// whether the set landed.
async fn race(table: &str, set_first: bool, how: Change) -> Result<bool> {
    let (s, _auth, mia) = signed_shop().await?;
    let key = if table == "base_user" { "id" } else { "user" };
    let holder = Admin::connect(s.db.owner_url()).await?;
    holder
        .script(&format!(
            "BEGIN; SELECT 1 FROM {table} WHERE tenant_id = {} AND \"{key}\" = 1 FOR UPDATE",
            s.acme.0
        ))
        .await?;
    let first_waits =
        async |second: bool| -> Result { if second { waiting(&s, 1).await } else { Ok(()) } };
    let (answer, changed, released) = tokio::join!(
        async {
            first_waits(!set_first).await?;
            set(&s, &mia, 1, "late").await
        },
        async {
            first_waits(set_first).await?;
            change(&s, &mia, how).await
        },
        async {
            waiting(&s, 2).await?;
            holder.script("ROLLBACK").await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        }
    );
    released?;
    // A lost deadlock would be `409 ZN-H454` on either side.
    changed?;
    let landed = match answer? {
        (StatusCode::NO_CONTENT, _) => true,
        (StatusCode::SERVICE_UNAVAILABLE, code) if code == json!("ZN-A515") => false,
        other => return Err(format!("the set: {other:?}").into()),
    };
    // What is left follows from who came first: the credential is the record's, or gone with it.
    match how {
        Change::Rename => {
            let (holds, other) = if landed {
                ("late", "old")
            } else {
                ("old", "late")
            };
            assert!(sign_in(&s, NEW, holds).await?.is_some(), "{holds}");
            assert!(sign_in(&s, NEW, other).await?.is_none(), "{other}");
            assert!(sign_in(&s, OLD, holds).await?.is_none());
            credentials(&s, 1, 1).await?;
        }
        Change::Delete => credentials(&s, 1, 0).await?,
    }
    Ok(landed)
}

/// Whoever holds the record first waits for the credential and wins; the other waits for the record.
#[test]
fn a_set_and_a_change_of_the_user_wait_for_each_other_in_one_order() -> Result {
    zn_sql::block_on(async {
        for how in [Change::Rename, Change::Delete] {
            for set_first in [true, false] {
                let landed = race("zn_credential", set_first, how).await?;
                assert_eq!(landed, set_first, "{how:?}");
            }
        }
        Ok(())
    })?
}

/// Both queue for the record itself: either may come first, and neither answer is a deadlock.
#[test]
fn a_set_and_a_change_queued_for_the_record_both_answer() -> Result {
    zn_sql::block_on(async {
        for how in [Change::Rename, Change::Delete] {
            for set_first in [true, false] {
                race("base_user", set_first, how).await?;
            }
        }
        Ok(())
    })?
}
