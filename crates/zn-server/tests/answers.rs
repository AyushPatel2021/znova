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
use common::shop::{ALICE, MIA, companies_readable, shop, shop_patched};
use common::{ACME, BETA, MANAGER, OTHER, Result, Server, USER, err};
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
        let s = shop_patched(zn_sql::db::LOCK_CAP, &companies_readable).await?;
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
        // A caller who reads the two lists' models: the lists are left out for being many, not unread.
        let s = shop_patched(zn_sql::db::LOCK_CAP, &companies_readable).await?;
        let (status, found) = s.post(ACME, MIA, "base:user", "search", &json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        let first = &found["records"][0];
        assert!(first["name"].is_string(), "{first}");
        for absent in ["roles", "companies"] {
            assert!(first.get(absent).is_none(), "{absent} in {first}");
        }
        let (_, found) = s
            .post(ACME, MIA, "base:user", "read", &json!({ "ids": [1] }))
            .await?;
        assert!(found["records"][0].get("companies").is_none(), "{found}");
        let (_, found) = s
            .post(
                ACME,
                MIA,
                "base:user",
                "search",
                &json!({ "fields": ["name", "companies"] }),
            )
            .await?;
        assert!(found["records"][0]["companies"].is_array(), "{found}");
        let (status, one) = s.get(ACME, MIA, "base:user", 1).await?;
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
        // A caller with no right on the model learns nothing of its fields: every name answers like
        // an unknown model.
        let nobody = "1;demo:none";
        let unknown = s
            .call(
                Method::POST,
                ACME,
                &format!("/api/v1/models/demo:nope/records/{id}/related/nothing"),
                Some(nobody),
                Some(&json!({})),
            )
            .await?;
        assert_eq!(err(&unknown), (StatusCode::NOT_FOUND, "ZN-H405", None));
        for field in ["tags", "title", "nothing"] {
            let answer = post(field, nobody, json!({})).await?;
            assert_eq!(err(&answer), err(&unknown), "{field}");
        }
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
/// a nullable whole number. Then the orders whose cursor is one row comparison (one direction, no
/// nullable term, `zn_sql::keyset`): the default order (a required title with duplicates, then
/// `id`), `created_at` alone (every row tied), both descending with `id` descending, and both
/// descending alone (`id` descending appended, every term `NULLS FIRST`). Walked 7 rows at a time,
/// every one of the ten orders gives exactly the ids of one big read in the same order, each once.
#[test]
fn keyset_pages_follow_real_sorts_with_duplicates_and_nulls() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, ratio, seen_at, weight, created_by)
               SELECT {t}, 'item ' || g % 50,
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
            json!([]),
            json!([{ "field": "created_at" }]),
            json!([{ "field": "title", "desc": true }, { "field": "id", "desc": true }]),
            json!([{ "field": "created_at", "desc": true }, { "field": "id", "desc": true }]),
            json!([{ "field": "title", "desc": true }]),
            json!([{ "field": "created_at", "desc": true }]),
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

// ── bytes and memory in flight (C5b) ──

/// `count` items of `demo:item` for `tenant`, each with a body of `bytes` characters (`marker`
/// leading it) and titles `i001`, `i002`, ...
async fn bodies(s: &Server, tenant: i64, count: usize, bytes: usize, marker: &str) -> Result {
    s.owner(&format!(
        "INSERT INTO demo_item (tenant_id, title, body, created_by)
           SELECT {tenant}, 'i' || lpad(g::text, 3, '0'), '{marker}' || repeat('b', {bytes}), 7
           FROM generate_series(1, {count}) AS g"
    ))
    .await
}

/// 100 records of 1 MiB with `limit` 10,000 pass the default 16 MiB byte budget: each page ends
/// before the row that would pass it and carries `next` (one statement a page), and the cursor walks
/// every record once; a read by ids does the same with the same ids.
#[test]
fn an_answer_past_the_byte_budget_is_a_page_whose_cursor_walks_every_row() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // The warm-up fills the host and time-zone caches, as in a running server.
        s.post(ACME, USER, "demo:tag", "search", &json!({ "limit": 1 }))
            .await?;
        bodies(&s, s.acme.0, 100, 1 << 20, "").await?;
        let asked = json!({ "fields": ["title", "body"], "limit": 10_000 });
        let (found, pages) = walk(&s, USER, "demo:item", "search", &asked).await?;
        once(&found, 100)?;
        assert!(pages.len() >= 7, "pages of at most 16 MiB: {pages:?}");
        assert!(pages.iter().all(|n| (1..=16).contains(n)), "{pages:?}");
        let asked = json!({ "ids": found, "fields": ["title", "body"] });
        let (read, pages) = walk(&s, USER, "demo:item", "read", &asked).await?;
        once(&read, 100)?;
        assert!(pages.len() >= 7, "{pages:?}");
        Ok(())
    })?
}

