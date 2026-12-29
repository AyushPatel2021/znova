//! The record API end to end as `zn_app`: every field kind written and read back, search, count,
//! group, and `ref_many` links added and removed on update.
mod common;

use axum::http::StatusCode;
use common::{ACME, MANAGER, Result, Server, USER, err};
use serde_json::{Value as Json, json};
use zn_testkit::{Budget, measure};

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
                &json!({"limit": 10000, "fields": []}),
            )
            .await?;
        assert_eq!(body["records"].as_array().map(Vec::len), Some(10000));
        // A limit above the most rows one page holds is a full page and a cursor, never refused.
        for (verb, body, list) in [
            ("search", json!({"limit": 10001, "fields": []}), "records"),
            (
                "group",
                json!({"limit": 10001, "group_by": ["name"]}),
                "groups",
            ),
        ] {
            let (status, page) = fast.post(ACME, USER, "demo:tag", verb, &body).await?;
            assert_eq!(
                (status, page[list].as_array().map(Vec::len)),
                (StatusCode::OK, Some(10000)),
                "{verb}"
            );
            assert!(page["next"].is_string(), "{verb}");
        }
        let (status, body) = fast
            .post(
                ACME,
                USER,
                "demo:tag",
                "group",
                &json!({"limit": 10000, "group_by": ["name"]}),
            )
            .await?;
        assert_eq!(
            (status, body["groups"].as_array().map(Vec::len)),
            (StatusCode::OK, Some(10000))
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

/// One read answers the display names of what its references name, child rows with their fields,
/// the records whose related list was cut at the cap, and the count of a search.
#[test]
fn a_read_answers_display_names_child_rows_and_the_cut() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (unit, group, [red, _, hidden]) = basics(&s).await?;
        let values = json!({"title": "Shown", "unit": unit, "group": group, "tags": [red]});
        let id = s.create(ACME, USER, "demo:item", &values).await?;
        let tenant = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item__tags (tenant_id, source, target) VALUES ({tenant}, {id}, {hidden});
             INSERT INTO demo_note (tenant_id, item, text)
               SELECT {tenant}, {id}, 'n' || g FROM generate_series(1, 1001) AS g"
        ))
        .await?;
        // A unit displays its code and a tag its name; a group has no display, so it is listed with
        // a null name. The tag nobody may read is neither listed nor named.
        let (status, body) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["refs"],
            json!({
                "demo:unit": {unit.to_string(): "kg"},
                "demo:group": {group.to_string(): null},
                "demo:tag": {red.to_string(): "red"},
            })
        );
        assert!(!body.to_string().contains("hidden"), "{body}");
        assert_eq!(body["more"], json!({}));
        assert_eq!(body["record"]["tags"], json!([red]));
        // Child rows with the fields asked for, in the child's order, cut at the cap.
        let (status, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "read",
                &json!({"ids": [id], "fields": ["title", "notes.text", "notes.item"], "related_limit": 1000}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let notes = body["records"][0]["notes"].as_array().map_or(0, Vec::len);
        assert_eq!(notes, 1000);
        let first = &body["records"][0]["notes"][0];
        assert_eq!((&first["text"], &first["item"]), (&json!("n1"), &json!(id)));
        assert!(first["id"].is_i64() && first["version"] == 1, "{first}");
        assert!(
            body["more"]["notes"][id.to_string()].is_string(),
            "{}",
            body["more"]
        );
        // The ids alone are cut the same way.
        let (_, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "read",
                &json!({"ids": [id], "fields": ["notes"], "related_limit": 1000}),
            )
            .await?;
        assert_eq!(
            body["records"][0]["notes"].as_array().map_or(0, Vec::len),
            1000
        );
        assert!(
            body["more"]["notes"][id.to_string()].is_string(),
            "{}",
            body["more"]
        );
        // A sub-field must be a stored field of the child.
        let answer = s
            .post(
                ACME,
                USER,
                "demo:item",
                "read",
                &json!({"ids": [id], "fields": ["notes.nope"]}),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H407", Some("/fields/0"))
        );
        // A search counts in the same statement, beyond its page.
        let (status, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({"limit": 0, "count": true}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["count"], &body["capped"]),
            (&json!(1), &json!(false))
        );
        assert_eq!(body["records"], json!([]));
        Ok(())
    })?
}

