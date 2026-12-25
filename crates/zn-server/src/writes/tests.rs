use std::collections::BTreeSet;
use std::sync::atomic::AtomicUsize;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::middleware::from_fn_with_state;
use axum::routing::post;
use tower::ServiceExt as _;

use super::*;

const T: TenantId = TenantId(1);
const U: Actor = Actor::User(7);
const RECORDS: &str = "/api/v1/models/{model}/records";

/// Allowances on a clock that stands still unless a test moves it: every level is exact.
fn writes(per_minute: u32) -> Writes {
    Writes::with_clock(
        WriteSettings {
            allowance: AllowanceSettings {
                per_minute,
                job_per_minute: 300,
                ..AllowanceSettings::default()
            },
            ..WriteSettings::default()
        },
        WriteClock::manual(),
    )
}

/// The real layer on `writes`, with user 7 of tenant 1 signed in when `signed`.
fn app(writes: &Writes, handler: axum::routing::MethodRouter<()>, signed: bool) -> Router {
    async fn bill(State(w): State<Writes>, req: Request, next: Next) -> Response {
        billed(&w, req, next).await
    }
    async fn sign(mut req: Request, next: Next) -> Response {
        req.extensions_mut().insert(Arc::new(Principal {
            tenant: T,
            user: 7,
            roles: Vec::new(),
            company: 1,
            companies: vec![1],
            tz: zn_auth::UTC.to_owned(),
        }));
        next.run(req).await
    }
    let router = Router::new()
        .route(RECORDS, handler)
        .route("/api/v1/models/{model}/search", post(|| async { "read" }))
        .route(
            "/api/v1/models/{model}/records/{id}/password",
            post(|| async { "own" }),
        )
        .route("/api/v1/unclassified", post(|| async { "never" }))
        .route_layer(from_fn_with_state(writes.clone(), bill));
    if signed {
        router.layer(axum::middleware::from_fn(sign))
    } else {
        router
    }
}

fn post_to(path: &str, body: &str) -> Request {
    axum::http::Request::builder()
        .method(Method::POST)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap_or_else(|e| panic!("{e}"))
}

async fn send(app: &Router, req: Request) -> (StatusCode, axum::http::HeaderMap, String) {
    let res = app
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| match e {});
    let status = res.status();
    let headers = res.headers().clone();
    let body = to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

fn interactive(w: &Writes) -> f64 {
    w.tokens(T, U, Lane::Interactive)
}

/// Equal but for float rounding: the clock does not move between the take and the read.
fn near(got: f64, want: f64) -> bool {
    (got - want).abs() < 1e-9
}

#[test]
fn every_route_has_a_class_and_every_class_a_route() {
    let routes: BTreeSet<&str> = crate::observe::ROUTES
        .iter()
        .copied()
        .filter(|r| *r != crate::observe::UNMATCHED)
        .collect();
    let classified: BTreeSet<&str> = ROUTE_CLASSES.iter().map(|(r, _)| *r).collect();
    assert_eq!(
        routes, classified,
        "a route without a write class, or a stale one"
    );
    assert_eq!(
        classified.len(),
        ROUTE_CLASSES.len(),
        "a route classified twice"
    );
    for (route, want) in ROUTE_CLASSES {
        let (m, p) = route.split_once(' ').unwrap_or(("", ""));
        let method = Method::from_bytes(m.as_bytes()).unwrap_or(Method::OPTIONS);
        assert_eq!(class(&method, p), Some(*want), "{route}");
    }
    // A method the path does not declare takes the path's strictest class (`any` routes reach
    // their handler with it; others answer 405 before the layer).
    assert_eq!(class(&Method::PUT, RECORDS), Some(RouteClass::Write));
    assert_eq!(
        class(&Method::GET, "/api/v1/audit/search"),
        Some(RouteClass::Read)
    );
    assert_eq!(class(&Method::POST, "/api/v1/unclassified"), None);
}

