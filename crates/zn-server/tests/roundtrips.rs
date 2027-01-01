//! Round-trip budgets per endpoint (CLAUDE.md rule 17): each call below is measured with
//! `zn_testkit::measure` and must send exactly its budget of statements and round trips to Postgres.
//! A change that raises a count records why in `docs/decisions.md` and raises the budget here; a
//! change that lowers one lowers the budget, so the tables always state what the code sends.
//!
//! Every route the server declares (the `.route(...)` calls of `src/records/mod.rs`, of zn-auth's
//! `src/http.rs`, of `src/lib.rs` and of `src/files.rs`) has at least one budget among the cases these tests run
//! ([`every_route_has_a_budget`]), and a read of many records sends what a read of one sends
//! ([`a_read_sends_the_same_for_one_record_or_a_hundred`]): no statement per record. Every route
//! also states the most values its answer can hold ([`CELLS`], rule 18 and audit2 A1): a read over
//! the answer budget is a page cut before it is sent, still one statement, and the next page after
//! a cursor is one statement too ([`a_page_after_a_cursor_is_one_statement`]); a bad cursor sends
//! nothing.
//!
//! The fixture is the spec examples (`common::shop`): `sales:order` has three `ref` fields
//! (`customer`, `currency`, `salesperson`) and `children` `lines`. Every call runs after a warm-up
//! request on the same host, so the host and time-zone caches are filled, as in a running server.
mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::shop::{ALICE, MIA, RICH, attachable, order, sheet, shop};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_sql::query::MAX_ANSWER_CELLS;
use zn_testkit::{Budget, Counts, measure};

const SEARCH: &str = "POST /models/{model}/search";
const READ: &str = "POST /models/{model}/read";
const COUNT: &str = "POST /models/{model}/count";
const GROUP: &str = "POST /models/{model}/group";
const CREATE: &str = "POST /models/{model}/records";
const GET: &str = "GET /models/{model}/records/{id}";
const PATCH: &str = "PATCH /models/{model}/records/{id}";
const DELETE: &str = "DELETE /models/{model}/records/{id}";
const PASSWORD: &str = "POST /models/{model}/records/{id}/password";
const ACTION: &str = "POST /models/{model}/actions/{name}";
const RELATED: &str = "POST /models/{model}/records/{id}/related/{field}";
const ME: &str = "GET /auth/me";
const LOGOUT: &str = "POST /auth/logout";
const LOGIN: &str = "POST /auth/login";
const LIVE: &str = "GET /health/live";
const READY: &str = "GET /health/ready";
const UPLOAD: &str = "POST /files";
const AUDIT_SEARCH: &str = "POST /audit/search";
const AUDIT_COUNT: &str = "POST /audit/count";
const JOB: &str = "GET /jobs/{id}";

/// One measured call.
struct Case {
    what: &'static str,
    /// The route it exercises, `METHOD /path` as the server declares it (under `/api/v1` unless it
    /// is a health check).
    route: &'static str,
    budget: Budget,
    method: Method,
    path: String,
    /// `x-test-user` for header calls, the session cookie for signed ones; empty for none.
    user: String,
    body: Option<Json>,
    want: StatusCode,
}

const fn budget(statements: u32, round_trips: u32) -> Budget {
    Budget {
        statements,
        round_trips,
    }
}

fn api(path: &str) -> String {
    format!("/api/v1{path}")
}

/// Sends `case` (signed: with its cookie from a client socket; with `key` as its
/// `Idempotency-Key`) and returns what it sent.
async fn send(
    s: &Server,
    case: &Case,
    signed: bool,
    key: Option<&str>,
) -> Result<(StatusCode, Json, Counts)> {
    let mut req = Request::builder()
        .method(case.method.clone())
        .uri(&case.path)
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin");
    if let Some(key) = key {
        req = req.header("idempotency-key", key);
    }
    if !case.user.is_empty() {
        req = if signed {
            req.header(header::COOKIE, &case.user)
        } else {
            req.header("x-test-user", &case.user)
        };
    }
    let mut req = match &case.body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))?,
        None => req.body(Body::empty())?,
    };
    let addr: SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut().insert(ConnectInfo(addr));
    let (answer, sent) = measure(s.send(req)).await;
    let (status, _, body) = answer?;
    Ok((status, body, sent))
}

/// Runs every case in order and reports every budget that is off, and any unexpected answer.
async fn run(s: &Server, cases: &[Case], signed: bool) -> Result<Vec<Json>> {
    let mut off = Vec::new();
    let mut bodies = Vec::new();
    for case in cases {
        let what = format!("{} ({})", case.what, case.route);
        if !exercises(case) {
            return Err(format!("{what}: sends {} {}", case.method, case.path).into());
        }
        let (status, body, sent) = send(s, case, signed, None).await?;
        if status != case.want {
            return Err(format!("{what}: {status} {body}").into());
        }
        if let Err(e) = case.budget.check(&what, sent) {
            off.push(e);
        }
        bodies.push(body);
    }
    if off.is_empty() {
        Ok(bodies)
    } else {
        Err(off.join("\n").into())
    }
}

/// Header-authenticated calls: what each endpoint sends for the record work alone.
#[test]
fn every_record_endpoint_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let lines = [("Pen", "2", "1.50"), ("Ink", "1", "4")];
        // Also the warm-up: fills the host and time-zone caches.
        let first = s
            .create(ACME, ALICE, "sales:order", &order("S1", RICH, &lines))
            .await?;
        let id = s
            .create(ACME, ALICE, "sales:order", &order("S2", RICH, &lines))
            .await?;
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        let version = read["record"]["version"].clone();
        let cases = record_cases(id, first, &version, &lines);
        let bodies = run(&s, &cases, false).await?;
        let new = cases
            .iter()
            .position(|c| c.route == CREATE)
            .and_then(|i| bodies.get(i))
            .and_then(|b| b["record"]["id"].as_i64())
            .ok_or("no id")?;
        run(&s, &[delete_case(new)], false).await?;
        run(&s, &user_cases(), false).await?;
        run(&s, &health_cases(), false).await.map(drop)
    })?
}

/// Writes of a user record (docs/decisions.md 7.7 "As built (AUDIT-1, the user writers)"): the
/// version read carries the old active marker, so a save of the value it holds costs what any
/// one-field update costs, and turning it off adds its `user.disable` record, its `session.revoke`
/// record and the bump ending the user's sessions to the commit wave (7.7 "Ending sessions"):
/// three statements more, no round trip more. A login change and a delete each add their record
/// to the commit wave (#669): one statement more than before (8 and 7), no round trip more; the
/// old login rides the version read.
fn user_cases() -> Vec<Case> {
    let user = |what, budget, version: i64, values: Json| Case {
        what,
        route: PATCH,
        budget,
        method: Method::PATCH,
        path: api("/models/base:user/records/2"),
        user: MIA.to_owned(),
        body: Some(json!({ "version": version, "values": values })),
        want: StatusCode::OK,
    };
    vec![
        user(
            "save a user's active marker unchanged",
            budget(7, 6),
            1,
            json!({ "active": true }),
        ),
        user(
            "disable a user: its records and the session bump ride the commit wave",
            budget(10, 6),
            2,
            json!({ "active": false }),
        ),
        user(
            "change a user's login: the old one rides the version read, the credential's read, \
             and its record rides the commit wave",
            budget(9, 7),
            3,
            json!({ "login": "bob.b@example.org" }),
        ),
        Case {
            what: "delete a user without a credential: the credential's keyed delete (the read it \
                   replaced cost the same; a user with one saves the second statement, #833), and its \
                   record rides the commit wave (its walk a cursor declared with its first page \
                   behind the lock of what it reaches, two statements more than the capped read \
                   before, in the same round trip; #741)",
            route: DELETE,
            budget: budget(10, 6),
            method: Method::DELETE,
            path: api("/models/base:user/records/2"),
            user: MIA.to_owned(),
            body: None,
            want: StatusCode::NO_CONTENT,
        },
    ]
}

/// Deleting the order created by the cases before it. Its walk of what the delete reaches is a
/// cursor declared with its first page behind the walk's lock (the roots, the rows something hangs
/// from and the rows a link targets), three statements in one round trip (docs/decisions.md 2.2
/// "On the write path, as built" and "Rows attached during a walk", #741): 9 before the lock, 8
/// before the walk was a cursor (a capped read).
fn delete_case(id: i64) -> Case {
    Case {
        what: "delete an order",
        route: DELETE,
        budget: budget(10, 7),
        method: Method::DELETE,
        path: api(&format!("/models/sales:order/records/{id}")),
        user: MIA.to_owned(),
        body: None,
        want: StatusCode::NO_CONTENT,
    }
}

/// The health checks, outside `/api/v1` and the tenant and auth layers.
fn health_cases() -> Vec<Case> {
    let get = |what, route, budget, path: &str| Case {
        what,
        route,
        budget,
        method: Method::GET,
        path: path.to_owned(),
        user: String::new(),
        body: None,
        want: StatusCode::OK,
    };
    vec![
        get("the process is alive", LIVE, budget(0, 0), "/health/live"),
        // One ping of the request pool and one of the control connection, by the first probe of a
        // `ZN_READY_CACHE_MS` interval; the others read its verdict and send nothing
        // ([`a_burst_of_probes_sends_one_ping_pair_per_interval`]).
        get("the database answers", READY, budget(2, 2), "/health/ready"),
    ]
}

const ORDERS: &str = "/models/sales:order";

