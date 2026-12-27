//! The grouped records read through the API (docs/decisions.md 4.2 part 3, #602), against Postgres
//! 18 as `zn_app`: `POST /models/{model}/group` with `records` answers each group's exact count,
//! its measures and its first records in one statement.
//!
//! 1. A group of 57 listed 20 at a time: its records are search's first page byte for byte, its
//!    `next` is search's own cursor, and two searches continue it to all 57 in order, none twice;
//!    a rule hiding rows keeps them out of the count, the sums and the records.
//! 2. No match: no groups, no `next`.
//! 3. A `ref` key: named in `refs`; the null group comes last and continues with the not-set
//!    condition.
//! 4. The answer's cells and bytes cut the page, never silently: fewer records a group with each
//!    group's `next`, fewer groups with the page's `next`, one group alone too wide `422 ZN-H450`;
//!    a small byte budget ends the page at a whole group.
//! 5. Refusals at their pointers: a related list (`ZN-H407`), a bucket term (`ZN-H402`), a bad
//!    `records` part, cursors of garbage, over the bound or of the other kind (`ZN-H457`); an
//!    unreadable model answers exactly like a missing one; held and suspended tenants are refused.
//! 6. A key on a required field trusts a fresh relaxed-column view (one `=` branch) and reads the
//!    null group once an install run relaxed it.
mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use axum::http::StatusCode;
use common::{ACME, BETA, OTHER, Result, Server, USER, app_role, err, relaxed_reading};
use serde_json::{Value as Json, json};
use zn_server::admission::{Refused, tenant_admission};
use zn_server::relaxed::{self, Relaxed};
use zn_server::{holds, suspended};
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_testkit::{Budget, measure};

const ONE: Budget = Budget {
    statements: 1,
    round_trips: 1,
};

const DEADLINE: Duration = Duration::from_secs(10);

/// 57 draft items of user 7 weighing `g % 5` (ties), 3 ready ones, and 10 draft items of user 8
/// (`OTHER`), which the `own_items` rule hides from user 7.
async fn board() -> Result<Server> {
    let s = Server::new().await?;
    let t = s.acme.0;
    s.owner(&format!(
        "INSERT INTO demo_item (tenant_id, title, state, weight, created_by)
           SELECT {t}, 'd' || g, 'draft', g % 5, 7 FROM generate_series(1, 57) AS g;
         INSERT INTO demo_item (tenant_id, title, state, weight, created_by)
           SELECT {t}, 'r' || g, 'ready', 1, 7 FROM generate_series(1, 3) AS g;
         INSERT INTO demo_item (tenant_id, title, state, weight, created_by)
           SELECT {t}, 'o' || g, 'draft', 100, 8 FROM generate_series(1, 10) AS g"
    ))
    .await?;
    Ok(s)
}

fn ids(records: &Json) -> Vec<i64> {
    records.as_array().map_or_else(Vec::new, |l| {
        l.iter().filter_map(|r| r["id"].as_i64()).collect()
    })
}

/// The group request by `state` with a weight sum and `limit` records a group, by weight.
fn by_state(limit: u32) -> Json {
    json!({
        "group_by": ["state"],
        "measures": [{"agg": "sum", "field": "weight"}],
        "records": {"fields": ["title", "weight"], "order": [{"field": "weight"}], "limit": limit},
    })
}

