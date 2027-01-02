//! Every request is observed (docs/decisions.md section 8 "Observability", CLAUDE.md rules 11, 19
//! and 20): one log line with its ids and database counts, the HTTP metrics by route template, a
//! `zn-request-id` header that equals the line's trace and an error answer's `"request"`; the trace
//! context of a caller joined only when trusted; requests cut by the deadline or by the client
//! recorded; no secret, header, path, query or value in a line, a scrape or an error answer; and the
//! operator listener guarded by its token, its rate and one scrape at a time, sending no statement.
mod common;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::from_fn;
use common::{ACME, Result, Server, USER};
use serde_json::{Value as Json, json};
use tower::ServiceExt;
use zn_obs::queue::Memory;
use zn_server::logging::{self, Format};
use zn_server::metrics::{Limits, Metrics, Token};
use zn_server::observe::{self, ROUTES, Settings, UNMATCHED};
use zn_sql::query::TenantId;

/// The log lines of this test binary, captured once.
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

/// Every line written so far.
fn lines() -> Vec<Json> {
    log_text()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn logs() {
    capture();
}

/// The request line with `trace`.
fn line_of(trace: &str) -> Option<Json> {
    lines()
        .into_iter()
        .find(|l| l["msg"] == "request" && l["trace"] == trace)
}

/// The value of the series `name{labels}` in a scrape (0 when absent).
fn sample(text: &str, series: &str) -> f64 {
    text.lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' '))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0)
}

fn scrape(s: &Server) -> String {
    Metrics::new(
        zn_server::metrics::sources(&s.state, None),
        None,
        Limits::default(),
    )
    .render()
}

fn request(method: Method, path: &str, user: Option<&str>, body: Option<&Json>) -> Result<Request> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, ACME);
    if let Some(u) = user {
        req = req.header("x-test-user", u);
    }
    Ok(match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))?,
        None => req.body(Body::empty())?,
    })
}

/// Sends `req` to `app`: status, headers, body text.
async fn send(app: &Router, req: Request) -> Result<(StatusCode, HeaderMap, String)> {
    let response = app.clone().oneshot(req).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

fn request_id(headers: &HeaderMap) -> String {
    headers
        .get("zn-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

/// The routes the source declares with `.route(` (as `tests/roundtrips.rs` reads them).
fn declared(source: &str, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, _) in source.match_indices(".route(") {
        let rest = &source[at + ".route(".len()..];
        let mut depth = 0usize;
        let mut end = rest.len();
        for (i, c) in rest.char_indices() {
            match c {
                '(' => depth += 1,
                ')' if depth == 0 => {
                    end = i;
                    break;
                }
                ')' => depth -= 1,
                _ => {}
            }
        }
        let call = &rest[..end];
        let Some(path) = call.trim_start().strip_prefix('"') else {
            continue;
        };
        let path = path.split('"').next().unwrap_or_default();
        for method in ["get", "post", "patch", "put", "delete"] {
            let named = call.match_indices(&format!("{method}(")).any(|(i, _)| {
                i == 0
                    || !call[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == ':')
            });
            if named {
                out.push(format!("{} {prefix}{path}", method.to_uppercase()));
            }
        }
    }
    out
}

#[test]
fn every_declared_route_has_its_label() {
    let mut listed = declared(include_str!("../src/records/mod.rs"), "/api/v1");
    listed.extend(declared(
        include_str!("../../zn-auth/src/http.rs"),
        "/api/v1/auth",
    ));
    listed.extend(declared(include_str!("../src/lib.rs"), ""));
    listed.extend(declared(include_str!("../src/files.rs"), "/api/v1"));
    listed.extend(declared(include_str!("../src/cascade/route.rs"), "/api/v1"));
    assert!(listed.len() >= 15, "the routes were not found: {listed:?}");
    let labels = &ROUTES[..ROUTES.len() - 1];
    let missing: Vec<&String> = listed
        .iter()
        .filter(|r| !labels.contains(&r.as_str()))
        .collect();
    let stale: Vec<&&str> = labels
        .iter()
        .filter(|l| !listed.iter().any(|r| r == **l))
        .collect();
    assert!(missing.is_empty(), "add to observe::ROUTES: {missing:?}");
    assert!(stale.is_empty(), "no longer declared: {stale:?}");
    assert_eq!(ROUTES.last(), Some(&UNMATCHED));
}

#[test]
fn a_form_read_moves_its_series_and_writes_one_line() -> Result {
    logs();
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let id = s
            .create(ACME, USER, "demo:item", &json!({"title": "Lamp"}))
            .await?;
        let route = "GET /api/v1/models/{model}/records/{id}";
        let before = scrape(&s);
        let path = format!("/api/v1/models/demo:item/records/{id}");
        let (status, headers, body) =
            send(&s.app, request(Method::GET, &path, Some(USER), None)?).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let after = scrape(&s);
        let trace = request_id(&headers);
        assert_eq!(trace.len(), 32, "{headers:?}");
        assert!(trace.bytes().all(|b| b.is_ascii_hexdigit()));
        let line = line_of(&trace).ok_or("no request line")?;
        assert_eq!(line["route"], route);
        assert_eq!(
            (line["status"].clone(), line["class"].clone()),
            (200.into(), "2xx".into())
        );
        assert_eq!(line["channel"], "http");
        assert_eq!(line["tenant"], s.acme.0);
        assert_eq!(
            (line["user"].clone(), line["company"].clone()),
            (7.into(), 1.into())
        );
        assert!(
            line["statements"].as_u64().is_some_and(|n| n >= 1),
            "{line}"
        );
        assert!(
            line["round_trips"].as_u64().is_some_and(|n| n >= 1),
            "{line}"
        );
        assert!(line.get("path").is_none() && line.get("host").is_none());
        let moved = |series: &str| sample(&after, series) - sample(&before, series);
        assert!(
            moved(&format!(
                "zn_http_requests_total{{route=\"{route}\",class=\"2xx\"}}"
            )) >= 1.0,
            "{after}"
        );
        assert!(
            moved(&format!(
                "zn_http_request_statements_count{{route=\"{route}\"}}"
            )) >= 1.0
        );
        assert!(
            moved(&format!(
                "zn_http_request_round_trips_sum{{route=\"{route}\"}}"
            )) >= 1.0
        );
        assert!(moved("zn_db_statements_total{channel=\"http\"}") >= 1.0);
        assert!(
            sample(&after, "zn_db_lane_open{pool=\"requests\",lane=\"point\"}") >= 1.0,
            "{after}"
        );
        Ok(())
    })?
}