#[test]
fn exempt_bills_stand_only_in_the_listed_files() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|x| x == "rs") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    assert!(files.len() > 50, "the source tree was not found");
    let mut found = BTreeSet::new();
    for path in files {
        let rel = path
            .strip_prefix(root)
            .map_or_else(|_| String::new(), |p| p.to_string_lossy().into_owned());
        if rel.ends_with("/tests.rs") || rel.contains("/tests/") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let code = text.split("#[cfg(test)]").next().unwrap_or("");
        if code.contains("Bill::exempt(") {
            found.insert(rel.clone());
        }
        // Any other way to an unbilled meter or an exempt request: only here, and the bootstrap's
        // mark only in the in-process caller.
        let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        for (shape, home) in [
            ("Meter::new", "src/writes.rs"),
            ("Meter::default", "src/writes.rs"),
            ("Meter{", "src/writes.rs"),
            ("MeterRef(", "src/writes.rs"),
            ("Bootstrap::new", "src/local.rs"),
            ("Bootstrap(", "src/writes.rs"),
        ] {
            let found_here = compact.match_indices(shape).any(|(i, _)| {
                // Not the tail of a longer name (`KeyMeter::new`, `RunMeter::default`).
                compact[..i]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_')
            });
            assert!(!found_here || rel == home, "{shape} in {rel}");
        }
    }
    let listed: BTreeSet<String> = EXEMPT_FILES.iter().map(|f| (*f).to_owned()).collect();
    assert_eq!(
        found, listed,
        "an exempt bill outside the list, or a stale entry"
    );
}

#[tokio::test]
async fn a_write_settles_after_a_handler_that_read_its_body_with_its_rows_charged() {
    let w = writes(60);
    let handler = post(|meter: MeterRef, body: Bytes| async move {
        let held = meter.reserve(500);
        meter.answer(held, 450);
        format!("{}", body.len())
    });
    let app = app(&w, handler, true);
    let (status, _, body) = send(&app, post_to("/api/v1/models/demo:item/records", "abc")).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "3"));
    // One token for the request and four for 450 rows: 55 of 60.
    assert!(near(interactive(&w), 55.0), "{}", interactive(&w));
    let s = w.stats();
    assert_eq!(s.takes[0][0], [1, 0]);
    assert_eq!((s.rows, s.unbilled_rows), (450, 0));
}

#[tokio::test]
async fn past_the_allowance_a_write_is_refused_before_its_handler_with_retry_after() {
    let w = writes(2);
    let ran = Arc::new(AtomicUsize::new(0));
    let seen = ran.clone();
    let handler = post(move || {
        let seen = seen.clone();
        async move {
            seen.fetch_add(1, Ordering::Relaxed);
            "ran"
        }
    });
    let app = app(&w, handler, true);
    for _ in 0..2 {
        let (status, _, _) = send(&app, post_to("/api/v1/models/x/records", "")).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, headers, body) = send(&app, post_to("/api/v1/models/x/records", "")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body.contains("ZN-H443"), "{body}");
    // Two a minute: the next token in 30 s.
    let retry = headers
        .get(axum::http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    assert_eq!(retry, Some(30));
    assert_eq!(
        ran.load(Ordering::Relaxed),
        2,
        "the refused request never ran"
    );
    assert_eq!(w.stats().takes[0][0], [2, 1]);
}

#[tokio::test]
async fn reads_and_routes_with_their_own_allowance_take_nothing_and_an_unclassified_route_fails() {
    let w = writes(1);
    let app = app(&w, post(|| async { "write" }), true);
    for _ in 0..3 {
        let (status, _, body) = send(&app, post_to("/api/v1/models/x/search", "")).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "read"));
        let (status, _, body) =
            send(&app, post_to("/api/v1/models/x/records/1/password", "")).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "own"));
    }
    assert!(near(interactive(&w), 1.0));
    let (status, _, body) = send(&app, post_to("/api/v1/unclassified", "")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.contains("ZN-H499"), "{body}");
    assert_eq!(w.stats().takes, [[[0; 2]; 2]; 3]);
}