#[test]
fn a_groups_records_continue_on_search_to_every_record_once() -> Result {
    zn_sql::block_on(async {
        let s = board().await?;
        // The host and the caller's zone are read once, before the measured read.
        s.post(ACME, USER, "demo:item", "search", &json!({"limit": 1}))
            .await?;
        let (answer, sent) = measure(s.post(ACME, USER, "demo:item", "group", &by_state(20))).await;
        let (status, page) = answer?;
        assert_eq!(status, StatusCode::OK, "{page}");
        ONE.check("a grouped read", sent)?;
        let groups = page["groups"].as_array().ok_or("no groups")?;
        assert_eq!(groups.len(), 2, "{page}");
        let (draft, ready) = (&groups[0], &groups[1]);
        // Exact counts and sums over the rows the caller may read: user 8's rows are neither.
        let sum: i64 = (1..=57).map(|g| g % 5).sum();
        assert_eq!(
            (&draft["key"], &draft["count"], &draft["values"]),
            (&json!(["draft"]), &json!(57), &json!([sum.to_string()]))
        );
        assert_eq!(
            (
                &ready["key"],
                &ready["count"],
                &ready["values"],
                &ready["next"]
            ),
            (&json!(["ready"]), &json!(3), &json!(["3"]), &Json::Null)
        );
        assert_eq!(ids(&ready["records"]).len(), 3);
        assert_eq!(page["next"], Json::Null, "every group on the page");
        // The draft group's records are search's first page, byte for byte, and its next is
        // search's own cursor.
        let mut search = json!({
            "filter": ["state", "=", "draft"],
            "order": [{"field": "weight"}],
            "fields": ["title", "weight"],
            "limit": 20,
        });
        let (_, first) = s.post(ACME, USER, "demo:item", "search", &search).await?;
        assert_eq!(draft["records"], first["records"]);
        assert_eq!(draft["next"], first["next"]);
        assert!(draft["next"].is_string());
        // Two searches after it read the rest: all 57 in (weight, id) order, none twice.
        let mut seen = ids(&draft["records"]);
        search["after"] = draft["next"].clone();
        loop {
            let (status, more) = s.post(ACME, USER, "demo:item", "search", &search).await?;
            assert_eq!(status, StatusCode::OK, "{more}");
            seen.extend(ids(&more["records"]));
            match &more["next"] {
                Json::String(next) => search["after"] = json!(next),
                _ => break,
            }
        }
        assert_eq!(seen.len(), 57);
        assert_eq!(seen.iter().collect::<BTreeSet<_>>().len(), 57, "none twice");
        search.as_object_mut().map(|o| o.remove("after"));
        search["limit"] = json!(100);
        let (_, all) = s.post(ACME, USER, "demo:item", "search", &search).await?;
        assert_eq!(seen, ids(&all["records"]), "in the search's order");
        // The manager sees user 8's rows too: counted, summed and listed.
        let (_, managed) = s
            .post(ACME, common::MANAGER, "demo:item", "group", &by_state(20))
            .await?;
        assert_eq!(managed["groups"][0]["count"], 67);
        assert_eq!(
            managed["groups"][0]["values"],
            json!([(sum + 1000).to_string()])
        );
        Ok(())
    })?
}

#[test]
fn no_match_answers_no_groups() -> Result {
    zn_sql::block_on(async {
        let s = board().await?;
        let mut body = by_state(5);
        body["filter"] = json!(["title", "=", "nothing like it"]);
        let (status, page) = s.post(ACME, USER, "demo:item", "group", &body).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page, json!({"groups": [], "next": null, "refs": {}}));
        // A grouping with no measures: values empty, the count apart; no grouping: one group.
        let body = json!({"group_by": [], "records": {"fields": ["title"], "limit": 2}});
        let (_, page) = s.post(ACME, USER, "demo:item", "group", &body).await?;
        let groups = page["groups"].as_array().ok_or("no groups")?;
        assert_eq!(groups.len(), 1);
        assert_eq!(
            (&groups[0]["key"], &groups[0]["count"], &groups[0]["values"]),
            (&json!([]), &json!(60), &json!([]))
        );
        assert_eq!(ids(&groups[0]["records"]).len(), 2);
        assert!(groups[0]["next"].is_string());
        assert_eq!(page["next"], Json::Null);
        Ok(())
    })?
}

