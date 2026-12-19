//! `Idempotency-Key` end to end, as `zn_app` (docs/decisions.md
//! 3 "Request keys"): a repeat replays and writes once, keys belong to their user and tenant, a key
//! reused for another request or sent on a route that takes none is refused, a replay after read
//! access is gone answers like a fresh unreadable record, a held tenant never reaches the claim, no
//! secret reaches a stored key, a lost commit retried with its key leaves exactly one record, and
//! twenty concurrent repeats write once. A repeat refused before its claim replays only when it is
//! the same request (a create, an action), and a key held past the claim wait answers `409
//! ZN-H472` quickly. Unique conflicts are reported per row, never with the other record's id or
//! values, in one statement whatever the number of rows.
mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::from_fn;
use common::shop::{ALICE, RICH, order, shop};
use common::{ACME, BETA, MANAGER, OTHER, Result, Server, USER, test_principal};
use serde_json::{Value as Json, json};
use zn_server::records::Idempotency;
use zn_testkit::measure;

const ITEMS: &str = "/api/v1/models/demo:item/records";

/// `method path` on `host` as `user` with `keys` as its `Idempotency-Key` headers and `body`.
async fn keyed(
    s: &Server,
    method: Method,
    host: &str,
    path: &str,
    user: &str,
    keys: &[&str],
    body: Option<&Json>,
) -> Result<(StatusCode, HeaderMap, Json)> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header("x-test-user", user);
    for k in keys {
        req = req.header("idempotency-key", *k);
    }
    let req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))?,
        None => req.body(Body::empty())?,
    };
    s.send(req).await
}

async fn create(
    s: &Server,
    host: &str,
    user: &str,
    key: &str,
    values: &Json,
) -> Result<(StatusCode, HeaderMap, Json)> {
    let body = json!({ "values": values });
    keyed(s, Method::POST, host, ITEMS, user, &[key], Some(&body)).await
}

fn replayed(h: &HeaderMap) -> bool {
    h.get("idempotent-replayed").is_some_and(|v| v == "true")
}

fn code(body: &Json) -> &str {
    body["code"].as_str().unwrap_or_default()
}

/// Items titled `title` the caller reads.
async fn titled(s: &Server, host: &str, user: &str, title: &str) -> Result<usize> {
    let (_, found) = s
        .post(
            host,
            user,
            "demo:item",
            "search",
            &json!({ "filter": ["title", "=", title] }),
        )
        .await?;
    Ok(found["records"].as_array().map_or(0, Vec::len))
}

#[test]
fn a_repeat_replays_the_answer_and_writes_once() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let values = json!({ "title": "Once", "notes": [{ "text": "a" }] });
        let (status, h, first) = create(&s, ACME, USER, "key-once-0001", &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        assert!(!replayed(&h));
        let (status, h, again) = create(&s, ACME, USER, "key-once-0001", &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{again}");
        assert!(replayed(&h));
        assert_eq!(again["record"]["id"], first["record"]["id"]);
        assert_eq!(again["record"]["notes"], first["record"]["notes"]);
        assert_eq!(titled(&s, ACME, USER, "Once").await?, 1);
        // Update and delete replay too.
        let id = first["record"]["id"].as_i64().ok_or("no id")?;
        let path = format!("{ITEMS}/{id}");
        let change = json!({ "version": first["record"]["version"], "values": { "weight": 3 } });
        for want in [false, true] {
            let (status, h, body) = keyed(
                &s,
                Method::PATCH,
                ACME,
                &path,
                USER,
                &["key-patch-1"],
                Some(&change),
            )
            .await?;
            assert_eq!((status, replayed(&h)), (StatusCode::OK, want), "{body}");
            assert_eq!(body["record"]["weight"], json!(3));
        }
        for want in [false, true] {
            let (status, h, _) = keyed(
                &s,
                Method::DELETE,
                ACME,
                &path,
                USER,
                &["key-delete-1"],
                None,
            )
            .await?;
            assert_eq!((status, replayed(&h)), (StatusCode::NO_CONTENT, want));
        }
        Ok(())
    })?
}

