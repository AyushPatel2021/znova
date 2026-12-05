//! The answer budget, static part (CLAUDE.md rule 18, audit2 A1): a read whose answer could hold
//! more than `MAX_ANSWER_CELLS` values is refused `422 ZN-H450` before anything is sent, with a
//! `limit` and a `related_limit` that both fit; `search` and `read` leave `ref_many` out of their
//! default selection; `related_limit` caps related rows per record and field (1 to 1,000) on every
//! read route, and a list cut there is named in `more`.
//!
//! The A1 gate runs on the spec examples (`common::shop`) with 2,000 more users each allowed in
//! 1,000 companies (2,000,000 links): `base:user` asked for `companies` reads 6 system columns, the
//! links array, and `related_limit + 1` links of 3 cells (its id, and the joined record's id and
//! display).
mod common;

use axum::http::{Method, StatusCode};
use common::shop::{ALICE, shop};
use common::{ACME, MANAGER, Result, Server, USER, err};
use serde_json::{Value as Json, json};
use zn_testkit::{Budget, measure};

const NO_WORK: Budget = Budget {
    statements: 0,
    round_trips: 0,
};

/// The `(code, limits)` of a `422` answer.
fn refusal(answer: &(StatusCode, Json)) -> (StatusCode, &str, &Json) {
    (answer.0, err(answer).1, &answer.1["limits"])
}

fn records(body: &Json) -> usize {
    body["records"].as_array().map_or(0, Vec::len)
}

/// The A1 search and read are refused before anything is sent, and following either suggestion
/// answers `200`.
#[test]
fn a_read_over_the_budget_is_refused_with_two_fixes_that_both_fit() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO base_company (tenant_id, name) SELECT {t}, 'Company ' || g
               FROM generate_series(1, 1000) AS g;
             INSERT INTO base_user (tenant_id, name, login, active)
               SELECT {t}, 'User ' || g, 'user' || g || '@example.org', true
               FROM generate_series(1, 2000) AS g;
             INSERT INTO base_user__companies (tenant_id, source, target)
               SELECT {t}, u.id, c.id FROM base_user AS u, base_company AS c
               WHERE u.tenant_id = {t} AND c.tenant_id = {t} AND u.id > 3 AND c.id > 2"
        ))
        .await?;
        let users = 2003;
        // The warm-up fills the host and time-zone caches, as in a running server.
        s.post(ACME, ALICE, "base:user", "search", &json!({ "limit": 1 }))
            .await?;
        // 10,000 records of 6 + 1 + 51 x 3 cells: 1,600,000.
        let asked = json!({ "limit": 10_000, "fields": ["companies"] });
        let (answer, sent) = measure(s.post(ACME, ALICE, "base:user", "search", &asked)).await;
        let answer = answer?;
        assert_eq!(
            refusal(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H450",
                &json!({ "cells": 250_000, "asked": 1_600_000, "limit": 1562, "related_limit": 5 })
            ),
            "{}",
            answer.1
        );
        assert_eq!(
            answer.1["message"],
            "the answer could hold 1,600,000 values; one answer holds at most 250,000"
        );
        assert_eq!(
            answer.1["fix"],
            "ask for at most 1,562 records with these fields, or set related_limit to 5 or lower"
        );
        NO_WORK.check("a refused search", sent)?;
        // Each fix fits: the page, then the related rows.
        for (body, want) in [
            (json!({ "limit": 1562, "fields": ["companies"] }), 1562),
            (
                json!({ "limit": 10_000, "fields": ["companies"], "related_limit": 5 }),
                users,
            ),
        ] {
            let (status, found) = s.post(ACME, ALICE, "base:user", "search", &body).await?;
            assert_eq!((status, records(&found)), (StatusCode::OK, want), "{body}");
        }
        // One more of either is refused.
        for body in [
            json!({ "limit": 1563, "fields": ["companies"] }),
            json!({ "limit": 10_000, "fields": ["companies"], "related_limit": 6 }),
        ] {
            let answer = s.post(ACME, ALICE, "base:user", "search", &body).await?;
            assert_eq!(err(&answer).1, "ZN-H450", "{body}");
        }
        // A read by ids is bounded by its id count: 1,000 records of 6 + 1 + 1,001 x 3 cells.
        let ids: Vec<i64> = (4..1004).collect();
        let asked = json!({ "ids": ids, "fields": ["companies"], "related_limit": 1000 });
        let (answer, sent) = measure(s.post(ACME, ALICE, "base:user", "read", &asked)).await;
        let answer = answer?;
        assert_eq!(
            refusal(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H450",
                &json!({ "cells": 250_000, "asked": 3_010_000, "limit": 83, "related_limit": 80 })
            ),
            "{}",
            answer.1
        );
        assert_eq!(
            answer.1["fix"],
            "ask for at most 83 ids with these fields, or set related_limit to 80 or lower"
        );
        NO_WORK.check("a refused read", sent)?;
        let (status, found) = s
            .post(
                ACME,
                ALICE,
                "base:user",
                "read",
                &json!({ "ids": &ids[..83], "fields": ["companies"], "related_limit": 1000 }),
            )
            .await?;
        assert_eq!((status, records(&found)), (StatusCode::OK, 83), "{found}");
        let (status, found) = s
            .post(
                ACME,
                ALICE,
                "base:user",
                "read",
                &json!({ "ids": ids, "fields": ["companies"], "related_limit": 80 }),
            )
            .await?;
        assert_eq!((status, records(&found)), (StatusCode::OK, 1000), "{found}");
        Ok(())
    })?
}