/// `order` and the group lists stop at their operator settings (`ZN_ORDER_TERMS`,
/// `ZN_GROUP_TERMS`): the setting passes, one more is `400 ZN-H412` at the list, never cut. A
/// repeated field and the terms after `id` are left out of the order, and its pages still walk every
/// record once.
#[test]
fn order_and_group_terms_stop_at_their_settings() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // Before the first request: the settings are read once.
        s.state.set_reads(zn_server::records::Reads {
            order_terms: 4,
            group_terms: 2,
            ..zn_server::records::Reads::default()
        });
        assert_eq!(s.state.reads().order_terms, 4);
        for (title, weight) in [("b", 3), ("a", 5), ("c", 5), ("d", 1)] {
            s.create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": title, "weight": weight}),
            )
            .await?;
        }
        let code = |b: &Json| b["code"].as_str().map(str::to_owned);
        let term = |f: &str, desc: bool| json!({"field": f, "desc": desc});
        // Four terms pass, with a repeat and a term after id; the pages walk weight desc, title.
        let order = json!([
            term("weight", true),
            term("title", false),
            term("weight", false),
            term("id", false)
        ]);
        let mut seen = Vec::new();
        let mut after = Json::Null;
        loop {
            let (status, page) = s
                .post(
                    ACME,
                    USER,
                    "demo:item",
                    "search",
                    &json!({
                        "order": order, "fields": ["title"], "limit": 1, "after": after
                    }),
                )
                .await?;
            assert_eq!(status, StatusCode::OK, "{page}");
            for r in page["records"].as_array().into_iter().flatten() {
                seen.push(r["title"].as_str().unwrap_or_default().to_owned());
            }
            if page["next"].is_null() {
                break;
            }
            after = page["next"].clone();
        }
        assert_eq!(seen, ["a", "c", "b", "d"]);
        let five = json!([
            term("weight", true),
            term("id", false),
            term("title", false),
            term("title", true),
            term("weight", false)
        ]);
        let (status, body) = s
            .post(ACME, USER, "demo:item", "search", &json!({"order": five}))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(code(&body).as_deref(), Some("ZN-H412"));
        assert_eq!(body["pointer"], json!("/order"));
        // Two group keys and two measures pass; a third of either is refused at its list.
        let count = json!({"agg": "count"});
        let (status, body) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "group",
                &json!({
                    "group_by": ["weight", "title"], "measures": [count, count]
                }),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["groups"].as_array().map(Vec::len), Some(4));
        for (key, b) in [
            (
                "/group_by",
                json!({"group_by": ["weight", "title", "state"]}),
            ),
            (
                "/measures",
                json!({"group_by": ["weight"], "measures": [count, count, count]}),
            ),
        ] {
            let (status, body) = s.post(ACME, USER, "demo:item", "group", &b).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(code(&body).as_deref(), Some("ZN-H412"), "{key}");
            assert_eq!(body["pointer"], json!(key));
        }
        Ok(())
    })?
}

/// The three routes that take a caller filter (`search`, `count`, `group`) with `body`'s filter.
async fn each_filter_route(s: &Server, filter: &Json) -> Result<Vec<(StatusCode, Json)>> {
    let mut out = Vec::new();
    for (route, body) in [
        ("search", json!({"filter": filter, "fields": ["title"]})),
        ("count", json!({"filter": filter, "exact": true})),
        (
            "group",
            json!({"filter": filter, "group_by": ["state"], "measures": [{"agg": "count"}]}),
        ),
    ] {
        out.push(s.post(ACME, USER, "demo:item", route, &body).await?);
    }
    Ok(out)
}

