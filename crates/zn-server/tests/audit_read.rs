//! The audit log's read model end to end (docs/decisions.md 7.7 "Reading"), on the spec examples
//! (`common::shop`) with the `x-test-user` header layer:
//!
//! - only an account-wide administrator (Mia: the update right on users, no record rule) reads the
//!   log; every other caller gets exactly the answer of a path no route serves, its body unread and
//!   nothing sent to the database;
//! - a search pages newest first through every record of the caller's tenant only, by its `next`
//!   cursor, each page one statement, with a capped count; the count route answers capped or exact;
//! - each filter narrows the read; a value the read does not take is `400 ZN-A579` at its pointer,
//!   and nothing is sent.

mod common;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use common::shop::{ALICE, BOB, MIA, STRANGER, shop};
use common::{ACME, BETA, Result, Server};
use serde_json::{Value as Json, json};
use zn_sql::audit::{self, Body as Record, BodyLimit, Kind, Via};
use zn_sql::query::TenantId;
use zn_sql::{End, Item, Wave};
use zn_testkit::{Budget, measure};

const SEARCH: &str = "/api/v1/audit/search";
const COUNT: &str = "/api/v1/audit/count";

const NONE: Budget = Budget {
    statements: 0,
    round_trips: 0,
};
const ONE: Budget = Budget {
    statements: 1,
    round_trips: 1,
};

/// Appends one record to `tenant`'s chain, committed alone.
async fn append(s: &Server, tenant: TenantId, body: &Record) -> Result {
    let tx = s.db.db().begin(tenant).await?;
    let mut wave = Wave::new();
    wave.push(Item::Fixed(audit::append(
        tenant,
        body,
        BodyLimit::default(),
    )?));
    tx.finish(wave, End::Commit).await?;
    Ok(())
}

/// Acme: seven records, `n` 1 to 7, every odd one a `user.disable` by user 3 about
/// `base:user/2`, the even ones `password.reset` by user 3 about `base:user/1`; Beta: one record.
async fn seed(s: &Server) -> Result {
    for n in 1..=7_i64 {
        let mut detail = serde_json::Map::new();
        detail.insert("n".to_owned(), json!(n));
        let (kind, subject) = if n % 2 == 1 {
            (Kind::UserDisable, "base:user/2")
        } else {
            (Kind::PasswordReset, "base:user/1")
        };
        let body = Record::new(kind, Some(3), Via::named("api")?, Some(subject), detail)?;
        append(s, s.acme, &body).await?;
    }
    let body = Record::new(
        Kind::UserDisable,
        Some(3),
        Via::named("api")?,
        Some("base:user/2"),
        serde_json::Map::new(),
    )?;
    append(s, s.beta, &body).await
}

/// One request on Acme first, so the host and time-zone caches are filled as in a running server
/// and the measured calls count only their own statements.
async fn warm(s: &Server) -> Result {
    let (status, found) = post(s, COUNT, MIA, &json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{found}");
    Ok(())
}

/// Sends `body` (raw text, so a broken one can be sent too) to `path` on `host` as `user`.
async fn send(
    s: &Server,
    host: &str,
    path: &str,
    user: &str,
    body: &str,
) -> Result<(StatusCode, HeaderMap, Json)> {
    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, host)
        .header("x-test-user", user)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))?;
    s.send(req).await
}

async fn post(s: &Server, path: &str, user: &str, body: &Json) -> Result<(StatusCode, Json)> {
    let (status, _, json) = send(s, ACME, path, user, &body.to_string()).await?;
    Ok((status, json))
}

/// An answer without its request id, which differs per request.
fn bare(mut body: Json) -> Json {
    if let Some(o) = body.as_object_mut() {
        o.remove("request");
    }
    body
}

fn header_names(h: &HeaderMap) -> Vec<String> {
    let mut names: Vec<String> = h.keys().map(|k| k.as_str().to_owned()).collect();
    names.sort();
    names
}

fn ns(body: &Json) -> Vec<i64> {
    body["records"].as_array().map_or_else(Vec::new, |rs| {
        rs.iter()
            .filter_map(|r| r["detail"]["n"].as_i64())
            .collect()
    })
}

#[test]
fn only_an_account_wide_administrator_reads_the_log_and_it_is_missing_for_others() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        seed(&s).await?;
        warm(&s).await?;
        // What a path no route serves answers, signed in as Mia.
        let (missing_status, missing_headers, missing) =
            send(&s, ACME, "/api/v1/audit/nothing", MIA, "{}").await?;
        assert_eq!(missing_status, StatusCode::NOT_FOUND);
        assert_eq!(missing["code"], json!("ZN-H418"));
        for user in [ALICE, BOB, STRANGER] {
            for path in [SEARCH, COUNT] {
                // A valid body, a refused one and a broken one: the body is never read.
                for body in ["{}", "{\"kind\": \"nothing\"}", "{not json"] {
                    let (answer, sent) = measure(send(&s, ACME, path, user, body)).await;
                    let (status, headers, found) = answer?;
                    assert_eq!(status, missing_status, "{user} {path} {body}: {found}");
                    assert_eq!(bare(found), bare(missing.clone()), "{user} {path} {body}");
                    assert_eq!(
                        header_names(&headers),
                        header_names(&missing_headers),
                        "{user} {path} {body}"
                    );
                    NONE.check(&format!("{user} {path}"), sent)?;
                }
            }
        }
        let (status, found) = post(&s, SEARCH, MIA, &json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(ns(&found), vec![7, 6, 5, 4, 3, 2, 1]);
        let first = &found["records"][0];
        assert_eq!(
            bare(first.clone()),
            json!({
                "seq": 7, "at": first["at"], "kind": "user.disable", "actor": 3, "via": "api",
                "subject": "base:user/2", "detail": {"n": 7},
            })
        );
        assert!(
            first["at"].as_str().is_some_and(|a| a.ends_with('Z')),
            "{first}"
        );
        assert_eq!(found["more"], json!(false));
        assert!(found.get("next").is_none(), "{found}");
        // Beta's log is Beta's own: Mia there reads its one record, never Acme's.
        let (_, _, beta) = send(&s, BETA, SEARCH, MIA, "{}").await?;
        assert_eq!(beta["records"].as_array().map(Vec::len), Some(1), "{beta}");
        Ok(())
    })?
}