/// A record whose own value is over the byte budget is answered, never refused: the value reads
/// `null` and the `deferred` side table gives its size (never its content), the rest of the record
/// as usual, on `search`, `GET`, a write's answer and a page of one related list.
#[test]
fn a_value_over_the_byte_budget_is_answered_deferred() -> Result {
    zn_sql::block_on(async {
        let s = Server::with_pool(&|c| c.answer_bytes = 64 * 1024).await?;
        let canary = "CANARY-7f3a91";
        bodies(&s, s.acme.0, 1, 100_000, canary).await?;
        let (status, found) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({ "fields": ["body"] }),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        let record = &found["records"][0];
        let size = 100_000 + canary.len();
        let id = record["id"].as_i64().ok_or("no id")?;
        assert_eq!(record["body"], Json::Null, "{found}");
        assert_eq!(
            found["deferred"],
            json!({ "body": { id.to_string(): size } })
        );
        assert_eq!(record["title"], Json::Null, "not asked for");
        assert!(!found.to_string().contains(canary));
        let (status, one) = s.get(ACME, USER, "demo:item", id).await?;
        assert_eq!(status, StatusCode::OK, "{one}");
        assert_eq!(one["record"]["title"], json!("i001"));
        assert_eq!(one["record"]["body"], Json::Null);
        assert_eq!(one["deferred"]["body"][id.to_string()], json!(size));
        assert!(!one.to_string().contains(canary));
        // A write's answer tells the same, so writing the record back never sends `null` for it.
        let (status, wrote) = s
            .patch(
                ACME,
                USER,
                "demo:item",
                id,
                &json!({ "version": 1, "values": { "title": "i001b" } }),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{wrote}");
        assert_eq!(wrote["record"]["title"], json!("i001b"));
        assert_eq!(wrote["record"]["body"], Json::Null);
        assert_eq!(wrote["deferred"]["body"][id.to_string()], json!(size));
        assert!(!wrote.to_string().contains(canary));
        // A page of one related list keeps its first row, its long text deferred, and moves on.
        // Note texts are unique, so each of the three ends in its own digit.
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_note (tenant_id, item, text)
               SELECT {t}, {id}, repeat('n', 99999) || g FROM generate_series(1, 3) g"
        ))
        .await?;
        let path = format!("/api/v1/models/demo:item/records/{id}/related/notes");
        let mut body = json!({ "fields": ["text"], "limit": 10 });
        let mut seen = Vec::new();
        loop {
            let (status, page) = s
                .call(Method::POST, ACME, &path, Some(USER), Some(&body))
                .await?;
            assert_eq!(status, StatusCode::OK, "{page}");
            let rows = page["records"].as_array().cloned().unwrap_or_default();
            assert_eq!(rows.len(), 1, "{page}");
            assert_eq!(rows[0]["text"], Json::Null);
            let row = rows[0]["id"].as_i64().ok_or("no row id")?.to_string();
            assert_eq!(page["deferred"], json!({ "text": { row: 100_000 } }));
            seen.extend(ids(&page["records"]));
            match &page["next"] {
                Json::String(next) => body["after"] = json!(next),
                _ => break,
            }
            assert!(seen.len() <= 3, "the pages move on: {seen:?}");
        }
        once(&seen, 3)?;
        Ok(())
    })?
}

/// A search on `host` whose response is kept unread, so its answer memory stays held.
async fn held(s: &Server, host: &str) -> Result<axum::response::Response> {
    use tower::ServiceExt as _;
    let req = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/api/v1/models/demo:item/search")
        .header(axum::http::header::HOST, host)
        .header("x-test-user", USER)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(
            json!({ "fields": ["title"], "limit": 1 }).to_string(),
        ))?;
    Ok(s.app.clone().oneshot(req).await?)
}

/// The answer memory is shared fairly: an answer holds its memory until its body is written, a
/// tenant holding its half waits a second and answers `503 ZN-H452` with `Retry-After` and nothing
/// sent, while another tenant's read still gets memory; once the bodies are written it reads again.
#[test]
fn answer_memory_is_held_until_written_and_a_tenant_takes_at_most_half() -> Result {
    zn_sql::block_on(async {
        // Six permits of 64 KiB: three a tenant.
        let s = Server::with_pool(&|c| {
            c.answer_bytes = 64 * 1024;
            c.answer_memory = 6 * 64 * 1024;
        })
        .await?;
        bodies(&s, s.acme.0, 3, 10, "").await?;
        bodies(&s, s.beta.0, 1, 10, "").await?;
        let mut kept = Vec::new();
        for _ in 0..3 {
            let r = held(&s, ACME).await?;
            assert_eq!(r.status(), StatusCode::OK);
            kept.push(r);
        }
        assert_eq!(
            s.state.db().answers().in_use,
            3,
            "held by the unwritten bodies"
        );
        let started = std::time::Instant::now();
        let (answer, sent) = measure(s.post(ACME, USER, "demo:item", "search", &json!({}))).await;
        let answer = answer?;
        assert_eq!(
            err(&answer),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H452", None),
            "{}",
            answer.1
        );
        assert!(started.elapsed() >= std::time::Duration::from_millis(900));
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a read refused for memory", sent)?;
        let busy = held(&s, ACME).await?;
        assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            busy.headers()
                .get("retry-after")
                .map(|v| v.as_bytes().to_vec()),
            Some(b"1".to_vec())
        );
        let (status, other) = s
            .post(BETA, USER, "demo:item", "search", &json!({}))
            .await?;
        assert_eq!(status, StatusCode::OK, "{other}");
        // Writing the bodies gives the memory back.
        for r in kept {
            axum::body::to_bytes(r.into_body(), usize::MAX).await?;
        }
        assert_eq!(s.state.db().answers().in_use, 0);
        let (status, _) = s
            .post(ACME, USER, "demo:item", "search", &json!({}))
            .await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    })?
}