#[test]
fn a_key_belongs_to_its_user_and_tenant() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let values = json!({ "title": "Shared" });
        let mut ids = Vec::new();
        for (host, user) in [(ACME, USER), (ACME, OTHER), (BETA, USER)] {
            let (status, h, body) = create(&s, host, user, "key-shared-01", &values).await?;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            // Never another user's or tenant's answer.
            assert!(!replayed(&h), "{host} {user}");
            ids.push((host, body["record"]["id"].clone()));
        }
        assert_ne!(ids[0].1, ids[1].1);
        assert_eq!(titled(&s, ACME, USER, "Shared").await?, 1);
        assert_eq!(titled(&s, ACME, OTHER, "Shared").await?, 1);
        assert_eq!(titled(&s, BETA, USER, "Shared").await?, 1);
        Ok(())
    })?
}

#[test]
fn a_key_used_for_another_request_or_on_another_route_is_refused() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (status, _, first) =
            create(&s, ACME, USER, "key-reused-01", &json!({ "title": "A" })).await?;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _, body) =
            create(&s, ACME, USER, "key-reused-01", &json!({ "title": "B" })).await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H471")
        );
        let id = first["record"]["id"].as_i64().ok_or("no id")?;
        let path = format!("{ITEMS}/{id}");
        let (status, _, body) = keyed(
            &s,
            Method::DELETE,
            ACME,
            &path,
            USER,
            &["key-reused-01"],
            None,
        )
        .await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H471")
        );
        assert_eq!(titled(&s, ACME, USER, "B").await?, 0);
        assert_eq!(
            titled(&s, ACME, USER, "A").await?,
            1,
            "the delete did not run"
        );
        // Routes that take no key, and keys that are not well formed.
        let search = json!({});
        for (method, path, keys, body) in [
            (Method::GET, path.clone(), vec!["key-read-0001"], None),
            (
                Method::POST,
                "/api/v1/models/demo:item/search".to_owned(),
                vec!["key-read-0001"],
                Some(&search),
            ),
            (
                Method::POST,
                ITEMS.to_owned(),
                vec!["has space"],
                Some(&search),
            ),
            (
                Method::POST,
                ITEMS.to_owned(),
                vec!["a", "b"],
                Some(&search),
            ),
            (Method::POST, ITEMS.to_owned(), vec![""], Some(&search)),
        ] {
            let (status, _, answer) = keyed(&s, method, ACME, &path, USER, &keys, body).await?;
            assert_eq!(
                (status, code(&answer)),
                (StatusCode::BAD_REQUEST, "ZN-H470"),
                "{path} {keys:?}"
            );
        }
        // At the limit (128 bytes) a key is taken, one byte more is refused.
        let at = "k".repeat(128);
        let (status, _, _) = create(&s, ACME, USER, &at, &json!({ "title": "Long" })).await?;
        assert_eq!(status, StatusCode::CREATED);
        let over = "k".repeat(129);
        let (status, _, body) = create(&s, ACME, USER, &over, &json!({ "title": "Long" })).await?;
        assert_eq!((status, code(&body)), (StatusCode::BAD_REQUEST, "ZN-H470"));
        Ok(())
    })?
}

#[test]
fn a_replay_after_read_access_is_gone_answers_like_a_fresh_unreadable_record() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let values = json!({ "title": "Mine" });
        let (_, _, first) = create(&s, ACME, USER, "key-gone-0001", &values).await?;
        let id = first["record"]["id"].as_i64().ok_or("no id")?;
        // The record now belongs to someone else: a demo user reads only their own items.
        s.owner(&format!(
            "UPDATE demo_item SET created_by = 8 WHERE tenant_id = {} AND id = {id}",
            s.acme.0
        ))
        .await?;
        let (status, h, again) = create(&s, ACME, USER, "key-gone-0001", &values).await?;
        assert_eq!(status, StatusCode::CREATED);
        assert!(replayed(&h));
        // Exactly what a create answers for a record its caller may write but not read.
        assert_eq!(again, json!({ "record": { "id": id }, "more": {} }));
        Ok(())
    })?
}