/// A caller filter stops at the operator's `ZN_FILTER_*` settings on every route that takes one,
/// through the request's caller (not a hand-built context): the setting passes, one more node is
/// `400 ZN-F214`, one more value in a list or in all lists is `400 ZN-F215`.
#[test]
fn caller_filters_stop_at_the_operators_settings_on_every_route() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state.set_reads(zn_server::records::Reads {
            filter: zn_engine::compile::FilterLimits {
                nodes: 3,
                list_values: 2,
                values: 3,
            },
            ..zn_server::records::Reads::default()
        });
        assert_eq!(s.state.reads().filter.nodes, 3);
        s.create(ACME, USER, "demo:item", &json!({"title": "a", "weight": 1}))
            .await?;
        let eq = |w: i64| json!(["weight", "=", w]);
        let fine = [
            json!({"or": [eq(1), eq(2)]}),
            json!(["weight", "in", [1, 2]]),
            json!({"or": [["weight", "in", [1, 2]], ["weight", "in", [3]]]}),
        ];
        for filter in &fine {
            for (status, body) in each_filter_route(&s, filter).await? {
                assert_eq!(status, StatusCode::OK, "{filter}: {body}");
            }
        }
        let refused = [
            (json!({"or": [eq(1), eq(2), eq(3)]}), "ZN-F214"),
            (json!(["weight", "in", [1, 2, 3]]), "ZN-F215"),
            (
                json!({"or": [["weight", "in", [1, 2]], ["weight", "in", [3, 4]]]}),
                "ZN-F215",
            ),
        ];
        for (filter, want) in &refused {
            for (status, body) in each_filter_route(&s, filter).await? {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{filter}: {body}");
                assert_eq!(body["code"], json!(want), "{filter}: {body}");
            }
        }
        Ok(())
    })?
}

/// The largest settings an operator may give (`MAX_FILTER_NODES_SETTING`,
/// `MAX_FILTER_VALUES_SETTING`) run on every route: one filter with every node a bound comparison
/// and every value in one list stays inside the wire protocol's 65,535 parameters, so none answers
/// a 500.
#[test]
fn the_largest_filter_settings_run_on_every_route() -> Result {
    use zn_engine::compile::{MAX_FILTER_NODES_SETTING, MAX_FILTER_VALUES_SETTING};
    zn_sql::block_on(async {
        let mut s = Server::new().await?;
        // A filter this large is 480 KB of JSON: inside the server's default `ZN_BODY_LIMIT_BYTES`
        // (1 MiB), but over the test router's own 64 KiB, so the router is built again with more.
        s.app = zn_server::app(
            s.state.clone(),
            std::time::Duration::from_secs(30),
            4 << 20,
            |r| r.layer(axum::middleware::from_fn(common::test_principal)),
        );
        s.state.set_reads(zn_server::records::Reads {
            filter: zn_engine::compile::FilterLimits {
                nodes: MAX_FILTER_NODES_SETTING,
                list_values: MAX_FILTER_VALUES_SETTING,
                values: MAX_FILTER_VALUES_SETTING,
            },
            ..zn_server::records::Reads::default()
        });
        for (title, weight) in [("a", 1), ("b", 2)] {
            s.create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": title, "weight": weight}),
            )
            .await?;
        }
        // One `and` group, one list of every value and the rest single comparisons, all distinct
        // so nothing folds; every one is true for both records.
        let base = 1_000_000_i64;
        let values: Vec<i64> = (0..i64::try_from(MAX_FILTER_VALUES_SETTING)?)
            .map(|i| base + i)
            .collect();
        let mut terms = vec![json!(["weight", "not_in", values])];
        let leaves = MAX_FILTER_NODES_SETTING - 2;
        terms.extend((0..i64::try_from(leaves)?).map(|i| json!(["weight", "!=", 2 * base + i])));
        let filter = json!({"and": terms});
        let answers = each_filter_route(&s, &filter).await?;
        let [(search, records), (count, counted), (group, groups)] = answers.as_slice() else {
            return Err("three answers".into());
        };
        assert_eq!(*search, StatusCode::OK, "{}", records["code"]);
        assert_eq!(records["records"].as_array().map(Vec::len), Some(2));
        assert_eq!(*count, StatusCode::OK, "{}", counted["code"]);
        assert_eq!(counted["count"], json!(2));
        assert_eq!(*group, StatusCode::OK, "{}", groups["code"]);
        Ok(())
    })?
}

