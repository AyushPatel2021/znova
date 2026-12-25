//! Turning a user off ends their sessions for good, end to end on the spec examples (`common::shop`,
//! signed in through the real session route; docs/decisions.md 7.7 "Ending sessions"):
//!
//! - the commit that turns the active marker off raises the user's auth epoch, so a session from
//!   before stays dead when the user is turned on again, while a new sign-in works;
//! - each disable is followed by its `session.revoke` record (`keys` false) through the same path
//!   (`api`, `action`), one bump for every user of the write;
//! - a user without a credential is turned off like any other, and a refused write leaves every
//!   epoch as it was;
//! - the session token never reaches an answer or an audit record.

mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::shop::{RICH, order, shop};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};

const LOGIN: &str = "/api/v1/auth/login";
const ME: &str = "/api/v1/auth/me";
const USER: &str = "/api/v1/models/base:user/records";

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

/// Signs in: the session cookie.
async fn sign_in(s: &Server, login: &str, who: &str) -> Result<String> {
    let body = json!({ "login": login, "password": secret(who) });
    match call(s, Method::POST, LOGIN, None, Some(&body)).await? {
        (StatusCode::OK, Some(c), _) => Ok(c),
        (status, _, answer) => Err(format!("{login} signs in: {status} {answer}").into()),
    }
}

/// The status of `/me` with `cookie`.
async fn me(s: &Server, cookie: &str) -> Result<StatusCode> {
    Ok(call(s, Method::GET, ME, Some(cookie), None).await?.0)
}

/// The shop signed in, Mia (3), Alice (1) and Bob (2) with passwords set: the server and Mia's
/// cookie.
async fn signed_shop() -> Result<(Server, String)> {
    let (s, auth) = shop(true).await?;
    let auth = auth.ok_or("no auth")?;
    for (id, login, who) in [
        (3, "mia@example.org", "mia"),
        (1, "alice@example.org", "alice"),
        (2, "bob@example.org", "bob"),
    ] {
        auth.set_password(s.acme, id, login, &secret(who), false, &common::by()?)
            .await?;
    }
    let mia = sign_in(&s, "mia@example.org", "mia").await?;
    Ok((s, mia))
}

/// Patches user `id` as `cookie` at its current version with `values`: the status and the answer.
async fn patch(s: &Server, cookie: &str, id: i64, values: Json) -> Result<(StatusCode, Json)> {
    let path = format!("{USER}/{id}");
    let (_, _, read) = call(s, Method::GET, &path, Some(cookie), None).await?;
    let body = json!({ "version": read["record"]["version"], "values": values });
    let (status, _, answer) = call(s, Method::PATCH, &path, Some(cookie), Some(&body)).await?;
    Ok((status, answer))
}

/// Fails unless Acme's `user.disable` and `session.revoke` records, in `seq` order, are `want`
/// (kind, via, user), each by Mia about a `base:user` and each revoke with `keys` false.
async fn ending_records(s: &Server, want: &[(&str, &str, i64)]) -> Result {
    let bodies: Vec<Json> = want
        .iter()
        .map(|(kind, via, user)| {
            let detail = if *kind == "session.revoke" {
                json!({ "keys": false })
            } else {
                json!({})
            };
            json!({ "actor": 3, "kind": kind, "subject": format!("base:user/{user}"),
                    "via": via, "detail": detail })
        })
        .collect();
    let want = Json::Array(bodies).to_string().replace('\'', "''");
    s.owner(&format!(
        "DO $$ DECLARE got jsonb; BEGIN \
         SELECT COALESCE(jsonb_agg(convert_from(body, 'UTF8')::jsonb ORDER BY seq), '[]') \
         INTO got FROM zn_audit WHERE tenant_id = {} \
         AND kind IN ('user.disable', 'session.revoke'); \
         IF got IS DISTINCT FROM '{want}'::jsonb THEN \
         RAISE EXCEPTION 'the records are %', got; END IF; END $$",
        s.acme.0
    ))
    .await
}

/// Keeps Acme's auth epochs as they are now, for [`epochs_kept`].
async fn keep_epochs(s: &Server) -> Result {
    s.owner(&format!(
        "DROP TABLE IF EXISTS zn_t_epochs; \
         CREATE TABLE zn_t_epochs AS SELECT \"user\", auth_epoch FROM zn_credential \
         WHERE tenant_id = {}",
        s.acme.0
    ))
    .await
}

/// Fails unless Acme's auth epochs are those [`keep_epochs`] kept.
async fn epochs_kept(s: &Server) -> Result {
    s.owner(&format!(
        "DO $$ BEGIN IF EXISTS ( \
           (SELECT \"user\", auth_epoch FROM zn_credential WHERE tenant_id = {0} \
            EXCEPT SELECT \"user\", auth_epoch FROM zn_t_epochs) \
           UNION ALL \
           (SELECT \"user\", auth_epoch FROM zn_t_epochs \
            EXCEPT SELECT \"user\", auth_epoch FROM zn_credential WHERE tenant_id = {0})) \
         THEN RAISE EXCEPTION 'an auth epoch changed'; END IF; END $$",
        s.acme.0
    ))
    .await
}