#[test]
fn a_held_tenant_is_refused_before_the_claim() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let hold = zn_install::Hold {
            tenant: s.acme,
            code: "ZN-M089".to_owned(),
            message: "held for the test".to_owned(),
        };
        s.state
            .replace_holds(zn_server::admission::Holds::new(vec![hold], 2));
        let (status, _, body) =
            create(&s, ACME, USER, "key-held-0001", &json!({ "title": "Held" })).await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H426")
        );
        s.owner(
            "DO $$ BEGIN IF EXISTS (SELECT 1 FROM zn_request_key) THEN \
             RAISE EXCEPTION 'a held tenant reached the claim'; END IF; END $$",
        )
        .await?;
        // Released, the same request runs.
        s.state.replace_holds(zn_server::admission::Holds::none());
        let (status, _, _) =
            create(&s, ACME, USER, "key-held-0001", &json!({ "title": "Held" })).await?;
        assert_eq!(status, StatusCode::CREATED);
        Ok(())
    })?
}

#[test]
fn no_secret_value_reaches_a_stored_key() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let canary = ["canary", "zq81", "secret", "value"].join("-");
        let values = json!({ "title": "Canary", "token": canary, "body": canary });
        let (status, _, body) = create(&s, ACME, USER, "key-canary-01", &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        // The row is there (the guarded run did store a key), and nothing of the canary is in it.
        s.owner(&format!(
            "DO $$ BEGIN \
               IF (SELECT count(*) FROM zn_request_key WHERE status = 201) <> 1 THEN \
                 RAISE EXCEPTION 'no stored key'; END IF; \
               IF EXISTS (SELECT 1 FROM zn_request_key AS k WHERE k::text LIKE '%{canary}%' \
                 OR encode(k.fingerprint, 'escape') LIKE '%{canary}%') THEN \
                 RAISE EXCEPTION 'a secret reached a stored key'; END IF; \
             END $$"
        ))
        .await?;
        Ok(())
    })?
}

/// The table of a model as the planner named it.
fn table(s: &Server, model: &str) -> Result<String> {
    let m = s.state.registry().model(model).ok_or("no model")?;
    Ok(m.table.as_str().to_owned())
}