/// A money field is stored at its currency's decimals beside its required currency (zeros past them
/// dropped, docs/decisions.md 7.20 part 4), and the currency model's `decimals` takes its default
/// when a create leaves it out.
#[test]
fn money_is_written_and_read_back_in_its_currency() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (unit, _, _) = basics(&s).await?;
        let (status, body) = s.get(ACME, USER, "demo:unit", unit).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["decimals"], json!(2), "{body}");
        let values = json!({"unit": unit, "amount": "1234567.8900"});
        let id = s.create(ACME, USER, "demo:price", &values).await?;
        let (status, body) = s.get(ACME, USER, "demo:price", id).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["unit"], json!(unit), "{body}");
        assert_eq!(body["record"]["amount"], json!("1234567.89"), "{body}");
        Ok(())
    })?
}

// ── a date's midnight in the caller's own zone, each date in its offset (#810) ──

/// The titles of the items whose `seen_at` matches `filter`, searched by a user in `zone`, in
/// `seen_at` order.
async fn seen_in(s: &Server, zone: &str, filter: &Json) -> Result<Vec<String>> {
    let user = format!("{USER};{zone}");
    let body = json!({"filter": filter, "fields": ["title"], "order": [{"field": "seen_at"}]});
    let (status, body) = s.post(ACME, &user, "demo:item", "search", &body).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(body["records"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["title"].as_str().map(str::to_owned))
        .collect())
}

#[test]
fn a_day_filter_on_a_datetime_is_the_day_in_the_callers_zone() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // Each instant once, titled by its letter: the starts and last seconds of 1 July in
        // Sydney (B, G), Kolkata (D, I) and Berlin (F, K), and around Havana's repeated hour (M,
        // N) and Santiago's gap (O, P).
        let stored = [
            ("A", "2026-06-30T13:59:59Z"),
            ("B", "2026-06-30T14:00:00Z"),
            ("C", "2026-06-30T18:29:59Z"),
            ("D", "2026-06-30T18:30:00Z"),
            ("E", "2026-06-30T21:59:59Z"),
            ("F", "2026-06-30T22:00:00Z"),
            ("G", "2026-07-01T13:59:59Z"),
            ("H", "2026-07-01T14:00:00Z"),
            ("I", "2026-07-01T18:29:59Z"),
            ("J", "2026-07-01T18:30:00Z"),
            ("K", "2026-07-01T21:59:59Z"),
            ("L", "2026-07-01T22:00:00Z"),
            ("M", "2024-11-03T04:30:00Z"),
            ("N", "2024-11-03T05:00:00Z"),
            ("O", "2024-09-08T03:59:59Z"),
            ("P", "2024-09-08T04:00:00Z"),
        ];
        for (title, at) in stored {
            s.create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": title, "seen_at": at}),
            )
            .await?;
        }
        let july = json!(["seen_at", "=", "2026-07-01"]);
        // A CET user, whose offset today may be +01:00: 1 July is +02:00, 22:00Z to 22:00Z.
        assert_eq!(
            seen_in(&s, "Europe/Berlin", &july).await?,
            ["F", "G", "H", "I", "J", "K"]
        );
        assert_eq!(
            seen_in(&s, "Australia/Sydney", &july).await?,
            ["B", "C", "D", "E", "F", "G"]
        );
        assert_eq!(
            seen_in(&s, "Asia/Kolkata", &july).await?,
            ["D", "E", "F", "G", "H", "I"]
        );
        // A zone the zone table does not know is UTC.
        assert_eq!(
            seen_in(&s, "Mars/Olympus", &july).await?,
            ["G", "H", "I", "J", "K", "L"]
        );
        // Havana's midnight of 3 November 2024 is the later 00:00 (05:00Z): 04:30Z is 2 November.
        let havana = |day: &str| json!(["seen_at", "=", day]);
        assert_eq!(
            seen_in(&s, "America/Havana", &havana("2024-11-02")).await?,
            ["M"]
        );
        assert_eq!(
            seen_in(&s, "America/Havana", &havana("2024-11-03")).await?,
            ["N"]
        );
        // Santiago's 8 September 2024 starts at the offset before the gap (04:00Z).
        assert_eq!(
            seen_in(&s, "America/Santiago", &havana("2024-09-07")).await?,
            ["O"]
        );
        assert_eq!(
            seen_in(&s, "America/Santiago", &havana("2024-09-08")).await?,
            ["P"]
        );
        // The other operators take the same midnights: before 1 July in Berlin ends at F.
        let before = seen_in(&s, "Europe/Berlin", &json!(["seen_at", "<", "2026-07-01"])).await?;
        assert_eq!(before.last().map(String::as_str), Some("E"), "{before:?}");
        Ok(())
    })?
}