#[test]
fn a_ref_key_is_named_and_the_null_group_comes_last() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let mut groups = Vec::new();
        for name in ["First", "Second"] {
            groups.push(
                s.create(ACME, USER, "demo:group", &json!({"name": name}))
                    .await?,
            );
        }
        let t = s.acme.0;
        let (g1, g2) = (groups[0], groups[1]);
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, state, \"group\", created_by)
               SELECT {t}, 'a' || g, 'draft', {g1}, 7 FROM generate_series(1, 3) AS g;
             INSERT INTO demo_item (tenant_id, title, state, \"group\", created_by)
               SELECT {t}, 'b' || g, 'draft', {g2}, 7 FROM generate_series(1, 2) AS g;
             INSERT INTO demo_item (tenant_id, title, state, created_by)
               SELECT {t}, 'n' || g, 'draft', 7 FROM generate_series(1, 4) AS g"
        ))
        .await?;
        let body = json!({
            "group_by": ["group"],
            "records": {"fields": ["title", "group"], "limit": 2},
        });
        let (status, page) = s.post(ACME, USER, "demo:item", "group", &body).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let found: Vec<(Json, Json, usize, bool)> = page["groups"]
            .as_array()
            .ok_or("no groups")?
            .iter()
            .map(|g| {
                (
                    g["key"].clone(),
                    g["count"].clone(),
                    ids(&g["records"]).len(),
                    g["next"].is_string(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                (json!([g1]), json!(3), 2, true),
                (json!([g2]), json!(2), 2, false),
                (json!([null]), json!(4), 2, true),
            ]
        );
        // The keys stay raw ids; both groups are named in refs.
        let named = page["refs"]["demo:group"]
            .as_object()
            .ok_or("no group refs")?;
        assert!(named.contains_key(&g1.to_string()) && named.contains_key(&g2.to_string()));
        // The null group continues with the not-set condition: the other 2, in order.
        let unset = &page["groups"][2];
        let search = json!({
            "filter": ["group", "=", null],
            "fields": ["title", "group"],
            "limit": 10,
            "after": unset["next"],
        });
        let (status, rest) = s.post(ACME, USER, "demo:item", "search", &search).await?;
        assert_eq!(status, StatusCode::OK, "{rest}");
        let titles: Vec<&str> = rest["records"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["title"].as_str())
            .collect();
        assert_eq!(titles, ["n3", "n4"]);
        Ok(())
    })?
}

#[test]
fn the_answers_cells_cut_records_then_groups_and_never_silently() -> Result {
    zn_sql::block_on(async {
        // A record here is 6 system columns, title and weight: 8 values; a group is its key, its
        // count and sum, its array and (limit + 1) records.
        let group = |limit: u64| 4 + (limit + 1) * 8;
        let s = Server::with_answer_cells(2 * group(20) - 1).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, state, weight, created_by)
               SELECT {t}, 'd' || g, (ARRAY['draft', 'ready', 'locked'])[1 + g % 3], g, 7
               FROM generate_series(1, 90) AS g"
        ))
        .await?;
        // Three groups of 30 at 20 a group do not fit; at 19 they do not either, ...: every group
        // lists the same smaller number, each with its next.
        let mut body = by_state(20);
        body["limit"] = json!(4);
        let (status, page) = s.post(ACME, USER, "demo:item", "group", &body).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let groups = page["groups"].as_array().ok_or("no groups")?;
        assert_eq!(groups.len(), 3);
        let listed: Vec<usize> = groups.iter().map(|g| ids(&g["records"]).len()).collect();
        let n = listed[0];
        assert!(n < 20 && listed.iter().all(|&l| l == n), "{listed:?}");
        assert!(3 * group(u64::try_from(n)?) < 2 * group(20), "{n}");
        assert!(groups.iter().all(|g| g["next"].is_string()));
        assert_eq!(page["next"], Json::Null);
        // A smaller budget: one record a group and fewer groups, the page carrying next.
        let s2 = Server::with_answer_cells(2 * group(1)).await?;
        let t2 = s2.acme.0;
        s2.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, state, weight, created_by)
               SELECT {t2}, 'd' || g, (ARRAY['draft', 'ready', 'locked'])[1 + g % 3], g, 7
               FROM generate_series(1, 90) AS g"
        ))
        .await?;
        let mut keys = Vec::new();
        loop {
            let (status, page) = s2.post(ACME, USER, "demo:item", "group", &body).await?;
            assert_eq!(status, StatusCode::OK, "{page}");
            let groups = page["groups"].as_array().ok_or("no groups")?;
            assert!(groups.len() <= 2);
            for g in groups {
                assert_eq!(ids(&g["records"]).len(), 1);
                assert!(g["next"].is_string());
                keys.push(g["key"][0].as_str().unwrap_or_default().to_owned());
            }
            match &page["next"] {
                Json::String(next) => body["after"] = json!(next),
                _ => break,
            }
            assert!(keys.len() <= 3, "{keys:?}");
        }
        assert_eq!(
            keys,
            ["draft", "locked", "ready"],
            "every group once, in order"
        );
        // One group with one record too wide for the answer: refused, nothing cut silently.
        let s3 = Server::with_answer_cells(group(1) - 1).await?;
        let answer = s3
            .post(ACME, USER, "demo:item", "group", &by_state(5))
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H450", None)
        );
        Ok(())
    })?
}