/// A search on `host` asking `asked`, its response kept unread so its answer memory stays held.
async fn unread(s: &Server, host: &str, asked: &Json) -> Result<axum::response::Response> {
    use tower::ServiceExt as _;
    let req = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/api/v1/models/demo:item/search")
        .header(axum::http::header::HOST, host)
        .header("x-test-user", USER)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(asked.to_string()))?;
    Ok(s.app.clone().oneshot(req).await?)
}

/// Follows `next` of `verb` on `demo:item` from `asked`: every page.
async fn pages(s: &Server, verb: &str, asked: &Json) -> Result<Vec<Json>> {
    let mut body = asked.clone();
    let mut out = Vec::new();
    loop {
        let (status, page) = s.post(ACME, USER, "demo:item", verb, &body).await?;
        if status != StatusCode::OK {
            return Err(format!("{verb} {body}: {status} {page}").into());
        }
        let next = page["next"].clone();
        out.push(page);
        match next {
            Json::String(next) => body["after"] = json!(next),
            Json::Null => return Ok(out),
            other => return Err(format!("next is {other}").into()),
        }
        if out.len() > 100 {
            return Err("the pages do not end".into());
        }
    }
}

/// Values count as the JSON they become: 12 records of 5,000 control characters (30,000 bytes each
/// as JSON, 5,000 on the wire) on a 64 KiB budget come two to a page, every body within the
/// budget, and the answer memory held covers the body until it is written.
#[test]
fn every_page_stays_within_the_byte_budget_as_json() -> Result {
    zn_sql::block_on(async {
        const BUDGET: usize = 64 * 1024;
        let s = Server::with_pool(&|c| c.answer_bytes = 64 * 1024).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, body, created_by)
               SELECT {t}, 'c' || lpad(g::text, 3, '0'), repeat(chr(1), 5000), 7
               FROM generate_series(1, 12) AS g"
        ))
        .await?;
        let asked = json!({ "fields": ["title", "body"], "limit": 100 });
        let walked = pages(&s, "search", &asked).await?;
        let mut seen = Vec::new();
        for page in &walked {
            let len = page.to_string().len();
            assert!(len <= BUDGET, "{len} bytes");
            assert!((1..=2).contains(&records(page)), "{page:.200}");
            seen.extend(ids(&page["records"]));
        }
        once(&seen, 12)?;
        let r = unread(&s, ACME, &asked).await?;
        assert_eq!(r.status(), StatusCode::OK);
        let held = u64::from(s.state.db().answers().in_use) * 64 * 1024;
        let body = axum::body::to_bytes(r.into_body(), usize::MAX).await?;
        assert!(
            held >= u64::try_from(body.len())?,
            "{held} < {}",
            body.len()
        );
        // The bytes own the memory: it goes back with the last of them.
        assert!(s.state.db().answers().in_use > 0);
        drop(body);
        assert_eq!(s.state.db().answers().in_use, 0, "freed: given back");
        Ok(())
    })?
}

/// Groups the byte budget ends early carry `next`, and the walk reaches every group once.
#[test]
fn groups_cut_by_bytes_walk_to_every_group() -> Result {
    zn_sql::block_on(async {
        let s = Server::with_pool(&|c| c.answer_bytes = 64 * 1024).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, body, created_by)
               SELECT {t}, 'g', lpad(g::text, 3, '0') || repeat('b', 20000), 7
               FROM generate_series(1, 10) AS g"
        ))
        .await?;
        let mut body = json!({ "group_by": ["body"], "limit": 100 });
        let mut keys = Vec::new();
        let mut sizes = Vec::new();
        loop {
            let (status, page) = s.post(ACME, USER, "demo:item", "group", &body).await?;
            assert_eq!(status, StatusCode::OK, "{page:.300}");
            let groups = page["groups"].as_array().ok_or("no groups")?;
            sizes.push(groups.len());
            for g in groups {
                let key = g["key"][0].as_str().ok_or("no key")?;
                keys.push(key.get(..3).unwrap_or_default().to_owned());
            }
            match &page["next"] {
                Json::String(next) => body["after"] = json!(next),
                _ => break,
            }
            assert!(sizes.len() <= 10, "{sizes:?}");
        }
        let want: Vec<String> = (1..=10).map(|g| format!("{g:03}")).collect();
        assert_eq!(keys, want, "every group once, in order");
        assert!(sizes.iter().all(|n| *n <= 3), "{sizes:?}");
        Ok(())
    })?
}