#[test]
fn a_lost_commit_retried_with_its_key_leaves_exactly_one_record() -> Result {
    zn_sql::block_on(async {
        let mut s = Server::new().await?;
        // A 1 s request deadline; the group table's commit takes 2 s (a deferred trigger sleeps).
        s.app = zn_server::app(s.state.clone(), Duration::from_secs(1), 64 * 1024, |r| {
            r.layer(from_fn(test_principal))
        });
        let groups = "/api/v1/models/demo:group/records";
        let late = json!({ "values": { "name": "late" } });
        s.owner(&format!(
            "CREATE FUNCTION slow_commit() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN PERFORM pg_sleep(2); RETURN NULL; END $$; \
             CREATE CONSTRAINT TRIGGER slow_commit AFTER INSERT ON \"{}\" \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION slow_commit()",
            table(&s, "demo:group")?
        ))
        .await?;
        let (status, _, body) = keyed(
            &s,
            Method::POST,
            ACME,
            groups,
            USER,
            &["key-lost-0001"],
            Some(&late),
        )
        .await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H455"),
            "{body}"
        );
        assert!(
            body["fix"]
                .as_str()
                .is_some_and(|f| f.contains("Idempotency-Key")),
            "{body}"
        );
        // Whichever way the commit went, the retry with the key leaves exactly one record.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        s.owner(&format!(
            "DROP TRIGGER slow_commit ON \"{}\"",
            table(&s, "demo:group")?
        ))
        .await?;
        let (status, _, body) = keyed(
            &s,
            Method::POST,
            ACME,
            groups,
            USER,
            &["key-lost-0001"],
            Some(&late),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let (_, found) = s
            .post(
                ACME,
                USER,
                "demo:group",
                "search",
                &json!({ "filter": ["name", "=", "late"] }),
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
fn twenty_concurrent_repeats_write_once() -> Result {
    zn_sql::block_on(async {
        let s = Arc::new(Server::new().await?);
        let values = json!({ "title": "Burst" });
        let mut runs = tokio::task::JoinSet::new();
        for _ in 0..20 {
            let (s, values) = (Arc::clone(&s), values.clone());
            runs.spawn(async move {
                create(&s, ACME, USER, "key-burst-001", &values)
                    .await
                    .map(|(status, h, body)| (status, replayed(&h), code(&body).to_owned()))
                    .map_err(|e| e.to_string())
            });
        }
        let mut fresh = 0;
        while let Some(done) = runs.join_next().await {
            let (status, again, code) = done??;
            match (status, again, code.as_str()) {
                (StatusCode::CREATED, false, _) => fresh += 1,
                (StatusCode::CREATED, true, _)
                | (StatusCode::CONFLICT, false, "ZN-H472")
                | (StatusCode::SERVICE_UNAVAILABLE, false, "ZN-H452") => {}
                other => return Err(format!("unexpected answer {other:?}").into()),
            }
        }
        assert_eq!(fresh, 1);
        assert_eq!(titled(&s, ACME, USER, "Burst").await?, 1);
        Ok(())
    })?
}

#[test]
fn unique_conflicts_are_reported_per_row_without_values() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let notes =
            |texts: &[&str]| -> Json { texts.iter().map(|t| json!({ "text": t })).collect() };
        // Repeats inside the request: each later row points at the first holding its values.
        let (status, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "records",
                &json!({ "values": { "title": "N", "notes": notes(&["a", "b", "a", "a"]) } }),
            )
            .await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::CONFLICT, "ZN-H416"),
            "{body}"
        );
        assert_eq!(body["pointer"], json!("/values/notes/2/text"));
        assert_eq!(body["message"], json!("This note is already on the item"));
        let rule = |pointer: &str, with: &str| json!({ "pointer": pointer, "rule": "text", "fields": ["item", "text"], "with": with });
        assert_eq!(
            body["conflicts"],
            json!([
                rule("/values/notes/2/text", "/values/notes/0"),
                rule("/values/notes/3/text", "/values/notes/0"),
            ])
        );
        // A value another record holds: "existing", never its id or the value.
        let secretish = "taken@example.org";
        s.create(
            ACME,
            USER,
            "demo:item",
            &json!({ "title": "First", "email": secretish }),
        )
        .await?;
        let (status, body) = s
            .post(
                ACME,
                OTHER,
                "demo:item",
                "records",
                &json!({ "values": { "title": "Second", "email": secretish } }),
            )
            .await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::CONFLICT, "ZN-H416"),
            "{body}"
        );
        assert_eq!(
            body["conflicts"],
            json!([{ "pointer": "/values/email", "rule": "email", "fields": ["email"],
                     "with": "existing" }])
        );
        assert!(!body.to_string().contains(secretish), "{body}");
        assert!(body.get("id").is_none() && body["conflicts"][0].get("id").is_none());
        Ok(())
    })?
}

#[test]
fn a_failed_create_sends_the_same_for_two_rows_or_a_hundred() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // The warm-up fills the host and time-zone caches.
        s.create(ACME, USER, "demo:item", &json!({ "title": "Warm" }))
            .await?;
        let mut sent = Vec::new();
        for n in [2_usize, 100] {
            let notes: Vec<Json> = (0..n).map(|_| json!({ "text": "same" })).collect();
            let body = json!({ "values": { "title": format!("Rows {n}"), "notes": notes } });
            let (answer, counts) = measure(s.post(ACME, USER, "demo:item", "records", &body)).await;
            let (status, found) = answer?;
            assert_eq!(status, StatusCode::CONFLICT, "{found}");
            assert_eq!(
                found["conflicts"].as_array().map_or(0, Vec::len),
                n - 1,
                "{found}"
            );
            sent.push(counts);
        }
        assert_eq!(sent[0], sent[1]);
        Ok(())
    })?
}

#[test]
fn an_action_answer_larger_than_a_key_keeps_is_refused_and_nothing_is_saved() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        s.state.set_idempotency(Idempotency {
            answer_bytes: 10,
            ..Idempotency::default()
        });
        let lines = [("Pen", "1", "1")];
        let id = s
            .create(ACME, ALICE, "sales:order", &order("L1", RICH, &lines))
            .await?;
        let path = "/api/v1/models/sales:order/actions/confirm";
        let body = json!({ "ids": [id] });
        let (status, _, answer) = keyed(
            &s,
            Method::POST,
            ACME,
            path,
            ALICE,
            &["key-large-01"],
            Some(&body),
        )
        .await?;
        assert_eq!(
            (status, code(&answer)),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H473"),
            "{answer}"
        );
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        assert_eq!(read["record"]["state"], json!("draft"), "{read}");
        // Without a key the same action runs.
        let (status, answer) = s
            .post(ACME, ALICE, "sales:order", "actions/confirm", &body)
            .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        Ok(())
    })?
}

