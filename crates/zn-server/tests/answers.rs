//! No data caps (CLAUDE.md rule 18, `docs/decisions.md` section 3): a read whose answer could hold
//! more values than one answer may (`ZN_ANSWER_CELLS`) is a page cut before it is sent, with a `next`
//! cursor that walks every row once while the data does not change (under concurrent change a walk
//! may miss a row inserted or moved before the cursor and return a row moved past it twice; a
//! consistent full walk needs one snapshot, an export job); a `limit` above `ZN_PAGE_MAX` is a full
//! page and a cursor; only one record too wide for one answer is refused (`ZN-H450`, nothing sent);
//! related lists are cut at `related_limit` (never refused, at most `ZN_RELATED_PAGE_MAX`) with a
//! cursor per list in `more`, and `.../records/{id}/related/{field}` pages one list at any size;
//! groups page by their keys. `search` and `read` leave `ref_many` out of their default selection.
//!
//! The A1 gate runs on the spec examples (`common::shop`) with 2,000 more users each allowed in
//! 1,000 companies (2,000,000 links).
mod common;

use std::collections::BTreeSet;

use axum::http::{Method, StatusCode};
use common::shop::{ALICE, shop};
use common::{ACME, OTHER, Result, Server, USER, err};
use serde_json::{Value as Json, json};
use zn_testkit::{Budget, measure};

const ONE: Budget = Budget {
    statements: 1,
    round_trips: 1,
};

fn records(body: &Json) -> usize {
    body["records"].as_array().map_or(0, Vec::len)
}

/// The ids of `list` (records, or ids themselves).
fn ids(list: &Json) -> Vec<i64> {
    list.as_array().map_or_else(Vec::new, |l| {
        l.iter()
            .filter_map(|r| r.as_i64().or_else(|| r["id"].as_i64()))
            .collect()
    })
}

/// Follows `next` from `body` (sent as `verb` on `model` as `user`) to the last page: every id, in
/// order, and the page sizes. Each page is one statement.
async fn walk(
    s: &Server,
    user: &str,
    model: &str,
    verb: &str,
    body: &Json,
) -> Result<(Vec<i64>, Vec<usize>)> {
    let mut all = Vec::new();
    let mut pages = Vec::new();
    let mut body = body.clone();
    loop {
        let (answer, sent) = measure(s.post(ACME, user, model, verb, &body)).await;
        let (status, found) = answer?;
        if status != StatusCode::OK {
            return Err(format!("{verb} {body}: {status} {found}").into());
        }
        ONE.check(&format!("a page of {verb}"), sent)?;
        all.extend(ids(&found["records"]));
        pages.push(records(&found));
        match &found["next"] {
            Json::String(next) => body["after"] = json!(next),
            Json::Null => return Ok((all, pages)),
            other => return Err(format!("next is {other}").into()),
        }
    }
}

/// Every id once: no duplicate, nothing missing against `want`.
fn once(found: &[i64], want: usize) -> Result {
    let unique: BTreeSet<i64> = found.iter().copied().collect();
    if unique.len() != found.len() || found.len() != want {
        return Err(format!(
            "{} ids, {} unique, {want} wanted",
            found.len(),
            unique.len()
        )
        .into());
    }
    Ok(())
}

