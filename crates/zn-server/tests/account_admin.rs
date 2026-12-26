//! Writes only an account administrator makes, end to end on the spec examples (`common::shop`,
//! signed in; docs/decisions.md 7.9 "Account administration"). Alice (`sales:user`) may update,
//! create and delete her own user record through a record rule (a role run, with no user, meets
//! nothing, so no schedule may change users, `ZN-E190`), so her update right on users is narrowed
//! and she is no account administrator; Mia is one.
//!
//! - Alice changing the roles, companies, active marker or login of any user record, her own
//!   included, or creating or deleting one, is refused with `403 ZN-A630` before any statement, the
//!   same bytes for her own record, another one and a missing one, through the record API and an
//!   action alike;
//! - her other fields still save, and Mia makes every one of those writes;
//! - the password route keeps its own gate.

mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::shop::{RICH, order};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_testkit::measure;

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

async fn sign_in(s: &Server, login: &str, who: &str) -> Result<String> {
    let body = json!({ "login": login, "password": secret(who) });
    match call(s, Method::POST, LOGIN, None, Some(&body)).await? {
        (StatusCode::OK, Some(c), _) => Ok(c),
        (status, _, answer) => Err(format!("{login} signs in: {status} {answer}").into()),
    }
}

/// The shop where `sales:user` updates, creates and deletes its own user record (a record rule)
/// and runs `run_ops`, and `sales:people` (Mia) creates and deletes any: the server, Alice's
/// cookie and Mia's.
async fn narrowed_shop() -> Result<(Server, String, String)> {
    let patch = |sales: &mut Json| -> Result {
        let access = sales["access"]
            .as_array_mut()
            .and_then(|a| {
                a.iter_mut()
                    .find(|e| e["model"] == "base:user" && e["role"] == "sales:user")
            })
            .ok_or("no access of sales:user to base:user")?;
        access["update"] = json!(true);
        access["create"] = json!(true);
        access["delete"] = json!(true);
        let people = sales["access"]
            .as_array_mut()
            .and_then(|a| {
                a.iter_mut()
                    .find(|e| e["model"] == "base:user" && e["role"] == "sales:people")
            })
            .ok_or("no access of sales:people to base:user")?;
        people["create"] = json!(true);
        people["delete"] = json!(true);
        sales["rules"]
            .as_array_mut()
            .ok_or("no rules")?
            .push(json!({
                "name": "own_user", "model": "base:user", "roles": ["sales:user"],
                "filter": ["id", "=", { "$ctx": "user" }],
                "ops": { "update": true, "create": true, "delete": true },
            }));
        let run_ops = sales["models"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter_map(|m| m["actions"].as_array_mut())
            .flatten()
            .find(|a| a["name"] == "run_ops")
            .ok_or("no run_ops action")?;
        run_ops["roles"] = json!(["sales:manager", "sales:user"]);
        Ok(())
    };
    let (s, auth) = common::shop::shop_signed_patched(&patch).await?;
    let (auth, by) = (auth.ok_or("no auth")?, common::by()?);
    auth.set_password(s.acme, 1, "alice@example.org", &secret("alice"), false, &by)
        .await?;
    auth.set_password(s.acme, 3, "mia@example.org", &secret("mia"), false, &by)
        .await?;
    let alice = sign_in(&s, "alice@example.org", "alice").await?;
    let mia = sign_in(&s, "mia@example.org", "mia").await?;
    Ok((s, alice, mia))
}

/// Patches user `id` as `cookie` with `values` at version `version`: the status, the answer and
/// what the request sent.
async fn patch(
    s: &Server,
    cookie: &str,
    id: i64,
    version: i64,
    values: &Json,
) -> Result<((StatusCode, Json), zn_testkit::Counts)> {
    let body = json!({ "version": version, "values": values });
    let path = format!("{USER}/{id}");
    let (answer, sent) = measure(call(s, Method::PATCH, &path, Some(cookie), Some(&body))).await;
    let (status, _, found) = answer?;
    Ok(((status, found), sent))
}

async fn version(s: &Server, cookie: &str, id: i64) -> Result<i64> {
    let (status, _, read) =
        call(s, Method::GET, &format!("{USER}/{id}"), Some(cookie), None).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    read["record"]["version"]
        .as_i64()
        .ok_or_else(|| format!("no version: {read}").into())
}

/// An answer's bytes without its request id, which differs for every request.
fn without_request(answer: &Json) -> String {
    let mut answer = answer.clone();
    if let Some(map) = answer.as_object_mut() {
        map.remove("request");
    }
    answer.to_string()
}

fn refused(answer: &(StatusCode, Json)) -> bool {
    answer.0 == StatusCode::FORBIDDEN && answer.1["code"] == json!("ZN-A630")
}

#[test]
fn a_narrowed_caller_changes_no_users_roles_companies_marker_or_login() -> Result {
    zn_sql::block_on(async {
        let (s, alice, mia) = narrowed_shop().await?;
        // Warm the session cache: what a signed-in request costs before any write.
        call(&s, Method::GET, ME, Some(&alice), None).await?;
        let (_, signed) = measure(call(&s, Method::GET, ME, Some(&alice), None)).await;
        let current = version(&s, &alice, 1).await?;
        let guarded = [
            json!({ "roles": [1] }),
            json!({ "roles": { "add": [2] } }),
            json!({ "companies": [1] }),
            json!({ "active": false }),
            json!({ "login": "alice.other@example.org" }),
            json!({ "tz": "Europe/Paris", "active": true }),
        ];
        for values in &guarded {
            // Her own record, another user's and a missing one: the same bytes, nothing sent past
            // what any signed-in request sends.
            let mut answers = Vec::new();
            for id in [1, 2, 999_999] {
                let (answer, sent) = patch(&s, &alice, id, current, values).await?;
                assert!(refused(&answer), "{id} {values}: {answer:?}");
                assert_eq!(
                    (sent.statements, sent.round_trips),
                    (signed.statements, signed.round_trips),
                    "{id} {values}: {sent:?} against {signed:?}"
                );
                answers.push(without_request(&answer.1));
            }
            assert!(answers.windows(2).all(|w| w[0] == w[1]), "{answers:?}");
        }
        assert_eq!(version(&s, &alice, 1).await?, current, "nothing written");
        // Her other fields still save.
        let ((status, found), _) =
            patch(&s, &alice, 1, current, &json!({ "tz": "Europe/Paris" })).await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        // Mia, an administrator, makes each of those changes.
        let bob = version(&s, &mia, 2).await?;
        let ((status, found), _) = patch(
            &s,
            &mia,
            2,
            bob,
            &json!({ "roles": [1, 2], "active": false, "login": "bob.new@example.org" }),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        // The password route keeps its own gate for Alice.
        let body = json!({ "password": secret("taken") });
        let (status, _, answer) = call(
            &s,
            Method::POST,
            &format!("{USER}/2/password"),
            Some(&alice),
            Some(&body),
        )
        .await?;
        assert_eq!(
            (status, &answer["code"]),
            (StatusCode::FORBIDDEN, &json!("ZN-A616")),
            "{answer}"
        );
        Ok(())
    })?
}

#[test]
fn a_narrowed_caller_creates_and_deletes_no_user_and_an_administrator_does() -> Result {
    zn_sql::block_on(async {
        let (s, alice, mia) = narrowed_shop().await?;
        let values = json!({ "values": { "name": "Noor", "login": "noor@example.org" } });
        let (status, _, answer) = call(&s, Method::POST, USER, Some(&alice), Some(&values)).await?;
        assert!(refused(&(status, answer.clone())), "{status} {answer}");
        // A delete: her own record, another one and a missing one, the same bytes.
        let mut answers = Vec::new();
        for id in [1, 2, 999_999] {
            let (status, _, answer) = call(
                &s,
                Method::DELETE,
                &format!("{USER}/{id}"),
                Some(&alice),
                None,
            )
            .await?;
            assert!(
                refused(&(status, answer.clone())),
                "{id}: {status} {answer}"
            );
            answers.push(without_request(&answer));
        }
        assert!(answers.windows(2).all(|w| w[0] == w[1]), "{answers:?}");
        // Mia creates the user and deletes it.
        let (status, _, created) = call(&s, Method::POST, USER, Some(&mia), Some(&values)).await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["record"]["id"].as_i64().ok_or("no id")?;
        let (status, _, answer) = call(
            &s,
            Method::DELETE,
            &format!("{USER}/{id}"),
            Some(&mia),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        Ok(())
    })?
}

#[test]
fn an_action_of_a_narrowed_caller_is_refused_at_the_guarded_op_and_writes_nothing() -> Result {
    zn_sql::block_on(async {
        let (s, alice, _) = narrowed_shop().await?;
        let create = json!({ "values": order("A1", RICH, &[("Pen", "1", "2")]) });
        let (status, _, created) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/records",
            Some(&alice),
            Some(&create),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let first = created["record"]["id"].clone();
        let run = async |ops: Json| -> Result<(StatusCode, Json)> {
            let body = json!({ "ids": [first.clone()], "args": { "ops": ops.to_string() } });
            let (status, _, answer) = call(
                &s,
                Method::POST,
                "/api/v1/models/sales:order/actions/run_ops",
                Some(&alice),
                Some(&body),
            )
            .await?;
            Ok((status, answer))
        };
        // Her own time zone, then her own active marker: the second op is refused and the first rolled
        // back.
        let before = version(&s, &alice, 1).await?;
        let answer = run(json!([
            { "op": "update", "model": "base:user", "id": "1", "values": { "tz": "Europe/Rome" } },
            { "op": "update", "model": "base:user", "id": "1", "values": { "active": false } },
        ]))
        .await?;
        assert!(refused(&answer), "{answer:?}");
        assert_eq!(version(&s, &alice, 1).await?, before, "rolled back");
        // A create and a delete through the action: refused alike.
        for ops in [
            json!([{ "op": "create", "model": "base:user", "tmp": "n",
                     "values": { "name": "Noor", "login": "noor@example.org" } }]),
            json!([{ "op": "delete", "model": "base:user", "id": "2" }]),
        ] {
            let answer = run(ops.clone()).await?;
            assert!(refused(&answer), "{ops}: {answer:?}");
        }
        // Her own time zone alone still saves through the action.
        let answer = run(json!([
            { "op": "update", "model": "base:user", "id": "1", "values": { "tz": "Europe/Rome" } },
        ]))
        .await?;
        assert_eq!(answer.0, StatusCode::OK, "{answer:?}");
        Ok(())
    })?
}