/// A page the byte budget ends early at tied and NULL sort keys continues after the exact row:
/// the walk by weight (four NULL, four 1, four 2), both ways, reaches every record once.
#[test]
fn a_cut_at_tied_and_null_sort_keys_walks_every_row_once() -> Result {
    zn_sql::block_on(async {
        let s = Server::with_pool(&|c| c.answer_bytes = 64 * 1024).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, body, created_by, weight)
               SELECT {t}, 'w', repeat('b', 20000), 7, (ARRAY[NULL, 1, 2])[1 + g % 3]
               FROM generate_series(1, 12) AS g"
        ))
        .await?;
        for order in [
            json!([{ "field": "weight" }]),
            json!([{ "field": "weight", "desc": true }]),
        ] {
            let asked = json!({ "fields": ["weight", "body"], "order": order, "limit": 100 });
            let walked = pages(&s, "search", &asked).await?;
            assert!(walked.len() >= 4, "{} pages", walked.len());
            let seen: Vec<i64> = walked.iter().flat_map(|p| ids(&p["records"])).collect();
            once(&seen, 12)?;
        }
        Ok(())
    })?
}

/// A record whose related list does not fit beside it keeps what fits, and the `more` cursor walks
/// the rest through `.../related/{field}`: every note once.
#[test]
fn a_fitted_record_continues_its_list_through_related() -> Result {
    zn_sql::block_on(async {
        let s = Server::with_pool(&|c| c.answer_bytes = 64 * 1024).await?;
        bodies(&s, s.acme.0, 1, 10, "").await?;
        let (_, found) = s
            .post(ACME, USER, "demo:item", "search", &json!({ "limit": 1 }))
            .await?;
        let id = found["records"][0]["id"].as_i64().ok_or("no id")?;
        let t = s.acme.0;
        // Six notes of 30,000 characters: two fit a page, never all six.
        s.owner(&format!(
            "INSERT INTO demo_note (tenant_id, item, text)
               SELECT {t}, {id}, repeat('n', 29999) || g FROM generate_series(1, 6) g"
        ))
        .await?;
        let asked = json!({ "ids": [id], "fields": ["title", "notes.text"] });
        let (status, one) = s.post(ACME, USER, "demo:item", "read", &asked).await?;
        assert_eq!(status, StatusCode::OK, "{one:.300}");
        let mut seen = ids(&one["records"][0]["notes"]);
        assert!(seen.len() < 6, "the list was fitted: {}", seen.len());
        let cursor = one["more"]["notes"][id.to_string()]
            .as_str()
            .ok_or("no more cursor")?
            .to_owned();
        let path = format!("/api/v1/models/demo:item/records/{id}/related/notes");
        let mut body = json!({ "fields": ["text"], "after": cursor });
        loop {
            let (status, page) = s
                .call(Method::POST, ACME, &path, Some(USER), Some(&body))
                .await?;
            assert_eq!(status, StatusCode::OK, "{page:.300}");
            seen.extend(ids(&page["records"]));
            match &page["next"] {
                Json::String(next) => body["after"] = json!(next),
                _ => break,
            }
            assert!(seen.len() <= 6, "{seen:?}");
        }
        once(&seen, 6)?;
        Ok(())
    })?
}

/// Every key counts with its value: 100 integer fields with 30-character names (a one-digit value
/// is 35 bytes as JSON against 12 on the wire) and 20 decimals of 60 digits (about twice their
/// wire bytes as text) each walk all 150 rows once on a 64 KiB budget, every body within the
/// budget exactly and covered by the answer memory it holds, and the fullest page at least half
/// the budget. Twenty of the integer fields are renamed after install to 63-byte names (their
/// columns keep the 30-byte ones), so their keys are counted as written, not as stored.
#[test]
fn long_names_and_long_decimals_stay_within_the_byte_budget() -> Result {
    zn_sql::block_on(async {
        const BUDGET: usize = 64 * 1024;
        let columns: Vec<String> = (0..100)
            .map(|i| format!("reading_counter_for_period_{i:03}"))
            .collect();
        let longer: Vec<String> = columns[..20]
            .iter()
            .map(|c| format!("{c}_{}", "r".repeat(32)))
            .collect();
        let renames: Vec<(&str, &str, &str)> = columns
            .iter()
            .zip(&longer)
            .map(|(c, l)| ("demo:wide", c.as_str(), l.as_str()))
            .collect();
        let s = Server::with_renamed(&|c| c.answer_bytes = 64 * 1024, &renames).await?;
        let t = s.acme.0;
        let ints: Vec<String> = longer.iter().chain(&columns[20..]).cloned().collect();
        assert!(longer.iter().all(|l| l.len() == 63));
        let decimals: Vec<String> = (0..20)
            .map(|i| format!("precise_measured_amount_{i:03}"))
            .collect();
        let long = "1234567890123456789012345678901234567890.12345678901234567890";
        let values: Vec<String> = columns
            .iter()
            .map(|_| "g % 10".to_owned())
            .chain(decimals.iter().map(|_| format!("'{long}'::numeric + g")))
            .collect();
        s.owner(&format!(
            "INSERT INTO demo_wide (tenant_id, created_by, {}, {})
               SELECT {t}, 7, {} FROM generate_series(1, 150) AS g",
            columns.join(", "),
            decimals.join(", "),
            values.join(", ")
        ))
        .await?;
        for fields in [&ints, &decimals] {
            let asked = json!({ "fields": fields, "limit": 1000 });
            let walked = written_pages(&s, "demo:wide", "search", &asked).await?;
            let mut seen = Vec::new();
            for (len, page) in &walked {
                assert!(*len <= BUDGET, "{len} bytes over {BUDGET}");
                seen.extend(ids(&page["records"]));
            }
            once(&seen, 150)?;
            let fullest = walked.iter().map(|(len, _)| *len).max().unwrap_or(0);
            assert!(
                walked.len() > 1 && fullest >= BUDGET / 2,
                "{} pages, the fullest {fullest} bytes",
                walked.len()
            );
        }
        Ok(())
    })?
}