/// A `POST {ORDERS}/{verb}` case as Alice, answered 200.
fn post(what: &'static str, route: &'static str, budget: Budget, verb: &str, body: Json) -> Case {
    Case {
        what,
        route,
        budget,
        method: Method::POST,
        path: api(&format!("{ORDERS}/{verb}")),
        user: ALICE.to_owned(),
        body: Some(body),
        want: StatusCode::OK,
    }
}

/// The reads: each is one statement, whatever it joins, nests or counts.
fn read_cases(id: i64) -> Vec<Case> {
    let mut cases = vec![
        Case {
            what: "read one order",
            route: GET,
            budget: budget(1, 1),
            method: Method::GET,
            path: api(&format!("{ORDERS}/records/{id}")),
            user: ALICE.to_owned(),
            body: None,
            want: StatusCode::OK,
        },
        post(
            "read an order with its lines",
            READ,
            budget(1, 1),
            "read",
            json!({ "ids": [id], "fields": ["number", "customer", "lines"] }),
        ),
        post(
            "open an order form: its lines' rows and every display name",
            READ,
            budget(1, 1),
            "read",
            json!({ "ids": [id], "fields": [
                "number", "customer", "currency", "salesperson",
                "lines.description", "lines.quantity", "lines.price",
            ] }),
        ),
        post(
            "search a page of orders",
            SEARCH,
            budget(1, 1),
            "search",
            json!({ "limit": 50 }),
        ),
        post(
            "search a page of orders with its count",
            SEARCH,
            budget(1, 1),
            "search",
            json!({ "limit": 50, "count": true }),
        ),
        post(
            "count orders (capped)",
            COUNT,
            budget(1, 1),
            "count",
            json!({}),
        ),
        post(
            "count orders (exact)",
            COUNT,
            budget(1, 1),
            "count",
            json!({ "exact": true }),
        ),
        post(
            "group orders by state",
            GROUP,
            budget(1, 1),
            "group",
            json!({ "group_by": ["state"] }),
        ),
        // Each group with its first records, their display names and the exact counts (#602).
        post(
            "group orders by state with records",
            GROUP,
            budget(1, 1),
            "group",
            json!({ "group_by": ["state"], "measures": [{ "agg": "count" }],
                    "records": { "fields": ["number", "customer"], "limit": 20 } }),
        ),
        post(
            "a full page of groups with records",
            GROUP,
            budget(1, 1),
            "group",
            json!({ "group_by": ["state"], "limit": 1,
                    "records": { "fields": ["number", "customer"], "limit": 1 } }),
        ),
        // 10,000 orders of up to 1,000 lines: the page is cut to the budget before it is sent.
        post(
            "a search cut to the answer budget",
            SEARCH,
            budget(1, 1),
            "search",
            json!({ "limit": 10_000, "fields": ["lines"], "related_limit": 1000 }),
        ),
    ];
    cases.extend(unindexed_group_cases());
    cases
}

/// The next pages after cursors (`next`, `more`) the reads before them answered: each one statement;
/// a cursor of another read is refused before anything is sent.
fn paging_cases(id: i64, next: &Json, lines: &Json, groups: &Json, grouped: &Json) -> Vec<Case> {
    vec![
        post(
            "search the page after a cursor",
            SEARCH,
            budget(1, 1),
            "search",
            json!({ "limit": 1, "after": next }),
        ),
        Case {
            want: StatusCode::BAD_REQUEST,
            ..post(
                "a cursor of another read: refused before anything is sent",
                SEARCH,
                budget(0, 0),
                "search",
                json!({ "limit": 1, "after": lines }),
            )
        },
        post(
            "group the page after a cursor",
            GROUP,
            budget(1, 1),
            "group",
            json!({ "group_by": ["state"], "limit": 1, "after": groups }),
        ),
        post(
            "a group's next on search",
            SEARCH,
            budget(1, 1),
            "search",
            json!({ "filter": ["state", "=", grouped["key"][0]], "limit": 1,
                    "after": grouped["next"] }),
        ),
        Case {
            what: "show more of an order's lines",
            route: RELATED,
            budget: budget(1, 1),
            method: Method::POST,
            path: api(&format!("{ORDERS}/records/{id}/related/lines")),
            user: ALICE.to_owned(),
            body: Some(json!({ "limit": 1, "after": lines })),
            want: StatusCode::OK,
        },
        Case {
            what: "show more of an order's lines as rows",
            route: RELATED,
            budget: budget(1, 1),
            method: Method::POST,
            path: api(&format!("{ORDERS}/records/{id}/related/lines")),
            user: ALICE.to_owned(),
            body: Some(json!({ "fields": ["description", "quantity"], "limit": 1 })),
            want: StatusCode::OK,
        },
    ]
}

/// The cursors [`paging_cases`] continue, from the first pages of an order search, group and lines,
/// then every paging case within its budget.
#[test]
fn a_page_after_a_cursor_is_one_statement() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let lines = [("Pen", "2", "1.50"), ("Ink", "1", "4")];
        let id = s
            .create(ACME, ALICE, "sales:order", &order("S1", RICH, &lines))
            .await?;
        s.create(ACME, ALICE, "sales:order", &order("S2", RICH, &lines))
            .await?;
        let (_, page) = s
            .post(ACME, ALICE, "sales:order", "search", &json!({ "limit": 1 }))
            .await?;
        let group = json!({ "group_by": ["state"], "limit": 1 });
        let (_, groups) = s.post(ACME, ALICE, "sales:order", "group", &group).await?;
        let with_records =
            json!({ "group_by": ["state"], "records": { "fields": ["number"], "limit": 1 } });
        let (_, grouped) = s
            .post(ACME, ALICE, "sales:order", "group", &with_records)
            .await?;
        let grouped = &grouped["groups"][0];
        let path = api(&format!("{ORDERS}/records/{id}/related/lines"));
        let (_, first) = s
            .call(
                Method::POST,
                ACME,
                &path,
                Some(ALICE),
                Some(&json!({ "limit": 1 })),
            )
            .await?;
        for (what, cursor) in [
            ("search", &page["next"]),
            ("group", &groups["next"]),
            ("lines", &first["next"]),
            ("a group's records", &grouped["next"]),
        ] {
            if !cursor.is_string() {
                return Err(format!("no {what} cursor: {page} {groups} {first}").into());
            }
        }
        let cases = paging_cases(id, &page["next"], &first["next"], &groups["next"], grouped);
        run(&s, &cases, false).await.map(drop)
    })?
}

/// The header-authenticated cases, in the order they run: the reads, then the writes.
fn record_cases(id: i64, first: i64, version: &Json, lines: &[(&str, &str, &str)]) -> Vec<Case> {
    let mut cases = read_cases(id);
    cases.extend([
        Case {
            what: "create an order with two lines",
            route: CREATE,
            budget: budget(21, 20),
            method: Method::POST,
            path: api(&format!("{ORDERS}/records")),
            user: ALICE.to_owned(),
            body: Some(json!({ "values": order("S3", RICH, lines) })),
            want: StatusCode::CREATED,
        },
        Case {
            what: "update one field nothing depends on",
            route: PATCH,
            budget: budget(7, 6),
            method: Method::PATCH,
            path: api(&format!("{ORDERS}/records/{id}")),
            user: ALICE.to_owned(),
            body: Some(json!({ "version": version, "values": { "terms": "Net 30" } })),
            want: StatusCode::OK,
        },
        post(
            "confirm one order",
            ACTION,
            budget(8, 7),
            "actions/confirm",
            json!({ "ids": [first] }),
        ),
        // The same with a `when`: checked in the statement that checks access, then in the batch
        // load that also locks the record (`FOR NO KEY UPDATE`) and in the update's filter, so it
        // costs nothing on success.
        post(
            "confirm one quotation (an action with when)",
            ACTION,
            budget(8, 7),
            "actions/confirm_draft",
            json!({ "ids": [id] }),
        ),
    ]);
    cases
}

/// Alice's password in the signed fixture.
fn alice_secret() -> String {
    ["fixture", "alice", "opaque", "value"].join("-")
}

/// Signs Alice in through the real auth layer; the session cookie.
async fn sign_in(
    s: &Server,
    auth: &zn_auth::Auth<zn_server::principal::Principals>,
) -> Result<String> {
    let password = alice_secret();
    auth.set_password(
        s.acme,
        1,
        "alice@example.org",
        &password,
        false,
        &common::by()?,
    )
    .await?;
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(api("/auth/login"))
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "login": "alice@example.org", "password": password }).to_string(),
        ))?;
    let addr: SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut().insert(ConnectInfo(addr));
    let (status, headers, body) = s.send(req).await?;
    if status != StatusCode::OK {
        return Err(format!("sign-in: {status} {body}").into());
    }
    headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|c| c.trim().to_owned())
        .ok_or_else(|| "no session cookie".into())
}

/// Session-authenticated calls: what signing in costs on top of the record work.
#[test]
fn a_signed_in_request_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let (s, auth) = shop(true).await?;
        let auth = auth.ok_or("no auth")?;
        let cookie = sign_in(&s, &auth).await?;
        let cases = signed_cases(&cookie);
        run(&s, &cases, true).await.map(drop)
    })?
}