#[test]
fn an_error_answer_carries_the_id_of_its_line() -> Result {
    logs();
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let before = scrape(&s);
        let path = "/api/v1/models/demo:item/records/999999";
        let (status, headers, body) =
            send(&s.app, request(Method::GET, path, Some(USER), None)?).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let body: Json = serde_json::from_str(&body)?;
        let trace = request_id(&headers);
        assert_eq!(body["request"], trace.as_str());
        assert_eq!(body["code"], "ZN-H406");
        let line = line_of(&trace).ok_or("no request line")?;
        assert_eq!(
            (line["code"].clone(), line["class"].clone()),
            ("ZN-H406".into(), "4xx".into())
        );
        assert_eq!(line["level"], "INFO");
        let errors = "zn_http_errors_total{code=\"ZN-H406\"}";
        assert!(sample(&scrape(&s), errors) - sample(&before, errors) >= 1.0);
        // A path no route serves.
        let (status, headers, body) =
            send(&s.app, request(Method::GET, "/nowhere/7", None, None)?).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let line = line_of(&request_id(&headers)).ok_or("no line for an unmatched path")?;
        assert_eq!(
            (line["route"].clone(), line["code"].clone()),
            (UNMATCHED.into(), "ZN-H418".into())
        );
        assert!(!line.to_string().contains("nowhere"));
        let unmatched = "zn_http_requests_total{route=\"unmatched\",class=\"4xx\"}";
        assert!(sample(&scrape(&s), unmatched) >= 1.0);
        Ok(())
    })?
}

const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

#[test]
fn a_caller_trace_is_joined_only_when_trusted() -> Result {
    logs();
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let health = |app: &Router, parent: &'static str| {
            let app = app.clone();
            async move {
                let req = Request::builder()
                    .uri("/health/live")
                    .header("traceparent", parent)
                    .body(Body::empty())?;
                send(&app, req).await.map(|(_, h, _)| request_id(&h))
            }
        };
        let ignored = health(&s.app, PARENT).await?;
        assert_ne!(ignored, "4bf92f3577b34da6a3ce929d0e0e4736");
        let trusting = zn_server::app_with(
            s.state.clone(),
            Duration::from_secs(10),
            64 * 1024,
            Settings {
                trust_parent: true,
                ..Settings::default()
            },
            |r| r.layer(from_fn(common::test_principal)),
        );
        let joined = health(&trusting, PARENT).await?;
        assert_eq!(joined, "4bf92f3577b34da6a3ce929d0e0e4736");
        let line = line_of(&joined).ok_or("no line")?;
        assert_eq!(line["route"], "GET /health/live");
        // A malformed parent starts a trace of its own.
        let malformed = health(
            &trusting,
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7",
        )
        .await?;
        assert_eq!(malformed.len(), 32);
        assert_ne!(malformed, "4bf92f3577b34da6a3ce929d0e0e4736");
        Ok(())
    })?
}

/// An owner session holding `ACCESS EXCLUSIVE` on `model`'s table until it is dropped.
async fn lock(s: &Server, model: &str) -> Result<zn_sql::admin::Admin> {
    let table = s
        .state
        .registry()
        .model(model)
        .ok_or("no such model")?
        .table
        .as_str()
        .to_owned();
    let holder = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
    holder
        .script(&format!(
            "BEGIN; LOCK TABLE \"{table}\" IN ACCESS EXCLUSIVE MODE"
        ))
        .await?;
    Ok(holder)
}

#[test]
fn cut_requests_are_recorded() -> Result {
    logs();
    zn_sql::block_on(async {
        let s = Server::with_deadline(Duration::from_millis(400)).await?;
        let holder = lock(&s, "demo:tag").await?;
        let search = || {
            request(
                Method::POST,
                "/api/v1/models/demo:tag/search",
                Some(USER),
                Some(&json!({})),
            )
        };
        // Past the deadline: 503 ZN-H419, logged at warn.
        let (status, headers, body) = send(&s.app, search()?).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        let line = line_of(&request_id(&headers)).ok_or("no line for the deadline")?;
        assert_eq!(
            (line["status"].clone(), line["code"].clone()),
            (503.into(), "ZN-H419".into())
        );
        assert_eq!(line["level"], "WARN");
        // The client goes away first: class cut, no status.
        let before = scrape(&s);
        let gone =
            tokio::time::timeout(Duration::from_millis(150), s.app.clone().oneshot(search()?))
                .await;
        assert!(gone.is_err(), "the request was meant to be held up");
        drop(holder);
        let route = "POST /api/v1/models/{model}/search";
        let cut = lines()
            .into_iter()
            .find(|l| l["class"] == "cut" && l["route"] == route)
            .ok_or("no line for the cut request")?;
        assert!(cut.get("status").is_none(), "{cut}");
        assert_eq!(
            (cut["level"].clone(), cut["tenant"].clone()),
            ("WARN".into(), s.acme.0.into())
        );
        let series = format!("zn_http_requests_total{{route=\"{route}\",class=\"cut\"}}");
        assert!(sample(&scrape(&s), &series) - sample(&before, &series) >= 1.0);
        Ok(())
    })?
}

/// `req` as a same-origin request from a client address (what the auth layer needs).
fn signed_in(mut req: Request) -> Result<Request> {
    req.headers_mut()
        .insert("sec-fetch-site", "same-origin".parse()?);
    let addr: std::net::SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(addr));
    Ok(req)
}

/// Reads of the canary record, then the canary in headers, a query, a cookie, a malformed parent,
/// a value in an error and a path.
fn canary_requests(canary: &str) -> Result<Vec<Request>> {
    let search = json!({"filter": ["title", "=", canary], "fields": ["title"]});
    let mut sends = vec![request(
        Method::POST,
        "/api/v1/models/demo:item/search",
        Some(USER),
        Some(&search),
    )?];
    // Headers, a query, a cookie, a malformed parent, a value in an error.
    let mut headed = request(
        Method::GET,
        &format!("/api/v1/models/demo:item/records/1?token={canary}"),
        Some(USER),
        None,
    )?;
    let h = headed.headers_mut();
    h.insert(header::AUTHORIZATION, format!("Bearer {canary}").parse()?);
    h.insert(header::COOKIE, format!("zn_session={canary}").parse()?);
    h.insert("traceparent", format!("00-{canary}").parse()?);
    sends.push(headed);
    sends.push(request(
        Method::POST,
        "/api/v1/models/demo:item/records",
        Some(USER),
        Some(&json!({"values": {"weight": canary}})),
    )?);
    sends.push(request(
        Method::GET,
        &format!("/api/v1/{canary}"),
        None,
        None,
    )?);
    // A grouped read of the canary record (#602), then the canary as a group page's cursor.
    let records = json!({"fields": ["title"], "limit": 5});
    let grouped =
        json!({"filter": ["title", "=", canary], "group_by": ["title"], "records": records});
    let cursor = json!({"group_by": ["title"], "after": canary, "records": records});
    for body in [grouped, cursor] {
        sends.push(request(
            Method::POST,
            "/api/v1/models/demo:item/group",
            Some(USER),
            Some(&body),
        )?);
    }
    Ok(sends)
}