// ── values Postgres would refuse never reach it, and a read it refuses is a 400 | #844 ──

/// Every read route that takes a caller filter, with `filter`: search, the capped and the exact
/// count, group, and group with its records.
async fn every_read_route(
    s: &Server,
    filter: &Json,
) -> Result<Vec<(&'static str, (StatusCode, Json))>> {
    let mut out = Vec::new();
    for (name, route, body) in [
        (
            "search",
            "search",
            json!({"filter": filter, "fields": ["title"]}),
        ),
        ("count", "count", json!({"filter": filter})),
        (
            "exact count",
            "count",
            json!({"filter": filter, "exact": true}),
        ),
        (
            "group",
            "group",
            json!({"filter": filter, "group_by": ["state"], "measures": [{"agg": "count"}]}),
        ),
        (
            "grouped",
            "group",
            json!({"filter": filter, "group_by": ["state"],
                   "records": {"fields": ["title"], "limit": 2}}),
        ),
    ] {
        out.push((name, s.post(ACME, USER, "demo:item", route, &body).await?));
    }
    Ok(out)
}

/// `n` digits after the point, every one counted. (The integer digits' bound, 131,072, is past
/// the test server's 64 KiB body; the engine's unit tests hold its edges.)
fn fraction_digits(n: usize) -> String {
    format!("0.{}", "1".repeat(n))
}

#[test]
fn a_refused_filter_value_is_400_on_every_filter_route() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.create(
            ACME,
            USER,
            "demo:item",
            &json!({"title": "a", "ratio": "1.50"}),
        )
        .await?;
        let nul = "zq\u{0}canary";
        let cases = [
            (json!(["title", "=", nul]), "/filter/2"),
            (json!(["title", "in", ["a", nul]]), "/filter/2/1"),
            (json!(["title", "contains", nul]), "/filter/2"),
            (json!(["state", "=", nul]), "/filter/2"),
            (json!(["ratio", "=", fraction_digits(16_384)]), "/filter/2"),
            (
                json!(["seen_at", "<", "2026-01-31T09:30:00+16:00"]),
                "/filter/2",
            ),
            (
                json!(["seen_at", "in", ["2026-01-31", "2026-01-31T09:30:00-16:00"]]),
                "/filter/2/1",
            ),
        ];
        for (filter, pointer) in &cases {
            for (route, answer) in every_read_route(&s, filter).await? {
                assert_eq!(
                    err(&answer),
                    (StatusCode::BAD_REQUEST, "ZN-F204", Some(*pointer)),
                    "{route} {}: {}",
                    filter[1],
                    answer.1
                );
                assert!(!answer.1.to_string().contains("canary"), "{}", answer.1);
            }
        }
        Ok(())
    })?
}

