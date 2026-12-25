//! The principal cache follows every write that changes a principal, end to end on the spec
//! examples (`common::shop`, signed in; docs/decisions.md 7.1 "Principal cache"): a company deleted
//! through the record API or an action takes its user links along, so a member's next request no
//! longer holds it, and a replayed delete forgets again.

mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::shop::{RICH, order};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};

const LOGIN: &str = "/api/v1/auth/login";
const ME: &str = "/api/v1/auth/me";
const USER: &str = "/api/v1/models/base:user/records";
const COMPANY: &str = "/api/v1/models/base:company/records";

/// A same-origin request from a client socket, with an idempotency key when given: its status,
/// whether it was a replay, the session cookie it sets and its body.
async fn send(
    s: &Server,
    method: Method,
    path: &str,
    (cookie, key): (Option<&str>, Option<&str>),
    body: Option<&Json>,
) -> Result<(StatusCode, bool, Option<String>, Json)> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin");
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    if let Some(k) = key {
        req = req.header("idempotency-key", k);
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
    let again = headers
        .get("idempotent-replayed")
        .is_some_and(|v| v == "true");
    let cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|c| c.trim().to_owned());
    Ok((status, again, cookie, body))
}

async fn call(
    s: &Server,
    method: Method,
    path: &str,
    cookie: &str,
    body: Option<&Json>,
) -> Result<(StatusCode, Json)> {
    let (status, _, _, body) = send(s, method, path, (Some(cookie), None), body).await?;
    Ok((status, body))
}

fn secret(who: &str) -> String {
    ["fixture", who, "opaque", "value"].join("-")
}

async fn sign_in(s: &Server, login: &str, who: &str) -> Result<String> {
    let body = json!({ "login": login, "password": secret(who) });
    match send(s, Method::POST, LOGIN, (None, None), Some(&body)).await? {
        (StatusCode::OK, _, Some(c), _) => Ok(c),
        (status, _, _, answer) => Err(format!("{login} signs in: {status} {answer}").into()),
    }
}

/// The shop where `sales:people` (Mia) also creates and deletes companies: the server, Mia's
/// cookie and Bob's.
async fn company_shop() -> Result<(Server, String, String)> {
    let patch = |sales: &mut Json| -> Result {
        sales["access"].as_array_mut().ok_or("no access")?.push(
            json!({ "model": "base:company", "role": "sales:people", "read": true,
                          "create": true, "delete": true }),
        );
        Ok(())
    };
    let (s, auth) = common::shop::shop_signed_patched(&patch).await?;
    let (auth, by) = (auth.ok_or("no auth")?, common::by()?);
    for (id, login, who) in [(3, "mia@example.org", "mia"), (2, "bob@example.org", "bob")] {
        auth.set_password(s.acme, id, login, &secret(who), false, &by)
            .await?;
    }
    let mia = sign_in(&s, "mia@example.org", "mia").await?;
    let bob = sign_in(&s, "bob@example.org", "bob").await?;
    Ok((s, mia, bob))
}