/// The session-authenticated cases, in the order they run, for the session `cookie`.
fn signed_cases(cookie: &str) -> Vec<Case> {
    let get = |what, route, budget, path: &str| Case {
        what,
        route,
        budget,
        method: Method::GET,
        path: api(path),
        user: cookie.to_owned(),
        body: None,
        want: StatusCode::OK,
    };
    vec![
        // The session, its user, companies and roles: one joined statement (SV-2; 4 and 2 before).
        get("me, first request", ME, budget(1, 1), "/auth/me"),
        get(
            "me, again (the principal cached)",
            ME,
            budget(0, 0),
            "/auth/me",
        ),
        get(
            "read one contact",
            GET,
            budget(1, 1),
            "/models/contacts:contact/records/1",
        ),
        Case {
            what: "set a password",
            route: PASSWORD,
            // Alice may not update users: refused before any database work.
            budget: budget(0, 0),
            method: Method::POST,
            path: api("/models/base:user/records/2/password"),
            user: cookie.to_owned(),
            body: Some(json!({ "password": "another-fixture-value-long" })),
            want: StatusCode::NOT_FOUND,
        },
        Case {
            what: "sign in again",
            route: LOGIN,
            // Rate limits, credential, the user in one statement (SV-2; 9 before), session: part 2
            // of the round-trip work.
            budget: budget(7, 6),
            method: Method::POST,
            path: api("/auth/login"),
            user: String::new(),
            body: Some(json!({ "login": "alice@example.org", "password": alice_secret() })),
            want: StatusCode::OK,
        },
        Case {
            what: "sign out",
            route: LOGOUT,
            budget: budget(5, 4),
            method: Method::POST,
            path: api("/auth/logout"),
            user: cookie.to_owned(),
            body: None,
            want: StatusCode::NO_CONTENT,
        },
    ]
}

/// A search, and a read by ids, of 100 orders with their lines send what the same calls send for
/// one order: related records are read per field, never per record.
#[test]
fn a_read_sends_the_same_for_one_record_or_a_hundred() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
               SELECT {t}, 'N' || g, 1, 1, 1, 'draft' FROM generate_series(1, 100) AS g;
             INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price)
               SELECT {t}, o.id, 'Line', 1, 1 FROM sales_order AS o, generate_series(1, 2)
               WHERE o.tenant_id = {t}"
        ))
        .await?;
        let fields = json!(["number", "customer", "currency", "salesperson", "lines"]);
        let form = json!(["number", "customer", "lines.quantity", "lines.price"]);
        let mut sent = Vec::new();
        for n in [1, 100] {
            let ids: Vec<i64> = (1..=n).collect();
            for (verb, body) in [
                ("search", json!({ "limit": n, "fields": fields })),
                ("read", json!({ "ids": ids, "fields": fields })),
                (
                    "search",
                    json!({ "limit": n, "fields": form, "count": true }),
                ),
                ("read", json!({ "ids": ids, "fields": form })),
            ] {
                // The first call also warms the caches; measure the second.
                s.post(ACME, ALICE, "sales:order", verb, &body).await?;
                let (answer, counts) =
                    measure(s.post(ACME, ALICE, "sales:order", verb, &body)).await;
                let (status, found) = answer?;
                let rows = found["records"].as_array().map_or(0, Vec::len);
                if status != StatusCode::OK || rows != usize::try_from(n)? {
                    return Err(format!("{verb} of {n}: {status}, {rows} records").into());
                }
                if found["records"][0]["lines"].as_array().map_or(0, Vec::len) != 2 {
                    return Err(format!("{verb} of {n}: no lines in {found}").into());
                }
                sent.push((
                    format!("{verb} {body}").replace(&format!("{n}"), "N"),
                    n,
                    counts,
                ));
            }
        }
        for (what, n, one) in sent.iter().filter(|(_, n, _)| *n == 1) {
            let hundred = sent.iter().find(|(w, k, _)| w == what && *k != *n);
            if let Some((_, _, hundred)) = hundred
                && one != hundred
            {
                return Err(
                    format!("{what}: one record sent {one}, a hundred sent {hundred}").into(),
                );
            }
        }
        Ok(())
    })?
}

/// `METHOD /path` for every `.route("/path", get(..).post(..)...)` call in `source`, paths under
/// `prefix`.
fn declared(source: &str, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, _) in source.match_indices(".route(") {
        let rest = &source[at + ".route(".len()..];
        // The call's own parentheses, so later code is not read as its methods.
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

/// Every route the server declares has a budget among the cases the tests above run.
#[test]
fn every_route_has_a_budget() -> Result {
    let version = json!(1);
    let cases = record_cases(1, 1, &version, &[])
        .into_iter()
        .chain([delete_case(1)])
        .chain(paging_cases(
            1,
            &json!("x"),
            &json!("x"),
            &json!("x"),
            &json!({}),
        ))
        .chain(health_cases())
        .chain(signed_cases("cookie"))
        .chain(upload_cases())
        .chain(audit_cases())
        .chain(jobs_cases());
    let cases: Vec<Case> = cases.collect();
    if let Some(c) = cases.iter().find(|c| !exercises(c)) {
        let (what, route) = (c.what, c.route);
        return Err(format!("{what}: {route} labels {} {}", c.method, c.path).into());
    }
    let covered: Vec<&str> = cases.iter().map(|c| c.route).collect();
    let mut listed = declared(include_str!("../src/records/mod.rs"), "");
    let records = listed.len();
    listed.extend(declared(include_str!("../../zn-auth/src/http.rs"), "/auth"));
    let auth = listed.len() - records;
    listed.extend(declared(include_str!("../src/lib.rs"), ""));
    listed.extend(declared(include_str!("../src/files.rs"), ""));
    listed.extend(declared(include_str!("../src/cascade/route.rs"), ""));
    if records < 10 || auth < 3 || listed.len() < records + auth + 2 {
        return Err(format!("the route declarations were not found: {listed:?}").into());
    }
    let missing: Vec<&String> = listed
        .iter()
        .filter(|r| !covered.contains(&r.as_str()))
        .collect();
    if !missing.is_empty() {
        return Err(format!("routes without a round-trip budget: {missing:?}").into());
    }
    let unstated: Vec<&String> = listed
        .iter()
        .filter(|r| CELLS.iter().filter(|(c, ..)| c == r).count() != 1)
        .collect();
    let stale: Vec<&str> = CELLS
        .iter()
        .map(|(r, ..)| *r)
        .filter(|r| !listed.iter().any(|l| l == r))
        .collect();
    let over: Vec<&str> = CELLS
        .iter()
        .filter(
            |(_, c, _)| matches!(c, Cells::At(n) | Cells::AtPlusRoles(n) if *n > MAX_ANSWER_CELLS),
        )
        .map(|(r, ..)| *r)
        .collect();
    if unstated.is_empty() && stale.is_empty() && over.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "routes without one worst-case cells entry: {unstated:?}; entries for no route: \
             {stale:?}; over the answer budget: {over:?}"
        )
        .into())
    }
}

/// The most values a route's answer can hold.
enum Cells {
    /// No records: a status, a principal, nothing.
    Nothing,
    /// A `zn_sql::query::Read` or a group page, cut to the answer budget (`ZN_ANSWER_CELLS`,
    /// [`MAX_ANSWER_CELLS`] by default) before it is sent; only one record too wide for it is
    /// refused (`ZN-H450`).
    Budget,
    /// A fixed bound from the route's caps.
    At(u64),
    /// A fixed bound from the route's caps plus one value per role the installed modules declare
    /// (a principal's roles: the registry bounds them, not the data).
    AtPlusRoles(u64),
    /// A write set's summary (the ids it touched and its messages), not a read answer.
    Summary,
}

/// The worst-case answer cells of every route, as a function of its caps (`fields.rs`, `read.rs`,
/// `group.rs`; `docs/decisions.md` section 3): `(route, cells, formula)`.
const CELLS: &[(&str, Cells, &str)] = &[
    (
        SEARCH,
        Cells::Budget,
        "max(limit (<= ZN_PAGE_MAX), 1 with a count) x (columns and sort keys + 2 per ref + per \
         nested field 1 + (related_limit (<= ZN_RELATED_PAGE_MAX, default 50) + 1) x its row width \
         + 2 with a count), the page cut to ZN_ANSWER_CELLS",
    ),
    (
        READ,
        Cells::Budget,
        "ids (<= 1,000) x (columns and sort keys + 2 per ref + per nested field 1 + \
         (related_limit (<= ZN_RELATED_PAGE_MAX, default 50) + 1) x its row width), the page cut \
         to ZN_ANSWER_CELLS",
    ),
    (
        GET,
        Cells::Budget,
        "1 x (columns + 2 per ref + per nested field 1 + (related_limit (<= and by default \
         ZN_RELATED_PAGE_MAX) + 1) x its row width), the lists cut to ZN_ANSWER_CELLS",
    ),
    (
        COUNT,
        Cells::At(3),
        "one row: the count, the page marker and a null id",
    ),
    (
        GROUP,
        Cells::Budget,
        "limit (<= ZN_PAGE_MAX) x (group_by + measures, <= 16; with records also 2 per ref key, the \
         count, the records' array and (records.limit (<= ZN_RELATED_PAGE_MAX) + 1) x its row \
         width), the page then the records cut to ZN_ANSWER_CELLS",
    ),
    (
        CREATE,
        Cells::Budget,
        "the record read back as GET reads it",
    ),
    (PATCH, Cells::Budget, "the record read back as GET reads it"),
    (DELETE, Cells::Nothing, "no body"),
    (PASSWORD, Cells::Nothing, "no body"),
    (
        RELATED,
        Cells::Budget,
        "1 x (system columns + 1 + (limit (<= ZN_PAGE_MAX, default 80) + 1) x the list's row \
         width and sort keys), the page cut to ZN_ANSWER_CELLS (at least one row)",
    ),
    (
        ACTION,
        Cells::Summary,
        "the ids its write set touched, and its messages",
    ),
    (
        ME,
        Cells::AtPlusRoles(100_009),
        "9 fields + at most ZN_COMPANIES_INLINE (<= 100,000) companies, the rest counted and read \
         by keyset (companies_after) through a search of the company model + one per role the \
         user holds (at most the roles the installed modules declare)",
    ),
    (LOGOUT, Cells::Nothing, "no body"),
    (LOGIN, Cells::Nothing, "the user id"),
    (LIVE, Cells::Nothing, "a status"),
    (READY, Cells::Nothing, "a status"),
    (
        UPLOAD,
        Cells::At(6),
        "the file: id, name, previews (none yet), size, state and type",
    ),
    (
        AUDIT_SEARCH,
        Cells::At(70_003),
        "limit (<= ZN_PAGE_MAX, at most 10,000) x 7 (seq, at, kind, actor, via, subject, detail) \
         + count, capped and more, the page also cut where its bytes pass ZN_ANSWER_BYTES",
    ),
    (AUDIT_COUNT, Cells::At(2), "the count and capped"),
    (
        JOB,
        Cells::At(7),
        "one job: its kind, state, count and code, and the job ahead's id, state and code",
    ),
];