#[test]
fn a_repeat_refused_before_its_claim_replays_only_the_same_request() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let tag = s
            .create(ACME, MANAGER, "demo:tag", &json!({ "name": "seen" }))
            .await?;
        let values = json!({ "title": "Before", "tags": [tag] });
        let (status, _, first) = create(&s, ACME, USER, "key-before-01", &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        let id = first["record"]["id"].as_i64().ok_or("no id")?;
        // The linked tag is hidden from demo users now: the same request is refused before its
        // claim (the link check), finds its committed key and replays, read as the caller now.
        s.owner(&format!(
            "UPDATE demo_tag SET name = 'hidden' WHERE tenant_id = {} AND id = {tag}",
            s.acme.0
        ))
        .await?;
        let (status, h, again) = create(&s, ACME, USER, "key-before-01", &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{again}");
        assert!(replayed(&h));
        assert_eq!(again["record"]["id"], json!(id));
        assert_eq!(again["record"]["title"], json!("Before"));
        // Another body under the same key, refused the same way: the refusal itself, never a
        // replay and never the mismatch (nothing proves it is the same request).
        let other = json!({ "title": "Other", "tags": [tag] });
        let (fresh_status, _, fresh) = create(&s, ACME, USER, "key-before-02", &other).await?;
        let (status, h, refused) = create(&s, ACME, USER, "key-before-01", &other).await?;
        assert!(!replayed(&h));
        assert_eq!(
            (status, code(&refused)),
            (fresh_status, code(&fresh)),
            "{refused}"
        );
        assert_eq!(code(&refused), "ZN-H411", "{refused}");
        assert_eq!(titled(&s, ACME, USER, "Before").await?, 1);
        assert_eq!(titled(&s, ACME, USER, "Other").await?, 0);
        Ok(())
    })?
}

#[test]
fn an_action_refused_before_its_claim_replays_its_stored_answer() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let lines = [("Pen", "1", "1")];
        let id = s
            .create(ACME, ALICE, "sales:order", &order("W1", RICH, &lines))
            .await?;
        let path = "/api/v1/models/sales:order/actions/confirm_draft";
        let body = json!({ "ids": [id] });
        let send = |key: &'static str| {
            let body = &body;
            let s = &s;
            async move { keyed(s, Method::POST, ACME, path, ALICE, &[key], Some(body)).await }
        };
        let (status, h, first) = send("key-when-0001").await?;
        assert_eq!((status, replayed(&h)), (StatusCode::OK, false), "{first}");
        // Confirmed now, so `when: state = draft` refuses the repeat before its claim: it replays
        // the stored answer (ids and messages), the same as the first.
        let (status, h, again) = send("key-when-0001").await?;
        assert_eq!((status, replayed(&h)), (StatusCode::OK, true), "{again}");
        assert_eq!(again, first);
        // A new key for the same body: the refusal itself.
        let (status, h, refused) = send("key-when-0002").await?;
        assert_eq!(
            (status, replayed(&h), code(&refused)),
            (StatusCode::CONFLICT, false, "ZN-H427"),
            "{refused}"
        );
        Ok(())
    })?
}

#[test]
fn a_key_held_past_the_claim_wait_answers_409_quickly() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state.set_idempotency(Idempotency {
            claim_wait: Duration::from_millis(200),
            ..Idempotency::default()
        });
        let values = json!({ "title": "Held" });
        let (status, _, _) = create(&s, ACME, USER, "key-held-claim", &values).await?;
        assert_eq!(status, StatusCode::CREATED);
        // Another session holds the key's row for 2 s; the repeat's claim waits for it with the
        // claim's own bound (200 ms), well inside the writers' 2 s, and answers 409 to retry.
        let hold = s.owner(
            "BEGIN; SELECT 1 FROM zn_request_key WHERE key = 'key-held-claim' FOR UPDATE; \
             SELECT pg_sleep(2); COMMIT",
        );
        let repeat = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let started = std::time::Instant::now();
            let answer = create(&s, ACME, USER, "key-held-claim", &values).await;
            (answer, started.elapsed())
        };
        let (released, (answer, waited)) = tokio::join!(hold, repeat);
        released?;
        let (status, h, body) = answer?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::CONFLICT, "ZN-H472"),
            "{body}"
        );
        assert_eq!(
            h.get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()),
            Some("1")
        );
        assert!(
            waited >= Duration::from_millis(150) && waited < Duration::from_millis(1500),
            "{waited:?}"
        );
        // Released, the repeat replays.
        let (status, h, _) = create(&s, ACME, USER, "key-held-claim", &values).await?;
        assert_eq!((status, replayed(&h)), (StatusCode::CREATED, true));
        assert_eq!(titled(&s, ACME, USER, "Held").await?, 1);
        Ok(())
    })?
}