/// The A1 search and read are pages within the budget, and their cursors walk every row once.
#[test]
fn an_oversized_read_is_a_page_whose_cursor_walks_every_row_once() -> Result {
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
        // 10,000 records of 1,600,000 values: cut to the budget, never refused.
        let asked = json!({ "limit": 10_000, "fields": ["companies"] });
        let (found, pages) = walk(&s, ALICE, "base:user", "search", &asked).await?;
        once(&found, users)?;
        let first = pages.first().copied().unwrap_or(0);
        assert!(
            (1000..users).contains(&first),
            "the first page is cut to the budget: {pages:?}"
        );
        // A read by ids: 1,000 ids with up to 1,000 links each, cut, continued with the same ids.
        let all: Vec<i64> = (4..1004).collect();
        let asked = json!({ "ids": all, "fields": ["companies"], "related_limit": 1000 });
        let (found, pages) = walk(&s, ALICE, "base:user", "read", &asked).await?;
        once(&found, 1000)?;
        assert!(pages.len() > 1, "{pages:?}");
        // Ids the caller sends that fit come back on one page with no next.
        let (_, small) = s
            .post(
                ACME,
                ALICE,
                "base:user",
                "read",
                &json!({ "ids": &all[..10], "fields": ["companies"] }),
            )
            .await?;
        assert_eq!((records(&small), &small["next"]), (10, &Json::Null));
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

/// An item of `USER` with `tags` tags and `notes` notes, written straight into the tables.
async fn item(s: &Server, tags: usize, notes: usize) -> Result<i64> {
    let id = s
        .create(ACME, USER, "demo:item", &json!({ "title": "Many" }))
        .await?;
    let t = s.acme.0;
    s.owner(&format!(
        "INSERT INTO demo_tag (tenant_id, name)
           SELECT {t}, 'tag ' || g FROM generate_series(1, {tags}) AS g;
         INSERT INTO demo_item__tags (tenant_id, source, target)
           SELECT {t}, {id}, id FROM demo_tag WHERE tenant_id = {t};
         INSERT INTO demo_note (tenant_id, item, text)
           SELECT {t}, {id}, 'n' || g FROM generate_series(1, {notes}) AS g"
    ))
    .await?;
    Ok(id)
}

/// `POST .../records/{id}/related/{field}`, every page to the end from `after`: the ids in order.
async fn show_more(
    s: &Server,
    id: i64,
    field: &str,
    after: Option<&str>,
    body: &Json,
) -> Result<Vec<i64>> {
    let path = format!("/api/v1/models/demo:item/records/{id}/related/{field}");
    let mut body = body.clone();
    if let Some(a) = after {
        body["after"] = json!(a);
    }
    let mut all = Vec::new();
    loop {
        let (answer, sent) =
            measure(s.call(Method::POST, ACME, &path, Some(USER), Some(&body))).await;
        let (status, page) = answer?;
        if status != StatusCode::OK {
            return Err(format!("show more {body}: {status} {page}").into());
        }
        ONE.check("a page of one related list", sent)?;
        all.extend(ids(&page["records"]));
        match &page["next"] {
            Json::String(next) => body["after"] = json!(next),
            _ => return Ok(all),
        }
    }
}

/// A list longer than `related_limit` is cut and named in `more` with its cursor, and show more walks
/// the rest of it to the end, each row once, in the list's order.
#[test]
fn show_more_walks_a_related_list_of_any_size() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let id = item(&s, 1200, 2500).await?;
        let key = id.to_string();
        // One record lists 1,000 (ZN_RELATED_PAGE_MAX) by default, and as many when asked for more.
        for query in ["", "?related_limit=5000"] {
            let path = format!("/api/v1/models/demo:item/records/{id}{query}");
            let (status, one) = s.call(Method::GET, ACME, &path, Some(USER), None).await?;
            assert_eq!(status, StatusCode::OK, "{one}");
            assert_eq!(ids(&one["record"]["tags"]).len(), 1000, "{query}");
            assert!(
                one["more"]["tags"][&key].is_string(),
                "{query}: {}",
                one["more"]
            );
        }
        let (_, one) = s.get(ACME, USER, "demo:item", id).await?;
        let shown = ids(&one["record"]["tags"]);
        let cursor = one["more"]["tags"][&key].as_str().ok_or("no cursor")?;
        let rest = show_more(&s, id, "tags", Some(cursor), &json!({ "limit": 300 })).await?;
        let all: Vec<i64> = shown.iter().chain(&rest).copied().collect();
        once(&all, 1200)?;
        assert!(all.windows(2).all(|w| w[0] < w[1]), "links come by id");
        // From the start, in one page of the page maximum and more.
        once(
            &show_more(&s, id, "tags", None, &json!({ "limit": 10_001 })).await?,
            1200,
        )?;
        // Children: 50 a record on a search, the rest as rows with the fields named.
        let (_, found) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({ "fields": ["notes"] }),
            )
            .await?;
        let shown = ids(&found["records"][0]["notes"]);
        let cursor = found["more"]["notes"][&key].as_str().ok_or("no cursor")?;
        let body = json!({ "fields": ["text"], "limit": 1000 });
        let rest = show_more(&s, id, "notes", Some(cursor), &body).await?;
        let all: Vec<i64> = shown.iter().chain(&rest).copied().collect();
        once(&all, 2500)?;
        // A write's answer names its cut lists too.
        let version = one["record"]["version"].clone();
        let (status, written) = s
            .call(
                Method::PATCH,
                ACME,
                &format!("/api/v1/models/demo:item/records/{id}"),
                Some(USER),
                Some(&json!({ "version": version, "values": { "title": "Renamed" } })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{written}");
        assert!(written["more"]["tags"][&key].is_string(), "{written}");
        Ok(())
    })?
}

