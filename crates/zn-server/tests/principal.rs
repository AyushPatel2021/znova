//! Sign-in end to end with the spec examples (docs/decisions.md 7.1): the principal reader built from
//! `base`'s declaration (roles from the role records, companies, the time zone), passwords set
//! through the record API, and the credential kept in step with the user record on login changes,
//! deactivation and deletion.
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

/// A same-origin request from a client socket.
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

/// Signs in; the session cookie, or the error body.
async fn sign_in(s: &Server, login: &str, who: &str) -> Result<std::result::Result<String, Json>> {
    let body = json!({ "login": login, "password": secret(who) });
    let (status, cookie, answer) = call(s, Method::POST, LOGIN, None, Some(&body)).await?;
    Ok(match (status, cookie) {
        (StatusCode::OK, Some(c)) => Ok(c),
        _ => Err(answer),
    })
}

#[test]
fn an_example_user_signs_in_and_reads_records() -> Result {
    zn_sql::block_on(async {
        let (s, auth) = shop(true).await?;
        let auth = auth.ok_or("no auth")?;
        // The first password comes from outside the API (tenant creation does it later).
        auth.set_password(
            s.acme,
            3,
            "mia@example.org",
            &secret("mia"),
            false,
            &common::by()?,
        )
        .await?;
        let mia = sign_in(&s, "MIA@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        let (_, _, me) = call(&s, Method::GET, ME, Some(&mia), None).await?;
        assert_eq!(
            me,
            json!({ "tenant": s.acme.0, "user": 3, "roles": ["sales:manager", "sales:people"], "company": 1,
                    "companies": [1], "companies_count": 1, "companies_more": false,
                    "companies_after": null,
                    "tz": "Asia/Tokyo", "password_breached": false })
        );
        // Mia manages users: she sets Alice's and Bob's passwords; the login comes from the record.
        for (id, who) in [(1, "alice"), (2, "bob")] {
            let path = format!("{USER}/{id}/password");
            let (status, _, body) = call(
                &s,
                Method::POST,
                &path,
                Some(&mia),
                Some(&json!({ "password": secret(who) })),
            )
            .await?;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        }
        // Alice signs in with her login in any case, holds her role and reads her own orders.
        let alice = sign_in(&s, "alice@example.org", "alice")
            .await?
            .map_err(|e| e.to_string())?;
        let (_, _, me) = call(&s, Method::GET, ME, Some(&alice), None).await?;
        assert_eq!(
            (&me["roles"], &me["tz"]),
            (&json!(["sales:user"]), &json!("UTC"))
        );
        let create = json!({ "values": order("P1", RICH, &[("Pen", "1", "2")]) });
        let (status, _, created) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/records",
            Some(&alice),
            Some(&create),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["record"]["created_by"], json!(1));
        let (status, _, found) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/search",
            Some(&alice),
            Some(&json!({})),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(
            found["records"].as_array().map(Vec::len),
            Some(1),
            "{found}"
        );
        // Bob's zone is unknown to the database: he works in UTC.
        let bob = sign_in(&s, "bob@example.org", "bob")
            .await?
            .map_err(|e| e.to_string())?;
        let (_, _, me) = call(&s, Method::GET, ME, Some(&bob), None).await?;
        assert_eq!(me["tz"], json!("UTC"));
        // Alice's order is not Bob's to read.
        let (_, _, found) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/search",
            Some(&bob),
            Some(&json!({})),
        )
        .await?;
        assert_eq!(found["records"], json!([]));
        Ok(())
    })?
}