/// `search` and `read` return stored columns only unless `ref_many` is named; one record keeps it.
#[test]
fn a_read_of_many_leaves_ref_many_out_unless_named() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let (status, found) = s
            .post(ACME, ALICE, "base:user", "search", &json!({}))
            .await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        let first = &found["records"][0];
        assert!(first["name"].is_string(), "{first}");
        for absent in ["roles", "companies"] {
            assert!(first.get(absent).is_none(), "{absent} in {first}");
        }
        let (_, found) = s
            .post(ACME, ALICE, "base:user", "read", &json!({ "ids": [1] }))
            .await?;
        assert!(found["records"][0].get("companies").is_none(), "{found}");
        let (_, found) = s
            .post(
                ACME,
                ALICE,
                "base:user",
                "search",
                &json!({ "fields": ["name", "companies"] }),
            )
            .await?;
        assert!(found["records"][0]["companies"].is_array(), "{found}");
        let (status, one) = s.get(ACME, ALICE, "base:user", 1).await?;
        assert_eq!(status, StatusCode::OK, "{one}");
        for present in ["roles", "companies"] {
            assert!(one["record"][present].is_array(), "{present} not in {one}");
        }
        Ok(())
    })?
}

/// An item with `tags` tags and `notes` notes, as `USER`.
async fn item(s: &Server, tags: usize, notes: usize) -> Result<i64> {
    let mut ids = Vec::new();
    for i in 0..tags {
        ids.push(
            s.create(
                ACME,
                MANAGER,
                "demo:tag",
                &json!({ "name": format!("t{i}") }),
            )
            .await?,
        );
    }
    let id = s
        .create(
            ACME,
            USER,
            "demo:item",
            &json!({ "title": "Many", "tags": ids }),
        )
        .await?;
    let tenant = s.acme.0;
    s.owner(&format!(
        "INSERT INTO demo_note (tenant_id, item, text)
           SELECT {tenant}, {id}, 'n' || g FROM generate_series(1, {notes}) AS g"
    ))
    .await?;
    Ok(id)
}

/// `related_limit` on `search`, `read` and one record: 1 to 1,000, refused outside with a pointer.
#[test]
fn related_limit_is_one_to_a_thousand_on_every_read_route() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let id = item(&s, 2, 0).await?;
        let one = |query: &str| format!("/api/v1/models/demo:item/records/{id}{query}");
        for (n, want) in [
            (0, StatusCode::BAD_REQUEST),
            (1, StatusCode::OK),
            (1000, StatusCode::OK),
            (1001, StatusCode::BAD_REQUEST),
        ] {
            for (verb, body) in [
                ("search", json!({ "fields": ["tags"], "related_limit": n })),
                (
                    "read",
                    json!({ "ids": [id], "fields": ["tags"], "related_limit": n }),
                ),
            ] {
                let answer = s.post(ACME, USER, "demo:item", verb, &body).await?;
                assert_eq!(answer.0, want, "{verb} {n}: {}", answer.1);
                if want == StatusCode::BAD_REQUEST {
                    assert_eq!(err(&answer).2, Some("/related_limit"), "{verb} {n}");
                }
            }
            let path = one(&format!("?related_limit={n}"));
            let answer = s.call(Method::GET, ACME, &path, Some(USER), None).await?;
            assert_eq!(answer.0, want, "GET {n}: {}", answer.1);
        }
        // One record takes no other parameter, and a number only.
        for (query, pointer) in [
            ("?limit=1", "/limit"),
            ("?related_limit=x", "/related_limit"),
        ] {
            let answer = s
                .call(Method::GET, ACME, &one(query), Some(USER), None)
                .await?;
            assert_eq!(
                err(&answer),
                (StatusCode::BAD_REQUEST, "ZN-H402", Some(pointer)),
                "{query}"
            );
        }
        Ok(())
    })?
}

/// A list cut at `related_limit` keeps its first rows and is named in `more`; the default is 50 on
/// `search` and `read` and 1,000 on one record.
#[test]
fn a_list_cut_at_related_limit_is_named_in_more() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let id = item(&s, 3, 60).await?;
        let len = |body: &Json, field: &str| {
            body["records"][0][field]
                .as_array()
                .or_else(|| body["record"][field].as_array())
                .map_or(0, Vec::len)
        };
        let (_, cut) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({ "fields": ["tags", "notes"], "related_limit": 2 }),
            )
            .await?;
        assert_eq!((len(&cut, "tags"), len(&cut, "notes")), (2, 2), "{cut}");
        assert_eq!(cut["more"], json!({ "tags": [id], "notes": [id] }));
        let (_, whole) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "read",
                &json!({ "ids": [id], "fields": ["tags", "notes"], "related_limit": 3 }),
            )
            .await?;
        assert_eq!(len(&whole, "tags"), 3, "{whole}");
        assert_eq!(whole["more"], json!({ "notes": [id] }));
        // The defaults: 50 rows on a read of many, every row on one record.
        let (_, many) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "read",
                &json!({ "ids": [id], "fields": ["notes"] }),
            )
            .await?;
        assert_eq!(len(&many, "notes"), 50, "{many}");
        assert_eq!(many["more"], json!({ "notes": [id] }));
        let (_, one) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(len(&one, "tags"), 3, "{one}");
        assert_eq!(one["more"], json!({}));
        let path = format!("/api/v1/models/demo:item/records/{id}?related_limit=1");
        let (status, one) = s.call(Method::GET, ACME, &path, Some(USER), None).await?;
        assert_eq!((status, len(&one, "tags")), (StatusCode::OK, 1), "{one}");
        assert_eq!(one["more"], json!({ "tags": [id] }));
        Ok(())
    })?
}