/// Every `zn_http_requests_total` series of a scrape, summed.
fn total(text: &str) -> f64 {
    text.lines()
        .filter(|l| l.starts_with("zn_http_requests_total{"))
        .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
        .sum()
}

#[test]
fn no_secret_header_path_query_or_value_is_written() -> Result {
    logs();
    zn_sql::block_on(async {
        let canary = ["canary", "obs", "5e1d9c"].join("-");
        let s = Server::new().await?;
        let before = scrape(&s);
        let mut answers = Vec::new();
        // A record value, then reads of it.
        let created = send(
            &s.app,
            request(
                Method::POST,
                "/api/v1/models/demo:item/records",
                Some(USER),
                Some(&json!({"values": {"title": canary}})),
            )?,
        )
        .await?;
        assert_eq!(created.0, StatusCode::CREATED, "{}", created.2);
        answers.push(created);
        let sends = canary_requests(&canary)?;
        for req in sends {
            answers.push(send(&s.app, req).await?);
        }
        // A password on the sign-in route of a server with the real auth layer.
        let (signed, auth) = Server::signed().await?;
        let login = json!({"login": "user7@acme.test", "password": canary});
        let refused = send(
            &signed.app,
            signed_in(request(
                Method::POST,
                "/api/v1/auth/login",
                None,
                Some(&login),
            )?)?,
        )
        .await?;
        assert_eq!(refused.0, StatusCode::UNAUTHORIZED, "{}", refused.2);
        answers.push(refused);
        // The operator listener's own token.
        let mut sources = zn_server::metrics::sources(&s.state, None);
        sources.push(Box::new(zn_server::metrics::Signin(auth)));
        let metrics = Metrics::new(sources, Some(Token::parse(&canary)?), Limits::default());
        let text = metrics.render();
        for series in [
            "zn_auth_cache_held{unit=\"entries\"}",
            "zn_auth_cache_total{event=\"miss\"}",
            "zn_fair_permits{pool=\"password_hash\"}",
            "zn_auth_unknown_total{event=\"hit\"}",
            "zn_auth_live_total{event=\"hit\"}",
            "zn_auth_live_held{unit=\"entries\"}",
            "zn_auth_lookup_total{outcome=\"refused\"}",
            "zn_auth_lookup_networks",
            "zn_auth_password_set_refusals_total",
        ] {
            assert!(text.contains(series), "{series}: {text}");
        }
        let log = log_text();
        assert!(!log.contains(&canary), "a line holds the canary: {log}");
        assert!(!text.contains(&canary), "the scrape holds the canary");
        assert!(!format!("{metrics:?}").contains(&canary));
        for (status, headers, body) in &answers {
            if status.as_u16() >= 400 {
                assert!(!body.contains(&canary), "{status} {body}");
                assert_eq!(
                    serde_json::from_str::<Json>(body)?["request"],
                    request_id(headers).as_str()
                );
            }
        }
        // The happy path: the requests were served and counted.
        let found = answers
            .iter()
            .filter(|(st, _, b)| *st == StatusCode::OK && b.contains(&canary))
            .count();
        assert_eq!(found, 2, "the search and the grouped read found the record");
        assert!(
            log.contains("\"route\":\"POST /api/v1/auth/login\""),
            "the login was logged"
        );
        assert!(total(&text) - total(&before) >= 8.0, "{text}");
        Ok(())
    })?
}

#[test]
fn the_operator_listener_is_guarded_and_sends_nothing() -> Result {
    logs();
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let token = ["scrape", "fixture", "3c4b8a"].join("-");
        let router = zn_server::metrics::router(Arc::new(Metrics::new(
            zn_server::metrics::sources(&s.state, None),
            Some(Token::parse(&token)?),
            Limits {
                per_window: 2,
                window: Duration::from_secs(60),
                timeout: Duration::from_secs(1),
            },
        )));
        let get = |bearer: Option<String>| {
            let mut req = Request::builder().uri("/metrics");
            if let Some(b) = bearer {
                req = req.header(header::AUTHORIZATION, b);
            }
            req.body(Body::empty())
        };
        let missing = send(&router, get(None)?).await?;
        let wrong = send(&router, get(Some(format!("Bearer {token}x")))?).await?;
        assert_eq!(missing.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            (missing.0, &missing.2),
            (wrong.0, &wrong.2),
            "the same answer"
        );
        assert_eq!(serde_json::from_str::<Json>(&missing.2)?["code"], "ZN-V905");
        // An authorised scrape sends no statement.
        let (sent, done) = zn_obs::scope(
            zn_obs::Begin::new(zn_obs::Channel::Http),
            send(&router, get(Some(format!("Bearer {token}")))?),
        )
        .await;
        let (status, _, text) = sent?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(done.stats.statements, 0);
        assert!(text.contains("zn_http_requests_total"));
        assert!(text.contains("zn_db_lane_size{pool=\"requests\",lane=\"write\"}"));
        assert!(
            text.contains("zn_metrics_scrapes_total{outcome=\"refused\"} 2"),
            "{text}"
        );
        assert!(
            text.contains("zn_db_waves_total{pool=\"requests\",outcome=\"committed\"}"),
            "{text}"
        );
        // Every answer written within what zn-sql counted for it.
        assert!(text.contains("zn_answer_undercounted_total 0"), "{text}");
        families_scraped(&text);
        // Module logic: its series exactly when a module has logic.
        assert_eq!(
            text.contains("zn_logic_calls_total{outcome=\"ran\"}"),
            s.state.runtime().stats().is_some(),
            "{text}"
        );
        for kind in ["trial", "expired", "build_refused"] {
            assert_eq!(
                text.contains(&format!("zn_logic_loads_total{{kind=\"{kind}\"}}")),
                s.state.runtime().stats().is_some(),
                "{text}"
            );
        }
        // The kept runtimes (RT-1): their count, their memory and every eviction reason.
        let mut kept = vec![
            "\nzn_logic_runtimes ".to_owned(),
            "\nzn_logic_runtime_bytes ".to_owned(),
            "\nzn_logic_runtime_bytes_unfreed ".to_owned(),
        ];
        for reason in ["memory", "share", "idle", "version", "limit", "panic"] {
            kept.push(format!("zn_logic_evictions_total{{reason=\"{reason}\"}}"));
        }
        for series in &kept {
            assert_eq!(
                text.contains(series.as_str()),
                s.state.runtime().stats().is_some(),
                "{series}: {text}"
            );
        }
        // The refused scrapes took nothing from the scraper's budget of 2; above it in one
        // window (60 s, so no wall-clock bound): 429 with Retry-After.
        let second = send(&router, get(Some(format!("Bearer {token}")))?).await?;
        assert_eq!(second.0, StatusCode::OK);
        let limited = send(&router, get(Some(format!("Bearer {token}")))?).await?;
        assert_eq!(limited.0, StatusCode::TOO_MANY_REQUESTS, "{}", limited.2);
        assert_eq!(
            limited
                .1
                .get(header::RETRY_AFTER)
                .map(axum::http::HeaderValue::as_bytes),
            Some(&b"60"[..])
        );
        let other = send(
            &router,
            Request::builder().uri("/other").body(Body::empty())?,
        )
        .await?;
        assert_eq!(other.0, StatusCode::NOT_FOUND);
        assert!(observe::registry().series() < zn_obs::MAX_SERIES);
        Ok(())
    })?
}