#[test]
fn the_numeric_limits_themselves_filter() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.create(
            ACME,
            USER,
            "demo:item",
            &json!({"title": "a", "ratio": "1.50"}),
        )
        .await?;
        for filter in [
            json!(["ratio", "<", fraction_digits(16_383)]),
            json!(["seen_at", "<", "2026-01-31T09:30:00+15:59"]),
        ] {
            for (route, (status, body)) in every_read_route(&s, &filter).await? {
                assert_eq!(status, StatusCode::OK, "{route}: {body}");
            }
        }
        Ok(())
    })?
}

/// base64url without padding, as the server writes cursors.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
        }
    }
    out
}

/// The bytes of base64url `text` without padding.
fn unbase64url(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut bits, mut held, mut out) = (0u32, 0, Vec::new());
    for c in text.bytes() {
        let six = u32::try_from(ALPHABET.iter().position(|&a| a == c)?).ok()?;
        bits = (bits << 6) | six;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push(u8::try_from((bits >> held) & 0xff).ok()?);
            bits &= (1 << held) - 1;
        }
    }
    Some(out)
}

/// `cursor` with its first key replaced by `key`.
fn with_first_key(cursor: &str, key: &str) -> Result<String> {
    let mut body: Json = serde_json::from_slice(&unbase64url(cursor).ok_or("not a cursor")?)?;
    body["k"][0] = json!(key);
    Ok(base64url(body.to_string().as_bytes()))
}

#[test]
fn a_hand_made_cursor_value_is_refused() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        for (title, ratio, seen) in [
            ("a", "1.50", "2026-01-01T00:00:00Z"),
            ("b", "2.50", "2026-01-02T00:00:00Z"),
        ] {
            s.create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": title, "ratio": ratio, "seen_at": seen}),
            )
            .await?;
        }
        let over = fraction_digits(16_384);
        for (field, key) in [
            ("ratio", over.as_str()),
            ("seen_at", "2026-01-31T09:30:00+16:00"),
        ] {
            // Search: a real `next`, its key swapped.
            let page = json!({"fields": ["title"], "order": [{"field": field}], "limit": 1});
            let (status, first) = s.post(ACME, USER, "demo:item", "search", &page).await?;
            assert_eq!(status, StatusCode::OK, "{first}");
            let next = first["next"].as_str().ok_or("no next")?;
            let mut asked = page.clone();
            asked["after"] = json!(with_first_key(next, key)?);
            let answer = s.post(ACME, USER, "demo:item", "search", &asked).await?;
            assert_eq!(
                err(&answer),
                (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after")),
                "search {field}: {}",
                answer.1
            );
            // Group: the same, over groups keyed by the field.
            let groups = json!({"group_by": [field], "measures": [{"agg": "count"}], "limit": 1});
            let (status, first) = s.post(ACME, USER, "demo:item", "group", &groups).await?;
            assert_eq!(status, StatusCode::OK, "{first}");
            let next = first["next"].as_str().ok_or("no group next")?;
            let mut asked = groups.clone();
            asked["after"] = json!(with_first_key(next, key)?);
            let answer = s.post(ACME, USER, "demo:item", "group", &asked).await?;
            assert_eq!(
                err(&answer),
                (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after")),
                "group {field}: {}",
                answer.1
            );
        }
        Ok(())
    })?
}