#[tokio::test]
async fn an_unsigned_request_goes_on_unbilled_and_an_operators_local_one_is_exempt() {
    let w = writes(1);
    let handler = post(|req: Request| async move {
        match req.extensions().get::<MeterRef>() {
            Some(m) => {
                let held = m.reserve(10_000);
                m.answer(held, 10_000);
                "metered"
            }
            None => "unmetered",
        }
    });
    let unsigned = app(&w, handler.clone(), false);
    let (status, _, body) = send(&unsigned, post_to("/api/v1/models/x/records", "")).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "unmetered"));
    let signed = app(&w, handler, true);
    let via = zn_sql::audit::Via::cli("ops").unwrap_or_else(|e| panic!("{e}"));
    for n in 0..4 {
        let mut req = post_to("/api/v1/models/x/records", "");
        req.extensions_mut().insert(zn_obs::Channel::Local);
        if n % 2 == 0 {
            req.extensions_mut()
                .insert(crate::caller::Operator(via.clone()));
        } else {
            req.extensions_mut().insert(Bootstrap::new());
        }
        let (status, _, body) = send(&signed, req).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "metered"));
    }
    assert!(
        near(interactive(&w), 1.0),
        "an operator's writes charge nobody"
    );
    let s = w.stats();
    assert_eq!((s.takes, s.rows), ([[[0; 2]; 2]; 3], 0));
}

#[tokio::test]
async fn a_cancelled_request_settles_charged_at_the_reserves_never_answered() {
    let w = writes(60);
    let handler = post(|meter: MeterRef| async move {
        let held = meter.reserve(120);
        meter.answer(held, 100);
        // A statement sent and never answered: the request is cut while it waits (a cut after
        // `COMMIT` was sent).
        let _unanswered = meter.reserve(300);
        std::future::pending::<()>().await;
        "never"
    });
    let app = app(&w, handler, true);
    let cut = tokio::time::timeout(
        Duration::from_millis(50),
        app.clone().oneshot(post_to("/api/v1/models/x/records", "")),
    )
    .await;
    assert!(cut.is_err(), "the request was cut");
    // One token, and 100 answered plus 300 reserved rows: 4 more.
    assert!(near(interactive(&w), 55.0), "{}", interactive(&w));
    assert_eq!(w.stats().rows, 400);
}

#[tokio::test]
async fn a_panicking_handler_still_settles_its_bill() {
    let w = writes(60);
    let handler = post(|meter: MeterRef| async move {
        let held = meter.reserve(250);
        meter.answer(held, 250);
        assert!(meter.rows() == 0, "a handler bug after its writes");
        "never"
    });
    let app = app(&w, handler, true);
    let joined =
        tokio::spawn(async move { app.oneshot(post_to("/api/v1/models/x/records", "")).await })
            .await;
    assert!(joined.is_err_and(|e| e.is_panic()));
    // One token and two for 250 rows.
    assert!(near(interactive(&w), 57.0), "{}", interactive(&w));
    assert_eq!(w.stats().rows, 250);
}

#[test]
fn a_job_page_bills_the_job_lane_only_and_gives_back_what_it_did_not_spend() {
    let w = writes(60);
    assert_eq!(w.settings().page_cost(), 101);
    let bill = w.page(T, U).unwrap_or_else(|r| panic!("{r:?}"));
    // The whole reserve is taken at once.
    assert!(near(w.tokens(T, U, Lane::Job), 199.0));
    let meter = bill.meter();
    let held = meter.reserve(2_000);
    meter.answer(held, 1_050);
    drop(bill);
    // One token for the page and ten for 1,050 rows; the other 90 came back.
    assert!(
        near(w.tokens(T, U, Lane::Job), 289.0),
        "{}",
        w.tokens(T, U, Lane::Job)
    );
    assert!(
        near(interactive(&w), 60.0),
        "the interactive lane is untouched"
    );
    assert_eq!(w.stats().takes[2][1], [1, 0]);
}

