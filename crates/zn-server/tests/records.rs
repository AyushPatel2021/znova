//! The record API end to end as `zn_app`: every field kind written and read back, search, count,
//! group, and `ref_many` links added and removed on update.
mod common;

use axum::http::StatusCode;
use common::{ACME, MANAGER, Result, Server, USER, err};
use serde_json::{Value as Json, json};

/// A unit, a group and three tags (one named `hidden`, which nobody may read), as the manager.
async fn basics(s: &Server) -> Result<(i64, i64, [i64; 3])> {
    let unit = s
        .create(ACME, USER, "demo:unit", &json!({"code": "kg"}))
        .await?;
    let group = s
        .create(ACME, USER, "demo:group", &json!({"name": "First"}))
        .await?;
    let mut tags = [0; 3];
    for (slot, name) in tags.iter_mut().zip(["red", "blue", "hidden"]) {
        *slot = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": name}))
            .await?;
    }
    Ok((unit, group, tags))
}

#[test]
fn every_kind_is_written_and_read_back() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (unit, group, [red, blue, _]) = basics(&s).await?;
        let values = json!({
            "title": "Crate", "body": "Long text ' with \\ quotes", "email": "a@b.example",
            "enabled": false, "weight": 12, "ratio": "-123.45", "unit": unit, "amount": "1234567.8900",
            "due": "2026-02-28", "seen_at": "2026-01-31T09:30:00.5+01:00", "state": "ready",
            "data": {"nested": [1, "two", null]}, "group": group, "tags": [blue, red, blue],
            "token": "fixture-opaque-value"
        });
        let id = s.create(ACME, USER, "demo:item", &values).await?;
        let (status, body) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let r = &body["record"];
        let expected = json!({
            "id": id, "version": 1, "created_by": 7, "updated_by": 7,
            "title": "Crate", "body": "Long text ' with \\ quotes", "email": "a@b.example",
            "enabled": false, "weight": 12, "ratio": "-123.45", "unit": unit, "amount": "1234567.8900",
            "due": "2026-02-28", "seen_at": "2026-01-31T08:30:00.5Z", "state": "ready",
            "data": {"nested": [1, "two", null]}, "attachment": null, "group": group,
            "total": 121, "code": null
        });
        for (k, v) in expected.as_object().into_iter().flatten() {
            assert_eq!(&r[k], v, "{k} in {r}");
        }
        let mut tags: Vec<i64> = r["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Json::as_i64)
            .collect();
        tags.sort_unstable();
        assert_eq!(tags, {
            let mut t = vec![red, blue];
            t.sort_unstable();
            t
        });
        assert!(r.get("token").is_none(), "secrets are never read: {r}");
        assert!(r.get("score").is_none() && r.get("notes").is_none(), "{r}");
        assert!(r["created_at"].as_str().is_some_and(|t| t.ends_with('Z')));
        // Defaults apply when values are left out; children come on request.
        let plain = s
            .create(ACME, USER, "demo:item", &json!({"title": "Plain"}))
            .await?;
        let note = s
            .create(
                ACME,
                USER,
                "demo:note",
                &json!({"item": plain, "text": "hi"}),
            )
            .await?;
        let (_, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "read",
                &json!({"ids": [plain, 999], "fields": ["title", "notes", "enabled"]}),
            )
            .await?;
        assert_eq!(
            body["records"],
            json!([{"id": plain, "version": 1, "created_at": body["records"][0]["created_at"],
                    "updated_at": body["records"][0]["updated_at"], "created_by": 7, "updated_by": 7,
                    "title": "Plain", "enabled": true, "notes": [note]}])
        );
        Ok(())
    })?
}

#[test]
fn search_count_and_group_follow_filters_and_order() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        for (title, weight, state) in [
            ("b", 3, "draft"),
            ("a", 5, "ready"),
            ("c", 5, "draft"),
            ("d", 1, "locked"),
        ] {
            s.create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": title, "weight": weight, "state": state}),
            )
            .await?;
        }
        // Default order is the model's (title), then id.
        let (status, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({"fields": ["title"]}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let titles = |b: &Json| -> Vec<String> {
            b["records"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["title"].as_str().map(str::to_owned))
                .collect()
        };
        assert_eq!(titles(&body), ["a", "b", "c", "d"]);
        let (_, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({
                    "filter": {"and": [["weight", ">=", 3], ["state", "!=", "ready"]]},
                    "order": [{"field": "weight", "desc": true}, {"field": "title"}],
                    "fields": ["title"], "limit": 1, "offset": 1
                }),
            )
            .await?;
        assert_eq!(titles(&body), ["b"]);
        let (_, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "count",
                &json!({"filter": ["weight", "=", 5]}),
            )
            .await?;
        assert_eq!(body, json!({"count": 2, "capped": false}));
        let (_, body) = s
            .post(ACME, USER, "demo:item", "count", &json!({"exact": true}))
            .await?;
        assert_eq!(body, json!({"count": 4, "capped": false}));
        let (status, body) = s
            .post(ACME, USER, "demo:item", "group", &json!({
                "group_by": ["state"],
                "measures": [{"agg": "count"}, {"agg": "sum", "field": "weight"}, {"agg": "max", "field": "weight"}]
            }))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["groups"],
            json!([{"key": ["draft"], "values": [2, "8", 5]},
                   {"key": ["locked"], "values": [1, "1", 1]},
                   {"key": ["ready"], "values": [1, "5", 5]}])
        );
        let (_, body) = s
            .post(ACME, USER, "demo:item", "group", &json!({"group_by": []}))
            .await?;
        assert_eq!(body["groups"], json!([{"key": [], "values": [4]}]));
        Ok(())
    })?
}