#[test]
fn the_host_cache_series_count_hosts_and_refreshes() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let search = async |host: &str| {
            s.call(
                Method::POST,
                host,
                "/api/v1/models/demo:item/search",
                Some(USER),
                Some(&json!({})),
            )
            .await
        };
        assert_eq!(search(ACME).await?.0, StatusCode::OK);
        assert_eq!(search("nobody.test").await?.0, StatusCode::NOT_FOUND);
        let text = scrape(&s);
        assert_eq!(sample(&text, "zn_tenants_known"), 2.0, "{text}");
        assert_eq!(sample(&text, "zn_tenants_unknown"), 1.0, "{text}");
        assert!(text.contains("zn_tenants_host_refreshes_total 0"), "{text}");
        // A known host made stale is refreshed once, in place: still one known host.
        assert!(s.state.tenants().expire(ACME));
        assert_eq!(search(ACME).await?.0, StatusCode::OK);
        let text = scrape(&s);
        assert_eq!(sample(&text, "zn_tenants_known"), 2.0, "{text}");
        assert_eq!(
            sample(&text, "zn_tenants_host_refreshes_total"),
            1.0,
            "{text}"
        );
        Ok(())
    })?
}

#[test]
fn the_request_slots_are_reported() -> Result {
    use zn_server::inflight::{InFlight, InFlightLimits};
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state.set_in_flight(InFlight::new(InFlightLimits {
            total: 4,
            per_tenant: 1,
        })?);
        let slots = s.state.in_flight().ok_or("no request slots")?.clone();
        // ACME's one slot taken: its request is refused and counted by code and by bound.
        let taken = slots.admit(s.acme).map_err(|e| e.code)?;
        let search = s
            .call(
                Method::POST,
                ACME,
                "/api/v1/models/demo:item/search",
                Some(USER),
                Some(&json!({})),
            )
            .await?;
        assert_eq!(search.1["code"], "ZN-H441", "{search:?}");
        drop(taken);
        let text = scrape(&s);
        for (series, value) in [
            ("zn_fair_permits{pool=\"requests_in_flight\"}", 4.0),
            ("zn_fair_in_use{pool=\"requests_in_flight\"}", 0.0),
            (
                "zn_fair_refused_total{pool=\"requests_in_flight\",bound=\"key\"}",
                1.0,
            ),
            (
                "zn_fair_refused_total{pool=\"requests_in_flight\",bound=\"total\"}",
                0.0,
            ),
            ("zn_http_errors_total{code=\"ZN-H441\"}", 1.0),
        ] {
            assert_eq!(sample(&text, series), value, "{series} in {text}");
        }
        Ok(())
    })?
}