#[test]
fn a_search_pages_by_its_cursor_one_statement_each_and_counts() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        seed(&s).await?;
        warm(&s).await?;
        let mut body = json!({ "limit": 3, "count": true });
        let mut all = Vec::new();
        let mut pages = 0;
        loop {
            let (answer, sent) = measure(post(&s, SEARCH, MIA, &body)).await;
            let (status, found) = answer?;
            assert_eq!(status, StatusCode::OK, "{found}");
            ONE.check("an audit page", sent)?;
            assert_eq!(
                (found["count"].clone(), found["capped"].clone()),
                (json!(7), json!(false))
            );
            all.extend(ns(&found));
            pages += 1;
            match found.get("next") {
                Some(next) => {
                    assert_eq!(found["more"], json!(true));
                    body["after"] = next.clone();
                }
                None => break,
            }
            assert!(pages < 10, "the pages did not end");
        }
        assert_eq!((all, pages), (vec![7, 6, 5, 4, 3, 2, 1], 3));
        // A limit past ZN_PAGE_MAX is a full page, never refused.
        let (status, found) = post(&s, SEARCH, MIA, &json!({ "limit": 4_000_000_000_u32 })).await?;
        assert_eq!((status, ns(&found).len()), (StatusCode::OK, 7), "{found}");
        // The count route: capped by default, exact on request.
        let (answer, sent) =
            measure(post(&s, COUNT, MIA, &json!({ "kind": "password.reset" }))).await;
        assert_eq!(answer?.1, json!({ "count": 3, "capped": false }));
        ONE.check("an audit count", sent)?;
        let (answer, sent) = measure(post(&s, COUNT, MIA, &json!({ "exact": true }))).await;
        assert_eq!(answer?.1, json!({ "count": 7, "capped": false }));
        ONE.check("an exact audit count", sent)?;
        Ok(())
    })?
}

#[test]
fn each_filter_narrows_the_read_and_a_bad_value_is_refused_before_anything_is_sent() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        seed(&s).await?;
        warm(&s).await?;
        let read = |body: Json| {
            let s = &s;
            async move {
                let (status, found) = post(s, SEARCH, MIA, &body).await?;
                assert_eq!(status, StatusCode::OK, "{body}: {found}");
                Ok::<_, Box<dyn std::error::Error>>(found)
            }
        };
        assert_eq!(
            ns(&read(json!({ "kind": "user.disable" })).await?),
            vec![7, 5, 3, 1]
        );
        assert_eq!(
            ns(&read(json!({ "subject": "base:user/1" })).await?),
            vec![6, 4, 2]
        );
        assert_eq!(
            ns(&read(json!({ "actor": 3, "kind": "password.reset" })).await?),
            vec![6, 4, 2]
        );
        assert_eq!(ns(&read(json!({ "actor": 4 })).await?), Vec::<i64>::new());
        let all = read(json!({})).await?;
        let at = |n: usize| all["records"][7 - n]["at"].clone();
        assert_eq!(
            ns(&read(json!({ "from": at(3), "to": at(6) })).await?),
            vec![5, 4, 3]
        );
        for (body, pointer) in [
            (json!({ "kind": "user.made" }), "/kind"),
            (json!({ "actor": 0 }), "/actor"),
            (json!({ "subject": "" }), "/subject"),
            (json!({ "from": "2026-01-01" }), "/from"),
            (json!({ "to": "later" }), "/to"),
            (json!({ "after": "12" }), "/after"),
        ] {
            let (answer, sent) = measure(post(&s, SEARCH, MIA, &body)).await;
            let (status, found) = answer?;
            assert_eq!(
                (status, found["code"].clone(), found["pointer"].clone()),
                (StatusCode::BAD_REQUEST, json!("ZN-A579"), json!(pointer)),
                "{body}: {found}"
            );
            NONE.check("a refused audit search", sent)?;
        }
        let (status, found) = post(&s, SEARCH, MIA, &json!({ "order": [] })).await?;
        assert_eq!(
            (status, &found["code"]),
            (StatusCode::BAD_REQUEST, &json!("ZN-H402"))
        );
        let (status, found) = post(&s, COUNT, MIA, &json!({ "limit": 3 })).await?;
        assert_eq!(
            (status, &found["code"]),
            (StatusCode::BAD_REQUEST, &json!("ZN-H402"))
        );
        Ok(())
    })?
}