#[test]
fn a_disabled_users_sessions_stay_ended_when_they_are_enabled_again() -> Result {
    zn_sql::block_on(async {
        let (s, mia) = signed_shop().await?;
        let bob = sign_in(&s, "bob@example.org", "bob").await?;
        let bob_too = sign_in(&s, "bob@example.org", "bob").await?;
        // The guarded run authenticates: both sessions read before the disable.
        assert_eq!(me(&s, &bob).await?, StatusCode::OK);
        assert_eq!(me(&s, &bob_too).await?, StatusCode::OK);
        let (status, off) = patch(&s, &mia, 2, json!({ "active": false })).await?;
        assert_eq!(status, StatusCode::OK, "{off}");
        let (status, on) = patch(&s, &mia, 2, json!({ "active": true })).await?;
        assert_eq!(status, StatusCode::OK, "{on}");
        // Turned on again, neither old session comes back; a new sign-in works.
        assert_eq!(me(&s, &bob).await?, StatusCode::UNAUTHORIZED);
        assert_eq!(me(&s, &bob_too).await?, StatusCode::UNAUTHORIZED);
        let fresh = sign_in(&s, "bob@example.org", "bob").await?;
        assert_eq!(me(&s, &fresh).await?, StatusCode::OK);
        // Mia's own session and Alice's are untouched.
        assert_eq!(me(&s, &mia).await?, StatusCode::OK);
        ending_records(
            &s,
            &[("user.disable", "api", 2), ("session.revoke", "api", 2)],
        )
        .await?;
        // The token is in no answer and no audit record.
        let token = bob.split_once('=').map_or(bob.as_str(), |(_, v)| v);
        assert!(
            token.len() >= 16,
            "a token, not a fragment: {}",
            token.len()
        );
        for answer in [&off, &on] {
            assert!(
                !answer.to_string().contains(token),
                "an answer shows the token"
            );
        }
        s.owner(&format!(
            "DO $$ BEGIN IF EXISTS (SELECT 1 FROM zn_audit \
             WHERE position(convert_to('{token}', 'UTF8') IN body) > 0) \
             THEN RAISE EXCEPTION 'an audit record holds the token'; END IF; END $$"
        ))
        .await?;
        Ok(())
    })?
}

#[test]
fn an_action_disabling_two_users_ends_both_and_writes_each_revoke_after_its_disable() -> Result {
    zn_sql::block_on(async {
        let (s, mia) = signed_shop().await?;
        let alice = sign_in(&s, "alice@example.org", "alice").await?;
        let bob = sign_in(&s, "bob@example.org", "bob").await?;
        assert_eq!(me(&s, &alice).await?, StatusCode::OK);
        assert_eq!(me(&s, &bob).await?, StatusCode::OK);
        let create = json!({ "values": order("D1", RICH, &[("Pen", "1", "2")]) });
        let (status, _, created) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/records",
            Some(&mia),
            Some(&create),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let first = created["record"]["id"].clone();
        let ops = json!([
            { "op": "update", "model": "base:user", "id": "1", "values": { "active": false } },
            { "op": "update", "model": "base:user", "id": "2", "values": { "active": false } },
        ]);
        let body = json!({ "ids": [first], "args": { "ops": ops.to_string() } });
        let (status, _, answer) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/actions/run_ops",
            Some(&mia),
            Some(&body),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        for id in [1, 2] {
            let (status, answer) = patch(&s, &mia, id, json!({ "active": true })).await?;
            assert_eq!(status, StatusCode::OK, "{answer}");
        }
        assert_eq!(me(&s, &alice).await?, StatusCode::UNAUTHORIZED);
        assert_eq!(me(&s, &bob).await?, StatusCode::UNAUTHORIZED);
        ending_records(
            &s,
            &[
                ("user.disable", "action", 1),
                ("session.revoke", "action", 1),
                ("user.disable", "action", 2),
                ("session.revoke", "action", 2),
            ],
        )
        .await?;
        Ok(())
    })?
}

#[test]
fn a_user_without_a_credential_is_disabled_and_a_refused_write_keeps_every_epoch() -> Result {
    zn_sql::block_on(async {
        let (s, mia) = signed_shop().await?;
        let bob = sign_in(&s, "bob@example.org", "bob").await?;
        keep_epochs(&s).await?;
        // A stale version (a write of another field moved it on): refused, nothing written.
        let (status, answer) = patch(&s, &mia, 2, json!({ "tz": "Europe/Paris" })).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let stale = json!({ "version": 1, "values": { "active": false } });
        let path = format!("{USER}/2");
        let (_, _, read) = call(&s, Method::GET, &path, Some(&mia), None).await?;
        assert_ne!(read["record"]["version"], json!(1), "the version moved on");
        let (status, _, answer) = call(&s, Method::PATCH, &path, Some(&mia), Some(&stale)).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        // A caller without the right on user records: refused.
        let alice = sign_in(&s, "alice@example.org", "alice").await?;
        let (status, answer) = patch(&s, &alice, 2, json!({ "active": false })).await?;
        assert!(status.is_client_error(), "{status} {answer}");
        epochs_kept(&s).await?;
        assert_eq!(me(&s, &bob).await?, StatusCode::OK);
        ending_records(&s, &[]).await?;
        // A user with no credential (Bob's removed): turned off, the revoke written, every other
        // epoch kept.
        s.owner(&format!(
            "DELETE FROM zn_credential WHERE tenant_id = {} AND \"user\" = 2; \
             DELETE FROM zn_t_epochs WHERE \"user\" = 2",
            s.acme.0
        ))
        .await?;
        let (status, answer) = patch(&s, &mia, 2, json!({ "active": false })).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        epochs_kept(&s).await?;
        ending_records(
            &s,
            &[("user.disable", "api", 2), ("session.revoke", "api", 2)],
        )
        .await?;
        s.owner("DROP TABLE zn_t_epochs").await?;
        Ok(())
    })?
}