#[test]
fn a_listener_reports_its_connections() -> Result {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zn_server::listener::{Limits as Bounds, Listener};
    zn_sql::block_on(async {
        // A listener whose one connection sent half a head: accepted, then closed and counted.
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let listener = Listener::new(
            tcp,
            Bounds {
                header_read: Duration::from_millis(300),
                idle: Duration::from_mins(5),
                connections: 3,
                ..Bounds::api()
            },
        )?;
        let addr = listener.local_addr()?;
        let connections = listener.connections();
        let serving = tokio::spawn(listener.serve(Router::new(), std::future::pending()));
        let op =
            zn_egress::Destination::Operator(zn_egress::Operator::new(&format!("http://{addr}"))?);
        let mut slow = zn_egress::Egress::new()?
            .connect_checked(&op, "127.0.0.1", addr.port(), Duration::from_secs(5))
            .await?
            .into_stream();
        slow.write_all(b"GET / HTTP/1.1\r\n").await?;
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(30), slow.read_to_end(&mut rest)).await??;
        assert!(rest.is_empty(), "closed without an answer");
        tokio::time::timeout(Duration::from_secs(30), async {
            while connections.stats().open > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        let text = Metrics::new(
            vec![Box::new(zn_server::metrics::Sockets {
                listener: "api",
                connections,
            })],
            None,
            Limits::default(),
        )
        .render();
        serving.abort();
        for (series, value) in [
            ("zn_http_connections{listener=\"api\"}", 0.0),
            ("zn_http_connection_slots{listener=\"api\"}", 3.0),
            (
                "zn_http_connections_total{listener=\"api\",event=\"accepted\"}",
                1.0,
            ),
            (
                "zn_http_connections_total{listener=\"api\",event=\"header_timeout\"}",
                1.0,
            ),
            (
                "zn_http_connections_total{listener=\"api\",event=\"idle\"}",
                0.0,
            ),
            (
                "zn_http_connections_total{listener=\"api\",event=\"full\"}",
                0.0,
            ),
            (
                "zn_http_connections_total{listener=\"api\",event=\"failed\"}",
                0.0,
            ),
            (
                "zn_http_connections_total{listener=\"api\",event=\"evicted\"}",
                0.0,
            ),
            (
                "zn_http_connections_total{listener=\"api\",event=\"write_timeout\"}",
                0.0,
            ),
            (
                "zn_http_connections_total{listener=\"api\",event=\"dropped\"}",
                0.0,
            ),
        ] {
            assert!(text.contains(series), "{series} in {text}");
            assert_eq!(sample(&text, series), value, "{series} in {text}");
        }
        Ok(())
    })?
}

/// The write path's runs in a scrape (decisions 2.3 "Writes in runs"): every outcome, and the ops a
/// static reason sent one at a time, without a tenant label.
fn write_runs_scraped(text: &str) {
    for series in [
        "zn_write_runs_total{outcome=\"together\"}",
        "zn_write_runs_total{outcome=\"skipped\"}",
        "zn_write_runs_total{outcome=\"mismatched\"}",
        "zn_write_runs_total{outcome=\"unreadable\"}",
        "zn_write_runs_total{outcome=\"savepoints\"}",
        "\nzn_write_run_ops_alone_total ",
        "\nzn_write_run_ops_unsettled_total ",
        "zn_write_settles_total{of=\"read\"}",
        "zn_write_settles_total{of=\"every\"}",
    ] {
        assert!(text.contains(series), "{series}: {text}");
    }
}

/// The `kind` label values of the job outcome family in a scrape, sorted.
fn job_kinds(text: &str) -> Vec<String> {
    let mut kinds: Vec<String> = text
        .lines()
        .filter_map(|l| l.strip_prefix("zn_jobs_total{kind=\""))
        .filter_map(|l| l.split_once('"').map(|(k, _)| k.to_owned()))
        .collect();
    kinds.sort();
    kinds.dedup();
    kinds
}

#[test]
fn a_request_that_runs_logic_reports_its_engine_time_per_route_and_on_its_line() -> Result {
    use common::shop::{ALICE, RICH, order, shop};
    logs();
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let route = "POST /api/v1/models/{model}/records";
        let before = scrape(&s);
        // An order with lines: its defaults and computes run in the sales module's logic.
        let body = json!({ "values": order("M1", RICH, &[("Pens", "2", "3.5")]) });
        let req = request(
            Method::POST,
            "/api/v1/models/sales:order/records",
            Some(ALICE),
            Some(&body),
        )?;
        let (status, headers, text) = send(&s.app, req).await?;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let after = scrape(&s);
        let moved = |series: &str| sample(&after, series) - sample(&before, series);
        // At least one: the registry is the process's, and other tests post records in
        // parallel. The exact count per request is on its line (`sandbox_calls`) below.
        assert!(
            moved(&format!(
                "zn_http_request_sandbox_seconds_count{{route=\"{route}\"}}"
            )) >= 1.0,
            "{after}"
        );
        assert!(
            moved(&format!(
                "zn_http_request_sandbox_wait_seconds_count{{route=\"{route}\"}}"
            )) >= 1.0
        );
        assert!(
            moved(&format!(
                "zn_http_request_sandbox_seconds_sum{{route=\"{route}\"}}"
            )) > 0.0
        );
        // The line is this request's alone: exactly the logic calls it made (the order's and its
        // line's defaults and computes in the sales module, five).
        let line = line_of(&request_id(&headers)).ok_or("no request line")?;
        assert!(
            line["sandbox_calls"].as_u64().is_some_and(|n| n == 5),
            "{line}"
        );
        assert!(
            line["sandbox_ms"].as_f64().is_some_and(|ms| ms > 0.0),
            "{line}"
        );
        assert!(line["sandbox_wait_ms"].is_number(), "{line}");
        // A read runs no logic: its route's logic series stay where they were.
        let read = "GET /api/v1/models/{model}/records/{id}";
        let id = serde_json::from_str::<Json>(&text)?["record"]["id"]
            .as_i64()
            .ok_or("no id")?;
        let path = format!("/api/v1/models/sales:order/records/{id}");
        let (status, headers, _) =
            send(&s.app, request(Method::GET, &path, Some(ALICE), None)?).await?;
        assert_eq!(status, StatusCode::OK);
        let last = scrape(&s);
        assert_eq!(
            sample(
                &last,
                &format!("zn_http_request_sandbox_seconds_count{{route=\"{read}\"}}")
            ),
            sample(
                &after,
                &format!("zn_http_request_sandbox_seconds_count{{route=\"{read}\"}}")
            )
        );
        let line = line_of(&request_id(&headers)).ok_or("no request line")?;
        assert!(line.get("sandbox_calls").is_none(), "{line}");
        assert!(observe::registry().series() < zn_obs::MAX_SERIES);
        Ok(())
    })?
}

