//! Writes per principal end to end, as `zn_app` (docs/decisions.md 8 "Writes per principal"; CLAUDE.md
//! rules 18 to 20): one past a user's allowance every write answers `429 ZN-H443` with
//! `Retry-After`, the same for every kind of target, while other users, tenants and reads go on; a
//! write's rows are charged; a held tenant and a request refused a slot spend nothing; a refused keyed
//! write claims nothing, and the retry of a lost commit meets the allowance and then replays;
//! password sets, an operator's in-process requests and schedule pages are not counted; the scrape
//! carries the families without a tenant label.
mod common;

use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::from_fn;
use common::{ACME, BETA, OTHER, Result, Server, USER, test_principal};
use serde_json::{Value as Json, json};
use zn_server::writes::{Actor, AllowanceSettings, Lane, WriteClock, WriteSettings, Writes};

const ITEMS: &str = "/api/v1/models/demo:item/records";

/// `per_minute` interactive writes a minute and `rows` rows a token, set before the first request, on
/// a clock that moves only when the test moves it (returned): every level and wait is exact.
fn allow(s: &Server, per_minute: u32, rows: u32) -> Result<WriteClock> {
    let settings = WriteSettings {
        allowance: AllowanceSettings {
            per_minute,
            ..AllowanceSettings::default()
        },
        rows_per_unit: rows,
        ..WriteSettings::default()
    };
    let clock = WriteClock::manual();
    s.state
        .set_writes(Writes::with_clock(settings, clock.clone()));
    if s.state.writes().settings() != settings {
        return Err("the write allowances were fixed before the test set them".into());
    }
    Ok(clock)
}

/// User 7's interactive tokens in `tenant`.
fn tokens(s: &Server, tenant: zn_sql::query::TenantId) -> f64 {
    s.state
        .writes()
        .tokens(tenant, Actor::User(7), Lane::Interactive)
}

/// `method path` on `host` as `user` with an optional request key and JSON body.
async fn call(
    s: &Server,
    method: Method,
    host: &str,
    path: &str,
    user: &str,
    key: Option<&str>,
    body: Option<&Json>,
) -> Result<(StatusCode, HeaderMap, Json)> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header("x-test-user", user);
    if let Some(k) = key {
        req = req.header("idempotency-key", k);
    }
    let req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))?,
        None => req.body(Body::empty())?,
    };
    s.send(req).await
}

async fn create(s: &Server, host: &str, user: &str, title: &str) -> Result<(StatusCode, Json)> {
    let body = json!({ "values": { "title": title } });
    let (status, _, json) = call(s, Method::POST, host, ITEMS, user, None, Some(&body)).await?;
    Ok((status, json))
}

fn code(body: &Json) -> &str {
    body["code"].as_str().unwrap_or_default()
}

fn retry_after(h: &HeaderMap) -> Option<u64> {
    h.get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
}

#[test]
fn one_past_the_allowance_every_target_is_refused_alike_and_others_go_on() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        allow(&s, 3, 100)?;
        let mut ids = Vec::new();
        for n in 0..3 {
            let (status, body) = create(&s, ACME, USER, &format!("Edge {n}")).await?;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            ids.push(body["record"]["id"].as_i64().ok_or("no id")?);
        }
        // At the edge: every write, whatever it names, answers the same refusal. A canary in a body
        // never reaches the answer.
        let canary = "canary-7f3a9c";
        let existing = format!("{ITEMS}/{}", ids[0]);
        let targets: Vec<(Method, String, Option<Json>)> = vec![
            (
                Method::POST,
                ITEMS.to_owned(),
                Some(json!({ "values": { "title": canary } })),
            ),
            (
                Method::POST,
                "/api/v1/models/demo:nothing/records".to_owned(),
                Some(json!({ "values": { "title": canary } })),
            ),
            (
                Method::PATCH,
                format!("{ITEMS}/987654321"),
                Some(json!({ "version": 1, "values": { "title": canary } })),
            ),
            (
                Method::PATCH,
                existing.clone(),
                Some(json!({ "version": 1, "values": { "title": canary } })),
            ),
            (Method::DELETE, existing.clone(), None),
            (Method::DELETE, format!("{ITEMS}/987654321"), None),
            (
                Method::POST,
                "/api/v1/models/demo:vault/records".to_owned(),
                Some(json!({ "values": { "name": canary } })),
            ),
            (
                Method::POST,
                "/api/v1/models/demo:item/actions/nothing".to_owned(),
                Some(json!({ "ids": [ids[0]] })),
            ),
            (
                Method::POST,
                "/api/v1/files?model=demo:item&field=attachment&name=a.txt".to_owned(),
                Some(json!(canary)),
            ),
        ];
        let mut answers = Vec::new();
        for (method, path, body) in &targets {
            let (status, h, json) =
                call(&s, method.clone(), ACME, path, USER, None, body.as_ref()).await?;
            assert_eq!(
                status,
                StatusCode::TOO_MANY_REQUESTS,
                "{method} {path}: {json}"
            );
            assert!(!json.to_string().contains(canary), "{json}");
            let retry = retry_after(&h).ok_or("no Retry-After")?;
            // Three a minute, the lane empty: the next token in 20 s.
            assert_eq!(retry, 20);
            answers.push((
                json["code"].clone(),
                json["message"].clone(),
                json["fix"].clone(),
            ));
        }
        assert!(answers.windows(2).all(|w| w[0] == w[1]), "{answers:?}");
        assert_eq!(answers[0].0, json!("ZN-H443"));
        // The refusals took nothing and wrote nothing: the record is still there.
        let (status, _, _) = call(&s, Method::GET, ACME, &existing, USER, None, None).await?;
        assert_eq!(status, StatusCode::OK);
        // Reads, another user and the same user in another tenant are served.
        let (status, _) = s
            .post(ACME, USER, "demo:item", "search", &json!({}))
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            create(&s, ACME, OTHER, "Other").await?.0,
            StatusCode::CREATED
        );
        assert_eq!(create(&s, BETA, USER, "Beta").await?.0, StatusCode::CREATED);
        Ok(())
    })?
}