#[test]
fn the_credential_follows_the_user_record() -> Result {
    zn_sql::block_on(async {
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
        let mia = sign_in(&s, "mia@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        let edit = |id: i64, version: i64, values: Json| {
            (
                format!("{USER}/{id}"),
                json!({ "version": version, "values": values }),
            )
        };
        // A login another user signs in with (in another case) is refused and nothing changes.
        let (path, body) = edit(1, 1, json!({ "login": "MIA@example.org" }));
        let (status, _, answer) = call(&s, Method::PATCH, &path, Some(&mia), Some(&body)).await?;
        assert_eq!(
            (status, &answer["code"]),
            (StatusCode::CONFLICT, &json!("ZN-A517")),
            "{answer}"
        );
        assert!(sign_in(&s, "alice@example.org", "alice").await?.is_ok());
        // A new login renames the credential.
        let (path, body) = edit(1, 1, json!({ "login": "Alice.New@Example.org" }));
        let (status, _, answer) = call(&s, Method::PATCH, &path, Some(&mia), Some(&body)).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(sign_in(&s, "alice@example.org", "alice").await?.is_err());
        assert!(sign_in(&s, "alice.new@example.org", "alice").await?.is_ok());
        // An inactive user's sessions end at the next request and sign-in is refused.
        let bob = sign_in(&s, "bob@example.org", "bob")
            .await?
            .map_err(|e| e.to_string())?;
        let (path, body) = edit(2, 1, json!({ "active": false }));
        let (status, _, answer) = call(&s, Method::PATCH, &path, Some(&mia), Some(&body)).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (status, _, _) = call(&s, Method::GET, ME, Some(&bob), None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let refused = sign_in(&s, "bob@example.org", "bob").await?;
        assert_eq!(
            refused.err().map(|e| e["code"].clone()),
            Some(json!("ZN-A501"))
        );
        // Deleting the user deletes the credential.
        let (status, _, answer) =
            call(&s, Method::DELETE, &format!("{USER}/1"), Some(&mia), None).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        let (status, _, _) = call(
            &s,
            Method::POST,
            "/api/v1/models/base:user/records/1/password",
            Some(&mia),
            Some(&json!({ "password": secret("x") })),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            sign_in(&s, "alice.new@example.org", "alice")
                .await?
                .is_err()
        );
        let tx = s.db.db().begin(s.acme).await?;
        assert!(
            !zn_auth::credential::remove(&tx, 1).await?,
            "already removed"
        );
        tx.rollback().await?;
        Ok(())
    })?
}

#[test]
fn the_password_route_checks_the_model_and_the_password() -> Result {
    zn_sql::block_on(async {
        let (s, auth) = shop(true).await?;
        let auth = auth.ok_or("no auth")?;
        auth.set_password(
            s.acme,
            3,
            "mia@example.org",
            &secret("mia"),
            false,
            &common::by()?,
        )
        .await?;
        let mia = sign_in(&s, "mia@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        let weak = call(
            &s,
            Method::POST,
            &format!("{USER}/1/password"),
            Some(&mia),
            Some(&json!({ "password": secret("x").chars().take(5).collect::<String>() })),
        )
        .await?;
        assert_eq!(
            (weak.0, &weak.2["code"], &weak.2["pointer"]),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                &json!("ZN-A509"),
                &json!("/password")
            )
        );
        let other = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/records/1/password",
            Some(&mia),
            Some(&json!({ "password": secret("x") })),
        )
        .await?;
        assert_eq!(
            (other.0, &other.2["code"]),
            (StatusCode::NOT_FOUND, &json!("ZN-H425"))
        );
        // A model she may not update answers like one that does not exist, whatever its kind.
        let at = |model: &str| format!("/api/v1/models/{model}/records/1/password");
        let body = json!({ "password": secret("x") });
        let locked = call(
            &s,
            Method::POST,
            &at("base:currency"),
            Some(&mia),
            Some(&body),
        )
        .await?;
        let unknown = call(&s, Method::POST, &at("sales:nope"), Some(&mia), Some(&body)).await?;
        assert_eq!(
            (locked.0, &locked.2["code"]),
            (StatusCode::NOT_FOUND, &json!("ZN-H405"))
        );
        assert_eq!(
            (locked.0, &locked.2["code"]),
            (unknown.0, &unknown.2["code"])
        );
        Ok(())
    })?
}