/// Show more answers like every read: a record the caller cannot read is not found, a field that is
/// no related list is unknown, a cursor of another list is refused, all before anything is sent.
#[test]
fn show_more_refuses_what_it_cannot_page() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let id = item(&s, 3, 3).await?;
        let path = |field: &str| format!("/api/v1/models/demo:item/records/{id}/related/{field}");
        let (_, one) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(one["more"], json!({}));
        let post = |field: &str, user: &str, body: Json| {
            let path = path(field);
            let user = user.to_owned();
            let s = &s;
            async move {
                s.call(Method::POST, ACME, &path, Some(&user), Some(&body))
                    .await
            }
        };
        // Another user's item answers exactly like a missing one.
        let hidden = post("tags", OTHER, json!({})).await?;
        let missing = s
            .call(
                Method::POST,
                ACME,
                "/api/v1/models/demo:item/records/999999/related/tags",
                Some(USER),
                Some(&json!({})),
            )
            .await?;
        assert_eq!(err(&hidden), err(&missing));
        assert_eq!(err(&hidden).0, StatusCode::NOT_FOUND);
        for field in ["title", "token", "nothing"] {
            let answer = post(field, USER, json!({})).await?;
            assert_eq!(err(&answer).1, "ZN-H407", "{field}");
        }
        let (_, page) = post("tags", USER, json!({ "limit": 1 })).await?;
        let next = page["next"].as_str().ok_or("no next")?.to_owned();
        let answer = post("notes", USER, json!({ "after": next })).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after"))
        );
        let answer = post("tags", USER, json!({ "limit": 0 })).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H402", Some("/limit"))
        );
        let answer = post("tags", USER, json!({ "fields": ["name"] })).await?;
        assert_eq!(err(&answer).1, "ZN-H407", "ref_many lists ids");
        // The page of a list, and its rows with sub-fields.
        let (_, page) = post("notes", USER, json!({ "fields": ["text"], "limit": 2 })).await?;
        assert_eq!(page["records"][0]["text"], "n1", "{page}");
        assert!(page["next"].is_string());
        Ok(())
    })?
}

/// `limit` above `ZN_PAGE_MAX` (10,000) is a full page and a cursor, on searches and groups; the
/// exact count has no cap.
#[test]
fn a_limit_above_the_page_maximum_is_a_full_page_and_a_cursor() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_tag (tenant_id, name)
               SELECT {t}, 'tag ' || g FROM generate_series(1, 10050) AS g"
        ))
        .await?;
        // The warm-up fills the host and time-zone caches, as in a running server.
        s.post(ACME, USER, "demo:tag", "search", &json!({ "limit": 1 }))
            .await?;
        let body = json!({ "limit": 10_001, "fields": ["name"] });
        let (found, pages) = walk(&s, USER, "demo:tag", "search", &body).await?;
        assert_eq!(pages, vec![10_000, 50]);
        once(&found, 10_050)?;
        let count = |exact: bool| {
            let s = &s;
            async move {
                s.post(ACME, USER, "demo:tag", "count", &json!({ "exact": exact }))
                    .await
            }
        };
        assert_eq!(
            count(false).await?.1,
            json!({ "count": 10_000, "capped": true })
        );
        assert_eq!(
            count(true).await?.1,
            json!({ "count": 10_050, "capped": false })
        );
        // Groups: one per name, 10,000 then the rest, by key.
        let mut body = json!({ "group_by": ["name"], "limit": 10_001 });
        let mut keys = Vec::new();
        let mut sizes = Vec::new();
        loop {
            let (status, page) = s.post(ACME, USER, "demo:tag", "group", &body).await?;
            assert_eq!(status, StatusCode::OK, "{page}");
            let groups = page["groups"].as_array().ok_or("no groups")?;
            sizes.push(groups.len());
            keys.extend(
                groups
                    .iter()
                    .filter_map(|g| g["key"][0].as_str().map(str::to_owned)),
            );
            match &page["next"] {
                Json::String(next) => body["after"] = json!(next),
                _ => break,
            }
        }
        assert_eq!(sizes, vec![10_000, 50]);
        let unique: BTreeSet<&String> = keys.iter().collect();
        assert_eq!((keys.len(), unique.len()), (10_050, 10_050));
        // A search cursor does not continue a group.
        let (_, page) = s
            .post(ACME, USER, "demo:tag", "search", &json!({ "limit": 1 }))
            .await?;
        let wrong = json!({ "group_by": ["name"], "after": page["next"] });
        let answer = s.post(ACME, USER, "demo:tag", "group", &wrong).await?;
        assert_eq!(err(&answer).1, "ZN-H457");
        // `after` and `offset` together are refused.
        let both = json!({ "offset": 1, "after": page["next"] });
        let answer = s.post(ACME, USER, "demo:tag", "search", &both).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H402", Some("/offset"))
        );
        Ok(())
    })?
}