#[test]
fn a_read_the_database_refuses_is_400_on_every_read_route() -> Result {
    zn_sql::block_on(async {
        // Each server has a database of its own, so the policy below reaches no other test.
        let s = Server::new().await?;
        let id = s
            .create(ACME, USER, "demo:item", &json!({"title": "a"}))
            .await?;
        s.create(ACME, USER, "demo:note", &json!({"item": id, "text": "n"}))
            .await?;
        // Every row read now divides by zero (22012).
        s.owner(
            "CREATE POLICY zn_boom ON demo_item AS RESTRICTIVE FOR SELECT \
             USING (1 / (id - id) = 1)",
        )
        .await?;
        let mut answers = every_read_route(&s, &json!(["title", "=", "a"])).await?;
        let path = format!("/api/v1/models/demo:item/records/{id}");
        answers.push(("get", s.get(ACME, USER, "demo:item", id).await?));
        answers.push((
            "read",
            s.post(
                ACME,
                USER,
                "demo:item",
                "read",
                &json!({"ids": [id], "fields": ["title"]}),
            )
            .await?,
        ));
        let related = format!("{path}/related/notes");
        answers.push((
            "related",
            s.call(
                axum::http::Method::POST,
                ACME,
                &related,
                Some(USER),
                Some(&json!({})),
            )
            .await?,
        ));
        for (route, answer) in &answers {
            assert_eq!(
                err(answer),
                (StatusCode::BAD_REQUEST, "ZN-F204", None),
                "{route}: {}",
                answer.1
            );
        }
        // A write's read-back keeps the server's mapping: only a row titled "boom" read outside a
        // writing transaction divides by zero, so the write itself passes (its transaction has an
        // id) and the read after it, its own statement, is what the database refuses.
        s.owner(
            "DROP POLICY zn_boom ON demo_item; \
             CREATE POLICY zn_boom ON demo_item AS RESTRICTIVE FOR SELECT \
             USING (title IS DISTINCT FROM 'boom' \
             OR pg_current_xact_id_if_assigned() IS NOT NULL OR 1 / (id - id) = 1)",
        )
        .await?;
        let written = s
            .patch(
                ACME,
                USER,
                "demo:item",
                id,
                &json!({"version": 1, "values": {"title": "boom"}}),
            )
            .await?;
        assert_eq!(
            err(&written),
            (StatusCode::INTERNAL_SERVER_ERROR, "ZN-H499", None),
            "{}",
            written.1
        );
        // The write committed: the refusal came from the read after it.
        s.owner("DROP POLICY zn_boom ON demo_item").await?;
        let (status, body) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(
            (status, &body["record"]["title"], &body["record"]["version"]),
            (StatusCode::OK, &json!("boom"), &json!(2))
        );
        Ok(())
    })?
}

#[test]
fn a_hand_made_read_or_related_cursor_key_is_refused() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        for title in ["a", "b"] {
            s.create(ACME, USER, "demo:item", &json!({"title": title}))
                .await?;
        }
        // A read and a related list page in a fixed order: demo:item's (title, id) and the notes'
        // (id). A cursor of any other order is refused before its keys are read, so neither can
        // carry a decimal or an instant key; each is proven with a key of its own kinds that the
        // database would refuse (a NUL text, 22021) or that is out of its column's range.
        let (status, first) = s
            .post(ACME, USER, "demo:item", "search", &json!({"limit": 1}))
            .await?;
        assert_eq!(status, StatusCode::OK, "{first}");
        let next = first["next"].as_str().ok_or("no search next")?;
        let id = first["records"][0]["id"].as_i64().ok_or("no id")?;
        // The real cursor reads; only the swapped key is refused.
        let whole = json!({"ids": [id], "after": next});
        let (status, page) = s.post(ACME, USER, "demo:item", "read", &whole).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let swapped = json!({"ids": [id], "after": with_first_key(next, "a\u{0}")?});
        let answer = s.post(ACME, USER, "demo:item", "read", &swapped).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after")),
            "read: {}",
            answer.1
        );
        for text in ["one", "two"] {
            s.create(ACME, USER, "demo:note", &json!({"item": id, "text": text}))
                .await?;
        }
        let related = format!("/api/v1/models/demo:item/records/{id}/related/notes");
        let (status, first) = s
            .call(
                axum::http::Method::POST,
                ACME,
                &related,
                Some(USER),
                Some(&json!({"limit": 1})),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{first}");
        let next = first["next"].as_str().ok_or("no related next")?;
        let (status, page) = s
            .call(
                axum::http::Method::POST,
                ACME,
                &related,
                Some(USER),
                Some(&json!({"limit": 1, "after": next})),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let mut body: Json = serde_json::from_slice(&unbase64url(next).ok_or("not a cursor")?)?;
        body["k"][0] = json!(u64::MAX);
        let asked = json!({"limit": 1, "after": base64url(body.to_string().as_bytes())});
        let answer = s
            .call(
                axum::http::Method::POST,
                ACME,
                &related,
                Some(USER),
                Some(&asked),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after")),
            "related: {}",
            answer.1
        );
        Ok(())
    })?
}