/// Bodies of a keyed create with children, fresh and replayed, are the same JSON: the children are
/// read again through the names the claim stored, also at the most a write sets whole (1,000: the
/// one-record page is never smaller, so a create's answer never continues in `more`).
#[test]
fn a_replayed_create_with_children_answers_exactly_like_the_fresh_one() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let few = json!({ "title": "Few", "notes": [{ "text": "a" }] });
        let many = json!({
            "title": "Many",
            "notes": (0..1000).map(|i| json!({ "text": format!("n{i}") })).collect::<Vec<_>>(),
        });
        for (key, values, kept) in [("key-kids-few-1", &few, 1), ("key-kids-many1", &many, 1000)] {
            let (status, h, fresh) = create(&s, ACME, USER, key, values).await?;
            assert_eq!(status, StatusCode::CREATED, "{key}: {fresh}");
            assert!(!replayed(&h));
            let listed = fresh["record"]["notes"].as_array().map(Vec::len);
            assert_eq!(listed, Some(kept), "{key}");
            assert!(
                !fresh["more"]
                    .as_object()
                    .is_some_and(|more| more.contains_key("notes")),
                "{key}: more"
            );
            let (status, h, again) = create(&s, ACME, USER, key, values).await?;
            assert_eq!(status, StatusCode::CREATED, "{key}");
            assert!(replayed(&h));
            assert_eq!(again, fresh, "the replay of {key}");
        }
        assert_eq!(titled(&s, ACME, USER, "Many").await?, 1);
        Ok(())
    })?
}

/// An order with its lines, through the spec examples: fresh and replay are equal.
#[test]
fn a_replayed_order_with_lines_answers_exactly_like_the_fresh_one() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let path = "/api/v1/models/sales:order/records";
        let lines = [("Pen", "2", "1.50"), ("Ink", "1", "4"), ("Pad", "3", "2")];
        for (key, number, lines) in [
            ("key-order-0001", "K1", &lines[..1]),
            ("key-order-0002", "K2", &lines[..]),
        ] {
            let body = json!({ "values": order(number, RICH, lines) });
            let keys = [key];
            let send = || keyed(&s, Method::POST, ACME, path, ALICE, &keys, Some(&body));
            let (status, h, fresh) = send().await?;
            assert_eq!(status, StatusCode::CREATED, "{fresh}");
            assert!(!replayed(&h));
            let (status, h, again) = send().await?;
            assert_eq!(status, StatusCode::CREATED, "{again}");
            assert!(replayed(&h));
            assert_eq!(again, fresh, "the replay of {key}");
        }
        Ok(())
    })?
}