#[test]
fn a_writes_rows_are_charged_after_it_answered() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        allow(&s, 60, 100)?;
        let notes: Vec<Json> = (0..249)
            .map(|n| json!({ "text": format!("n{n}") }))
            .collect();
        let body = json!({ "values": { "title": "Big", "notes": notes } });
        let (status, _, json) =
            call(&s, Method::POST, ACME, ITEMS, USER, None, Some(&body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{json}");
        // One token for the request and two for 250 rows (the item and its notes): 57 of 60.
        let left = tokens(&s, s.acme);
        assert!((left - 57.0).abs() < 1e-9, "{left}");
        let seen = s.state.writes().stats();
        assert_eq!(seen.rows, 250);
        assert_eq!(seen.takes[0][0], [1, 0]);
        Ok(())
    })?
}

#[test]
fn a_held_tenant_and_a_request_refused_a_slot_spend_nothing() -> Result {
    use zn_server::inflight::{InFlight, InFlightLimits};
    zn_sql::block_on(async {
        let s = Server::new().await?;
        allow(&s, 5, 100)?;
        s.state.set_in_flight(InFlight::new(InFlightLimits {
            total: 4,
            per_tenant: 1,
        })?);
        let hold = zn_install::Hold {
            tenant: s.acme,
            code: "ZN-M089".to_owned(),
            message: "held for the test".to_owned(),
        };
        s.state
            .replace_holds(zn_server::admission::Holds::new(vec![hold], 2));
        let (status, body) = create(&s, ACME, USER, "Held").await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H426")
        );
        s.state.replace_holds(zn_server::admission::Holds::none());
        // The tenant's one slot held: the request is refused before the allowance.
        let slot = s
            .state
            .in_flight()
            .ok_or("no slots")?
            .admit(s.acme)
            .map_err(|e| e.message)?;
        let (status, body) = create(&s, ACME, USER, "Busy").await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H441")
        );
        drop(slot);
        let seen = s.state.writes().stats();
        assert_eq!(seen.takes, [[[0; 2]; 2]; 3], "neither took a token");
        assert!((tokens(&s, s.acme) - 5.0).abs() < 1e-9);
        let (status, _) = create(&s, ACME, USER, "Served").await?;
        assert_eq!(status, StatusCode::CREATED);
        Ok(())
    })?
}

#[test]
fn a_refused_keyed_write_claims_nothing() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        allow(&s, 1, 100)?;
        assert_eq!(
            create(&s, ACME, USER, "First").await?.0,
            StatusCode::CREATED
        );
        let body = json!({ "values": { "title": "Keyed" } });
        let (status, h, json) = call(
            &s,
            Method::POST,
            ACME,
            ITEMS,
            USER,
            Some("key-refused-01"),
            Some(&body),
        )
        .await?;
        assert_eq!(
            (status, code(&json)),
            (StatusCode::TOO_MANY_REQUESTS, "ZN-H443")
        );
        assert_eq!(retry_after(&h), Some(60));
        s.owner(
            "DO $$ BEGIN IF EXISTS (SELECT 1 FROM zn_request_key) THEN \
             RAISE EXCEPTION 'a refused write claimed its key'; END IF; END $$",
        )
        .await?;
        Ok(())
    })?
}