/// Follows `next` of `verb` (`search`, `group`) on `model` from `asked`: each page's body length
/// and the page, checking that the answer memory held covers each body until it is freed and
/// that no answer was written longer than zn-sql counted it.
async fn written_pages(
    s: &Server,
    model: &str,
    verb: &str,
    asked: &Json,
) -> Result<Vec<(usize, Json)>> {
    use tower::ServiceExt as _;
    let mut body = asked.clone();
    let mut out = Vec::new();
    loop {
        let req = axum::http::Request::builder()
            .method(Method::POST)
            .uri(format!("/api/v1/models/{model}/{verb}"))
            .header(axum::http::header::HOST, ACME)
            .header("x-test-user", USER)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body.to_string()))?;
        let r = s.app.clone().oneshot(req).await?;
        let status = r.status();
        let held = u64::from(s.state.db().answers().in_use) * 64 * 1024;
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await?;
        let page: Json = serde_json::from_slice(&bytes)?;
        if status != StatusCode::OK {
            return Err(format!("{verb} {body}: {status} {page}").into());
        }
        assert!(
            held >= u64::try_from(bytes.len())?,
            "{held} held < {} written",
            bytes.len()
        );
        assert_eq!(
            zn_server::records::undercounted(),
            0,
            "written over its count"
        );
        let next = page["next"].clone();
        out.push((bytes.len(), page));
        match next {
            Json::String(next) => body["after"] = json!(next),
            Json::Null => return Ok(out),
            other => return Err(format!("next is {other}").into()),
        }
        if out.len() > 100 {
            return Err("the pages do not end".into());
        }
    }
}

/// The parts counted from bounds, checked against what is written: pages of records with two
/// references, a cut list of tags and a cut list of notes each (many small values, so their `refs`
/// and `more` entries weigh), the first record with a value over the budget (`deferred`), and
/// pages of many small groups. Every page is within the 64 KiB budget, and no answer is written
/// longer than zn-sql counted it (`Out::body` compares the two on every answer).
#[test]
fn side_tables_and_group_pages_are_counted_within_the_budget() -> Result {
    zn_sql::block_on(async {
        const BUDGET: usize = 64 * 1024;
        let s = Server::with_pool(&|c| c.answer_bytes = 64 * 1024).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_unit (tenant_id, code) VALUES ({t}, 'kg');
             INSERT INTO demo_group (tenant_id, name) VALUES ({t}, 'first group');
             INSERT INTO demo_tag (tenant_id, name)
               SELECT {t}, 't' || g FROM generate_series(1, 8) AS g;
             INSERT INTO demo_item (tenant_id, title, body, unit, \"group\", created_by)
               SELECT {t}, 'r' || lpad(g::text, 3, '0'),
                      CASE WHEN g = 1 THEN repeat('x', 100000) ELSE 'b' END,
                      (SELECT id FROM demo_unit WHERE tenant_id = {t}),
                      (SELECT id FROM demo_group WHERE tenant_id = {t}), 7
               FROM generate_series(1, 120) AS g;
             INSERT INTO demo_item__tags (tenant_id, source, target)
               SELECT {t}, i.id, g.id FROM demo_item i, demo_tag g
               WHERE i.tenant_id = {t} AND g.tenant_id = {t};
             INSERT INTO demo_note (tenant_id, item, text)
               SELECT {t}, i.id, 'n' || g FROM demo_item i, generate_series(1, 12) AS g
               WHERE i.tenant_id = {t}"
        ))
        .await?;
        let asked = json!({
            "fields": ["title", "body", "unit", "group", "tags", "notes.text"],
            "related_limit": 5,
            "limit": 1000,
        });
        let walked = written_pages(&s, "demo:item", "search", &asked).await?;
        let mut seen = Vec::new();
        for (len, page) in &walked {
            assert!(*len <= BUDGET, "{len} bytes over {BUDGET}");
            seen.extend(ids(&page["records"]));
        }
        once(&seen, 120)?;
        let first = &walked.first().ok_or("no page")?.1;
        assert!(first["deferred"]["body"].is_object(), "{first:.300}");
        for (_, page) in &walked {
            assert!(page["more"]["tags"].is_object() && page["more"]["notes"].is_object());
            assert!(page["refs"]["demo:unit"].is_object(), "{page:.300}");
        }
        assert!(walked.len() > 2, "{} pages", walked.len());
        // Many small groups: 3,000 titles, each a group of its own.
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, body, created_by)
               SELECT {t}, 'g' || lpad(g::text, 5, '0'), 'b', 7
               FROM generate_series(1, 3000) AS g"
        ))
        .await?;
        let asked = json!({ "group_by": ["title"], "limit": 10000 });
        let groups = written_pages(&s, "demo:item", "group", &asked).await?;
        let mut keys = 0;
        for (len, page) in &groups {
            assert!(*len <= BUDGET, "{len} bytes over {BUDGET}");
            keys += page["groups"].as_array().map_or(0, Vec::len);
        }
        assert_eq!(keys, 3120, "every group once");
        assert!(groups.len() > 1, "{} pages", groups.len());
        Ok(())
    })?
}