/// A principal served from memory is read again at the very next request after this process
/// changes it: an action writing the user, new roles, deactivation (docs/decisions.md 7.1
/// "Principal cache").
#[test]
fn a_cached_principal_follows_writes_at_once() -> Result {
    zn_sql::block_on(async {
        let (s, auth) = shop(true).await?;
        let auth = auth.ok_or("no auth")?;
        for (id, login, who) in [(3, "mia@example.org", "mia"), (2, "bob@example.org", "bob")] {
            auth.set_password(s.acme, id, login, &secret(who), false, &common::by()?)
                .await?;
        }
        let mia = sign_in(&s, "mia@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        let bob = sign_in(&s, "bob@example.org", "bob")
            .await?
            .map_err(|e| e.to_string())?;
        let me = |cookie: String| {
            let s = &s;
            async move { call(s, Method::GET, ME, Some(&cookie), None).await }
        };
        // Cached by these two requests.
        for _ in 0..2 {
            let (status, _, body) = me(bob.clone()).await?;
            assert_eq!((status, &body["tz"]), (StatusCode::OK, &json!("UTC")));
        }
        // An action writes Bob's record: his next request sees the new zone.
        let (status, _, answer) = call(
            &s,
            Method::POST,
            "/api/v1/models/sales:order/actions/set_zone",
            Some(&mia),
            Some(&json!({ "args": { "user": 2, "tz": "Asia/Tokyo" } })),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (_, _, body) = me(bob.clone()).await?;
        assert_eq!(body["tz"], json!("Asia/Tokyo"));
        // New roles show at once.
        let (_, _, record) = call(&s, Method::GET, &format!("{USER}/2"), Some(&mia), None).await?;
        let version = record["record"]["version"].clone();
        let patch = json!({ "version": version, "values": { "roles": [2] } });
        let (status, _, answer) = call(
            &s,
            Method::PATCH,
            &format!("{USER}/2"),
            Some(&mia),
            Some(&patch),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (_, _, body) = me(bob.clone()).await?;
        assert_eq!(body["roles"], json!(["sales:manager"]));
        // Deactivated: the next request is refused.
        let patch =
            json!({ "version": answer["record"]["version"], "values": { "active": false } });
        let (status, _, answer) = call(
            &s,
            Method::PATCH,
            &format!("{USER}/2"),
            Some(&mia),
            Some(&patch),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (status, _, _) = me(bob).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        Ok(())
    })?
}

/// A user may belong to any number of companies (docs/decisions.md 7.1, no cap): with 5,001, more
/// than `ZN_COMPANIES_INLINE` (1,000), sign-in works, `$ctx companies` is read from the user's
/// company links in SQL, and the record rule on contacts grants exactly the contacts of those
/// companies (the compiled form is pinned in zn-engine's `many_companies_compile_to_a_membership_exists`).
#[test]
fn a_user_in_five_thousand_companies_signs_in_and_reads_what_they_grant() -> Result {
    zn_sql::block_on(five_thousand_companies(None))?
}

/// The same 5,001 companies with `$ctx companies` read as the array, or (`inline` `None`, the
/// default 1,000) through the membership `EXISTS`; both grant the same 203 and then 254 contacts.
async fn five_thousand_companies(inline: Option<usize>) -> Result {
    let (s, auth) = shop(true).await?;
    let auth = auth.ok_or("no auth")?;
    if let Some(companies_inline) = inline {
        s.state.set_reads(zn_server::records::Reads {
            companies_inline,
            ..zn_server::records::Reads::default()
        });
    }
    assert_eq!(
        s.state.reads().companies_inline,
        inline.unwrap_or(zn_engine::compile::INLINE_COMPANIES)
    );
    let t = s.acme.0;
    // Companies 3 to 5,002 for Alice (and 1 already); 200 contacts in hers, 50 in company 2.
    s.owner(&format!(
        "INSERT INTO base_company (tenant_id, name)
               SELECT {t}, 'Company ' || g FROM generate_series(1, 5000) AS g;
             INSERT INTO base_user__companies (tenant_id, source, target)
               SELECT {t}, 1, id FROM base_company WHERE tenant_id = {t} AND id > 2;
             INSERT INTO contacts_contact (tenant_id, name, company)
               SELECT {t}, 'Mine ' || g, 2 + g FROM generate_series(1, 200) AS g;
             INSERT INTO contacts_contact (tenant_id, name, company)
               SELECT {t}, 'Theirs ' || g, 2 FROM generate_series(1, 50) AS g"
    ))
    .await?;
    auth.set_password(
        s.acme,
        1,
        "alice@example.org",
        &secret("alice"),
        false,
        &common::by()?,
    )
    .await?;
    let alice = sign_in(&s, "alice@example.org", "alice")
        .await?
        .map_err(|e| e.to_string())?;
    let (status, _, me) = call(&s, Method::GET, ME, Some(&alice), None).await?;
    assert_eq!(status, StatusCode::OK, "{me}");
    // `/auth/me` lists the first 1,000 (`me_companies`) and says there are more; the rest are read
    // through a search of the company model.
    assert_eq!(me["companies"].as_array().map(Vec::len), Some(1_000));
    assert_eq!(
        (&me["companies_count"], &me["companies_more"]),
        (&json!(5001), &json!(true))
    );
    // The keyset cursor for the rest is the last id listed, the highest of the page.
    let listed: Vec<i64> = me["companies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Json::as_i64)
        .collect();
    assert!(listed.windows(2).all(|w| w[0] < w[1]), "lowest first");
    assert_eq!(me["companies_after"].as_i64(), listed.last().copied());
    let count = |filter: Json| {
        let (s, alice) = (&s, alice.clone());
        async move {
            let body = json!({ "filter": filter, "exact": true });
            let path = "/api/v1/models/contacts:contact/count";
            call(s, Method::POST, path, Some(&alice), Some(&body)).await
        }
    };
    // Rich, Tight and Elsewhere have no company; the 200 are in hers; company 2 is not.
    let (status, _, n) = count(Json::Null).await?;
    assert_eq!((status, &n["count"]), (StatusCode::OK, &json!(203)), "{n}");
    let (status, _, _) = call(
        &s,
        Method::GET,
        "/api/v1/models/contacts:contact/records/4",
        Some(&alice),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "Hidden is in company 2");
    // Joining company 2 grants its 51 contacts once the principal is read again.
    s.owner(&format!(
        "INSERT INTO base_user__companies (tenant_id, source, target) VALUES ({t}, 1, 2)"
    ))
    .await?;
    auth.forget_principals(s.acme);
    let (_, _, n) = count(Json::Null).await?;
    assert_eq!(n["count"], json!(254), "{n}");
    Ok(())
}

/// With `ZN_COMPANIES_INLINE` above the user's 5,001 companies, `$ctx companies` is bound as one
/// array and grants exactly what the membership `EXISTS` grants (the test above).
#[test]
fn five_thousand_companies_bound_as_one_array_grant_the_same() -> Result {
    zn_sql::block_on(five_thousand_companies(Some(100_000)))?
}

/// A keyed write whose answer was lost is repeated with its key and replays; the replay tells the
/// principal cache again, as the first attempt did, so a user changed meanwhile is read afresh at
/// their next request rather than after the cache's time to live. Here the "meanwhile" is a change
/// made behind the server's back (the first attempt's own notice is long past).
#[test]
fn a_replayed_write_to_the_principal_model_drops_the_cached_principal_again() -> Result {
    zn_sql::block_on(async {
        let (s, auth) = shop(true).await?;
        let auth = auth.ok_or("no auth")?;
        for (id, login, who) in [(3, "mia@example.org", "mia"), (2, "bob@example.org", "bob")] {
            auth.set_password(s.acme, id, login, &secret(who), false, &common::by()?)
                .await?;
        }
        let mia = sign_in(&s, "mia@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        let bob = sign_in(&s, "bob@example.org", "bob")
            .await?
            .map_err(|e| e.to_string())?;
        let zone = |cookie: &str| {
            let (s, cookie) = (&s, cookie.to_owned());
            async move {
                let (_, _, me) = call(s, Method::GET, ME, Some(&cookie), None).await?;
                Ok::<_, Box<dyn std::error::Error>>(me["tz"].clone())
            }
        };
        let keyed = |method, path: String, key: &'static str, body: Json| {
            let (s, mia) = (&s, mia.clone());
            async move {
                let mut req = Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::HOST, ACME)
                    .header("sec-fetch-site", "same-origin")
                    .header(header::COOKIE, mia)
                    .header("idempotency-key", key)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))?;
                let addr: SocketAddr = "192.0.2.10:50000".parse()?;
                req.extensions_mut().insert(ConnectInfo(addr));
                let (status, headers, body) = s.send(req).await?;
                let again = headers
                    .get("idempotent-replayed")
                    .is_some_and(|v| v == "true");
                Ok::<_, Box<dyn std::error::Error>>((status, again, body))
            }
        };
        // An update: first attempt, then Bob's zone is cached, then changed behind the server's
        // back; the replay drops the cache, so Bob's next request reads the change at once.
        let (_, _, record) = call(&s, Method::GET, &format!("{USER}/2"), Some(&mia), None).await?;
        let patch =
            json!({ "version": record["record"]["version"], "values": { "tz": "Asia/Tokyo" } });
        let (status, again, body) = keyed(
            Method::PATCH,
            format!("{USER}/2"),
            "key-zone-patch1",
            patch.clone(),
        )
        .await?;
        assert_eq!((status, again), (StatusCode::OK, false), "{body}");
        assert_eq!(zone(&bob).await?, json!("Asia/Tokyo"));
        s.owner("UPDATE base_user SET tz = 'Europe/Paris' WHERE id = 2")
            .await?;
        assert_eq!(
            zone(&bob).await?,
            json!("Asia/Tokyo"),
            "still the cached one"
        );
        let (status, again, body) =
            keyed(Method::PATCH, format!("{USER}/2"), "key-zone-patch1", patch).await?;
        assert_eq!((status, again), (StatusCode::OK, true), "{body}");
        assert_eq!(
            zone(&bob).await?,
            json!("Europe/Paris"),
            "an update's replay"
        );
        // An action writing the user: the same.
        let action = json!({ "args": { "user": 2, "tz": "Asia/Tokyo" } });
        let action_path = "/api/v1/models/sales:order/actions/set_zone".to_owned();
        let (status, again, body) = keyed(
            Method::POST,
            action_path.clone(),
            "key-zone-action",
            action.clone(),
        )
        .await?;
        assert_eq!((status, again), (StatusCode::OK, false), "{body}");
        assert_eq!(zone(&bob).await?, json!("Asia/Tokyo"));
        s.owner("UPDATE base_user SET tz = 'Europe/Rome' WHERE id = 2")
            .await?;
        assert_eq!(
            zone(&bob).await?,
            json!("Asia/Tokyo"),
            "still the cached one"
        );
        let (status, again, body) =
            keyed(Method::POST, action_path, "key-zone-action", action).await?;
        assert_eq!((status, again), (StatusCode::OK, true), "{body}");
        assert_eq!(
            zone(&bob).await?,
            json!("Europe/Rome"),
            "an action's replay"
        );
        Ok(())
    })?
}

/// Rule 19 on the joined read (`Principals` has a shape, so a refresh is the one statement of
/// `zn_sql::principal`): a session whose credential epoch moved, a session past its expiry and a
/// token presented on another tenant are each refused like an unknown token, and the last sends
/// exactly what an unknown token sends.
#[test]
fn the_joined_read_refuses_ended_expired_and_foreign_sessions() -> Result {
    zn_sql::block_on(async {
        let (s, auth) = shop(true).await?;
        let auth = auth.ok_or("no auth")?;
        auth.set_password(
            s.acme,
            3,
            "mia@example.org",
            &secret("mia"),
            false,
            &common::by()?,
        )
        .await?;
        let me = async |cookie: &str| -> Result<(StatusCode, Json)> {
            let (status, _, body) = call(&s, Method::GET, ME, Some(cookie), None).await?;
            Ok((status, body))
        };
        let refused = (StatusCode::UNAUTHORIZED, json!("ZN-A502"));
        // (a) The epoch moves: sessions revoked, then a password set.
        let mia = sign_in(&s, "mia@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        assert_eq!(me(&mia).await?.0, StatusCode::OK);
        assert!(auth.revoke_sessions(s.acme, 3).await?);
        let (status, body) = me(&mia).await?;
        assert_eq!((status, body["code"].clone()), refused, "revoked: {body}");
        let mia = sign_in(&s, "mia@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        assert_eq!(me(&mia).await?.0, StatusCode::OK);
        auth.set_password(
            s.acme,
            3,
            "mia@example.org",
            &secret("mia"),
            false,
            &common::by()?,
        )
        .await?;
        let (status, body) = me(&mia).await?;
        assert_eq!(
            (status, body["code"].clone()),
            refused,
            "password set: {body}"
        );
        // (b) Past its expiry, also while cached.
        let mia = sign_in(&s, "mia@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        let token = zn_auth::token::from_cookie_header(&mia)
            .ok_or("no session cookie")?
            .to_owned();
        assert_eq!(auth.authenticate(s.acme, &token).await?.user, 3);
        let late = std::time::SystemTime::now()
            + auth.config().session_absolute
            + std::time::Duration::from_secs(1);
        assert_eq!(
            auth.authenticate_at(s.acme, &token, late).await,
            Err(zn_auth::AuthError::NotSignedIn)
        );
        // (c) The same token on another tenant: refused, sending what an unknown token sends.
        let unknown = "u".repeat(token.len());
        let (foreign, sent) = zn_testkit::measure(auth.authenticate(s.beta, &token)).await;
        let (nobody, unknown_sent) = zn_testkit::measure(auth.authenticate(s.acme, &unknown)).await;
        assert_eq!(foreign, Err(zn_auth::AuthError::NotSignedIn));
        assert_eq!(nobody, Err(zn_auth::AuthError::NotSignedIn));
        assert_eq!(
            (sent.statements, sent.round_trips),
            (1, 1),
            "another tenant: {sent}"
        );
        assert_eq!(
            (sent.statements, sent.round_trips),
            (unknown_sent.statements, unknown_sent.round_trips)
        );
        // The session still works on its own tenant.
        assert_eq!(auth.authenticate(s.acme, &token).await?.user, 3);
        Ok(())
    })?
}

// ── account-wide administrators only | hardening ──

/// The record password route needs an account-wide administrator: a role whose update right on users
/// comes only through a record rule is `403 ZN-A616` for every id, its own, a colleague's and one
/// that does not exist alike, and nothing changes. An administrator sets another user's password
/// (a missing user is `404 ZN-H406`), but their own only while it is the operator's setup one: past
/// it `403 ZN-A617`, nothing changed.
#[test]
fn only_an_account_wide_administrator_sets_a_password() -> Result {
    zn_sql::block_on(async {
        let own_record = |sales: &mut Json| -> Result {
            let access = sales["access"]
                .as_array_mut()
                .and_then(|a| {
                    a.iter_mut()
                        .find(|e| e["model"] == "base:user" && e["role"] == "sales:user")
                })
                .ok_or("no access of sales:user to base:user")?;
            access["update"] = json!(true);
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "own_user", "model": "base:user", "roles": ["sales:user"],
                    "filter": ["id", "=", { "$ctx": "user" }], "ops": { "update": true },
                }));
            Ok(())
        };
        let (s, auth) = common::shop::shop_signed_patched(&own_record).await?;
        let (auth, by) = (auth.ok_or("no auth")?, common::by()?);
        auth.set_password(s.acme, 1, "alice@example.org", &secret("alice"), false, &by)
            .await?;
        auth.set_password(s.acme, 3, "mia@example.org", &secret("mia"), false, &by)
            .await?;
        let alice = sign_in(&s, "alice@example.org", "alice")
            .await?
            .map_err(|e| e.to_string())?;
        let mia = sign_in(&s, "mia@example.org", "mia")
            .await?
            .map_err(|e| e.to_string())?;
        let set = |cookie: String, id: i64, who: &'static str| {
            let s = &s;
            async move {
                let path = format!("{USER}/{id}/password");
                let body = json!({ "password": secret(who) });
                call(s, Method::POST, &path, Some(&cookie), Some(&body)).await
            }
        };
        // Alice may update her own record (the rule), so she is no account-wide administrator.
        for id in [1, 2, 999_999] {
            let (status, _, body) = set(alice.clone(), id, "taken").await?;
            assert_eq!(
                (status, &body["code"]),
                (StatusCode::FORBIDDEN, &json!("ZN-A616")),
                "{id}: {body}"
            );
        }
        assert!(sign_in(&s, "alice@example.org", "alice").await?.is_ok());
        assert!(sign_in(&s, "bob@example.org", "taken").await?.is_err());
        // Mia is one: she sets Bob's; a user that does not exist is not found.
        let (status, _, body) = set(mia.clone(), 2, "bob").await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert!(sign_in(&s, "bob@example.org", "bob").await?.is_ok());
        let (status, _, body) = set(mia.clone(), 999_999, "taken").await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::NOT_FOUND, &json!("ZN-H406")),
            "{body}"
        );
        // Her own password is no longer the setup one: refused, nothing changed.
        let (status, _, body) = set(mia.clone(), 3, "taken").await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::FORBIDDEN, &json!("ZN-A617")),
            "{body}"
        );
        assert!(sign_in(&s, "mia@example.org", "mia").await?.is_ok());
        assert!(sign_in(&s, "mia@example.org", "taken").await?.is_err());
        // After the operator's setup (as `zn tenant token --reset-password` does), she sets her own
        // first password once; the next own set is refused again.
        auth.set_setup_password(s.acme, 3, "mia@example.org", &secret("setup"), &by)
            .await?;
        let mia = sign_in(&s, "mia@example.org", "setup")
            .await?
            .map_err(|e| e.to_string())?;
        let (status, _, body) = set(mia.clone(), 3, "mia2").await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let mia = sign_in(&s, "mia@example.org", "mia2")
            .await?
            .map_err(|e| e.to_string())?;
        let (status, _, body) = set(mia, 3, "mia3").await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::FORBIDDEN, &json!("ZN-A617")),
            "{body}"
        );
        assert!(sign_in(&s, "mia@example.org", "mia2").await?.is_ok());
        Ok(())
    })?
}