/// Whether `case` sends what its `route` names: the same method, and a path (under `/api/v1` unless
/// a health check, query string aside) whose segments equal the route's, `{name}` matching any one
/// segment. A mislabelled case would leave its real route without a budget unnoticed.
fn exercises(case: &Case) -> bool {
    let Some((method, pattern)) = case.route.split_once(' ') else {
        return false;
    };
    let full = if pattern.starts_with("/health/") {
        pattern.to_owned()
    } else {
        api(pattern)
    };
    let path = case.path.split('?').next().unwrap_or_default();
    let (want, got): (Vec<&str>, Vec<&str>) =
        (full.split('/').collect(), path.split('/').collect());
    method == case.method.as_str()
        && want.len() == got.len()
        && want
            .iter()
            .zip(&got)
            .all(|(w, g)| w == g || (w.starts_with('{') && w.ends_with('}') && !g.is_empty()))
}

/// A `ref_many` delta at its worst: new links to add and one to remove (rule 17; the route is
/// `PATCH`, whose update of one field is budgeted with the record cases).
#[test]
fn a_link_delta_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO contacts_tag (tenant_id, name) VALUES ({t}, 'a'), ({t}, 'b'), ({t}, 'c');
             INSERT INTO contacts_contact__tags (tenant_id, source, target)
               SELECT {t}, 1, id FROM contacts_tag WHERE tenant_id = {t} AND name = 'c'"
        ))
        .await?;
        // Also the warm-up: fills the host and time-zone caches.
        let (_, read) = s.get(ACME, ALICE, "contacts:contact", 1).await?;
        let version = read["record"]["version"].clone();
        let case = Case {
            what: "add two links and remove one (a ref_many delta)",
            route: PATCH,
            // The update of one field (7), one readable check over add and remove, the delete,
            // the look-up of the added ids among the links, the insert of the new ones.
            budget: budget(11, 10),
            method: Method::PATCH,
            path: api("/models/contacts:contact/records/1"),
            user: ALICE.to_owned(),
            body: Some(json!({
                "version": version,
                "values": { "tags": { "add": [1, 2], "remove": [3] } },
            })),
            want: StatusCode::OK,
        };
        run(&s, &[case], false).await.map(drop)
    })?
}

/// Runs keyed cases in order, each with its `Idempotency-Key`, and reports every budget that is
/// off, and any unexpected answer; the bodies in order.
async fn run_keyed(s: &Server, cases: &[(Case, &str)]) -> Result<Vec<Json>> {
    let mut off = Vec::new();
    let mut bodies = Vec::new();
    for (case, key) in cases {
        let what = format!("{} ({}, key {key})", case.what, case.route);
        if !exercises(case) {
            return Err(format!("{what}: sends {} {}", case.method, case.path).into());
        }
        let (status, body, sent) = send(s, case, false, Some(key)).await?;
        if status != case.want {
            return Err(format!("{what}: {status} {body}").into());
        }
        if let Err(e) = case.budget.check(&what, sent) {
            off.push(e);
        }
        bodies.push(body);
    }
    if off.is_empty() {
        Ok(bodies)
    } else {
        Err(off.join("\n").into())
    }
}

/// Keyed writes (`Idempotency-Key`, docs/decisions.md 3 "Request keys"): the claim rides with
/// `BEGIN` and the finish with `COMMIT` (one statement each, no round trip of their own); a
/// replay is the request's own checks before the claim, `BEGIN` with the claim, then the rollback
/// beside the answer's read (one round trip); a key reused for another request is the checks, the
/// claim and the rollback; a keyed request refused before its claim looks its key up once.
/// Unkeyed budgets are unchanged (the cases above).
#[test]
fn keyed_writes_stay_within_their_budget() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let lines = [("Pen", "2", "1.50"), ("Ink", "1", "4")];
        let first = s
            .create(ACME, ALICE, "sales:order", &order("S1", RICH, &lines))
            .await?;
        let id = s
            .create(ACME, ALICE, "sales:order", &order("S2", RICH, &lines))
            .await?;
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        let version = read["record"]["version"].clone();
        let cases = keyed_cases(id, first, &version, &lines);
        let bodies = run_keyed(&s, &cases).await?;
        let new = bodies
            .first()
            .and_then(|b| b["record"]["id"].as_i64())
            .ok_or("no id")?;
        let delete = |what, budget| Case {
            what,
            budget,
            ..delete_case(new)
        };
        let deletes = [
            (
                // 11 before the walk's lock (#741).
                delete("delete an order with a key", budget(12, 7)),
                "key-delete-0001",
            ),
            (
                delete("delete it again with the same key: a replay", budget(4, 2)),
                "key-delete-0001",
            ),
        ];
        run_keyed(&s, &deletes).await.map(drop)
    })?
}