/// A money field is an unconstrained `numeric`, so a value can be far longer as text than on the
/// wire (`1e-16000`: 10 bytes, 16,002 characters): 40 such records on a 64 KiB budget come a few
/// to a page, counted from the decimal's header before it is decoded, every body within the
/// budget and covered by the memory held, and the walk reaches every record once.
#[test]
fn decimals_far_longer_than_their_wire_bytes_are_counted_before_decoding() -> Result {
    zn_sql::block_on(async {
        const BUDGET: usize = 64 * 1024;
        let s = Server::with_pool(&|c| c.answer_bytes = 64 * 1024).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "WITH u AS (INSERT INTO demo_unit (tenant_id, code) VALUES ({t}, 'big') RETURNING id)
             INSERT INTO demo_price (tenant_id, unit, amount, created_by)
               SELECT {t}, u.id, '1e-16000'::numeric, 7 FROM u, generate_series(1, 40) AS g"
        ))
        .await?;
        let asked = json!({ "fields": ["unit", "amount"], "limit": 1000 });
        let walked = written_pages(&s, "demo:price", "search", &asked).await?;
        let mut seen = Vec::new();
        for (len, page) in &walked {
            assert!(*len <= BUDGET, "{len} bytes over {BUDGET}");
            let n = records(page);
            assert!((1..=4).contains(&n), "{n} records of 16 kB in 64 KiB");
            seen.extend(ids(&page["records"]));
        }
        once(&seen, 40)?;
        let amount = walked[0].1["records"][0]["amount"]
            .as_str()
            .map_or(0, str::len);
        assert_eq!(amount, 16_002);
        Ok(())
    })?
}

/// Whether this test's database ran a statement on `demo_item` whose text holds `needle`, read from
/// `pg_stat_statements` (the extension `dev/compose.yaml` preloads; the text keeps the shape zn-sql
/// rendered, with `$n` for the values).
async fn ran_statement_with(s: &Server, needle: &str) -> bool {
    s.owner(&format!(
        "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stat_statements p JOIN pg_database d \
         ON d.oid = p.dbid WHERE d.datname = current_database() AND p.query LIKE 'SELECT%' AND p.query LIKE '%demo_item%' \
         AND strpos(p.query, '{needle}') > 0) THEN RAISE EXCEPTION 'no such statement'; END IF; \
         END $zn$"
    ))
    .await
    .is_ok()
}

/// The server path really sends the row comparison: a continued page on the default order (a
/// required title, then `id`) holds `(..) > ($n, $n)`, both descending holds `<`, and so does the
/// required title descending alone, whose `id` now follows it and which sorts `DESC NULLS FIRST`
/// (docs/decisions.md section 3 "Tie-break and nulls of a descending order"); a mixed order (title
/// descending, `id` ascending) and an optional field descending keep the nested form and nulls
/// last. If `Keys::nullable` turned true for a required field the walks of the test above would
/// still pass; only the statement text shows it.
#[test]
fn a_continued_page_sends_the_row_comparison_only_when_the_order_allows_it() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, created_by)
               SELECT {t}, 'item ' || g % 5, 7 FROM generate_series(1, 30) AS g"
        ))
        .await?;
        s.owner("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
            .await?;
        s.post(ACME, USER, "demo:item", "search", &json!({ "limit": 1 }))
            .await?;
        let cases = [
            (json!([]), Some(") > ("), false),
            (
                json!([{ "field": "title", "desc": true }, { "field": "id", "desc": true }]),
                Some(") < ("),
                true,
            ),
            (
                json!([{ "field": "title", "desc": true }]),
                Some(") < ("),
                true,
            ),
            (
                json!([{ "field": "title", "desc": true }, { "field": "id" }]),
                None,
                false,
            ),
            (json!([{ "field": "weight", "desc": true }]), None, false),
        ];
        for (order, row, nulls_first) in cases {
            s.owner("SELECT pg_stat_statements_reset()").await?;
            let body = json!({ "order": order, "fields": ["title"], "limit": 7 });
            let (found, _) = walk(&s, USER, "demo:item", "search", &body).await?;
            assert_eq!(found.len(), 30, "{order}");
            for sign in [") > (", ") < ("] {
                assert_eq!(
                    ran_statement_with(&s, sign).await,
                    row == Some(sign),
                    "{order}: a statement with `{sign}`"
                );
            }
            assert_eq!(
                ran_statement_with(&s, "NULLS FIRST").await,
                nulls_first,
                "{order}: nulls first"
            );
        }
        Ok(())
    })?
}