#[test]
fn a_known_job_run_moves_its_kinds_series_and_no_tenant_is_a_label() -> Result {
    use common::jobs::{EXPIRE, quotation, setup};
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let jobs_scrape = || {
            Metrics::new(
                zn_server::metrics::sources(&s.state, Some(&worker)),
                None,
                Limits::default(),
            )
            .render()
        };
        let before = jobs_scrape();
        // The label set: the worker's kinds (the sweep and the shop's schedules), then `other`.
        let handled = zn_server::jobs::handlers(
            &s.state,
            zn_auth::AuthConfig::default(),
            zn_jobs::SweepConfig::default(),
        )
        .kinds();
        let mut labelled = zn_jobs::labelled(handled, zn_jobs::DEFAULT_METRIC_KINDS);
        labelled.sort();
        assert_eq!(job_kinds(&before), labelled);
        assert!(job_kinds(&before).len() <= 1 + zn_jobs::MAX_METRIC_KINDS as usize);
        quotation(&s, "Q1", 40).await?;
        // The first pass computes the next firings; then the nightly firing is made due.
        worker.pass(s.acme).await?;
        s.owner(&format!(
            "UPDATE zn_job_schedule SET next_at = now() - interval '1 minute' WHERE name = '{EXPIRE}'"
        ))
        .await?;
        let pass = worker.pass(s.acme).await?;
        assert_eq!(pass.outcomes.len(), 1, "{pass:?}");
        let after = jobs_scrape();
        let moved = |series: &str| sample(&after, series) - sample(&before, series);
        for (series, value) in [
            (
                format!("zn_jobs_total{{kind=\"{EXPIRE}\",outcome=\"done\"}}"),
                1.0,
            ),
            (
                format!("zn_jobs_total{{kind=\"{EXPIRE}\",outcome=\"retried\"}}"),
                0.0,
            ),
            (
                format!("zn_job_run_seconds_count{{kind=\"{EXPIRE}\"}}"),
                1.0,
            ),
            (
                format!("zn_job_queue_wait_seconds_count{{kind=\"{EXPIRE}\"}}"),
                1.0,
            ),
            (
                format!("zn_job_sandbox_seconds_count{{kind=\"{EXPIRE}\"}}"),
                1.0,
            ),
            (
                format!("zn_job_sandbox_wait_seconds_count{{kind=\"{EXPIRE}\"}}"),
                1.0,
            ),
            (format!("zn_job_retries_total{{kind=\"{EXPIRE}\"}}"), 0.0),
            (
                "zn_jobs_total{kind=\"zn.sweep\",outcome=\"done\"}".to_owned(),
                0.0,
            ),
        ] {
            assert_eq!(moved(&series), value, "{series} in {after}");
        }
        assert!(
            moved("zn_db_statements_total{channel=\"job\"}") >= 1.0,
            "{after}"
        );
        // The depth, read once like the timer does.
        worker
            .refresh_depth(10, std::time::Duration::from_secs(30))
            .await?;
        let depth = jobs_scrape();
        assert_eq!(
            sample(&depth, "zn_job_queue{state=\"running\"}"),
            0.0,
            "{depth}"
        );
        assert_eq!(sample(&depth, "zn_job_queue_cap"), 10.0);
        assert_eq!(
            sample(&depth, "zn_job_queue_reads_total{outcome=\"ok\"}"),
            1.0
        );
        // No tenant label anywhere in the job families (the registry refuses one too).
        for line in depth.lines().filter(|l| l.starts_with("zn_job")) {
            assert!(
                !line.contains("tenant=") && !line.contains("tenant_id"),
                "{line}"
            );
        }
        Ok(())
    })?
}

// ── The audit records written | #618 ──

/// The audit records committed: every kind, always, so a kind never seen still has its series.
fn audit_writes_scraped(text: &str) {
    for kind in zn_sql::audit::KINDS {
        assert!(
            text.contains(&format!("zn_audit_writes_total{{kind=\"{kind}\"}} ")),
            "{kind}: {text}"
        );
    }
}

/// The settle pages halved, by lane, whether or not a module has logic (decisions 2.2 "Settle
/// pages"): none yet. The install's are in its own report, never a server series.
fn settle_scraped(text: &str) {
    for lane in ["request", "job"] {
        let series = format!("zn_settle_halvings_total{{lane=\"{lane}\"}} 0");
        assert!(text.contains(&series), "{series}: {text}");
    }
    assert!(
        !text.contains("zn_settle_halvings_total{lane=\"install\"}"),
        "{text}"
    );
    for kind in ["compute", "constraint"] {
        let series = format!("zn_logic_empty_inputs_total{{kind=\"{kind}\"}} 0");
        assert!(text.contains(&series), "{series}: {text}");
    }
}

/// A delete's walk run again and a delete refused for a walk that never settled (#772): both
/// series on every lane of the request pool, at 0 with no delete.
fn walks_scraped(text: &str) {
    for family in ["zn_db_walk_redos_total", "zn_db_walk_refusals_total"] {
        for lane in ["point", "write"] {
            let series = format!("{family}{{pool=\"requests\",lane=\"{lane}\"}} 0");
            assert!(text.contains(&series), "{series}: {text}");
        }
    }
}

// ── the aggregate share | docs/decisions.md 8 "Aggregate share" (#606) ──