/// The keyed cases, in the order they run.
fn keyed_cases(
    id: i64,
    first: i64,
    version: &Json,
    lines: &[(&str, &str, &str)],
) -> Vec<(Case, &'static str)> {
    let create = |what, budget, number: &str, want| Case {
        what,
        route: CREATE,
        budget,
        method: Method::POST,
        path: api(&format!("{ORDERS}/records")),
        user: ALICE.to_owned(),
        body: Some(json!({ "values": order(number, RICH, lines) })),
        want,
    };
    let update = |what, budget| Case {
        what,
        route: PATCH,
        budget,
        method: Method::PATCH,
        path: api(&format!("{ORDERS}/records/{id}")),
        user: ALICE.to_owned(),
        body: Some(json!({ "version": version, "values": { "terms": "Net 60" } })),
        want: StatusCode::OK,
    };
    let confirm = |what, budget| {
        post(
            what,
            ACTION,
            budget,
            "actions/confirm",
            json!({ "ids": [first] }),
        )
    };
    vec![
        (
            create(
                "create an order with two lines, with a key",
                budget(23, 20),
                "S3",
                StatusCode::CREATED,
            ),
            "key-create-0001",
        ),
        (
            create(
                // Its link checks before the claim (3), `BEGIN` with the claim, then the rollback
                // beside the answer's read.
                "the same create again: a replay",
                budget(8, 5),
                "S3",
                StatusCode::CREATED,
            ),
            "key-create-0001",
        ),
        (
            create(
                // The link checks, `BEGIN` with the claim, the rollback.
                "the key with another body: refused",
                budget(7, 5),
                "S4",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            "key-create-0001",
        ),
        (
            Case {
                body: Some(json!({ "values": 1 })),
                ..create(
                    "a keyed create refused before its claim: one look-up",
                    budget(1, 1),
                    "S5",
                    StatusCode::BAD_REQUEST,
                )
            },
            "key-create-0002",
        ),
        (
            create(
                // The write up to the failing insert, its rollback, then one collision statement.
                "a keyed create whose number is taken: the conflicts in one statement more",
                budget(10, 8),
                "S1",
                StatusCode::CONFLICT,
            ),
            "key-create-0003",
        ),
        (
            update("update one field with a key", budget(9, 6)),
            "key-update-0001",
        ),
        (
            update("the same update again: a replay", budget(5, 2)),
            "key-update-0001",
        ),
        (
            confirm("confirm one order with a key", budget(10, 7)),
            "key-action-0001",
        ),
        (
            // The readable check before the claim, `BEGIN` with the claim, the rollback.
            confirm("the same confirm again: a replay", budget(5, 3)),
            "key-action-0001",
        ),
    ]
}

// ── Writes of many records and children (SV-1) ──

/// A create of an order with `n` lines, of a contact with `n` people (each with an owner and two
/// tags, so every child names records the caller must read and links to add), a confirm of `n`
/// orders (`first..first + n`) and a purge of `n` quotations (`purged..purged + n`, as Mia), with
/// their budgets for `n`.
fn many_cases(n: usize, first: i64, purged: i64, budgets: [Budget; 4]) -> Vec<Case> {
    let lines: Vec<(&str, &str, &str)> = vec![("Pen", "2", "1.50"); n];
    let people: Vec<Json> = (1..=n)
        .map(|i| json!({ "name": format!("Person {i}"), "owner": 1, "tags": [1, 2] }))
        .collect();
    let ids: Vec<i64> = (first..).take(n).collect();
    let [lines_budget, people_budget, confirm_budget, purge_budget] = budgets;
    vec![
        Case {
            what: "create an order with n lines",
            route: CREATE,
            budget: lines_budget,
            method: Method::POST,
            path: api(&format!("{ORDERS}/records")),
            user: ALICE.to_owned(),
            body: Some(json!({ "values": order(&format!("L{n}"), RICH, &lines) })),
            want: StatusCode::CREATED,
        },
        Case {
            what: "create a contact with n people, each with an owner and two tags",
            route: CREATE,
            budget: people_budget,
            method: Method::POST,
            path: api("/models/contacts:contact/records"),
            user: ALICE.to_owned(),
            body: Some(json!({ "values": {
                "name": format!("Organisation {n}"), "kind": "organisation", "tags": [1],
                "people": people,
            } })),
            want: StatusCode::CREATED,
        },
        post(
            "confirm n orders",
            ACTION,
            confirm_budget,
            "actions/confirm",
            json!({ "ids": ids }),
        ),
        Case {
            user: MIA.to_owned(),
            ..post(
                "purge n quotations",
                ACTION,
                purge_budget,
                "actions/purge_draft",
                json!({ "ids": (purged..).take(n).collect::<Vec<i64>>() }),
            )
        },
    ]
}

/// A create with 100 children sends what a create with one sends: the children are inserted in one
/// statement, their links in one per field, the records they name checked in one per target model
/// together with the parent's, and every written record's scope in one per model and scope. A
/// confirm of 100 orders sends what a confirm of one sends: its updates are one run (a locking read
/// and one update), its scope checks one statement; so does a purge of 100 quotations (its deletes
/// a locking read and one delete).
#[test]
fn a_write_sends_the_same_for_one_child_or_a_hundred() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO contacts_tag (tenant_id, name) VALUES ({t}, 'a'), ({t}, 'b');
             INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
               SELECT {t}, 'C' || g, 1, 1, 1, 'draft' FROM generate_series(1, 203) AS g"
        ))
        .await?;
        // The warm-up: fills the host and time-zone caches and starts the module's runtime.
        s.create(
            ACME,
            ALICE,
            "sales:order",
            &order("W1", RICH, &[("Pen", "1", "1")]),
        )
        .await?;
        let (status, _) = s
            .post(
                ACME,
                ALICE,
                "sales:order",
                "actions/confirm",
                &json!({ "ids": [1] }),
            )
            .await?;
        if status != StatusCode::OK {
            return Err(format!("warm-up confirm: {status}").into());
        }
        // Before SV-1 the creates sent one statement more per line (its scope check) and four more
        // per person (its scope check, its two link checks, its links' insert): 120 and 411 at 100.
        // The contact and its people run the caller check `own_company` (#783): one statement more,
        // in the scope check's round trip, for one person or a hundred (13 before).
        let creates = [budget(21, 20), budget(14, 12)];
        // A confirm sends 8 for one order (its version read and update) and 9 in the same 7 round
        // trips for 100: the run's savepoint sent with its locking read, and one update (decisions
        // 2.3 "Writes in runs"); 206 at 100 before, two statements per order, and 305 before the
        // scope checks became one statement.
        // A purge of quotations sends 10 for one (the record's check, the records its delete
        // reaches as a cursor declared with its first page behind their lock, three statements of
        // one round trip, and the delete) and 11 in 7 round trips for 100: the savepoint with the
        // locking read, one walk and one delete; 305 at 100 before, three statements per record,
        // one fewer before the walk's lock (#741) and two fewer before the walk was a cursor
        // (decisions 2.2 "On the write path, as built", "Rows attached during a walk").
        let one = [creates[0], creates[1], budget(8, 7), budget(10, 7)];
        let hundred = [creates[0], creates[1], budget(9, 7), budget(11, 7)];
        let mut off = Vec::new();
        if let Err(e) = run(&s, &many_cases(1, 2, 103, one), false).await {
            off.push(e.to_string());
        }
        if let Err(e) = run(&s, &many_cases(100, 3, 104, hundred), false).await {
            off.push(e.to_string());
        }
        if off.is_empty() {
            Ok(())
        } else {
            Err(off.join("\n").into())
        }
    })?
}

/// Concurrent first requests of one session share one refresh (SV-2): eight cold `me` calls at
/// once send the one joined statement a single cold call sends, and every one is answered. Those
/// that arrive while it runs share its outcome; any that arrive after it landed hit the cache.
#[test]
fn concurrent_first_requests_of_a_session_share_one_refresh() -> Result {
    zn_sql::block_on(async {
        let (server, auth) = shop(true).await?;
        let auth = auth.ok_or("no auth")?;
        let cookie = sign_in(&server, &auth).await?;
        let me = || async {
            let mut req = Request::builder()
                .method(Method::GET)
                .uri(api("/auth/me"))
                .header(header::HOST, ACME)
                .header("sec-fetch-site", "same-origin")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())?;
            let addr: SocketAddr = "192.0.2.10:50000".parse()?;
            req.extensions_mut().insert(ConnectInfo(addr));
            let (status, _, body) = server.send(req).await?;
            Result::<(StatusCode, Option<i64>)>::Ok((status, body["user"].as_i64()))
        };
        let before = auth.cache_stats();
        let me = || Box::pin(me());
        let (answers, sent) = measure(Box::pin(async {
            let (one, two, three, four, five, six, seven, eight) =
                tokio::join!(me(), me(), me(), me(), me(), me(), me(), me());
            [one, two, three, four, five, six, seven, eight]
        }))
        .await;
        for answer in answers {
            let answer = answer?;
            if answer != (StatusCode::OK, Some(1)) {
                return Err(format!("a concurrent first request: {answer:?}").into());
            }
        }
        budget(1, 1).check("eight concurrent first requests of one session", sent)?;
        let after = auth.cache_stats();
        let refreshes = after.refreshes - before.refreshes;
        let others = (after.shared - before.shared) + (after.hits - before.hits);
        if (refreshes, others) != (1, 7) {
            return Err(format!("{refreshes} refreshes, {others} shared or cached").into());
        }
        Ok(())
    })?
}

/// Readiness (rules 17 and 18, docs/decisions.md 8 "Readiness is cheap"): a burst of concurrent probes sends
/// one ping pair, later probes within `ZN_READY_CACHE_MS` send nothing, and the first probe after the
/// interval sends the next pair; counted with the meter, never timed. The bodies are generic: no
/// tenant count, no command, no reason.
#[test]
fn a_burst_of_probes_sends_one_ping_pair_per_interval() -> Result {
    use std::time::Duration;
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state.ready().set_every(Duration::from_secs(3600));
        let probe = || s.call(Method::GET, ACME, "/health/ready", None, None);
        let (burst, sent) = measure(Box::pin(async {
            let b = tokio::join!(
                probe(),
                probe(),
                probe(),
                probe(),
                probe(),
                probe(),
                probe(),
                probe()
            );
            [b.0, b.1, b.2, b.3, b.4, b.5, b.6, b.7]
        }))
        .await;
        budget(2, 2).check("eight probes at once", sent)?;
        for answer in burst {
            assert_eq!(answer?, (StatusCode::OK, json!({"status": "ready"})));
        }
        let (again, sent) = measure(probe()).await;
        assert_eq!(again?.0, StatusCode::OK);
        budget(0, 0).check("a probe within the interval", sent)?;
        // At the shortest interval: the first probe after it sends the next pair.
        s.state.ready().set_every(Duration::from_millis(100));
        tokio::time::sleep(Duration::from_millis(150)).await;
        let (after, sent) = measure(probe()).await;
        assert_eq!(after?.0, StatusCode::OK);
        budget(2, 2).check("the first probe after the interval", sent)?;
        let counted = s.state.ready_stats();
        assert_eq!((counted.probes, counted.pings), (10, 2));
        // Not ready: the code and two words, nothing about why.
        s.state.mark_unsafe();
        let (down, sent) = measure(probe()).await;
        budget(0, 0).check("a probe of an unsafe pool", sent)?;
        let (status, mut body) = down?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        // The request id every error answer carries (observe), and nothing else.
        assert!(
            body["request"].as_str().is_some_and(|r| r.len() == 32),
            "{body}"
        );
        body.as_object_mut().map(|o| o.remove("request"));
        assert_eq!(body, json!({"code": "ZN-H420", "message": "not ready"}));
        Ok(())
    })?
}

/// Files for tenant `t` (docs/decisions.md 7.8): a blob and a file named `name`, referenced by the
/// contact Rich's `photo`.
fn photo(t: i64, name: &str) -> String {
    format!(
        "INSERT INTO zn_blob (tenant_id, sha256, size, type, state)
           VALUES ({t}, sha256(convert_to('{name}', 'UTF8')), 1234, 'image/png', 'clean');
         INSERT INTO zn_file (tenant_id, blob_id, name, type, model, field, created_by)
           SELECT {t}, id, '{name}', 'image/png', 'contacts:contact', 'photo', 1
           FROM zn_blob WHERE tenant_id = {t} AND sha256 = sha256(convert_to('{name}', 'UTF8'));
         UPDATE contacts_contact SET photo__file =
           (SELECT id FROM zn_file WHERE tenant_id = {t} AND name = '{name}')
         WHERE tenant_id = {t} AND name = 'Rich'"
    )
}