/// What the key meter counts, per tenant and route: a claim, a replay, a key sent for another
/// request and a claim that gave up on a key in flight.
#[test]
fn the_key_meter_counts_claims_replays_mismatches_and_in_flight_refusals() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state.set_idempotency(Idempotency {
            claim_wait: Duration::from_millis(200),
            ..Idempotency::default()
        });
        assert!(
            s.state
                .key_meter()
                .snapshot()
                .iter()
                .all(|(_, st)| *st == zn_server::records::KeyStat::default())
        );
        let values = json!({ "title": "Metered" });
        let (status, _, first) = create(&s, ACME, USER, "key-meter-001", &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        let (_, h, _) = create(&s, ACME, USER, "key-meter-001", &values).await?;
        assert!(replayed(&h));
        let other = json!({ "title": "Another" });
        let (status, _, body) = create(&s, ACME, USER, "key-meter-001", &other).await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H471")
        );
        // A key held by another session: this repeat answers 409.
        let hold = s.owner(
            "BEGIN; SELECT 1 FROM zn_request_key WHERE key = 'key-meter-001' FOR UPDATE; \
             SELECT pg_sleep(2); COMMIT",
        );
        let repeat = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            create(&s, ACME, USER, "key-meter-001", &values).await
        };
        let (released, answer) = tokio::join!(hold, repeat);
        released?;
        let (status, _, body) = answer?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::CONFLICT, "ZN-H472"),
            "{body}"
        );
        // Another tenant adds to the same route; another route counts apart.
        let (status, _, _) = create(&s, BETA, USER, "key-meter-001", &values).await?;
        assert_eq!(status, StatusCode::CREATED);
        let id = first["record"]["id"].as_i64().ok_or("no id")?;
        let change = json!({ "version": first["record"]["version"], "values": { "weight": 1 } });
        let path = format!("{ITEMS}/{id}");
        let (status, _, _) = keyed(
            &s,
            Method::PATCH,
            ACME,
            &path,
            USER,
            &["key-meter-002"],
            Some(&change),
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        let counts =
            |claimed, replayed, mismatched, in_flight| (claimed, replayed, mismatched, in_flight);
        // Totals per route, every tenant together (a tenant id is never a metric label): acme's and
        // beta's creates add up.
        let got: Vec<_> = s
            .state
            .key_meter()
            .snapshot()
            .into_iter()
            .map(|(route, st)| {
                (
                    route,
                    counts(st.claimed, st.replayed, st.mismatched, st.in_flight),
                    st.claim_time > Duration::ZERO,
                )
            })
            .collect();
        let want = vec![
            ("create", counts(2, 1, 1, 1), true),
            ("update", counts(1, 0, 0, 0), true),
            ("delete", counts(0, 0, 0, 0), false),
            ("action", counts(0, 0, 0, 0), false),
        ];
        assert_eq!(got, want);
        assert_key_series(&s.state);
        Ok(())
    })?
}

/// The operator listener renders the key meter's counts, one series per route and outcome, with no
/// tenant label.
fn assert_key_series(state: &zn_server::state::AppState) {
    let text = zn_server::metrics::Metrics::new(
        zn_server::metrics::sources(state, None),
        None,
        zn_server::metrics::Limits::default(),
    )
    .render();
    let series: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("zn_idempotency_"))
        .collect();
    for want in [
        "zn_idempotency_requests_total{route=\"create\",outcome=\"claimed\"} 2",
        "zn_idempotency_requests_total{route=\"create\",outcome=\"replayed\"} 1",
        "zn_idempotency_requests_total{route=\"create\",outcome=\"mismatched\"} 1",
        "zn_idempotency_requests_total{route=\"create\",outcome=\"in_flight\"} 1",
        "zn_idempotency_requests_total{route=\"update\",outcome=\"claimed\"} 1",
        "zn_idempotency_requests_total{route=\"update\",outcome=\"replayed\"} 0",
        "zn_idempotency_requests_total{route=\"delete\",outcome=\"claimed\"} 0",
        "zn_idempotency_claim_seconds_total{route=\"delete\"} 0",
    ] {
        assert!(series.contains(&want), "{want} not in {series:?}");
    }
    // Opening the keyed transactions took time on the routes that were used, none on the others.
    let seconds = |route: &str| -> f64 {
        let head = format!("zn_idempotency_claim_seconds_total{{route=\"{route}\"}} ");
        series
            .iter()
            .find_map(|l| l.strip_prefix(head.as_str()))
            .and_then(|v| v.parse().ok())
            .unwrap_or(-1.0)
    };
    assert!(
        seconds("create") > 0.0 && seconds("update") > 0.0,
        "{series:?}"
    );
    assert!(seconds("action").abs() < f64::EPSILON, "{series:?}");
    assert_eq!(
        series
            .iter()
            .filter(|l| l.starts_with("zn_idempotency_requests_total{"))
            .count(),
        16,
        "four outcomes on each of four routes"
    );
    assert!(!series.iter().any(|l| l.contains("tenant")), "{series:?}");
}