/// `related_limit` is never refused for its size on any read route: above `ZN_RELATED_PAGE_MAX` the
/// list holds that many; a list cut keeps its first rows and is named in `more`.
#[test]
fn related_limit_is_never_refused_and_a_cut_list_is_named_in_more() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let id = item(&s, 3, 60).await?;
        let key = id.to_string();
        let one = |query: &str| format!("/api/v1/models/demo:item/records/{id}{query}");
        let len = |body: &Json, field: &str| {
            body["records"][0][field]
                .as_array()
                .or_else(|| body["record"][field].as_array())
                .map_or(0, Vec::len)
        };
        for (n, tags) in [(0, 0), (1, 1), (1000, 3), (1001, 3), (u32::MAX, 3)] {
            for (verb, body) in [
                ("search", json!({ "fields": ["tags"], "related_limit": n })),
                (
                    "read",
                    json!({ "ids": [id], "fields": ["tags"], "related_limit": n }),
                ),
            ] {
                let (status, found) = s.post(ACME, USER, "demo:item", verb, &body).await?;
                assert_eq!(
                    (status, len(&found, "tags")),
                    (StatusCode::OK, tags),
                    "{verb} {n}"
                );
            }
            let path = one(&format!("?related_limit={n}"));
            let (status, found) = s.call(Method::GET, ACME, &path, Some(USER), None).await?;
            assert_eq!(
                (status, len(&found, "tags")),
                (StatusCode::OK, tags),
                "GET {n}"
            );
        }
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
        for field in ["tags", "notes"] {
            assert!(cut["more"][field][&key].is_string(), "{}", cut["more"]);
        }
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
        assert!(many["more"]["notes"][&key].is_string());
        let (_, whole) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!((len(&whole, "tags"), &whole["more"]), (3, &json!({})));
        Ok(())
    })?
}