#[test]
fn a_job_page_waits_when_its_lane_holds_less_than_its_reserve() {
    let w = writes(60);
    let bill = w.page(T, U).unwrap_or_else(|r| panic!("{r:?}"));
    let meter = bill.meter();
    let held = meter.reserve(10_000);
    meter.answer(held, 10_000);
    drop(bill);
    // 300 - 101 = 199, the page spent its whole reserve; then 199 - 101 = 98 while the second page
    // runs, below a page's reserve.
    let second = w.page(T, U);
    assert!(second.is_ok());
    let refused = w.page(T, U);
    assert!(
        refused.as_ref().is_err_and(|r| r.wait > Duration::ZERO),
        "{refused:?}"
    );
    assert_eq!(w.stats().takes[2][1][1], 1);
    drop(second);
    // Nothing went into debt on the job lane.
    assert!(w.tokens(T, U, Lane::Job) >= 0.0);
}

#[test]
fn rows_past_the_floor_are_counted_unbilled() {
    let w = writes(10);
    let bill = w
        .take(T, U, Lane::Interactive, 1, Channel::Api)
        .unwrap_or_else(|r| panic!("{r:?}"));
    let meter = bill.meter();
    let held = meter.reserve(5_000);
    meter.answer(held, 5_000);
    drop(bill);
    // 9 left, 50 charged: the floor is -10, so 31 tokens (3,100 rows) go unbilled.
    let s = w.stats();
    assert_eq!((s.rows, s.unbilled_rows), (5_000, 3_100));
    assert!(near(interactive(&w), -10.0));
}

#[test]
fn a_refusal_answers_whole_seconds_of_at_least_one() {
    let retry = |ms: u64| {
        Refused {
            wait: Duration::from_millis(ms),
        }
        .retry_after()
    };
    assert_eq!(retry(0), Duration::from_secs(1));
    assert_eq!(retry(1), Duration::from_secs(1));
    assert_eq!(retry(1_000), Duration::from_secs(1));
    assert_eq!(retry(1_001), Duration::from_secs(2));
    let e = ApiError::from(Refused {
        wait: Duration::from_millis(2_500),
    });
    assert_eq!(
        (e.status, e.code, e.retry_after),
        (
            StatusCode::TOO_MANY_REQUESTS,
            code::WRITE_ALLOWANCE,
            Some(Duration::from_secs(3))
        )
    );
}

#[test]
fn a_meter_replaces_each_reserve_with_its_answer() {
    let m = Meter::new();
    let a = m.reserve(10);
    let b = m.reserve(5);
    assert_eq!(m.rows(), 15);
    m.answer(a, 7);
    assert_eq!(m.rows(), 12);
    m.answer(b, 0);
    assert_eq!(m.rows(), 7);
    let exempt = Bill::exempt(Exempt::Framework);
    let held = exempt.meter().reserve(3);
    exempt.meter().answer(held, 3);
    assert_eq!(exempt.meter().rows(), 3);
    assert!(format!("{exempt:?}").starts_with("Bill"));
}

#[tokio::test]
async fn a_local_request_with_a_users_session_is_billed_under_its_channel() {
    let w = writes(2);
    let handler = post(|meter: MeterRef| async move {
        let held = meter.reserve(100);
        meter.answer(held, 100);
        "metered"
    });
    let app = app(&w, handler, true);
    let local = || {
        let mut req = post_to("/api/v1/models/x/records", "");
        req.extensions_mut().insert(zn_obs::Channel::Local);
        req
    };
    let (status, _, body) = send(&app, local()).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "metered"));
    // One token and one for 100 rows: the lane is empty, so the next local write is refused.
    assert!(near(interactive(&w), 0.0), "{}", interactive(&w));
    let (status, headers, body) = send(&app, local()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(headers.contains_key(axum::http::header::RETRY_AFTER));
    let s = w.stats();
    assert_eq!(s.takes[1][0], [1, 1], "counted under channel local");
    assert_eq!(s.takes[0], [[0; 2]; 2]);
    assert_eq!(s.rows, 100);
}