#[test]
fn ref_many_links_are_added_and_removed_on_update() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_, _, [red, blue, hidden]) = basics(&s).await?;
        let id = s
            .create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": "Tagged", "tags": [red]}),
            )
            .await?;
        let (status, body) = s
            .patch(
                ACME,
                USER,
                "demo:item",
                id,
                &json!({"version": 1, "values": {"tags": [blue, red], "weight": 2}}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["version"], 2);
        assert_eq!(body["record"]["weight"], 2);
        assert_eq!(
            sorted_ids(&body["record"]["tags"]),
            sorted_ids(&json!([red, blue]))
        );
        let (status, body) = s
            .patch(
                ACME,
                USER,
                "demo:item",
                id,
                &json!({"version": 2, "values": {"tags": [blue]}}),
            )
            .await?;
        assert_eq!(
            (status, &body["record"]["tags"]),
            (StatusCode::OK, &json!([blue]))
        );
        let (status, body) = s
            .patch(
                ACME,
                USER,
                "demo:item",
                id,
                &json!({"version": 3, "values": {"tags": null}}),
            )
            .await?;
        assert_eq!(
            (status, &body["record"]["tags"]),
            (StatusCode::OK, &json!([]))
        );
        // A tag nobody may read can neither be linked nor probed.
        let answer = s
            .patch(
                ACME,
                USER,
                "demo:item",
                id,
                &json!({"version": 4, "values": {"tags": [red, hidden]}}),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H411",
                Some("/values/tags/1")
            )
        );
        // Links written behind the API to an unreadable tag are cut from reads.
        let tenant = s.acme.0;
        s.owner(&format!("INSERT INTO demo_item__tags (tenant_id, source, target) VALUES ({tenant}, {id}, {hidden})")).await?;
        let (_, body) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(body["record"]["tags"], json!([]));
        assert_eq!(body["record"]["version"], 4);
        // Setting the visible tags leaves the link the caller cannot see in place.
        let (status, body) = s
            .patch(
                ACME,
                USER,
                "demo:item",
                id,
                &json!({"version": 4, "values": {"tags": [blue]}}),
            )
            .await?;
        assert_eq!(
            (status, &body["record"]["tags"]),
            (StatusCode::OK, &json!([blue]))
        );
        s.owner(&format!(
            "DO $$ BEGIN IF (SELECT count(*) FROM demo_item__tags WHERE source = {id}) <> 2 \
             OR NOT EXISTS (SELECT 1 FROM demo_item__tags WHERE source = {id} AND target = {hidden}) \
             THEN RAISE EXCEPTION 'the hidden link was removed'; END IF; END $$"
        ))
        .await?;
        Ok(())
    })?
}

#[test]
fn counts_stop_at_the_cap_unless_exact_and_slow_requests_time_out() -> Result {
    zn_sql::block_on(async {
        let s = Server::with_deadline(std::time::Duration::from_nanos(1)).await?;
        let fast = Server::new().await?;
        for server in [&s, &fast] {
            let tenant = server.acme.0;
            server
                .owner(&format!("INSERT INTO demo_tag (tenant_id, name) SELECT {tenant}, 't' || g FROM generate_series(1, 10001) g"))
                .await?;
        }
        let (_, body) = fast
            .post(ACME, USER, "demo:tag", "count", &json!({}))
            .await?;
        assert_eq!(body, json!({"count": 10000, "capped": true}));
        let (_, body) = fast
            .post(ACME, USER, "demo:tag", "count", &json!({"exact": true}))
            .await?;
        assert_eq!(body, json!({"count": 10001, "capped": false}));
        let (_, body) = fast
            .post(
                ACME,
                USER,
                "demo:tag",
                "search",
                &json!({"limit": 50000, "fields": []}),
            )
            .await?;
        assert_eq!(
            body["records"].as_array().map(Vec::len),
            Some(10000),
            "limits are clamped"
        );
        let answer = s
            .post(ACME, USER, "demo:tag", "search", &json!({"limit": 10000}))
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H419", None)
        );
        Ok(())
    })?
}

/// The ids of a JSON list, sorted.
fn sorted_ids(list: &Json) -> Vec<i64> {
    let mut ids: Vec<i64> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Json::as_i64)
        .collect();
    ids.sort_unstable();
    ids
}

#[test]
fn a_repeated_id_keeps_the_pointer_on_the_entry_as_sent() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_, _, [red, _, hidden]) = basics(&s).await?;
        let values = json!({"title": "Tagged", "tags": [red, red, hidden]});
        let answer = s
            .post(
                ACME,
                USER,
                "demo:item",
                "records",
                &json!({ "values": values }),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H411",
                Some("/values/tags/2")
            )
        );
        Ok(())
    })?
}

#[test]
fn a_delete_the_database_carries_on_recomputes_what_read_it() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_, group, _) = basics(&s).await?;
        let id = s
            .create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": "Grouped", "weight": 2, "group": group}),
            )
            .await?;
        let (_, body) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(body["record"]["total"], json!(21));
        // Deleting the group empties the item's `set_null` reference behind the API's back.
        let (status, _) = s.delete(ACME, USER, "demo:group", group).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(
            (&body["record"]["group"], &body["record"]["total"]),
            (&Json::Null, &json!(20))
        );
        Ok(())
    })?
}