/// Keyset pages on real sorts: a nullable decimal sorted descending with many duplicates and nulls,
/// then `created_at` (the same instant for every row); a nullable datetime with microseconds first;
/// a nullable whole number. Walked 7 rows at a time, every order gives exactly the ids of one big
/// read in the same order, each once.
#[test]
fn keyset_pages_follow_real_sorts_with_duplicates_and_nulls() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, ratio, seen_at, weight, created_by)
               SELECT {t}, 'item ' || g,
                 (ARRAY[NULL, 1.50, 2.25, 3.00, -0.75])[1 + g % 5]::numeric,
                 CASE WHEN g % 4 = 0 THEN NULL
                   ELSE timestamptz '2026-12-05 10:00:00+00' + (g % 9) * interval '1.000001 second'
                 END,
                 CASE WHEN g % 6 = 0 THEN NULL ELSE g % 3 END,
                 7
               FROM generate_series(1, 300) AS g"
        ))
        .await?;
        s.post(ACME, USER, "demo:item", "search", &json!({ "limit": 1 }))
            .await?;
        let fields = json!(["title", "ratio", "seen_at", "weight"]);
        for order in [
            json!([{ "field": "ratio", "desc": true }, { "field": "created_at" }]),
            json!([{ "field": "seen_at" }, { "field": "ratio", "desc": true }]),
            json!([{ "field": "weight", "desc": true }]),
            json!([{ "field": "seen_at", "desc": true }]),
        ] {
            let all = json!({ "order": order, "fields": fields, "limit": 1000 });
            let (status, whole) = s.post(ACME, USER, "demo:item", "search", &all).await?;
            assert_eq!(status, StatusCode::OK, "{whole}");
            let want = ids(&whole["records"]);
            assert_eq!(want.len(), 300, "{order}");
            let by_seven = json!({ "order": order, "fields": fields, "limit": 7 });
            let (found, sizes) = walk(&s, USER, "demo:item", "search", &by_seven).await?;
            assert_eq!(found, want, "{order}: pages {sizes:?}");
        }
        // The keys carry microseconds and decimals exactly: past the first instant every `seen_at`
        // has them, and a walk of those 7 at a time is the big read again.
        let late = json!(["seen_at", ">", "2026-12-05T10:00:00Z"]);
        let order = json!([{ "field": "seen_at" }, { "field": "ratio" }]);
        let all = json!({ "filter": late, "order": order, "fields": ["seen_at", "ratio"], "limit": 1000 });
        let (_, whole) = s.post(ACME, USER, "demo:item", "search", &all).await?;
        let first = whole["records"][0]["seen_at"].as_str().unwrap_or_default();
        assert_eq!(first, "2026-12-05T10:00:01.000001Z", "{whole}");
        let by_seven =
            json!({ "filter": late, "order": order, "fields": ["seen_at", "ratio"], "limit": 7 });
        let (found, _) = walk(&s, USER, "demo:item", "search", &by_seven).await?;
        assert_eq!(found, ids(&whole["records"]));
        Ok(())
    })?
}

/// One record too wide for one answer even with no related rows is the one refusal left: `422
/// ZN-H450` before anything is sent, with the bound and what one record holds.
#[test]
fn one_record_too_wide_for_one_answer_is_refused_before_sending() -> Result {
    zn_sql::block_on(async {
        let s = Server::with_answer_cells(10).await?;
        // Written by the owner: a write's answer is one record of every field, too wide here.
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, created_by) VALUES ({}, 'Wide', 7)",
            s.acme.0
        ))
        .await?;
        // Six system columns and the title fit; every field does not.
        let narrow = json!({ "fields": ["title"], "limit": 1 });
        let (status, found) = s.post(ACME, USER, "demo:item", "search", &narrow).await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        let id = found["records"][0]["id"]
            .as_i64()
            .ok_or_else(|| format!("no record: {found}"))?;
        let (answer, sent) = measure(s.get(ACME, USER, "demo:item", id)).await;
        let answer = answer?;
        assert_eq!(
            err(&answer),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H450", None),
            "{}",
            answer.1
        );
        assert_eq!(answer.1["limits"]["cells"], json!(10), "{}", answer.1);
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("one record too wide", sent)?;
        // A search of every field is cut to nothing that fits, and refused the same way.
        let (answer, sent) = measure(s.post(ACME, USER, "demo:item", "search", &json!({}))).await;
        assert_eq!(err(&answer?).1, "ZN-H450");
        assert_eq!((sent.statements, sent.round_trips), (0, 0));
        Ok(())
    })?
}