/// A cursor taken before the change of an order whose appended `id` flipped (`["-title", "id"]`
/// then, `["-title", "-id"]` now) is `400 ZN-H457` with the fix to start again, before any
/// statement: never a page in the wrong order. The caller may still send `id` ascending itself to
/// keep the old order, and its cursors keep working.
#[test]
fn a_cursor_of_the_old_descending_order_is_refused_before_any_statement() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, created_by)
               SELECT {t}, 'item ' || g % 5, 7 FROM generate_series(1, 30) AS g"
        ))
        .await?;
        s.post(ACME, USER, "demo:item", "search", &json!({ "limit": 1 }))
            .await?;
        // The cursor `["-title"]` gave before: its order named `id` ascending.
        let old_order = json!([{ "field": "title", "desc": true }, { "field": "id" }]);
        let (status, page) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({ "order": old_order, "limit": 7 }),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let old = page["next"].as_str().ok_or("no next")?.to_owned();
        let asked = json!({
            "order": [{ "field": "title", "desc": true }],
            "limit": 7,
            "after": old,
        });
        let (answer, sent) = measure(s.call(
            Method::POST,
            ACME,
            "/api/v1/models/demo:item/search",
            Some(USER),
            Some(&asked),
        ))
        .await;
        let answer = answer?;
        let (status, code, at) = err(&answer);
        assert_eq!(
            (status, code, at),
            (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after"))
        );
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("an old cursor", sent)?;
        // A cursor of an instance that reads `title` as optional (a rolling deploy of the field made
        // optional: it sorts nulls last and names `title` without the mark) is refused the same way,
        // so a walk never crosses the two placements.
        let theirs = base64url(
            json!({"m": "demo:item", "f": null, "o": ["-title", "-id"], "k": ["item 1", 1]})
                .to_string()
                .as_bytes(),
        );
        let asked = json!({
            "order": [{ "field": "title", "desc": true }],
            "limit": 7,
            "after": theirs,
        });
        let (answer, sent) = measure(s.call(
            Method::POST,
            ACME,
            "/api/v1/models/demo:item/search",
            Some(USER),
            Some(&asked),
        ))
        .await;
        let answer = answer?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H457", Some("/after"))
        );
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a cursor of the other placement", sent)?;
        // Ours names the mark, and walks.
        let (status, page) = s
            .post(
                ACME,
                USER,
                "demo:item",
                "search",
                &json!({ "order": [{ "field": "title", "desc": true }], "limit": 7 }),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let ours = page["next"].as_str().ok_or("no next")?;
        let ours = unbase64url(ours).ok_or("not base64url")?;
        let ours: Json = serde_json::from_slice(&ours)?;
        assert_eq!(ours["o"], json!(["-title nulls first", "-id"]));
        // The old order sent in full keeps paging with it.
        let continued = json!({ "order": old_order, "limit": 7, "after": old });
        let (status, next) = s
            .post(ACME, USER, "demo:item", "search", &continued)
            .await?;
        assert_eq!(status, StatusCode::OK, "{next}");
        assert_eq!(records(&next), 7);
        Ok(())
    })?
}

/// base64url without padding (RFC 4648 section 5), as the server writes cursors, to make one an
/// instance of another release would write.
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