#[test]
fn after_a_lost_commit_the_retry_meets_the_allowance_then_replays() -> Result {
    zn_sql::block_on(async {
        let mut s = Server::new().await?;
        // A token a second, one per row: the lost create's 63 rows leave the bucket in debt.
        let clock = allow(&s, 60, 1)?;
        // A 1 s request deadline; the item table's commit takes 2 s (a deferred trigger sleeps).
        s.app = zn_server::app(s.state.clone(), Duration::from_secs(1), 64 * 1024, |r| {
            r.layer(from_fn(test_principal))
        });
        let table = s
            .state
            .registry()
            .model("demo:item")
            .map(|m| m.table.as_str().to_owned())
            .ok_or("no demo:item")?;
        s.owner(&format!(
            "CREATE FUNCTION slow_commit() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN PERFORM pg_sleep(2); RETURN NULL; END $$; \
             CREATE CONSTRAINT TRIGGER slow_commit AFTER INSERT ON \"{table}\" \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION slow_commit()"
        ))
        .await?;
        let notes: Vec<Json> = (0..62)
            .map(|n| json!({ "text": format!("n{n}") }))
            .collect();
        let body = json!({ "values": { "title": "Lost", "notes": notes } });
        let key = Some("key-lost-allowance");
        let (status, _, json) = call(&s, Method::POST, ACME, ITEMS, USER, key, Some(&body)).await?;
        assert_eq!(
            (status, code(&json)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H455"),
            "{json}"
        );
        assert!(
            json["fix"].as_str().is_some_and(|f| f.contains("429")),
            "the fix names the allowance: {json}"
        );
        // Charged when the cut request's bill dropped: 59 - 63, so in debt.
        assert!(tokens(&s, s.acme) < 0.0, "{}", tokens(&s, s.acme));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        s.owner(&format!("DROP TRIGGER slow_commit ON \"{table}\""))
            .await?;
        let (status, h, json) = call(&s, Method::POST, ACME, ITEMS, USER, key, Some(&body)).await?;
        assert_eq!(
            (status, code(&json)),
            (StatusCode::TOO_MANY_REQUESTS, "ZN-H443"),
            "{json}"
        );
        let wait = retry_after(&h).ok_or("no Retry-After")?;
        assert!((1..=5).contains(&wait), "{wait}");
        // Still refused one second short of the wait, served after it.
        clock.advance(Duration::from_secs(wait - 1));
        let (status, _, json) = call(&s, Method::POST, ACME, ITEMS, USER, key, Some(&body)).await?;
        assert_eq!(
            (status, code(&json)),
            (StatusCode::TOO_MANY_REQUESTS, "ZN-H443"),
            "{json}"
        );
        clock.advance(Duration::from_secs(1));
        let (status, _, json) = call(&s, Method::POST, ACME, ITEMS, USER, key, Some(&body)).await?;
        // It replays when the first attempt committed and claims afresh when it did not: either
        // way exactly one record.
        assert_eq!(status, StatusCode::CREATED, "{json}");
        let (_, found) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({ "filter": ["title", "=", "Lost"] }),
            )
            .await?;
        assert_eq!(
            found["records"].as_array().map_or(0, Vec::len),
            1,
            "{found}"
        );
        Ok(())
    })?
}

#[test]
fn password_sets_and_an_operators_requests_are_not_counted() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        allow(&s, 1, 1)?;
        assert_eq!(
            create(&s, ACME, USER, "Spent").await?.0,
            StatusCode::CREATED
        );
        assert_eq!(
            create(&s, ACME, USER, "Refused").await?.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        // A password set has an allowance of its own: with the lane empty it still reaches its handler.
        let phrase = ["a long", "enough", "phrase"].join(" ");
        let (status, _, json) = call(
            &s,
            Method::POST,
            ACME,
            &format!("{ITEMS}/1/password"),
            USER,
            None,
            Some(&json!({ "password": phrase })),
        )
        .await?;
        // Its handler ran and answered for the model (no password on `demo:item`), past the layer.
        assert_eq!(
            (status, code(&json)),
            (StatusCode::NOT_FOUND, "ZN-H425"),
            "{json}"
        );
        // An operator's in-process requests charge nobody.
        let principal = zn_auth::Principal {
            tenant: s.acme,
            user: 7,
            roles: vec!["demo:user".to_owned()],
            company: 1,
            companies: vec![1],
            tz: zn_auth::UTC.to_owned(),
        };
        let local = zn_server::local::Local::as_principal(s.state.clone(), ACME, principal);
        for n in 0..3 {
            let answer = local
                .post(
                    "/api/v1/models/demo:item/records",
                    &json!({ "values": { "title": format!("Local {n}") } }),
                    None,
                )
                .await?;
            assert_eq!(answer.status, 201, "{}", answer.text);
        }
        let seen = s.state.writes().stats();
        // Two takes of the API channel (one refused), none of the local one.
        assert_eq!(seen.takes[0][0], [1, 1]);
        assert_eq!(seen.takes[1], [[0; 2]; 2]);
        Ok(())
    })?
}