/// A new company Mia makes Bob a member of, Bob's principal cached with it: its id.
async fn bob_joins_a_new_company(s: &Server, mia: &str, bob: &str, name: &str) -> Result<i64> {
    let (status, created) = call(
        s,
        Method::POST,
        COMPANY,
        mia,
        Some(&json!({ "values": { "name": name } })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["record"]["id"].as_i64().ok_or("no id")?;
    let (_, read) = call(s, Method::GET, &format!("{USER}/2"), mia, None).await?;
    let mut companies: Vec<i64> = read["record"]["companies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_i64().or_else(|| c["id"].as_i64()))
        .collect();
    companies.push(id);
    let patch =
        json!({ "version": read["record"]["version"], "values": { "companies": companies } });
    let (status, answer) = call(s, Method::PATCH, &format!("{USER}/2"), mia, Some(&patch)).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // Cached by these two requests.
    for _ in 0..2 {
        assert!(member(s, bob, id).await?, "Bob is a member of {id}");
    }
    Ok(id)
}

/// Whether Bob's `/me` lists company `id`.
async fn member(s: &Server, bob: &str, id: i64) -> Result<bool> {
    let (status, me) = call(s, Method::GET, ME, bob, None).await?;
    assert_eq!(status, StatusCode::OK, "{me}");
    Ok(me["companies"].as_array().is_some_and(|l| {
        l.iter()
            .any(|c| c.as_i64() == Some(id) || c["id"] == json!(id))
    }))
}

#[test]
fn a_deleted_company_leaves_its_members_principals_at_once() -> Result {
    zn_sql::block_on(async {
        let (s, mia, bob) = company_shop().await?;
        // Through the record API.
        let first = bob_joins_a_new_company(&s, &mia, &bob, "Spare One").await?;
        let (status, answer) = call(
            &s,
            Method::DELETE,
            &format!("{COMPANY}/{first}"),
            &mia,
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        assert!(!member(&s, &bob, first).await?, "dropped at once");
        // Through an action of Mia's.
        let second = bob_joins_a_new_company(&s, &mia, &bob, "Spare Two").await?;
        let (status, created) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/records",
            &mia,
            Some(&json!({ "values": order("C1", RICH, &[("Pen", "1", "2")]) })),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let ops = json!([{ "op": "delete", "model": "base:company", "id": second.to_string() }]);
        let body = json!({ "ids": [created["record"]["id"]], "args": { "ops": ops.to_string() } });
        let (status, answer) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/actions/run_ops",
            &mia,
            Some(&body),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer.get("principals"), None, "the flag stays internal");
        assert!(!member(&s, &bob, second).await?, "dropped at once");
        Ok(())
    })?
}

#[test]
fn a_replayed_company_delete_forgets_the_principals_again() -> Result {
    zn_sql::block_on(async {
        let (s, mia, bob) = company_shop().await?;
        let id = bob_joins_a_new_company(&s, &mia, &bob, "Spare").await?;
        // Bob joins company 2 behind the server's back: his cached principal does not know yet.
        s.owner(&format!(
            "INSERT INTO base_user__companies (tenant_id, source, target) VALUES ({}, 2, 2)",
            s.acme.0
        ))
        .await?;
        assert!(!member(&s, &bob, 2).await?, "still the cached one");
        let path = format!("{COMPANY}/{id}");
        let (status, again, _, answer) = send(
            &s,
            Method::DELETE,
            &path,
            (Some(&mia), Some("key-company-delete")),
            None,
        )
        .await?;
        assert_eq!((status, again), (StatusCode::NO_CONTENT, false), "{answer}");
        // The delete forgot it: read anew, with company 2 and without the deleted one, and cached.
        assert!(member(&s, &bob, 2).await?, "read anew after the delete");
        assert!(!member(&s, &bob, id).await?);
        // Bob leaves company 2 behind the server's back: the cached principal still lists it.
        s.owner(&format!(
            "DELETE FROM base_user__companies WHERE tenant_id = {} AND source = 2 AND target = 2",
            s.acme.0
        ))
        .await?;
        assert!(member(&s, &bob, 2).await?, "still the cached one");
        // The replay forgets again, so Bob's next request reads his companies anew.
        let (status, again, _, answer) = send(
            &s,
            Method::DELETE,
            &path,
            (Some(&mia), Some("key-company-delete")),
            None,
        )
        .await?;
        assert_eq!((status, again), (StatusCode::NO_CONTENT, true), "{answer}");
        assert!(!member(&s, &bob, 2).await?, "read anew after the replay");
        Ok(())
    })?
}

/// The flag decides a replay: an action whose stored answer lacks it (stored by an earlier
/// release, or a write that changed no principal) tells the cache only about the models its
/// answer lists, and one carrying it forgets the tenant's principals, never showing the flag.
#[test]
fn a_replay_forgets_when_its_stored_answer_carries_the_flag_and_never_answers_it() -> Result {
    zn_sql::block_on(async {
        let (s, mia, bob) = company_shop().await?;
        let (status, created) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/records",
            &mia,
            Some(&json!({ "values": order("C2", RICH, &[("Pen", "1", "2")]) })),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let first = created["record"]["id"].clone();
        let ops = json!([{ "op": "update", "model": "sales:order", "id": first.to_string(),
                           "values": { "terms": "Net 30" } }]);
        let body = json!({ "ids": [first], "args": { "ops": ops.to_string() } });
        let path = "/api/v1/models/sales:order/actions/run_ops";
        let run = async || {
            send(
                &s,
                Method::POST,
                path,
                (Some(&mia), Some("key-terms")),
                Some(&body),
            )
            .await
        };
        let (status, again, _, answer) = run().await?;
        assert_eq!((status, again), (StatusCode::OK, false), "{answer}");
        // Bob's principal cached, then Bob joins company 2 behind the server's back.
        assert!(!member(&s, &bob, 2).await?);
        s.owner(&format!(
            "INSERT INTO base_user__companies (tenant_id, source, target) VALUES ({}, 2, 2)",
            s.acme.0
        ))
        .await?;
        // An order's write changed no principal: its replay forgets nothing.
        let (status, again, _, replayed) = run().await?;
        assert_eq!((status, again), (StatusCode::OK, true), "{replayed}");
        assert!(!member(&s, &bob, 2).await?, "still the cached one");
        // The same stored answer carrying the flag: the replay forgets, and answers without it.
        s.owner(&format!(
            "UPDATE zn_request_key SET answer = answer || '{{\"principals\": true}}'::jsonb \
             WHERE tenant_id = {} AND key = 'key-terms'",
            s.acme.0
        ))
        .await?;
        let (status, again, _, flagged) = run().await?;
        assert_eq!((status, again), (StatusCode::OK, true), "{flagged}");
        assert_eq!(flagged, replayed, "the flag is never answered");
        assert!(
            member(&s, &bob, 2).await?,
            "read anew after the flagged replay"
        );
        Ok(())
    })?
}

// ── A user record made as a child, and a deleted role | docs/decisions.md 7.1, 7.9 ──

/// The shop where an order lists users as children (`staff`, through `desk` added to `base:user`),
/// `sales:user` writes only its own user record (a record rule, so Bob administers no account),
/// and `sales:people` (Mia) creates users and deletes roles: the server, Mia's cookie and Bob's.
async fn staff_shop() -> Result<(Server, String, String)> {
    let patch = |sales: &mut Json| -> Result {
        sales["extensions"]
            .as_array_mut()
            .ok_or("no extensions")?
            .push(json!({ "target": "base:user", "fields": [
                { "name": "desk", "stable_id": 1, "label": "Desk", "help": "Order the user came with",
                  "type": { "kind": "ref", "target": "sales:order", "on_delete": "set_null" },
                  "subject": { "retain": "A user keeps their account when an order is erased" } }] }));
        sales["models"]
            .as_array_mut()
            .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
            .and_then(|m| m["fields"].as_array_mut())
            .ok_or("no sales:order fields")?
            .push(json!({ "name": "staff", "stable_id": 13, "label": "Staff",
                          "help": "Users that came with the order",
                          "type": { "kind": "children", "target": "base:user", "inverse": "desk" } }));
        for e in sales["access"].as_array_mut().ok_or("no access")? {
            match (e["model"].as_str(), e["role"].as_str()) {
                (Some("base:user"), Some("sales:user")) => {
                    e["update"] = json!(true);
                    e["create"] = json!(true);
                }
                (Some("base:user"), Some("sales:people")) => e["create"] = json!(true),
                _ => {}
            }
        }
        sales["access"].as_array_mut().ok_or("no access")?.push(
            json!({ "model": "base:role", "role": "sales:people", "read": true, "delete": true }),
        );
        sales["rules"]
            .as_array_mut()
            .ok_or("no rules")?
            .push(json!({
                "name": "own_user", "model": "base:user", "roles": ["sales:user"],
                "filter": ["id", "=", { "$ctx": "user" }], "ops": { "update": true, "create": true },
            }));
        Ok(())
    };
    let (s, auth) = common::shop::shop_signed_patched(&patch).await?;
    let (auth, by) = (auth.ok_or("no auth")?, common::by()?);
    for (id, login, who) in [(3, "mia@example.org", "mia"), (2, "bob@example.org", "bob")] {
        auth.set_password(s.acme, id, login, &secret(who), false, &by)
            .await?;
    }
    let mia = sign_in(&s, "mia@example.org", "mia").await?;
    let bob = sign_in(&s, "bob@example.org", "bob").await?;
    Ok((s, mia, bob))
}

/// The number of user records with `login`, as Mia reads them.
async fn users_named(s: &Server, mia: &str, login: &str) -> Result<usize> {
    let search = json!({ "filter": ["login", "=", login] });
    let path = "/api/v1/models/base:user/search";
    let (status, list) = call(s, Method::POST, path, mia, Some(&search)).await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    Ok(list["records"].as_array().map_or(0, Vec::len))
}

#[test]
fn a_user_created_as_a_child_is_an_account_administrators_and_forgets_the_principals() -> Result {
    zn_sql::block_on(async {
        let (s, mia, bob) = staff_shop().await?;
        let orders = "/api/v1/models/sales:order/records";
        let with_staff = |number: &str, login: &str| {
            let mut values = order(number, RICH, &[("Pen", "1", "2")]);
            values["staff"] = json!([{ "name": "Nia", "login": login }]);
            json!({ "values": values })
        };
        // Bob administers no account: refused, nothing created.
        let (status, answer) = call(
            &s,
            Method::POST,
            orders,
            &bob,
            Some(&with_staff("S1", "nia@example.org")),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert_eq!(answer["code"], "ZN-A630", "{answer}");
        assert_eq!(users_named(&s, &mia, "nia@example.org").await?, 0);
        // Bob's principal cached, then Bob joins company 2 behind the server's back.
        assert!(!member(&s, &bob, 2).await?);
        s.owner(&format!(
            "INSERT INTO base_user__companies (tenant_id, source, target) VALUES ({}, 2, 2)",
            s.acme.0
        ))
        .await?;
        assert!(!member(&s, &bob, 2).await?, "still the cached one");
        // Mia's order with a user child: created, and the tenant's principals are read anew.
        let (status, created) = call(
            &s,
            Method::POST,
            orders,
            &mia,
            Some(&with_staff("S2", "nia@example.org")),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(users_named(&s, &mia, "nia@example.org").await?, 1);
        assert!(member(&s, &bob, 2).await?, "read anew after the create");
        Ok(())
    })?
}

#[test]
fn a_deleted_role_leaves_its_holders_principals_at_once() -> Result {
    zn_sql::block_on(async {
        let (s, mia, bob) = staff_shop().await?;
        let roles = async || -> Result<Json> {
            let (status, me) = call(&s, Method::GET, ME, &bob, None).await?;
            assert_eq!(status, StatusCode::OK, "{me}");
            Ok(me["roles"].clone())
        };
        assert_eq!(roles().await?, json!(["sales:user"]));
        // A new role for Bob behind the server's back: his cached principal does not know yet.
        s.owner(&format!(
            "INSERT INTO base_role (tenant_id, key, label) VALUES ({t}, 'sales:spare', 'Spare');
             INSERT INTO base_user__roles (tenant_id, source, target) VALUES ({t}, 2, 4);",
            t = s.acme.0
        ))
        .await?;
        assert_eq!(
            roles().await?,
            json!(["sales:user"]),
            "still the cached one"
        );
        // Bob joins company 2 behind the server's back too, which only a forget shows.
        s.owner(&format!(
            "INSERT INTO base_user__companies (tenant_id, source, target) VALUES ({}, 2, 2)",
            s.acme.0
        ))
        .await?;
        let (status, answer) = call(
            &s,
            Method::DELETE,
            "/api/v1/models/base:role/records/4",
            &mia,
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        // Read anew: the deleted role gone with its links, the company there.
        assert_eq!(roles().await?, json!(["sales:user"]));
        assert!(
            member(&s, &bob, 2).await?,
            "read anew after the role delete"
        );
        Ok(())
    })?
}