/// A `file` field reads as its file's metadata, joined in the read's one statement: a record that
/// references a file, a record that does not (`null`), a page of both, and a child row's file in an
/// order's lines, each with the budget of the same read without files (rule 17). Another tenant's
/// file never shows, and every answer is counted at least as long as it is written (the test
/// server checks it after every response).
#[test]
fn a_file_reads_as_its_metadata_in_the_same_statement() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &sheet).await?;
        let (a, b) = (s.acme.0, s.beta.0);
        s.owner(&format!(
            "INSERT INTO contacts_contact (tenant_id, name) VALUES ({b}, 'Rich');
             {}; {};
             INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
               VALUES ({a}, 'F1', 1, 1, 1, 'draft');
             INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
               VALUES ({a}, 1, 'With', 1, 5, 5), ({a}, 1, 'Without', 1, 5, 5);
             UPDATE sales_order_line SET sheet__file = (SELECT id FROM zn_file WHERE tenant_id = {a})
               WHERE tenant_id = {a} AND description = 'With'",
            photo(a, "face \"1\".png"),
            photo(b, "beta.png"),
        ))
        .await?;
        let face = |id: i64, name: &str| {
            json!({
                "id": id, "name": name, "previews": [], "size": 1234, "state": "clean",
                "type": "image/png",
            })
        };
        // Also the warm-up: fills the host and time-zone caches.
        let (_, warm) = s.get(ACME, ALICE, "contacts:contact", 2).await?;
        assert_eq!(warm["record"]["photo"], Json::Null, "{warm}");
        let get = |what, user: &str, id: i64| Case {
            what,
            route: GET,
            budget: budget(1, 1),
            method: Method::GET,
            path: api(&format!("/models/contacts:contact/records/{id}")),
            user: user.to_owned(),
            body: None,
            want: StatusCode::OK,
        };
        let post = |what, model: &str, verb: &str, body: Json| Case {
            what,
            route: if verb == "search" { SEARCH } else { READ },
            budget: budget(1, 1),
            method: Method::POST,
            path: api(&format!("/models/{model}/{verb}")),
            user: ALICE.to_owned(),
            body: Some(body),
            want: StatusCode::OK,
        };
        let cases = [
            get("read a contact with a photo", ALICE, 1),
            get("read a contact without one", ALICE, 2),
            post(
                "search contacts with their photos",
                "contacts:contact",
                "search",
                json!({ "limit": 50, "fields": ["name", "photo"] }),
            ),
            post(
                "read an order's lines with their sheets",
                "sales:order",
                "read",
                json!({ "ids": [1], "fields": ["number", "lines.description", "lines.sheet"] }),
            ),
        ];
        let bodies = run(&s, &cases, false).await?;
        let acme = face(1, "face \"1\".png");
        assert_eq!(bodies[0]["record"]["photo"], acme, "{}", bodies[0]);
        assert_eq!(bodies[1]["record"]["photo"], Json::Null, "{}", bodies[1]);
        let photos: Vec<(&Json, &Json)> =
            bodies[2]["records"].as_array().map_or_else(Vec::new, |r| {
                r.iter().map(|c| (&c["name"], &c["photo"])).collect()
            });
        assert!(photos.contains(&(&json!("Rich"), &acme)), "{}", bodies[2]);
        assert!(
            photos.contains(&(&json!("Tight"), &Json::Null)),
            "{}",
            bodies[2]
        );
        let lines = &bodies[3]["records"][0]["lines"];
        let sheets = [0, 1].map(|i| (&lines[i]["description"], &lines[i]["sheet"]));
        assert_eq!(
            sheets,
            [(&json!("With"), &acme), (&json!("Without"), &Json::Null)],
            "{}",
            bodies[3]
        );
        // The other tenant's Rich references its own file, which no Acme answer shows.
        assert!(
            bodies.iter().all(|b| !b.to_string().contains("beta.png")),
            "{bodies:?}"
        );
        Ok(())
    })?
}

// ── uploads (docs/decisions.md 7.8 "The upload path") ──

/// An upload of new bytes (reserve, the store, then stored: two waves) and of the same bytes again
/// (reserve finds them stored and writes the file row: one wave).
fn upload_cases() -> Vec<Case> {
    let case = |what, budget, name: &str| Case {
        what,
        route: UPLOAD,
        budget,
        method: Method::POST,
        path: api(&format!(
            "/files?model=contacts:contact&field=photo&name={name}"
        )),
        user: ALICE.to_owned(),
        body: None,
        want: StatusCode::CREATED,
    };
    vec![
        case("upload new bytes", budget(8, 2), "new.png"),
        case("upload bytes the tenant holds", budget(4, 1), "again.png"),
    ]
}

/// A PNG header of 2 by 2 pixels and some padding: an image the photo field takes.
fn photo_bytes() -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    b.extend(2_u32.to_be_bytes());
    b.extend(2_u32.to_be_bytes());
    b.extend([8, 6, 0, 0, 0]);
    b.resize(256, 0);
    b
}

#[test]
fn an_upload_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let root = std::env::temp_dir().join(format!("zn-roundtrips-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let settings = zn_files::Settings {
            store: Some(zn_files::StoreKind::Local {
                dir: root.join("files"),
            }),
            spool_dir: root.join("spool"),
            ..zn_files::Settings::default()
        };
        s.state
            .set_files(zn_files::Files::open(settings)?.ok_or("no store")?);
        if s.state.files().is_none() {
            return Err("the filestore did not take".into());
        }
        // The warm-up: fills the host and time-zone caches.
        s.get(ACME, ALICE, "contacts:contact", 1).await?;
        let mut off = Vec::new();
        for case in upload_cases() {
            let what = format!("{} ({})", case.what, case.route);
            if !exercises(&case) {
                return Err(format!("{what}: sends {} {}", case.method, case.path).into());
            }
            let req = Request::builder()
                .method(case.method.clone())
                .uri(&case.path)
                .header(header::HOST, ACME)
                .header("x-test-user", &case.user)
                .body(Body::from(photo_bytes()))?;
            let (answer, sent) = measure(s.send(req)).await;
            let (status, _, body) = answer?;
            if status != case.want {
                return Err(format!("{what}: {status} {body}").into());
            }
            if let Err(e) = case.budget.check(&what, sent) {
                off.push(e);
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        if off.is_empty() {
            Ok(())
        } else {
            Err(off.join("\n").into())
        }
    })?
}

// ── the password route's refusals and its success | hardening ──

/// Signs `login` (user `user`) in with `password` set by an administrator, or by the operator's
/// setup when `setup` (the user may then set their own once); the session cookie.
async fn sign_in_user(
    s: &Server,
    auth: &zn_auth::Auth<zn_server::principal::Principals>,
    (user, login): (i64, &str),
    password: &str,
    setup: bool,
) -> Result<String> {
    let by = common::by()?;
    if setup {
        auth.set_setup_password(s.acme, user, login, password, &by)
            .await?;
    } else {
        auth.set_password(s.acme, user, login, password, false, &by)
            .await?;
    }
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(api("/auth/login"))
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "login": login, "password": password }).to_string(),
        ))?;
    let addr: SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut().insert(ConnectInfo(addr));
    let (status, headers, body) = s.send(req).await?;
    if status != StatusCode::OK {
        return Err(format!("sign-in: {status} {body}").into());
    }
    headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|c| c.trim().to_owned())
        .ok_or_else(|| "no session cookie".into())
}

/// The record password route: a narrowed update right (`ZN-A616`) is refused before any database
/// work; an administrator's set of another user's password (a new credential) and a user's own set
/// of the setup one (a replaced credential) each send the two reads and one write wave with the
/// audit record; the refusal of an own set past the setup one (`ZN-A617`) stops at the credential
/// read, before the hash.
#[test]
fn the_password_route_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let own_record = |sales: &mut Json| -> Result {
            let access = sales["access"]
                .as_array_mut()
                .and_then(|a| {
                    a.iter_mut()
                        .find(|e| e["model"] == "base:user" && e["role"] == "sales:user")
                })
                .ok_or("no access of sales:user to base:user")?;
            access["update"] = json!(true);
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "own_user", "model": "base:user", "roles": ["sales:user"],
                    "filter": ["id", "=", { "$ctx": "user" }], "ops": { "update": true },
                }));
            Ok(())
        };
        let (s, auth) = common::shop::shop_signed_patched(&own_record).await?;
        let auth = auth.ok_or("no auth")?;
        let alice =
            sign_in_user(&s, &auth, (1, "alice@example.org"), &alice_secret(), false).await?;
        let mia_secret = ["fixture", "mia", "opaque", "value"].join("-");
        let mia = sign_in_user(&s, &auth, (3, "mia@example.org"), &mia_secret, false).await?;
        let set = |what, budget, user: &str, id: i64, want| Case {
            what,
            route: PASSWORD,
            budget,
            method: Method::POST,
            path: api(&format!("/models/base:user/records/{id}/password")),
            user: user.to_owned(),
            body: Some(json!({ "password": "another-fixture-value-long" })),
            want,
        };
        let me = |what, user: &str| Case {
            what,
            route: ME,
            budget: budget(1, 1),
            method: Method::GET,
            path: api("/auth/me"),
            user: user.to_owned(),
            body: None,
            want: StatusCode::OK,
        };
        // Each session's first request reads its principal; the sets below are measured warm.
        let cases = [
            me("alice's first request", &alice),
            me("mia's first request", &mia),
            set(
                "a narrowed update right (ZN-A616)",
                budget(0, 0),
                &alice,
                2,
                StatusCode::FORBIDDEN,
            ),
            set(
                "an administrator sets another user's",
                // Bob has no credential yet: the login read, the credential read, then one write
                // wave, the insert, its audit record and COMMIT (docs/decisions.md 7.7, 7.9).
                budget(7, 3),
                &mia,
                2,
                StatusCode::NO_CONTENT,
            ),
            set(
                "an administrator's own, past the setup one (ZN-A617)",
                // The login read and the credential read: refused before the hash and the update.
                budget(2, 2),
                &mia,
                3,
                StatusCode::FORBIDDEN,
            ),
        ];
        run(&s, &cases, true).await?;
        // After the operator's setup the user sets their own once, replacing the credential: the
        // write wave is the update, the guard that it landed, the audit record and COMMIT.
        let setup = ["fixture", "setup", "opaque", "value"].join("-");
        let mia = sign_in_user(&s, &auth, (3, "mia@example.org"), &setup, true).await?;
        let cases = [
            me("mia's first request after the setup", &mia),
            set(
                "a user's own, the setup one",
                budget(8, 3),
                &mia,
                3,
                StatusCode::NO_CONTENT,
            ),
        ];
        run(&s, &cases, true).await.map(drop)
    })?
}