/// An instant whose UTC time leaves the years 1 to 9999 is refused as the field's value (`422`,
/// its pointer) before anything is sent, at each edge; the instant at the edge itself is stored
/// and reads back in UTC.
#[test]
fn an_instant_outside_the_utc_years_1_to_9999_is_refused_before_anything_is_sent() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        for (edge, utc) in [
            ("0001-01-01T15:59:00+15:59", "0001-01-01T00:00:00Z"),
            (
                "9999-12-31T08:00:59.999999-15:59",
                "9999-12-31T23:59:59.999999Z",
            ),
        ] {
            let id = s
                .create(
                    ACME,
                    USER,
                    "demo:item",
                    &json!({"title": "edge", "seen_at": edge}),
                )
                .await?;
            let (status, body) = s.get(ACME, USER, "demo:item", id).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["record"]["seen_at"], json!(utc), "{body}");
        }
        for past in [
            "0001-01-01T00:00:00+15:59",
            "0001-01-01T15:58:59.999999+15:59",
            "9999-12-31T23:59:59-15:59",
            "9999-12-31T08:01:00-15:59",
            "9999-12-31T23:59:59.9999999Z",
        ] {
            let body = json!({"values": {"title": "past", "seen_at": past}});
            let (answer, sent) = measure(s.post(ACME, USER, "demo:item", "records", &body)).await;
            let answer = answer?;
            assert_eq!(
                err(&answer),
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "ZN-H409",
                    Some("/values/seen_at")
                ),
                "{past}: {}",
                answer.1
            );
            Budget {
                statements: 0,
                round_trips: 0,
            }
            .check(past, sent)?;
        }
        Ok(())
    })?
}

// ── the window filter from a caller | docs/decisions.md 4.2 part 3, #603 PR 0 ──

/// Until PR 1 compiles it, a caller's window answers `400 ZN-F217` at its pointer on every route
/// that takes a filter, whatever field it names; a model the caller cannot read still answers as
/// missing (`ZN-H405`), so the window never tells an unreadable model from a readable one.
#[test]
fn a_callers_window_is_f217_on_every_filter_route_and_an_unreadable_model_is_missing() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let span = |start: &str| json!({"window": {"start": start, "from": "2026-01-01", "to": "2026-02-01"}});
        for (filter, pointer) in [
            (span("due"), "/filter/window"),
            (span("nothing"), "/filter/window"),
            (
                json!({"and": [["weight", "=", 1], span("due")]}),
                "/filter/and/1/window",
            ),
        ] {
            for (status, body) in each_filter_route(&s, &filter).await? {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{filter}: {body}");
                assert_eq!(body["code"], json!("ZN-F217"), "{filter}: {body}");
                assert_eq!(body["pointer"], json!(pointer), "{filter}: {body}");
            }
        }
        for model in ["demo:vault", "demo:nothing"] {
            let answer = s
                .post(ACME, USER, model, "search", &json!({"filter": span("due")}))
                .await?;
            assert_eq!(
                err(&answer),
                (StatusCode::NOT_FOUND, "ZN-H405", None),
                "{model}"
            );
        }
        Ok(())
    })?
}