// ── A schedule's write to the principal model, told to the cache after its commit ──

#[test]
fn a_user_a_schedule_deactivates_is_refused_at_the_next_request() -> Result {
    use zn_jobs::{NewJob, Outcome, RunAs};
    zn_sql::block_on(async {
        // A schedule run as a role that may change users: `zn check` refuses one (ZN-E190), but
        // the server still tells the cache about whatever a page wrote.
        let retire: common::shop::Patch = &|sales| {
            sales["schedules"]
                .as_array_mut()
                .ok_or("no schedules")?
                .push(json!({
                    "name": "retire_bob", "label": "Retire Bob", "help": "Deactivates user 2",
                    "cron": "0 3 * * *", "function": "retireUser", "run_as": "sales:people",
                }));
            Ok(())
        };
        let (s, auth) = common::shop::shop_signed_patched(retire).await?;
        let auth = auth.ok_or("no auth")?;
        let worker = common::jobs::worker_of(&s, common::jobs::quick()).await?;
        auth.set_password(
            s.acme,
            2,
            "bob@example.org",
            &secret("bob"),
            false,
            &common::by()?,
        )
        .await?;
        let bob = sign_in(&s, "bob@example.org", "bob")
            .await?
            .map_err(|e| e.to_string())?;
        // Bob's principal is cached by these requests.
        for _ in 0..2 {
            let (status, _, body) = call(&s, Method::GET, ME, Some(&bob), None).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let retire = NewJob::new(
            "sales:retire_bob",
            json!({}),
            RunAs::Role("sales:people".into()),
        );
        let id = common::jobs::add(&s, &retire).await?;
        assert_eq!(worker.pass(s.acme).await?.outcomes, [(id, Outcome::Done)]);
        // Refused at once, not after the cache's time to live.
        let (status, _, body) = call(&s, Method::GET, ME, Some(&bob), None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        Ok(())
    })?
}