// ── gapless numbering | docs/decisions.md 7.17 ──

/// The order's create, update and confirm with its `number` numbered as the example declares it
/// send what they send on the fixture's plain field (`create an order with two lines`, `update one
/// field nothing depends on`), except the confirm that numbers the order, which sends the draw first
/// in the wave of its `COMMIT`: one statement more than `confirm one order` and no round trip more.
/// A create giving a number (Mia, an administrator) sends the draw that keeps it and its
/// `sequence.explicit` audit record in the same wave: two statements more than the plain create, no
/// round trip more (decisions 7.17 "As built", SQ1).
#[test]
fn a_numbered_order_costs_its_draw_and_record_only_in_the_commit_wave() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(10_000, &common::shop::numbered_number).await?;
        let lines = [("Pen", "2", "1.50"), ("Ink", "1", "4")];
        let mut values = order("", RICH, &lines);
        values.as_object_mut().ok_or("no values")?.remove("number");
        // Also the warm-up: fills the host and time-zone caches.
        s.create(ACME, ALICE, "sales:order", &values).await?;
        let id = s.create(ACME, ALICE, "sales:order", &values).await?;
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        let version = read["record"]["version"].clone();
        let mut given = values.clone();
        given["number"] = json!("ORD-2612-0040");
        given["quoted_on"] = json!("2026-12-03");
        let cases = [
            Case {
                what: "create a numbered order with two lines",
                route: CREATE,
                budget: budget(21, 20),
                method: Method::POST,
                path: api(&format!("{ORDERS}/records")),
                user: ALICE.to_owned(),
                body: Some(json!({ "values": values })),
                want: StatusCode::CREATED,
            },
            Case {
                what: "update one field of a numbered order",
                route: PATCH,
                budget: budget(7, 6),
                method: Method::PATCH,
                path: api(&format!("{ORDERS}/records/{id}")),
                user: ALICE.to_owned(),
                body: Some(json!({ "version": version, "values": { "terms": "Net 30" } })),
                want: StatusCode::OK,
            },
            post(
                "confirm one order that numbers it",
                ACTION,
                budget(9, 7),
                "actions/confirm",
                json!({ "ids": [id] }),
            ),
            Case {
                what: "create an order giving its number",
                route: CREATE,
                budget: budget(23, 20),
                method: Method::POST,
                path: api(&format!("{ORDERS}/records")),
                user: MIA.to_owned(),
                body: Some(json!({ "values": given })),
                want: StatusCode::CREATED,
            },
        ];
        run(&s, &cases, false).await?;
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        assert!(read["record"]["number"].is_string(), "{read}");
        Ok(())
    })?
}

// ── The attach guard rides the write's first statement | filestore step 3b ──

/// An upload of Alice's for `model`.`field`; the file's id.
async fn alices_file(s: &Server, model: &str, field: &str) -> Result<i64> {
    let req = Request::builder()
        .method(Method::POST)
        .uri(api(&format!(
            "/files?model={model}&field={field}&name=a.png"
        )))
        .header(header::HOST, ACME)
        .header("x-test-user", ALICE)
        .body(Body::from(photo_bytes()))?;
    let (status, _, body) = s.send(req).await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["id"]
        .as_i64()
        .ok_or_else(|| format!("no id in {body}").into())
}

/// A write that sets files sends one statement more than the same write without one (the attach
/// guard, one for every model and field it names) and no round trip more.
#[test]
fn a_write_that_attaches_a_file_costs_one_statement_and_no_round_trip() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &attachable).await?;
        let root =
            std::env::temp_dir().join(format!("zn-roundtrips-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let settings = zn_files::Settings {
            store: Some(zn_files::StoreKind::Local {
                dir: root.join("files"),
            }),
            spool_dir: root.join("spool"),
            ..zn_files::Settings::default()
        };
        s.state
            .set_files(zn_files::Files::open(settings)?.ok_or("no store")?);
        let lines = [("Pen", "2", "1.50")];
        // The warm-up: fills the host and time-zone caches.
        s.create(ACME, ALICE, "sales:order", &order("W1", RICH, &lines))
            .await?;
        let document = alices_file(&s, "sales:order", "document").await?;
        let sheet = alices_file(&s, "sales:order_line", "sheet").await?;
        let next = alices_file(&s, "sales:order", "document").await?;
        let create = |what, statements, number: &str, files: bool| {
            let mut values = order(number, RICH, &lines);
            if files {
                values["document"] = json!(document);
                values["lines"][0]["sheet"] = json!(sheet);
            }
            Case {
                what,
                route: CREATE,
                budget: budget(statements, 20),
                method: Method::POST,
                path: api("/models/sales:order/records"),
                user: ALICE.to_owned(),
                body: Some(json!({ "values": values })),
                want: StatusCode::CREATED,
            }
        };
        let made = run(
            &s,
            &[
                create("create an order", 21, "A1", false),
                create("create an order with two files", 22, "A2", true),
            ],
            false,
        )
        .await?;
        let record = &made[1]["record"];
        let id = record["id"].as_i64().ok_or("no id")?;
        let update = |what, statements, version: &Json, values: Json| Case {
            what,
            route: PATCH,
            budget: budget(statements, 6),
            method: Method::PATCH,
            path: api(&format!("/models/sales:order/records/{id}")),
            user: ALICE.to_owned(),
            body: Some(json!({ "version": version, "values": values })),
            want: StatusCode::OK,
        };
        let version = record["version"].clone();
        let terms = update("change terms", 7, &version, json!({ "terms": "Net 30" }));
        let changed = run(&s, &[terms], false).await?;
        let version = changed[0]["record"]["version"].clone();
        let file = update(
            "replace a document",
            8,
            &version,
            json!({ "document": next }),
        );
        run(&s, &[file], false).await?;
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    })?
}

// ── the audit log's read model (docs/decisions.md 7.7 "Reading") ──

/// A search with its capped count and a count, as the account-wide administrator Mia: one
/// statement each; as Alice, who lacks `audit.read`: refused before any database work.
fn audit_cases() -> Vec<Case> {
    let case = |what, route, budget, path: &str, user: &str, body: Json, want| Case {
        what,
        route,
        budget,
        method: Method::POST,
        path: api(path),
        user: user.to_owned(),
        body: Some(body),
        want,
    };
    vec![
        case(
            "an audit page with its count",
            AUDIT_SEARCH,
            budget(1, 1),
            "/audit/search",
            MIA,
            json!({ "kind": "password.reset", "count": true }),
            StatusCode::OK,
        ),
        case(
            "an exact audit count",
            AUDIT_COUNT,
            budget(1, 1),
            "/audit/count",
            MIA,
            json!({ "exact": true }),
            StatusCode::OK,
        ),
        case(
            "an audit page without audit.read",
            AUDIT_SEARCH,
            budget(0, 0),
            "/audit/search",
            ALICE,
            json!({}),
            StatusCode::NOT_FOUND,
        ),
    ]
}

#[test]
fn the_audit_read_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        // The warm-up: fills the host and time-zone caches.
        s.get(ACME, ALICE, "contacts:contact", 1).await?;
        run(&s, &audit_cases(), false).await?;
        Ok(())
    })?
}

// ── Caller checks (#783; docs/decisions.md 2.2 "Caller checks") ──

/// The contacts' caller check `own_company` reads `company`: a create runs it, one statement more
/// in the scope check's round trip (8 before); an update naming only other fields (the tags, the
/// name) runs nothing more, and one setting the company runs it: 9 statements in 7 round trips
/// against the name's 7 in 6, the company's reference check (one statement, one round trip, as
/// before) and the caller check (one statement in the scope check's round trip).
fn caller_cases(id: i64, version: &Json) -> Vec<Case> {
    let contact = |what, route, budget, method, path: String, body: Json, want| Case {
        what,
        route,
        budget,
        method,
        path: api(&path),
        user: ALICE.to_owned(),
        body: Some(body),
        want,
    };
    let records = "/models/contacts:contact/records";
    vec![
        contact(
            "create a contact of the caller's company",
            CREATE,
            budget(9, 7),
            Method::POST,
            records.to_owned(),
            json!({ "values": { "name": "Checked", "company": 1 } }),
            StatusCode::CREATED,
        ),
        contact(
            "update a contact's tags only",
            PATCH,
            budget(11, 10),
            Method::PATCH,
            format!("{records}/{id}"),
            json!({ "version": version, "values": { "tags": [1] } }),
            StatusCode::OK,
        ),
        contact(
            "update a contact's name only",
            PATCH,
            budget(7, 6),
            Method::PATCH,
            format!("{records}/{id}"),
            json!({ "version": version.as_i64().map_or(0, |v| v + 1), "values": { "name": "Renamed" } }),
            StatusCode::OK,
        ),
        contact(
            "update a contact setting its company",
            PATCH,
            budget(9, 7),
            Method::PATCH,
            format!("{records}/{id}"),
            json!({ "version": version.as_i64().map_or(0, |v| v + 2), "values": { "company": 1 } }),
            StatusCode::OK,
        ),
    ]
}

