//! The audit log's read model end to end (docs/decisions.md 7.7 "Reading"), on the spec examples
//! (`common::shop`) with the `x-test-user` header layer:
//!
//! - only an account-wide administrator (Mia: the update right on users, no record rule) reads the
//!   log; every other caller gets exactly the answer of a path no route serves, its body unread and
//!   nothing sent to the database, for any method and with an `Idempotency-Key` too (Mia gets `405`
//!   and `ZN-H470` for those);
//! - a search pages newest first through every record of the caller's tenant only, by its `next`
//!   cursor, each page one statement, with a capped count; the count route answers capped or exact;
//! - each filter narrows the read; a value the read does not take is `400 ZN-A579` at its pointer,
//!   and nothing is sent;
//! - a held tenant and a suspended one are refused like on every route (rule 19);
//! - a record's detail and subject reach no request line and no error answer, only the answer of
//!   the administrator who reads them (a canary).

mod common;

use std::sync::OnceLock;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use common::shop::{ALICE, BOB, MIA, STRANGER, shop};
use common::{ACME, BETA, Result, Server, app_role};
use serde_json::{Value as Json, json};
use zn_obs::queue::Memory;
use zn_server::logging::{self, Format};
use zn_sql::audit::{self, Body as Record, BodyLimit, Kind, Via};
use zn_sql::ddl::{AppRole, FrameworkMigration};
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
    send_as(s, Method::POST, None, (host, path, user), body).await
}

/// [`send`] with `method`, and an `Idempotency-Key` when `key` is given.
async fn send_as(
    s: &Server,
    method: Method,
    key: Option<&str>,
    (host, path, user): (&str, &str, &str),
    body: &str,
) -> Result<(StatusCode, HeaderMap, Json)> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header("x-test-user", user)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(k) = key {
        req = req.header("idempotency-key", k);
    }
    s.send(req.body(Body::from(body.to_owned()))?).await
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
                // Another method, or a request key: still what the missing path answers to the
                // same request, nothing sent.
                for (method, key) in [
                    (Method::GET, None),
                    (Method::HEAD, None),
                    (Method::PUT, None),
                    (Method::PATCH, None),
                    (Method::DELETE, None),
                    (Method::OPTIONS, None),
                    (Method::POST, Some("k-1")),
                ] {
                    let label = format!("{user} {method} {path} {key:?}");
                    let (gone_status, gone_headers, gone) = send_as(
                        &s,
                        method.clone(),
                        key,
                        (ACME, "/api/v1/audit/nothing", user),
                        "{}",
                    )
                    .await?;
                    assert_eq!(gone_status, missing_status, "{label}: {gone}");
                    let (answer, sent) =
                        measure(send_as(&s, method, key, (ACME, path, user), "{}")).await;
                    let (status, headers, found) = answer?;
                    assert_eq!(status, gone_status, "{label}: {found}");
                    assert_eq!(bare(found), bare(gone), "{label}");
                    assert_eq!(
                        header_names(&headers),
                        header_names(&gone_headers),
                        "{label}"
                    );
                    NONE.check(&label, sent)?;
                }
            }
        }
        // Past the gate, Mia is told the method is not served and the key not taken.
        for path in [SEARCH, COUNT] {
            let (status, _, found) =
                send_as(&s, Method::GET, None, (ACME, path, MIA), "{}").await?;
            assert_eq!(
                (status, &found["code"]),
                (StatusCode::METHOD_NOT_ALLOWED, &json!("ZN-H418")),
                "{found}"
            );
            let (status, _, found) =
                send_as(&s, Method::POST, Some("k-1"), (ACME, path, MIA), "{}").await?;
            assert_eq!(
                (status, &found["code"]),
                (StatusCode::BAD_REQUEST, &json!("ZN-H470")),
                "{found}"
            );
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
            // Past what Postgres holds: refused here, never a database error.
            (json!({ "from": "2026-01-01T00:00:00+16:00" }), "/from"),
            (json!({ "after": "253402300800000000.1" }), "/after"),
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

const DEADLINE: Duration = Duration::from_secs(10);

fn across_role() -> Result<AppRole> {
    Ok(AppRole::new(zn_sql::Ident::new(
        zn_sql::across::DEFAULT_ACROSS_ROLE,
    )?)?)
}

/// The lists the test server lacks for the holds and the suspensions (as `tests/files.rs`).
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
fn a_held_or_suspended_tenant_is_refused_and_nothing_is_read() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        zn_server::migrate::run(s.db.owner_url(), &admission_lists()?).await?;
        zn_server::suspended::start(&s.state, DEADLINE).await?;
        seed(&s).await?;
        warm(&s).await?;
        let acme = s.acme.0;
        // Held: an install run left a hold.
        s.owner(&format!(
            "INSERT INTO zn_tenant_hold (tenant_id, code, message) VALUES ({acme}, 'ZN-M090', \
             'held for the test')"
        ))
        .await?;
        zn_server::holds::refresh(&s.state, DEADLINE).await?;
        for path in [SEARCH, COUNT] {
            let (answer, sent) = measure(post(&s, path, MIA, &json!({}))).await;
            let (status, found) = answer?;
            assert_eq!(
                (status, &found["code"]),
                (StatusCode::SERVICE_UNAVAILABLE, &json!("ZN-H426")),
                "{path}: {found}"
            );
            NONE.check(&format!("held {path}"), sent)?;
        }
        s.owner(&format!(
            "DELETE FROM zn_tenant_hold WHERE tenant_id = {acme}"
        ))
        .await?;
        zn_server::holds::refresh(&s.state, DEADLINE).await?;
        let (status, found) = post(&s, COUNT, MIA, &json!({})).await?;
        assert_eq!(
            (status, found),
            (StatusCode::OK, json!({"count": 7, "capped": false}))
        );
        // Suspended: answers exactly like a host nobody serves.
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {acme}"
        ))
        .await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        let (_, _, nobody) = send(&s, "nobody.test", SEARCH, MIA, "{}").await?;
        for path in [SEARCH, COUNT] {
            let (answer, sent) = measure(send(&s, ACME, path, MIA, "{}")).await;
            let (status, _, found) = answer?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {found}");
            assert_eq!(found["code"], json!("ZN-H404"), "{path}: {found}");
            assert_eq!(bare(found), bare(nobody.clone()), "{path}");
            NONE.check(&format!("suspended {path}"), sent)?;
        }
        Ok(())
    })?
}