#[test]
fn a_small_byte_budget_ends_the_page_at_a_whole_group() -> Result {
    zn_sql::block_on(async {
        let s = Server::with_pool(&|c| c.answer_bytes = 64 * 1024).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, body, state, created_by)
               SELECT {t}, 't' || g, repeat('b', 9000), (ARRAY['draft', 'ready', 'locked'])[1 + g % 3], 7
               FROM generate_series(1, 30) AS g"
        ))
        .await?;
        let mut body = json!({
            "group_by": ["state"],
            "records": {"fields": ["title", "body"], "limit": 3},
        });
        let mut keys = Vec::new();
        let mut pages = 0;
        loop {
            let (status, page) = s.post(ACME, USER, "demo:item", "group", &body).await?;
            assert_eq!(status, StatusCode::OK, "{page:.300}");
            pages += 1;
            for g in page["groups"].as_array().ok_or("no groups")? {
                assert_eq!(g["count"], 10);
                assert_eq!(ids(&g["records"]).len(), 3, "a whole group");
                keys.push(g["key"][0].as_str().unwrap_or_default().to_owned());
            }
            match &page["next"] {
                Json::String(next) => body["after"] = json!(next),
                _ => break,
            }
            assert!(pages <= 3, "{keys:?}");
        }
        assert_eq!(
            keys,
            ["draft", "locked", "ready"],
            "every group once, in order"
        );
        assert!(pages > 1, "the budget ended a page early");
        Ok(())
    })?
}