#[test]
fn a_schedule_page_run_as_its_role_is_not_counted() -> Result {
    use common::jobs::{EXPIRE, quotation, record, setup};
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        allow(&s, 1, 1)?;
        let old = quotation(&s, "Q1", 40).await?;
        // The quotation itself was a user's write through the API; the schedule's page adds nothing.
        let before = s.state.writes().stats();
        worker.pass(s.acme).await?;
        s.owner(&format!(
            "UPDATE zn_job_schedule SET next_at = now() - interval '1 minute' WHERE name = '{EXPIRE}'"
        ))
        .await?;
        let pass = worker.pass(s.acme).await?;
        assert_eq!(pass.outcomes.len(), 1, "{pass:?}");
        assert_eq!(record(&s, old).await?["state"], json!("cancelled"));
        let after = s.state.writes().stats();
        assert_eq!((after.takes, after.rows), (before.takes, before.rows));
        Ok(())
    })?
}

#[test]
fn the_scrape_carries_the_allowance_families_without_a_tenant_label() -> Result {
    use zn_server::metrics::{Limits, Metrics, WriteAllowance};
    zn_sql::block_on(async {
        let s = Server::new().await?;
        allow(&s, 1, 100)?;
        assert_eq!(create(&s, ACME, USER, "One").await?.0, StatusCode::CREATED);
        assert_eq!(
            create(&s, ACME, USER, "Two").await?.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        let text = Metrics::new(
            vec![Box::new(WriteAllowance(s.state.clone()))],
            None,
            Limits::default(),
        )
        .render();
        for series in [
            "zn_write_allowance_total{channel=\"api\",lane=\"interactive\",outcome=\"taken\"} 1",
            "zn_write_allowance_total{channel=\"api\",lane=\"interactive\",outcome=\"refused\"} 1",
            "zn_write_allowance_total{channel=\"job\",lane=\"job\",outcome=\"refused\"} 0",
            "\nzn_write_allowance_rows_total 1",
            "\nzn_write_allowance_unbilled_rows_total 0",
            "zn_write_allowance_principals{class=\"staff\"} 1",
            "zn_write_allowance_principals{class=\"portal\"} 0",
            "zn_write_allowance_principals{class=\"ledger\"} 0",
            "zn_write_allowance_evicted_total{class=\"staff\",debt=\"yes\"} 0",
        ] {
            assert!(text.contains(series), "{series}: {text}");
        }
        // No series of the families carries a tenant label.
        assert!(
            text.lines()
                .filter(|l| l.starts_with("zn_write_allowance"))
                .all(|l| !l.contains("tenant")),
            "{text}"
        );
        Ok(())
    })?
}

/// A delete is charged for the rows its walk reaches (#743): the item and its 249 notes, which
/// Postgres deletes by cascade, are 250 rows, as many as the create that wrote them.
#[test]
fn a_deletes_cascaded_rows_are_charged_with_it() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        allow(&s, 60, 100)?;
        let notes: Vec<Json> = (0..249)
            .map(|n| json!({ "text": format!("n{n}") }))
            .collect();
        let body = json!({ "values": { "title": "Big", "notes": notes } });
        let (status, _, json) =
            call(&s, Method::POST, ACME, ITEMS, USER, None, Some(&body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{json}");
        let id = json["record"]["id"].as_i64().ok_or("no id")?;
        assert_eq!(s.state.writes().stats().rows, 250);
        let path = format!("{ITEMS}/{id}");
        let (status, _, json) = call(&s, Method::DELETE, ACME, &path, USER, None, None).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{json}");
        // One token for the request and two for 250 rows: 54 of 60 (57 after the create).
        let left = tokens(&s, s.acme);
        assert!((left - 54.0).abs() < 1e-9, "{left}");
        assert_eq!(s.state.writes().stats().rows, 500);
        Ok(())
    })?
}