#[test]
fn aggregate_reads_are_counted_by_route_and_outcome_never_by_tenant() -> Result {
    logs();
    zn_sql::block_on(async {
        let canary = ["canary", "agg", "7c3e21"].join("-");
        // One slot, refusing at once, so a second exact count while one is held is refused; the
        // scanners wait 7 s for a table lock (below the 8 s statement bound), so the held count keeps
        // its slot until the holder commits, never for a window the test must finish in.
        let s = Server::with_pool(&|c| {
            c.range.lock = Duration::from_secs(7);
            c.aggregates = zn_sql::db::AggregateSetting::Share(zn_sql::db::AggregateShare {
                in_flight: 1,
                per_tenant: 1,
                wait: Duration::ZERO,
            });
        })
        .await?;
        let before = scrape(&s);
        let count = || {
            request(
                Method::POST,
                "/api/v1/models/demo:item/count",
                Some(USER),
                Some(&json!({"exact": true, "filter": ["title", "=", canary]})),
            )
        };
        // Admitted: its line carries the wait, never a refusal.
        let (status, headers, body) = send(&s.app, count()?).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let line = line_of(&request_id(&headers)).ok_or("no line for the count")?;
        assert!(line["aggregate_wait_ms"].is_number(), "{line}");
        assert!(line.get("aggregate_refused").is_none(), "{line}");
        assert_eq!(line["tenant"], s.acme.0);
        // Refused while another count holds the slot.
        let holder = lock(&s, "demo:unit").await?;
        let held = tokio::spawn({
            let app = s.app.clone();
            let req = request(
                Method::POST,
                "/api/v1/models/demo:unit/count",
                Some(USER),
                Some(&json!({"exact": true})),
            )?;
            async move { app.oneshot(req).await.ok().map(|r| r.status()) }
        });
        let mut holding = false;
        for _ in 0..4_000 {
            holding = s.state.db().aggregates().is_some_and(|a| a.in_use == 1);
            if holding {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(holding, "the held count never took the slot");
        let (status, headers, body) = send(&s.app, count()?).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(!body.contains(&canary), "{body}");
        let line = line_of(&request_id(&headers)).ok_or("no line for the refusal")?;
        assert_eq!(
            (line["code"].clone(), line["aggregate_refused"].clone()),
            ("ZN-H731".into(), 1.into()),
            "{line}"
        );
        holder.script("COMMIT").await?;
        let _ = held.await;
        // The series: by route and outcome, the wait for the process, the share as a fair pool.
        let text = scrape(&s);
        let route = "POST /api/v1/models/{model}/count";
        for (outcome, least) in [("admitted", 2.0), ("refused_tenant", 1.0)] {
            let series =
                format!("zn_aggregate_reads_total{{route=\"{route}\",outcome=\"{outcome}\"}}");
            assert!(
                sample(&text, &series) - sample(&before, &series) >= least,
                "{series}: {text}"
            );
        }
        assert!(
            sample(&text, "zn_aggregate_wait_seconds_count") >= 3.0,
            "{text}"
        );
        assert_eq!(
            sample(&text, "zn_fair_permits{pool=\"aggregates_requests\"}"),
            1.0
        );
        assert_eq!(
            sample(&text, "zn_fair_in_use{pool=\"aggregates_requests\"}"),
            0.0
        );
        // No aggregate series names a tenant; no line, series or answer holds the canary.
        let series: Vec<&str> = text
            .lines()
            .filter(|l| !l.starts_with('#') && l.contains("aggregate"))
            .collect();
        assert!(series.len() >= 10, "{series:?}");
        for l in series {
            assert!(!l.contains("tenant=") && !l.contains("tenant_id"), "{l}");
        }
        assert!(!text.contains(&canary), "the scrape holds the canary");
        assert!(!log_text().contains(&canary), "a line holds the canary");
        Ok(())
    })?
}

/// A filter value Postgres would refuse, and a read Postgres refuses (#844): each is a 400 whose
/// body and log lines hold none of the values, and no request line is at error level.
#[test]
fn a_refused_value_reaches_neither_answer_nor_log() -> Result {
    logs();
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let text = ["zq", "obs844", "4d2e"].join("-");
        let digits = "8448".repeat(4_096);
        let instant = "2026-01-31T09:31:07+16:00";
        let search = |filter: Json| {
            request(
                Method::POST,
                "/api/v1/models/demo:item/search",
                Some(USER),
                Some(&json!({"filter": filter, "fields": ["title"]})),
            )
        };
        let mut sends = vec![
            search(json!(["title", "=", format!("{text}\u{0}")]))?,
            search(json!(["ratio", "=", format!("0.{digits}")]))?,
            search(json!(["seen_at", "<", instant]))?,
        ];
        // The backstop: every row read divides by zero.
        let made = send(
            &s.app,
            request(
                Method::POST,
                "/api/v1/models/demo:item/records",
                Some(USER),
                Some(&json!({"values": {"title": "a"}})),
            )?,
        )
        .await?;
        assert_eq!(made.0, StatusCode::CREATED, "{}", made.2);
        // Its database message echoes a canary: 22P02 quotes the text that is not an integer
        // (`invalid input syntax for type integer: "zq-boom844-1"` from Postgres 18). zn-sql's own
        // errors drop a class 22 message, so the owner's error proves the SQLSTATE only.
        let boom = "zq-boom844";
        let refused = s
            .owner(&format!("SELECT ('{boom}-' || 1)::int"))
            .await
            .err()
            .ok_or("the cast passed")?;
        assert!(refused.to_string().contains("(22P02)"), "{refused}");
        s.owner(&format!(
            "CREATE POLICY zn_boom ON demo_item AS RESTRICTIVE FOR SELECT \
             USING (('{boom}-' || id)::int = 1)"
        ))
        .await?;
        sends.push(search(json!(["title", "=", "a"]))?);
        let mut ids = Vec::new();
        for req in sends {
            let (status, headers, body) = send(&s.app, req).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(body.contains("ZN-F204"), "{body}");
            for canary in [text.as_str(), "84488448", "09:31:07+16", boom] {
                assert!(!body.contains(canary), "{canary} in {body}");
            }
            ids.push(request_id(&headers));
        }
        let written = log_text();
        for canary in [text.as_str(), "84488448", "09:31:07+16", boom] {
            assert!(!written.contains(canary), "{canary} reached the log");
        }
        for id in ids {
            let line = line_of(&id).ok_or("no request line")?;
            assert_eq!(
                (line["status"].clone(), line["code"].clone()),
                (400.into(), "ZN-F204".into()),
                "{line}"
            );
            assert_ne!(line["level"], "ERROR", "{line}");
        }
        Ok(())
    })?
}

// ── a delete's walk | docs/decisions.md 8 "Writes per principal" (#743) ──

#[test]
fn a_deletes_walk_moves_its_route_series_and_its_line_never_by_tenant() -> Result {
    logs();
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let route = "DELETE /api/v1/models/{model}/records/{id}";
        let notes: Vec<Json> = (0..3).map(|n| json!({ "text": format!("w{n}") })).collect();
        let body = json!({ "values": { "title": "Walked", "notes": notes } });
        let req = request(
            Method::POST,
            "/api/v1/models/demo:item/records",
            Some(USER),
            Some(&body),
        )?;
        let (status, _, text) = send(&s.app, req).await?;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let created: Json = serde_json::from_str(&text)?;
        let id = created["record"]["id"].as_i64().ok_or("no id")?;
        let mine = json!({ "fields": ["text"], "filter": ["item", "=", id], "limit": 1 });
        let (status, found) = s.post(ACME, USER, "demo:note", "search", &mine).await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        let note = found["records"][0]["id"]
            .as_i64()
            .ok_or_else(|| format!("no note: {found}"))?;
        // A note has nothing below it: its delete walks nothing and its line says nothing of walks.
        let path = format!("/api/v1/models/demo:note/records/{note}");
        let (status, headers, text) =
            send(&s.app, request(Method::DELETE, &path, Some(USER), None)?).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
        let line = line_of(&request_id(&headers)).ok_or("no request line")?;
        assert!(
            line.get("walk_rows").is_none() && line.get("walk_pages").is_none(),
            "{line}"
        );
        // The item's delete walks its two notes left, in one page.
        let before = scrape(&s);
        let path = format!("/api/v1/models/demo:item/records/{id}");
        let (status, headers, text) =
            send(&s.app, request(Method::DELETE, &path, Some(USER), None)?).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
        let after = scrape(&s);
        let moved = |series: &str| sample(&after, series) - sample(&before, series);
        // At least: the registry is the process's, and other tests delete in parallel. The exact
        // counts of this request are on its line.
        let rows = format!("zn_http_request_walk_rows_total{{route=\"{route}\"}}");
        assert!(moved(&rows) >= 2.0, "{after}");
        assert!(moved("zn_http_request_walk_pages_count") >= 1.0, "{after}");
        let line = line_of(&request_id(&headers)).ok_or("no request line")?;
        assert_eq!(
            (line["walk_rows"].as_u64(), line["walk_pages"].as_u64()),
            (Some(2), Some(1)),
            "{line}"
        );
        // Both families are there, the rows by route, the pages for the process; never by tenant.
        let walk_series: Vec<&str> = after
            .lines()
            .filter(|l| l.starts_with("zn_http_request_walk_"))
            .collect();
        assert!(!walk_series.is_empty(), "{after}");
        assert!(
            walk_series.iter().all(|l| !l.contains("tenant")),
            "{walk_series:?}"
        );
        assert!(observe::registry().series() < zn_obs::MAX_SERIES);
        Ok(())
    })?
}