#[test]
fn refusals_answer_at_their_pointers() -> Result {
    zn_sql::block_on(async {
        let s = board().await?;
        // Cursors of at most 1 KiB (ZN_CURSOR_MAX_BYTES), set before the first request.
        s.state.set_reads(zn_server::records::Reads {
            cursor_max_bytes: 1024,
            ..zn_server::records::Reads::default()
        });
        let post = |body: Json| {
            let s = &s;
            async move { s.post(ACME, USER, "demo:item", "group", &body).await }
        };
        let related =
            json!({"group_by": ["state"], "records": {"fields": ["title", "tags"], "limit": 2}});
        assert_eq!(
            err(&post(related).await?),
            (
                StatusCode::BAD_REQUEST,
                "ZN-H407",
                Some("/records/fields/1")
            )
        );
        let bucket = json!({"group_by": [{"field": "due", "bucket": "month"}], "records": {"fields": [], "limit": 2}});
        assert_eq!(
            err(&post(bucket).await?),
            (StatusCode::BAD_REQUEST, "ZN-H402", Some("/group_by/0"))
        );
        let no_limit = json!({"group_by": ["state"], "records": {"fields": []}});
        assert_eq!(
            err(&post(no_limit).await?),
            (StatusCode::BAD_REQUEST, "ZN-H402", Some("/records/limit"))
        );
        let unknown = json!({"group_by": ["state"], "records": {"fields": ["nope"], "limit": 2}});
        assert_eq!(
            err(&post(unknown).await?),
            (
                StatusCode::BAD_REQUEST,
                "ZN-H407",
                Some("/records/fields/0")
            )
        );
        let order = json!({"group_by": ["state"], "records": {"fields": [], "limit": 2, "order": [{"field": "nope"}]}});
        let ordered = post(order).await?;
        let (status, code, pointer) = err(&ordered);
        assert_eq!(
            (status, pointer.map(|p| p.starts_with("/records/order"))),
            (StatusCode::BAD_REQUEST, Some(true)),
            "{code}"
        );
        // Cursors: garbage, over the bound, and each kind where the other belongs.
        for after in [json!("not a cursor"), json!("x".repeat(1025))] {
            let mut body = by_state(2);
            body["after"] = after;
            assert_eq!(
                err(&post(body).await?),
                (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after"))
            );
        }
        let (_, page) = post(by_state(2)).await?;
        let group_next = page["groups"][0]["next"].clone();
        let mut swapped = by_state(2);
        swapped["after"] = group_next;
        assert_eq!(
            err(&post(swapped).await?),
            (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after"))
        );
        let mut paged = by_state(2);
        paged["limit"] = json!(1);
        let (_, first) = post(paged).await?;
        assert!(first["next"].is_string(), "{first}");
        let search = json!({"filter": ["state", "=", "draft"], "order": [{"field": "weight"}],
                            "fields": ["title", "weight"], "after": first["next"]});
        assert_eq!(
            err(&s.post(ACME, USER, "demo:item", "search", &search).await?),
            (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after"))
        );
        // An unreadable model answers exactly like a missing one.
        let strip = |(status, mut body): (StatusCode, Json)| {
            body.as_object_mut().map(|o| o.remove("request"));
            (
                status,
                body.to_string()
                    .replace("demo:vault", "M")
                    .replace("demo:nope", "M"),
            )
        };
        let vault = s
            .post(ACME, USER, "demo:vault", "group", &by_state(2))
            .await?;
        let nope = s
            .post(ACME, USER, "demo:nope", "group", &by_state(2))
            .await?;
        assert_eq!(vault.0, StatusCode::NOT_FOUND);
        assert_eq!(strip(vault), strip(nope));
        Ok(())
    })?
}

fn across_role() -> Result<AppRole> {
    Ok(AppRole::new(zn_sql::Ident::new(
        zn_sql::across::DEFAULT_ACROSS_ROLE,
    )?)?)
}

/// The lists the test server lacks for the holds and the suspended tenants (as `tests/holds.rs`).
fn admission_lists() -> Result<Vec<Vec<FrameworkMigration>>> {
    let app = app_role()?;
    let across = across_role()?;
    Ok(vec![
        zn_install::framework_migrations(&app)?,
        zn_jobs::framework_migrations(&app)?,
        zn_sql::across::framework_migrations(&app, &across)?,
        zn_sql::across::held_migrations(&app, &across)?,
        zn_server::migrate::suspended_index()?,
    ])
}

#[test]
fn held_and_suspended_tenants_are_refused() -> Result {
    zn_sql::block_on(async {
        let s = board().await?;
        zn_server::migrate::run(s.db.owner_url(), &admission_lists()?).await?;
        suspended::start(&s.state, DEADLINE).await?;
        let (status, _) = s
            .post(BETA, USER, "demo:item", "group", &by_state(2))
            .await?;
        assert_eq!(status, StatusCode::OK);
        // Held: 503 ZN-H426 on this route as on every other.
        s.owner(&format!(
            "INSERT INTO zn_tenant_hold (tenant_id, code, message) VALUES ({}, 'ZN-M090', 'held')",
            s.acme.0
        ))
        .await?;
        holds::refresh(&s.state, DEADLINE).await?;
        let answer = s
            .post(ACME, USER, "demo:item", "group", &by_state(2))
            .await?;
        assert_eq!(err(&answer).0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err(&answer).1, "ZN-H426");
        s.owner("DELETE FROM zn_tenant_hold").await?;
        holds::refresh(&s.state, DEADLINE).await?;
        // Suspended: exactly like a host nobody serves.
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        suspended::refresh(&s.state, DEADLINE).await?;
        assert_eq!(
            tenant_admission(&s.state, s.acme),
            Err(Refused::Suspended(s.acme))
        );
        let strip = |(status, mut body): (StatusCode, Json)| {
            body.as_object_mut().map(|o| o.remove("request"));
            (status, body)
        };
        let refused = s
            .post(ACME, USER, "demo:item", "group", &by_state(2))
            .await?;
        let missing = s
            .post("nobody.test", USER, "demo:item", "group", &by_state(2))
            .await?;
        assert_eq!(strip(refused), strip(missing));
        Ok(())
    })?
}

#[test]
fn a_required_key_trusts_a_fresh_view_and_reads_the_null_group_once_relaxed() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, state, created_by)
               SELECT {t}, 'item ' || g % 5, 'draft', 7 FROM generate_series(1, 30) AS g"
        ))
        .await?;
        let body = json!({"group_by": ["title"], "records": {"fields": ["title"], "limit": 2}});
        // The host and the caller's zone are read once, before the measured read.
        s.post(ACME, USER, "demo:item", "search", &json!({"limit": 1}))
            .await?;
        // The start's fresh view does not list title: the trusted read goes out, one statement.
        let before = s.state.relaxed_stats();
        let (answer, sent) = measure(s.post(ACME, USER, "demo:item", "group", &body)).await;
        let (status, page) = answer?;
        ONE.check("a trusted grouped read", sent)?;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["groups"].as_array().map(Vec::len), Some(5));
        let after = s.state.relaxed_stats();
        assert_eq!(
            (after.trusted, after.closed),
            (before.trusted + 1, before.closed)
        );
        // No view: the closed page (title gated as nullable), counted, the same answer.
        s.state.replace_relaxed(Relaxed::none());
        let (_, closed) = s.post(ACME, USER, "demo:item", "group", &body).await?;
        assert_eq!(closed, page, "the same answer");
        let last = s.state.relaxed_stats();
        assert_eq!(
            (last.trusted, last.closed),
            (after.trusted, after.closed + 1)
        );
        relaxed::start(&s.state, &relaxed_reading()).await?;
        // An install run records title and drops NOT NULL; new rows come without one: the null
        // group is read last, by its own branch.
        s.owner(
            "INSERT INTO zn_relaxed_column (table_name, column_name, release_id) \
             VALUES ('demo_item', 'title', 2)",
        )
        .await?;
        relaxed::refresh(&s.state, &relaxed_reading()).await?;
        s.owner(&format!(
            "ALTER TABLE demo_item ALTER COLUMN title DROP NOT NULL;
             INSERT INTO demo_item (tenant_id, title, state, created_by)
               SELECT {t}, NULL, 'draft', 7 FROM generate_series(1, 5)"
        ))
        .await?;
        let (_, page) = s.post(ACME, USER, "demo:item", "group", &body).await?;
        let groups = page["groups"].as_array().ok_or("no groups")?;
        assert_eq!(groups.len(), 6, "{page}");
        assert_eq!(
            (&groups[5]["key"], &groups[5]["count"]),
            (&json!([null]), &json!(5))
        );
        assert_eq!(ids(&groups[5]["records"]).len(), 2);
        Ok(())
    })?
}

/// `OTHER` reads only its own rows: none of user 7's are counted or listed.
#[test]
fn another_user_sees_only_its_own_groups() -> Result {
    zn_sql::block_on(async {
        let s = board().await?;
        let (status, page) = s
            .post(ACME, OTHER, "demo:item", "group", &by_state(3))
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let groups = page["groups"].as_array().ok_or("no groups")?;
        assert_eq!(groups.len(), 1);
        assert_eq!(
            (&groups[0]["key"], &groups[0]["count"]),
            (&json!(["draft"]), &json!(10))
        );
        assert!(
            groups[0]["records"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|r| r["weight"] == 100)
        );
        Ok(())
    })?
}