#[test]
fn the_manual_clock_refills_only_when_moved() {
    let clock = WriteClock::manual();
    let w = Writes::with_clock(
        WriteSettings {
            allowance: AllowanceSettings {
                per_minute: 60,
                ..AllowanceSettings::default()
            },
            ..WriteSettings::default()
        },
        clock.clone(),
    );
    let bill = w
        .take(T, U, Lane::Interactive, 1, Channel::Api)
        .unwrap_or_else(|r| panic!("{r:?}"));
    drop(bill);
    assert!(near(interactive(&w), 59.0));
    clock.advance(Duration::from_millis(500));
    assert!(near(interactive(&w), 59.5));
    // The wall clock answers a time and moves itself; advancing it does nothing.
    let wall = WriteClock::Wall;
    wall.advance(Duration::from_secs(60));
    assert!(wall.now() <= Instant::now());
}

// ── A HEAD is its GET | #715 ──

#[test]
fn a_head_takes_the_class_of_its_get() {
    let record = "/api/v1/models/{model}/records/{id}";
    assert_eq!(class(&Method::HEAD, record), Some(RouteClass::Read));
    assert_eq!(class(&Method::GET, record), Some(RouteClass::Read));
    assert_eq!(class(&Method::PATCH, record), Some(RouteClass::Write));
    // A path with no GET still takes its strictest class for a HEAD, as for any undeclared method.
    assert_eq!(class(&Method::HEAD, RECORDS), Some(RouteClass::Write));
    assert_eq!(
        class(&Method::HEAD, "/api/v1/audit/search"),
        Some(RouteClass::Read)
    );
    assert_eq!(class(&Method::HEAD, "/api/v1/unclassified"), None);
}

#[tokio::test]
async fn a_head_on_a_record_path_takes_no_token_and_answers_at_a_spent_allowance() {
    async fn bill(State(w): State<Writes>, req: Request, next: Next) -> Response {
        billed(&w, req, next).await
    }
    async fn sign(mut req: Request, next: Next) -> Response {
        req.extensions_mut().insert(Arc::new(Principal {
            tenant: T,
            user: 7,
            roles: Vec::new(),
            company: 1,
            companies: vec![1],
            tz: zn_auth::UTC.to_owned(),
        }));
        next.run(req).await
    }
    let w = writes(1);
    let app = Router::new()
        .route(
            "/api/v1/models/{model}/records/{id}",
            axum::routing::get(|| async { "read" }).patch(|| async { "written" }),
        )
        .route_layer(from_fn_with_state(w.clone(), bill))
        .layer(axum::middleware::from_fn(sign));
    let to = |method: Method| {
        axum::http::Request::builder()
            .method(method)
            .uri("/api/v1/models/x/records/1")
            .body(Body::empty())
            .unwrap_or_else(|e| panic!("{e}"))
    };
    let (status, _, _) = send(&app, to(Method::HEAD)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(near(interactive(&w), 1.0), "a HEAD took a token");
    let (status, _, body) = send(&app, to(Method::PATCH)).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "written"));
    assert!(near(interactive(&w), 0.0));
    // The allowance is spent: a write is refused, a HEAD and a GET still answer.
    let (status, _, body) = send(&app, to(Method::PATCH)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let (status, _, _) = send(&app, to(Method::HEAD)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = send(&app, to(Method::GET)).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "read"));
    assert_eq!(w.stats().takes[0][0], [1, 1], "only the PATCHes took");
}