#[test]
fn a_caller_check_costs_one_statement_and_no_round_trip() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &common::shop::companies_readable)
            .await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO contacts_tag (tenant_id, name) VALUES ({t}, 'a')"
        ))
        .await?;
        // The warm-up: fills the host and time-zone caches and starts the module's runtime.
        let id = s
            .create(
                ACME,
                ALICE,
                "contacts:contact",
                &json!({ "name": "Warm", "company": 1, "owner": 1 }),
            )
            .await?;
        let (_, read) = s.get(ACME, ALICE, "contacts:contact", id).await?;
        run(&s, &caller_cases(id, &read["record"]["version"]), false).await?;
        Ok(())
    })?
}

/// The groupings no index leads with (#841, #881): one statement whatever reads the large groups.
fn unindexed_group_cases() -> Vec<Case> {
    vec![
        // A grouping no index leads with: the small groups' records by one partitioned scan and
        // the large ones walked along the default order's index, in the same one statement (#841,
        // #881).
        post(
            "group orders by an unindexed field with records",
            GROUP,
            budget(1, 1),
            "group",
            json!({ "group_by": ["terms"],
                    "records": { "fields": ["number", "customer"], "limit": 5 } }),
        ),
        // The same in an order no index holds: the large groups past an eighth of the page by
        // their laterals, the rest by the scan (#881, #891).
        post(
            "group orders by an unindexed field with records in an unindexed order",
            GROUP,
            budget(1, 1),
            "group",
            json!({ "group_by": ["terms"],
                    "records": { "fields": ["number", "customer"],
                                 "order": [{ "field": "quoted_on" }], "limit": 5 } }),
        ),
    ]
}

// ── The jobs route (docs/decisions.md 2.2 "The delete job, part 1", #833 step 5b) ──

/// A job read: one statement outside a transaction whether the job is the caller's, another
/// user's or missing (`tests/cascade_job.rs` measures each); a malformed id sends nothing.
fn jobs_cases() -> Vec<Case> {
    let case = |what, budget, path: &str| Case {
        what,
        route: JOB,
        budget,
        method: Method::GET,
        path: api(path),
        user: ALICE.to_owned(),
        body: None,
        want: StatusCode::NOT_FOUND,
    };
    vec![
        case("a missing job", budget(1, 1), "/jobs/987654321"),
        case("a malformed job id", budget(0, 0), "/jobs/0"),
    ]
}

#[test]
fn the_jobs_route_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        // The queue, whose rows the read joins for the job ahead.
        zn_server::migrate::run(
            s.db.owner_url(),
            &[zn_jobs::framework_migrations(&common::app_role()?)?],
        )
        .await?;
        // The warm-up: fills the host and time-zone caches.
        s.get(ACME, ALICE, "contacts:contact", 1).await?;
        run(&s, &jobs_cases(), false).await?;
        Ok(())
    })?
}

// ── An action's arguments: every `ref` argument in one statement (rule 17, #955) ──

/// The examples with an order `deposit` and the action `take_deposit` (`takeDeposit`, as in
/// `tests/money.rs`) taking a money `amount` in its `currency` argument (required, `ZN-E473`) and an
/// optional `customer`: two `ref` arguments to two models and one money argument.
const ARGS: common::shop::Patch<'static> = &|sales| {
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    order["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .push(json!({
            "name": "deposit", "stable_id": 90, "label": "Deposit", "help": "Paid up front",
            "type": { "kind": "money", "currency": "currency" },
        }));
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .push(json!({
            "name": "take_deposit", "label": "Take deposit", "help": "Records a deposit on each order",
            "function": "takeDeposit", "ai": "never", "records": "many", "roles": ["sales:user"],
            "writes": ["deposit", "terms"],
            "params": [
                { "name": "amount", "label": "Amount", "help": "The deposit",
                  "type": { "kind": "money", "currency": "currency" } },
                { "name": "currency", "label": "Currency", "help": "Its currency",
                  "type": { "kind": "ref", "target": "base:currency" }, "required": true },
                { "name": "customer", "label": "Customer", "help": "Who paid it",
                  "type": { "kind": "ref", "target": "contacts:contact" } },
            ],
        }));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(json!("takeDeposit"));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
};

/// The action with its currency argument alone, then with a second `ref` argument to another model
/// and a money argument fitted to the currency's decimals: the same count, since every `ref`
/// argument is read in one statement outside the transaction (a branch per model, the decimals in
/// the currency's branch), whatever their number. A `ref` argument naming no record the caller
/// reads stops at that statement.
fn args_cases(id: i64) -> Vec<Case> {
    vec![
        post(
            "an action with one ref argument",
            ACTION,
            budget(8, 7),
            "actions/take_deposit",
            json!({ "ids": [id], "args": { "currency": common::shop::CURRENCY } }),
        ),
        post(
            "an action with two ref arguments and a money argument",
            ACTION,
            budget(8, 7),
            "actions/take_deposit",
            json!({ "ids": [id],
                    "args": { "amount": "1.5", "currency": common::shop::CURRENCY,
                              "customer": RICH } }),
        ),
        Case {
            want: StatusCode::NOT_FOUND,
            ..post(
                "an action with a ref argument naming no record",
                ACTION,
                budget(1, 1),
                "actions/take_deposit",
                json!({ "ids": [id],
                        "args": { "currency": common::shop::CURRENCY, "customer": 999 } }),
            )
        },
    ]
}

#[test]
fn an_actions_ref_arguments_are_one_statement() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, ARGS).await?;
        // The warm-up: fills the host and time-zone caches and starts the module's runtime.
        let id = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &order("A1", RICH, &[("Pen", "1", "2")]),
            )
            .await?;
        run(&s, &args_cases(id), false).await?;
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        assert_eq!(read["record"]["deposit"], json!("1.50"), "{read}");
        Ok(())
    })?
}

/// An update and a delete of a locked record (docs/decisions.md 2.2 "Locked records"): the opening of
/// the transaction (two statements in one round trip), the read before the write, the one statement
/// that says why it found nothing, and the rollback. A record that is not there sends the same.
#[test]
fn a_refused_write_of_a_locked_record_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            sales["models"]
                .as_array_mut()
                .and_then(|models| models.iter_mut().find(|m| m["id"] == "sales:order"))
                .ok_or("no order model")?["capabilities"]["immutable_when"] =
                json!(["terms", "=", "Final"]);
            Ok(())
        })
        .await?;
        let id = s
            .create(ACME, ALICE, "sales:order", &order("L1", RICH, &[]))
            .await?;
        s.owner("UPDATE sales_order SET terms = 'Final'").await?;
        // Also the warm-up: fills the host and time-zone caches.
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        let version = read["record"]["version"].clone();
        let case = |what, route, id: i64, want| {
            let update = route == PATCH;
            Case {
                what,
                route,
                budget: budget(5, 4),
                method: if update {
                    Method::PATCH
                } else {
                    Method::DELETE
                },
                path: api(&format!("{ORDERS}/records/{id}")),
                user: MIA.to_owned(),
                body: update.then(|| json!({ "version": version, "values": { "terms": "x" } })),
                want,
            }
        };
        let cases = [
            case("update a locked order", PATCH, id, StatusCode::CONFLICT),
            case("delete a locked order", DELETE, id, StatusCode::CONFLICT),
            case("update no order", PATCH, 9999, StatusCode::NOT_FOUND),
        ];
        run(&s, &cases, false).await.map(drop)
    })?
}

/// A delete of an order whose line's model declares `immutable_when` (docs/decisions.md 2.2 "Locked
/// records"): one statement and round trip more than [`delete_case`], which judges the page of rows
/// the delete reaches; refused, it ends there with the rollback.
#[test]
fn a_delete_judging_what_it_reaches_stays_within_its_budget() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            sales["models"]
                .as_array_mut()
                .and_then(|models| models.iter_mut().find(|m| m["id"] == "sales:order_line"))
                .ok_or("no line model")?["capabilities"]["immutable_when"] =
                json!(["description", "=", "Kept"]);
            Ok(())
        })
        .await?;
        let mut ids = Vec::new();
        for (number, line) in [("K1", "Kept"), ("K2", "Pen")] {
            let values = order(number, RICH, &[(line, "1", "2")]);
            ids.push(s.create(ACME, ALICE, "sales:order", &values).await?);
        }
        // The warm-up: fills the host and time-zone caches of the caller.
        s.get(ACME, MIA, "sales:order", ids[0]).await?;
        let cases = [
            Case {
                what: "delete an order with a locked line",
                budget: budget(8, 5),
                want: StatusCode::CONFLICT,
                ..delete_case(ids[0])
            },
            Case {
                what: "delete an order whose line is judged",
                budget: budget(11, 8),
                ..delete_case(ids[1])
            },
        ];
        run(&s, &cases, false).await.map(drop)
    })?
}