/// The log lines of this test binary, captured once (as `tests/observe.rs`).
fn capture() -> &'static (Memory, Option<logging::Logs>) {
    static LOGS: OnceLock<(Memory, Option<logging::Logs>)> = OnceLock::new();
    LOGS.get_or_init(|| {
        let memory = Memory::default();
        let started = logging::start(
            Some("info"),
            tracing::Level::INFO,
            Format::Json,
            1 << 16,
            64 << 20,
            Box::new(memory.clone()),
        );
        assert!(started.is_ok(), "{started:?}");
        (memory, started.ok())
    })
}

/// Everything written so far, flushed first.
fn log_text() -> String {
    let (memory, logs) = capture();
    if let Some(l) = logs {
        assert!(
            l.flush(Duration::from_secs(5)),
            "the log queue did not drain"
        );
    }
    memory.text()
}

#[test]
fn a_records_detail_and_subject_reach_no_request_line_or_error_answer() -> Result {
    capture();
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let canary = ["canary", "audit", "7f3a"].join("-");
        let subject = format!("base:user/{canary}");
        let mut detail = serde_json::Map::new();
        detail.insert("note".to_owned(), json!(canary));
        let body = Record::new(
            Kind::UserRoles,
            Some(3),
            Via::named("api")?,
            Some(&subject),
            detail,
        )?;
        append(&s, s.acme, &body).await?;
        // The administrator's answer holds them: it is what was asked for.
        let (status, found) = post(&s, SEARCH, MIA, &json!({ "subject": subject })).await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found["records"][0]["detail"]["note"], json!(canary));
        let (status, found) = post(&s, COUNT, MIA, &json!({ "subject": subject })).await?;
        assert_eq!(
            (status, found),
            (StatusCode::OK, json!({"count": 1, "capped": false}))
        );
        // Refused values and callers: no answer repeats them.
        let refusals = [
            (MIA, SEARCH, json!({ "kind": canary })),
            (MIA, SEARCH, json!({ "subject": format!("{canary}\u{0}") })),
            (MIA, SEARCH, json!({ "subject": canary.repeat(40) })),
            (MIA, SEARCH, json!({ "from": canary })),
            (MIA, SEARCH, json!({ "after": canary })),
            (MIA, COUNT, json!({ "to": canary })),
            (ALICE, SEARCH, json!({ "subject": subject })),
            (BOB, COUNT, json!({ "subject": subject })),
        ];
        for (user, path, body) in refusals {
            let (status, found) = post(&s, path, user, &body).await?;
            assert!(status.is_client_error(), "{user} {body}: {status} {found}");
            assert!(
                !found.to_string().contains(&canary),
                "{user} {body}: {found}"
            );
        }
        let log = log_text();
        assert!(!log.contains(&canary), "a line holds the canary: {log}");
        // The requests were logged: the check read their lines.
        let lines = log
            .lines()
            .filter_map(|l| serde_json::from_str::<Json>(l).ok())
            .filter(|l| {
                l["msg"] == "request"
                    && (l["route"] == "POST /api/v1/audit/search"
                        || l["route"] == "POST /api/v1/audit/count")
            })
            .count();
        assert!(lines >= 10, "{lines} audit request lines: {log}");
        Ok(())
    })?
}

/// A read the database refuses (#844): with every row of the log dividing by zero (`22012`), the
/// search and both counts are `400 ZN-F204` without a pointer, never a 500. The policy lives in
/// this test's own database.
#[test]
fn an_audit_read_the_database_refuses_is_400() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        seed(&s).await?;
        s.owner(
            "CREATE POLICY zn_boom ON zn_audit AS RESTRICTIVE FOR SELECT \
             USING (1 / (seq - seq) = 1)",
        )
        .await?;
        for (path, body) in [
            (SEARCH, json!({ "limit": 3 })),
            (COUNT, json!({})),
            (COUNT, json!({ "exact": true })),
        ] {
            let (status, found) = post(&s, path, MIA, &body).await?;
            assert_eq!(
                (status, found["code"].clone(), found.get("pointer")),
                (StatusCode::BAD_REQUEST, json!("ZN-F204"), None),
                "{path} {body}: {found}"
            );
        }
        Ok(())
    })?
}