/// The bytes of base64url `text` without padding; `None` for anything else.
fn unbase64url(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bits = 0u32;
    let mut held = 0;
    let mut out = Vec::new();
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

/// A server with 60 items of `created_by` 7, 8, 9 or null (ties and a null group), and `budget` as
/// `ZN_KEYSET_SPLIT_BRANCHES`; the same rows and ids on every call.
async fn split_server(budget: usize) -> Result<Server> {
    let s = Server::new().await?;
    s.state.set_reads(zn_server::records::Reads {
        keyset_split_branches: budget,
        ..zn_server::records::Reads::default()
    });
    assert_eq!(s.state.reads().keyset_split_branches, budget);
    let t = s.acme.0;
    s.owner(&format!(
        "INSERT INTO demo_item (tenant_id, title, weight, created_by)
           SELECT {t}, 'item ' || g % 5, g % 4,
             CASE WHEN g % 4 = 0 THEN NULL ELSE 7 + g % 3 END
           FROM generate_series(1, 60) AS g"
    ))
    .await?;
    s.owner("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await?;
    Ok(s)
}

/// Keyset pages split by runs (docs/decisions.md section 3 "Keyset pages split by runs"): a
/// continued page in an order whose nullable first term an index holds (`created_by`, the filter
/// path `own_items` declares, `(created_by, id)`) sends the chain of branches, and walks every row
/// once in the order of one big read, across the null group; a caller's order no index holds
/// (`weight`) and one the index holds only the wrong way round (`created_by` descending, nulls last)
/// send the nested form; with `ZN_KEYSET_SPLIT_BRANCHES=1` nothing is split. A cursor of either
/// instance gives the same page on the other, so a walk across a rolling change reads every row once.
#[test]
fn a_continued_page_is_split_by_runs_only_where_an_index_holds_them() -> Result {
    zn_sql::block_on(async {
        let split = split_server(9).await?;
        let nested = split_server(1).await?;
        let by = |order: &Json, limit: u32| json!({ "order": order, "fields": ["title"], "limit": limit });
        let held = json!([{ "field": "created_by" }]);
        for (order, chained) in [
            (held.clone(), true),
            (json!([{ "field": "weight" }]), false),
            (json!([{ "field": "created_by", "desc": true }]), false),
        ] {
            let mut walks = Vec::new();
            for (s, budget) in [(&split, 9), (&nested, 1)] {
                s.owner("SELECT pg_stat_statements_reset()").await?;
                let (_, whole) = s
                    .post(ACME, MANAGER, "demo:item", "search", &by(&order, 1000))
                    .await?;
                let want = ids(&whole["records"]);
                assert_eq!(want.len(), 60, "{order}");
                let (found, sizes) =
                    walk(s, MANAGER, "demo:item", "search", &by(&order, 7)).await?;
                assert_eq!(found, want, "{order} at {budget}: pages {sizes:?}");
                assert_eq!(
                    ran_statement_with(s, "\"zn$b1\" AS MATERIALIZED").await,
                    chained && budget > 1,
                    "{order} at {budget}: the chain"
                );
                walks.push(found);
            }
            assert_eq!(walks[0], walks[1], "{order}");
        }
        // Every cursor of the walk gives the same page on both instances.
        let mut body = by(&held, 7);
        loop {
            let (_, mine) = split
                .post(ACME, MANAGER, "demo:item", "search", &body)
                .await?;
            let (_, theirs) = nested
                .post(ACME, MANAGER, "demo:item", "search", &body)
                .await?;
            assert_eq!(ids(&mine["records"]), ids(&theirs["records"]), "{body}");
            assert_eq!(mine["next"], theirs["next"], "{body}");
            match &mine["next"] {
                Json::String(next) => body["after"] = json!(next),
                _ => break,
            }
        }
        // The chain answers the count of the rows from the cursor on, as the nested form does.
        let (_, first) = split
            .post(ACME, MANAGER, "demo:item", "search", &by(&held, 20))
            .await?;
        let mut counted = by(&held, 7);
        counted["after"] = first["next"].clone();
        counted["count"] = json!(true);
        let (_, mine) = split
            .post(ACME, MANAGER, "demo:item", "search", &counted)
            .await?;
        let (_, theirs) = nested
            .post(ACME, MANAGER, "demo:item", "search", &counted)
            .await?;
        assert_eq!(mine["count"], json!(40), "{mine}");
        assert_eq!(mine["count"], theirs["count"]);
        Ok(())
    })?
}

// ── sensitive fields on the record routes (decisions 7.11 "Query model") ──

#[test]
fn a_sensitive_field_takes_only_null_tests_and_lookup_equality_on_every_read_route() -> Result {
    // `contacts:contact.tax_number` is sensitive with a lookup in the spec examples.
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let model = "contacts:contact";
        let search = |body: Json| {
            let s = &s;
            async move { s.post(ACME, ALICE, model, "search", &body).await }
        };
        // The happy path: null tests, and `=` and `in` on the lookup field.
        for filter in [
            json!(["tax_number", "=", null]),
            json!(["tax_number", "!=", null]),
            json!(["tax_number", "=", "NL-0001"]),
            json!(["tax_number", "in", ["NL-0001", "NL-0002"]]),
        ] {
            let (status, body) = search(json!({ "filter": filter })).await?;
            assert_eq!(status, StatusCode::OK, "{filter}: {body}");
        }
        let canary = "canary-tax-7d1f";
        for op in ["<", ">=", "!=", "contains", "icontains", "starts_with"] {
            let answer = search(json!({ "filter": ["tax_number", op, canary] })).await?;
            assert_eq!(
                err(&answer),
                (StatusCode::BAD_REQUEST, "ZN-H687", Some("/filter/0")),
                "{op}: {}",
                answer.1
            );
            assert!(!answer.1.to_string().contains(canary), "{}", answer.1);
        }
        let answer = search(json!({ "filter": ["tax_number", "not_in", [canary]] })).await?;
        assert_eq!(err(&answer).1, "ZN-H687", "{}", answer.1);
        // A sort.
        let answer = search(json!({ "order": [{ "field": "tax_number" }] })).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H687", Some("/order/0/field")),
            "{}",
            answer.1
        );
        // A group, and a measure of it (a count included).
        let group = |body: Json| {
            let s = &s;
            async move { s.post(ACME, ALICE, model, "group", &body).await }
        };
        let answer = group(json!({ "group_by": ["tax_number"] })).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H687", Some("/group_by/0")),
            "{}",
            answer.1
        );
        let answer = group(json!({
            "group_by": ["name"],
            "measures": [{ "agg": "count", "field": "tax_number" }]
        }))
        .await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::BAD_REQUEST,
                "ZN-H687",
                Some("/measures/0/field")
            ),
            "{}",
            answer.1
        );
        let (status, body) = group(json!({ "group_by": ["name"] })).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })?
}