// ── transactions lost to a deadlock | #762 ──

/// Transactions Postgres rolled back to end a deadlock: the series on every lane of the request
/// pool, at 0 with none lost.
fn deadlocks_scraped(text: &str) {
    for lane in ["point", "range", "write"] {
        let series = format!("zn_db_deadlocks_total{{pool=\"requests\",lane=\"{lane}\"}} 0");
        assert!(text.contains(&series), "{series}: {text}");
    }
}

// ── the sequence draws | #557 ──

/// The families of the write path, the settle, the walks, the deadlocks, the audit writes and the
/// sequence draws, each with every series it always shows.
fn families_scraped(text: &str) {
    write_runs_scraped(text);
    settle_scraped(text);
    walks_scraped(text);
    deadlocks_scraped(text);
    audit_writes_scraped(text);
    sequences_scraped(text);
    cascade_refusals_scraped(text);
}

/// Every series of the sequence families is present (0 before any draw), and none carries another
/// label than its `kind` or `reason`: never a tenant, model, field or series.
fn sequences_scraped(text: &str) {
    let want = [
        "zn_sequence_draws_total{kind=\"gapless\"}",
        "zn_sequence_draws_total{kind=\"fast\"}",
        "zn_sequence_refused_total{reason=\"explicit\"}",
        "zn_sequence_refused_total{reason=\"immutable\"}",
        "zn_sequence_refused_total{reason=\"series\"}",
        "zn_sequence_refused_total{reason=\"held\"}",
        "zn_sequence_refused_total{reason=\"exhausted\"}",
    ];
    for series in want {
        assert!(text.contains(&format!("\n{series} ")), "{series}: {text}");
    }
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("zn_sequence_"))
        .collect();
    assert_eq!(lines.len(), want.len(), "{lines:?}");
    for line in lines {
        assert!(
            want.iter().any(|w| line.starts_with(&format!("{w} "))),
            "{line}"
        );
    }
}

/// The delete jobs refused for a dead queue job (#833 step 5b): one series, present before any
/// refusal, its only label the reason.
fn cascade_refusals_scraped(text: &str) {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("zn_cascade_refused_total"))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines
            .iter()
            .all(|l| l.starts_with("zn_cascade_refused_total{reason=\"dead\"} ")),
        "{lines:?}"
    );
    // The queue jobs made ready again (#934): two series, present before any, labelled by reason.
    let want = [
        "zn_cascade_requeued_total{reason=\"refused\"}",
        "zn_cascade_requeued_total{reason=\"cleanup\"}",
        "zn_cascade_requeued_total{reason=\"abandoned\"}",
    ];
    for series in want {
        assert!(text.contains(&format!("\n{series} ")), "{series}: {text}");
    }
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("zn_cascade_requeued_total"))
        .collect();
    assert_eq!(lines.len(), want.len(), "{lines:?}");
}

// ── the server's egress client | #943 ──

/// The egress families are scraped once the state holds the client, from the client the start set:
/// a second one is ignored, so every caller shares one set of budgets.
#[test]
fn the_egress_client_is_scraped_once_set_and_set_once() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let permits = "zn_fair_permits{pool=\"egress_requests\"}";
        let before = scrape(&s);
        assert!(!before.contains(permits), "{before}");
        assert!(s.state.egress().is_none());
        let settings = zn_egress::Settings {
            requests: 100,
            ..zn_egress::Settings::default()
        };
        s.state
            .set_egress(zn_egress::Egress::with_settings(settings)?);
        s.state.set_egress(zn_egress::Egress::new()?);
        let after = scrape(&s);
        assert!(
            (sample(&after, permits) - 100.0).abs() < f64::EPSILON,
            "{after}"
        );
        for series in [
            "zn_egress_breakers{state=\"open\"} 0",
            "zn_egress_failed_name_lookups_total{result=\"miss\"} 0",
            "zn_secret_opens_total 0",
        ] {
            assert!(after.contains(series), "{series}: {after}");
        }
        Ok(())
    })?
}

#[test]
fn the_upload_slots_are_reported_by_tenant_and_by_user() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let root =
            std::env::temp_dir().join(format!("zn-server-observe-files-{}", std::process::id()));
        let settings = zn_files::Settings {
            store: Some(zn_files::StoreKind::Local {
                dir: root.join("files"),
            }),
            spool_dir: root.join("spool"),
            uploads: 4,
            uploads_per_tenant: 2,
            uploads_per_user: 1,
            ..zn_files::Settings::default()
        };
        s.state
            .set_files(zn_files::Files::open(settings)?.ok_or("no store")?);
        let files = s.state.files().ok_or("no files")?;
        // One user at their share, refused once more: counted for the user, not for the tenant.
        let mut held = vec![files.admit(s.acme, 7)?];
        assert!(files.admit(s.acme, 7).is_err());
        // Then every slot of the process is taken: counted for the slots, not for the user.
        held.push(files.admit(s.acme, 8)?);
        held.push(files.admit(s.beta, 7)?);
        held.push(files.admit(s.beta, 8)?);
        assert!(files.admit(TenantId(s.beta.0 + 1), 7).is_err());
        let text = scrape(&s);
        // Permits, keys, and refusals by key and by total.
        for (pool, permits, keys, by_key, by_total) in [
            ("files_uploads", 4, 2, 0, 1),
            ("files_uploads_user", 8, 4, 1, 0),
        ] {
            for line in [
                format!("zn_fair_permits{{pool=\"{pool}\"}} {permits}"),
                format!("zn_fair_in_use{{pool=\"{pool}\"}} 4"),
                format!("zn_fair_keys{{pool=\"{pool}\"}} {keys}"),
                format!("zn_fair_refused_total{{pool=\"{pool}\",bound=\"key\"}} {by_key}"),
                format!("zn_fair_refused_total{{pool=\"{pool}\",bound=\"total\"}} {by_total}"),
            ] {
                assert!(text.lines().any(|l| l == line), "{line} in {text}");
            }
        }
        drop(held);
        files.close();
        std::fs::remove_dir_all(&root)?;
        Ok(())
    })?
}