/// A `ref_many` written as a delta (`{"add": [...], "remove": [...]}`) keeps every link it does not
/// name: a record reaches 5,000 links in requests of at most 1,000 ids each, loses exactly the ones
/// removed, and keeps them all through a write of another field. The whole-set form stays at most
/// 1,000 ids.
#[test]
fn a_record_holds_any_number_of_links_written_as_deltas() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let id = s
            .create(ACME, USER, "demo:item", &json!({ "title": "Linked" }))
            .await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_tag (tenant_id, name)
               SELECT {t}, 'link ' || g FROM generate_series(1, 5000) AS g"
        ))
        .await?;
        let body = json!({ "fields": ["name"], "limit": 10_000 });
        let (tags, _) = walk(&s, USER, "demo:tag", "search", &body).await?;
        let tags: Vec<i64> = tags.into_iter().take(5000).collect();
        assert_eq!(tags.len(), 5000);
        for chunk in tags.chunks(1000) {
            let (status, answer) =
                patch_values(&s, id, json!({ "tags": { "add": chunk } })).await?;
            assert_eq!(status, StatusCode::OK, "{answer}");
        }
        let all: BTreeSet<i64> = tags.iter().copied().collect();
        let held: BTreeSet<i64> = links_of(&s, id).await?.into_iter().collect();
        assert_eq!(held, all);
        // Adding links already held changes nothing; removing ten keeps the other 4,990.
        let removed: BTreeSet<i64> = tags[100..110].iter().copied().collect();
        let body = json!({
            "version": version_of(&s, id).await?,
            "values": { "tags": { "add": &tags[..5], "remove": &tags[100..110] } },
        });
        let (answer, sent) = measure(s.patch(ACME, USER, "demo:item", id, &body)).await;
        let (status, answer) = answer?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        // Rule 17: what an update of one field sends (7, as `PATCH` in roundtrips.rs) plus one
        // readable check over add and remove, the delete and the links of `add` held (no insert).
        Budget {
            statements: 10,
            round_trips: 9,
        }
        .check("a link delta", sent)?;
        let want: BTreeSet<i64> = all.difference(&removed).copied().collect();
        let held: BTreeSet<i64> = links_of(&s, id).await?.into_iter().collect();
        assert_eq!((held.len(), &held), (4990, &want));
        // A write of another field leaves every link alone.
        let (status, answer) = patch_values(&s, id, json!({ "title": "Still linked" })).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(links_of(&s, id).await?.len(), 4990);
        // The whole set stays at most 1,000 ids, refused above (nothing written).
        let (status, answer) = patch_values(&s, id, json!({ "tags": &tags[..1001] })).await?;
        assert_eq!(
            err(&(status, answer)),
            (StatusCode::BAD_REQUEST, "ZN-H412", Some("/values/tags"))
        );
        assert_eq!(links_of(&s, id).await?.len(), 4990);
        // A whole set never reads the record's links into the server: replacing 4,990 links by
        // 1,000 (ten of them new) and then those by 15 (five new) send the same statements, one
        // removal, one look-up of the listed ids, one insert, whatever the record holds.
        let whole = |ids: Vec<i64>| {
            let s = &s;
            async move {
                let body =
                    json!({ "version": version_of(s, id).await?, "values": { "tags": &ids } });
                let (answer, sent) = measure(s.patch(ACME, USER, "demo:item", id, &body)).await;
                let (status, answer) = answer?;
                if status != StatusCode::OK {
                    return Err(format!("whole set: {status} {answer}").into());
                }
                Ok::<_, Box<dyn std::error::Error>>(sent)
            }
        };
        let big = whole(tags[..1000].to_vec()).await?;
        let few: Vec<i64> = tags[..10]
            .iter()
            .chain(&tags[4000..4005])
            .copied()
            .collect();
        let small = whole(few.clone()).await?;
        // The update's seven, the readable check, the removal, the look-up, the insert.
        let budget = Budget {
            statements: 11,
            round_trips: 10,
        };
        budget.check("a whole set of 1,000 over 4,990 links", big)?;
        budget.check("a whole set of 15 over 1,000 links", small)?;
        let held: BTreeSet<i64> = links_of(&s, id).await?.into_iter().collect();
        assert_eq!(held, few.into_iter().collect::<BTreeSet<i64>>());
        Ok(())
    })?
}

/// Every tag `id` links to, walked to the end.
async fn links_of(s: &Server, id: i64) -> Result<Vec<i64>> {
    show_more(s, id, "tags", None, &json!({ "limit": 10_000 })).await
}

/// `PATCH` item `id` with `values`, at the version it has now.
async fn patch_values(s: &Server, id: i64, values: Json) -> Result<(StatusCode, Json)> {
    let body = json!({ "version": version_of(s, id).await?, "values": values });
    s.patch(ACME, USER, "demo:item", id, &body).await
}

/// The version item `id` has now.
async fn version_of(s: &Server, id: i64) -> Result<Json> {
    let (status, one) = s.get(ACME, USER, "demo:item", id).await?;
    if status != StatusCode::OK {
        return Err(format!("read {id}: {status} {one}").into());
    }
    Ok(one["record"]["version"].clone())
}
