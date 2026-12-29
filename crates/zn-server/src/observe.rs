//! Every request observed (CLAUDE.md rule 20, docs/decisions.md section 8 "Observability"): one
//! [`zn_obs::scope`] per request, so the database hooks count what it sends; the HTTP metrics by route
//! template and status class; the request line ([`crate::logging::request`]); a `zn-request-id`
//! header on every answer and a `"request"` member in every JSON error answer, both the trace id the
//! request line carries, so a caller's report finds its line.
//!
//! Layers (wired in [`crate::app_with`]): [`layer`] outermost, around hardening, so a request cut by
//! the deadline is seen with its `503 ZN-H419`; [`route`] names the route template from
//! [`MatchedPath`]; [`tenant`] reads the tenant the tenant layer resolved; [`principal`] the signed-in
//! user, company and tenant. Labels are closed sets fixed at startup ([`ROUTES`], [`CLASSES`],
//! [`codes`]): never a path, a tenant, a user or a record id.
//!
//! A request whose client went away is dropped by the server mid-way: the [`End`] guard inside the
//! scope still sees its counts and records it as class `cut`, with no status.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::{Body, HttpBody as _, to_bytes};
use axum::extract::{MatchedPath, Request, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::Value as Json;
use zn_auth::Principal;
use zn_obs::{
    Begin, Channel, Counter, Family, Finished, Gauge, Histogram, Label, Registry, RegistryLimits,
    RouteId, Unit,
};
use zn_sql::query::TenantId;

use crate::logging::{self, RequestLine};

/// Which requests get a log line (`ZN_LOG_REQUESTS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Requests {
    /// Every request (the default).
    #[default]
    All,
    /// Requests slower than `ZN_LOG_SLOW_MS`.
    Slow,
    /// Error answers (status 400 and above), cut requests and slow ones.
    Errors,
    /// None.
    Off,
}

/// How requests are observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub requests: Requests,
    /// A request slower than this is logged at `warn` with `slow` (`ZN_LOG_SLOW_MS`, 500 ms).
    pub slow: Duration,
    /// Join the caller's W3C `traceparent` (`ZN_TRACE_TRUST_PARENT`, off): only behind a proxy
    /// that sets or strips it, since a client could otherwise choose the trace id of its lines.
    pub trust_parent: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            requests: Requests::All,
            slow: Duration::from_millis(500),
            trust_parent: false,
        }
    }
}

/// The header carrying the request's trace id on every answer.
pub const REQUEST_ID: HeaderName = HeaderName::from_static("zn-request-id");

/// Most bytes of an error answer the `"request"` member is added to; a larger one (none is) is
/// passed on unchanged.
pub const ERROR_BODY_MAX: usize = 64 * 1024;

/// Every route template served, as `METHOD /path` (the label `route`), then `unmatched` for a path
/// or method no route serves. `tests/observe.rs` fails when a declared route is missing (a new route
/// is added here in the same change: CLAUDE.md "Nothing goes stale").
pub const ROUTES: &[&str] = &[
    "GET /health/live",
    "GET /health/ready",
    "POST /api/v1/models/{model}/search",
    "POST /api/v1/models/{model}/read",
    "POST /api/v1/models/{model}/count",
    "POST /api/v1/models/{model}/group",
    "POST /api/v1/models/{model}/records",
    "GET /api/v1/models/{model}/records/{id}",
    "PATCH /api/v1/models/{model}/records/{id}",
    "DELETE /api/v1/models/{model}/records/{id}",
    "POST /api/v1/models/{model}/records/{id}/password",
    "POST /api/v1/models/{model}/actions/{name}",
    "POST /api/v1/models/{model}/records/{id}/related/{field}",
    "GET /api/v1/auth/me",
    "POST /api/v1/auth/login",
    "POST /api/v1/auth/logout",
    "POST /api/v1/files",
    "POST /api/v1/audit/search",
    "POST /api/v1/audit/count",
    "GET /api/v1/jobs/{id}",
    UNMATCHED,
];

/// The route label of a request no route serves.
pub const UNMATCHED: &str = "unmatched";

/// The status classes (the label `class`); `cut` is a request whose client went away first.
pub const CLASSES: &[&str] = &["1xx", "2xx", "3xx", "4xx", "5xx", "cut"];

const CUT: usize = 5;

/// How the aggregate share answered a request's aggregate reads (`zn_aggregate_reads_total`).
pub const OUTCOMES: &[&str] = &["admitted", "refused_tenant", "refused_total"];

/// The error register, compiled in: the code label's values are read from it once.
const REGISTER: &str = include_str!("../../../docs/error-codes.md");

/// The kinds of code an answer may carry: `ZN-H` (the server), `ZN-A` (auth), `ZN-F` (filters and
/// files).
const ANSWER_KINDS: &[u8; 3] = b"HAF";

/// Every code an answer may carry (the `ZN-H`, `ZN-A` and `ZN-F` rows of `docs/error-codes.md`,
/// read from the register compiled in, sorted), then `other`. Built once; still a closed set fixed
/// at startup, and a code added to the register needs no change here.
#[must_use]
pub fn codes() -> &'static [&'static str] {
    static CODES: OnceLock<&'static [&'static str]> = OnceLock::new();
    CODES.get_or_init(|| Box::leak(answer_codes(REGISTER).into_boxed_slice()))
}

/// The answer codes of the register text `doc` (its table rows whose first cell is a code), sorted
/// and unique, then [`OTHER`].
fn answer_codes(doc: &'static str) -> Vec<&'static str> {
    let mut codes: Vec<&'static str> = doc
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|l| l.get(..7))
        .filter(|c| {
            c.starts_with("ZN-")
                && ANSWER_KINDS.contains(&c.as_bytes()[3])
                && c[4..].bytes().all(|b| b.is_ascii_digit())
        })
        .collect();
    codes.sort_unstable();
    codes.dedup();
    codes.push(OTHER);
    codes
}

/// The code label of an error answer whose code is not in [`codes`] (or that has none).
pub const OTHER: &str = "other";

const ROUTE: Label = Label {
    name: "route",
    values: ROUTES,
};
const CLASS: Label = Label {
    name: "class",
    values: CLASSES,
};
const OUTCOME: Label = Label {
    name: "outcome",
    values: OUTCOMES,
};

/// Bounds of the request and database time histograms, in seconds.
const SECONDS: &[f64] = &[
    0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5,
    5.0, 10.0, 30.0,
];
/// Bounds of the statement and round-trip histograms.
const COUNTS: &[f64] = &[1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 32.0, 64.0, 128.0];
/// Bounds of the module logic time histograms, in seconds (a call's deadline is 10 s by default).
const SANDBOX_SECONDS: &[f64] = &[
    0.0001, 0.0005, 0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0,
];

const REQUESTS: Family = Family {
    name: "zn_http_requests_total",
    help: "HTTP requests, by route template and status class (cut: the client went away first).",
};
const DURATION: Family = Family {
    name: "zn_http_request_duration_seconds",
    help: "Time to answer an HTTP request, by route template.",
};
const STATEMENTS: Family = Family {
    name: "zn_http_request_statements",
    help: "SQL statements one HTTP request sent, by route template (rule 17).",
};
const ROUND_TRIPS: Family = Family {
    name: "zn_http_request_round_trips",
    help: "Round trips to Postgres of one HTTP request, by route template (rule 17).",
};
const DB_SECONDS: Family = Family {
    name: "zn_http_request_db_seconds",
    help: "Time one HTTP request had a database request in flight, by route template.",
};
const ERRORS: Family = Family {
    name: "zn_http_errors_total",
    help: "HTTP error answers, by code.",
};
const IN_FLIGHT: Family = Family {
    name: "zn_http_in_flight",
    help: "HTTP requests being served now.",
};
const SANDBOX: Family = Family {
    name: "zn_http_request_sandbox_seconds",
    help: "Module logic run time of one HTTP request, on the engine threads, by route template \
           (requests that called logic).",
};
const SANDBOX_WAIT: Family = Family {
    name: "zn_http_request_sandbox_wait_seconds",
    help: "Time one HTTP request's module logic calls waited in the engine threads' queues, by \
           route template (requests that called logic).",
};
const AGGREGATE_READS: Family = Family {
    name: "zn_aggregate_reads_total",
    help: "Aggregate reads (groups, exact counts) at the aggregate share, by route template and \
           outcome (admitted, refused_tenant: the tenant held its share, refused_total: every slot \
           was in use; both answered 503 ZN-H731).",
};
const AGGREGATE_WAIT: Family = Family {
    name: "zn_aggregate_wait_seconds",
    help: "Time one HTTP request's aggregate reads waited for a slot of the aggregate share \
           (requests that read an aggregate; per route on the request line, aggregate_wait_ms).",
};
/// Bounds of the aggregate wait histogram, in seconds (the wait is at most 5 s).
const AGGREGATE_WAIT_SECONDS: &[f64] = &[0.0001, 0.001, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0];
const WALK_ROWS: Family = Family {
    name: "zn_http_request_walk_rows_total",
    help: "Rows the delete walks of HTTP requests reached past their roots (taken by cascade or \
           emptied by set_null, charged to the write allowance), by route template.",
};
const WALK_PAGES: Family = Family {
    name: "zn_http_request_walk_pages",
    help: "Pages one HTTP request's delete walks read, every try counted (requests that walked a \
           delete; per route on the request line, walk_pages).",
};

/// The HTTP families; one missing when its registration was refused (logged once, `ZN-V902`).
struct Http {
    registry: Registry,
    requests: Option<Counter>,
    duration: Option<Histogram>,
    statements: Option<Histogram>,
    round_trips: Option<Histogram>,
    db: Option<Histogram>,
    errors: Option<Counter>,
    in_flight: Option<Gauge>,
    sandbox: Option<Histogram>,
    sandbox_wait: Option<Histogram>,
    aggregate_reads: Option<Counter>,
    aggregate_wait: Option<Histogram>,
    walk_rows: Option<Counter>,
    walk_pages: Option<Histogram>,
}

/// Keeps a registered family, or logs why it was refused and goes on without it.
fn kept<T>(registered: Result<T, zn_obs::ObsError>) -> Option<T> {
    registered
        .map_err(|e| tracing::error!(code = e.code(), "{e}"))
        .ok()
}

fn http() -> &'static Http {
    static HTTP: OnceLock<Http> = OnceLock::new();
    HTTP.get_or_init(|| {
        let registry = Registry::new(RegistryLimits::default());
        let route = || -> &'static [Label] { &[ROUTE] };
        // Once per process: the code label is built from the register at startup.
        let code: &'static [Label] = Box::leak(Box::new([Label {
            name: "code",
            values: codes(),
        }]));
        Http {
            requests: kept(registry.counter(REQUESTS, &[ROUTE, CLASS])),
            duration: kept(registry.histogram(DURATION, route(), SECONDS, Unit::Seconds)),
            statements: kept(registry.histogram(STATEMENTS, route(), COUNTS, Unit::Count)),
            round_trips: kept(registry.histogram(ROUND_TRIPS, route(), COUNTS, Unit::Count)),
            db: kept(registry.histogram(DB_SECONDS, route(), SECONDS, Unit::Seconds)),
            errors: kept(registry.counter(ERRORS, code)),
            in_flight: kept(registry.gauge(IN_FLIGHT, &[])),
            sandbox: kept(registry.histogram(SANDBOX, route(), SANDBOX_SECONDS, Unit::Seconds)),
            sandbox_wait: kept(registry.histogram(
                SANDBOX_WAIT,
                route(),
                SANDBOX_SECONDS,
                Unit::Seconds,
            )),
            aggregate_reads: kept(registry.counter(AGGREGATE_READS, &[ROUTE, OUTCOME])),
            // One histogram for the process: per route it would take 19 x 13 series of the
            // registry's budget for a handful of routes; the request line has it per route.
            aggregate_wait: kept(registry.histogram(
                AGGREGATE_WAIT,
                &[],
                AGGREGATE_WAIT_SECONDS,
                Unit::Seconds,
            )),
            walk_rows: kept(registry.counter(WALK_ROWS, route())),
            // One histogram for the process, like the aggregate wait: per route it would take 20 x 14
            // series and bring the registry past half its budget; the request line has it per route.
            walk_pages: kept(registry.histogram(WALK_PAGES, &[], COUNTS, Unit::Count)),
            registry,
        }
    })
}

/// The registry of the HTTP families, rendered by the metrics listener.
#[must_use]
pub fn registry() -> &'static Registry {
    &http().registry
}

/// The route templates of [`ROUTES`] by path, each with its methods and ids, built once.
fn route_map() -> &'static HashMap<&'static str, Vec<(&'static str, RouteId)>> {
    static MAP: OnceLock<HashMap<&'static str, Vec<(&'static str, RouteId)>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<&'static str, Vec<(&'static str, RouteId)>> = HashMap::new();
        for (i, r) in ROUTES.iter().enumerate() {
            if let (Some((m, p)), Ok(i)) = (r.split_once(' '), u16::try_from(i)) {
                map.entry(p).or_default().push((m, RouteId(i)));
            }
        }
        map
    })
}

/// The index of the route `method path` in [`ROUTES`] (a `HEAD` as its `GET`): one hash lookup by
/// path, then its few methods.
#[must_use]
pub fn route_id(method: &Method, path: &str) -> Option<RouteId> {
    let method = if method == Method::HEAD {
        "GET"
    } else {
        method.as_str()
    };
    route_map()
        .get(path)?
        .iter()
        .find_map(|(m, id)| (*m == method).then_some(*id))
}

fn unmatched() -> usize {
    ROUTES.len() - 1
}

/// The route label index of a finished request.
fn route_index(done: &Finished) -> usize {
    done.route
        .map_or_else(unmatched, |RouteId(i)| usize::from(i).min(unmatched()))
}

/// The method as a closed label.
fn method_name(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::PATCH => "PATCH",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::HEAD => "HEAD",
        Method::OPTIONS => "OPTIONS",
        _ => "other",
    }
}

/// The index of `status`'s class in [`CLASSES`].
fn class(status: StatusCode) -> usize {
    match status.as_u16() {
        100..=199 => 0,
        200..=299 => 1,
        300..=399 => 2,
        400..=499 => 3,
        _ => 4,
    }
}

/// The index of `code` in [`codes`] (`other` when it is unknown): a binary search of the sorted
/// codes.
fn code_index(code: Option<&str>) -> usize {
    let codes = codes();
    let known = &codes[..codes.len() - 1];
    code.and_then(|c| known.binary_search(&c).ok())
        .unwrap_or(codes.len() - 1)
}

/// Whether the request line is written.
fn logged(requests: Requests, status: Option<StatusCode>, slow: bool) -> bool {
    match requests {
        Requests::All => true,
        Requests::Slow => slow,
        Requests::Errors => slow || status.is_none_or(|s| s.as_u16() >= 400),
        Requests::Off => false,
    }
}

/// Records a finished request: metrics, then the line when `settings` lets it through.
fn record(
    settings: Settings,
    method: &'static str,
    done: &Finished,
    status: Option<StatusCode>,
    code: Option<&str>,
) {
    let h = http();
    let route = route_index(done);
    let class = status.map_or(CUT, class);
    let s = done.stats;
    if let Some(c) = &h.requests {
        c.add(&[route, class], 1);
    }
    if let Some(d) = &h.duration {
        d.observe_duration(&[route], done.elapsed);
    }
    if let Some(st) = &h.statements {
        st.observe(&[route], u64::from(s.statements));
    }
    if let Some(r) = &h.round_trips {
        r.observe(&[route], u64::from(s.round_trips));
    }
    if let Some(db) = &h.db {
        db.observe_duration(&[route], s.db);
    }
    // Only a request that called module logic: one branch for every other.
    let logic = done.sandbox;
    if logic.calls > 0 {
        if let Some(h) = &h.sandbox {
            h.observe_duration(&[route], logic.ran);
        }
        if let Some(h) = &h.sandbox_wait {
            h.observe_duration(&[route], logic.waited);
        }
    }
    // Only a request that read an aggregate: one branch for every other.
    let aggregates = done.aggregates;
    if aggregates.any() {
        aggregate_samples(h, route, aggregates);
    }
    // Only a request that walked a delete: one branch for every other.
    let walk = done.walk;
    if walk.walks > 0 {
        if let Some(c) = &h.walk_rows {
            c.add(&[route], walk.rows);
        }
        if let Some(p) = &h.walk_pages {
            p.observe(&[], u64::from(walk.pages));
        }
    }
    if let (Some(e), Some(st)) = (&h.errors, status)
        && st.as_u16() >= 400
    {
        e.add(&[code_index(code)], 1);
    }
    let slow = done.elapsed >= settings.slow;
    if logged(settings.requests, status, slow) {
        logging::request(&RequestLine {
            ids: done.ids,
            route: ROUTES[route],
            method,
            status: status.map(|s| s.as_u16()),
            class: CLASSES[class],
            code,
            channel: done.channel.name(),
            tenant: done.tenant,
            company: done.company,
            user: done.user,
            elapsed: done.elapsed,
            stats: s,
            sandbox: logic,
            slow,
            aggregates,
            walk,
        });
    }
}

/// Inside the scope: records the request as `cut` when it is dropped before it answered.
struct End {
    settings: Settings,
    method: &'static str,
    answered: bool,
}

impl Drop for End {
    fn drop(&mut self) {
        if !self.answered
            && let Some(done) = zn_obs::snapshot()
        {
            record(self.settings, self.method, &done, None, None);
        }
    }
}

/// Lowers the in-flight gauge however the request ends.
struct Serving;

impl Serving {
    fn start() -> Self {
        if let Some(g) = &http().in_flight {
            g.add(&[], 1);
        }
        Self
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        if let Some(g) = &http().in_flight {
            g.add(&[], -1);
        }
    }
}

/// Middleware, outermost: runs the request in its scope and records it (see the module).
pub async fn layer(State(settings): State<Settings>, req: Request, next: Next) -> Response {
    let _serving = Serving::start();
    let channel = match req.extensions().get::<Channel>() {
        Some(Channel::Local) => Channel::Local,
        _ => Channel::Http,
    };
    let parent = if settings.trust_parent {
        req.headers()
            .get("traceparent")
            .and_then(|v| zn_obs::parse_traceparent(v.as_bytes()))
    } else {
        None
    };
    let method = method_name(req.method());
    let (response, done) = zn_obs::scope(Begin::new(channel).parent(parent), async move {
        let mut end = End {
            settings,
            method,
            answered: false,
        };
        let response = next.run(req).await;
        end.answered = true;
        response
    })
    .await;
    let trace = done.ids.trace.hex();
    let (mut response, code) = if response.status().as_u16() >= 400 {
        with_request(response, &trace).await
    } else {
        (response, None)
    };
    // One small copy into the header value: a `HeaderValue` owns its bytes, and only a `'static`
    // one (`from_static`) is free.
    if let Ok(value) = HeaderValue::from_bytes(&trace) {
        response.headers_mut().insert(REQUEST_ID, value);
    }
    record(
        settings,
        method,
        &done,
        Some(response.status()),
        code.as_deref(),
    );
    response
}

/// Whether `response` says its body is JSON (`application/json`, parameters allowed).
fn is_json(response: &Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

/// Adds `"request": trace` to a JSON error answer (`Content-Type: application/json`) held in
/// memory (an exact size of at most [`ERROR_BODY_MAX`]) and reads its code; any other answer passes
/// unchanged.
async fn with_request(response: Response, trace: &[u8; 32]) -> (Response, Option<String>) {
    let exact = response.body().size_hint().exact();
    if !is_json(&response) || exact.is_none_or(|n| n > ERROR_BODY_MAX as u64) {
        return (response, None);
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, ERROR_BODY_MAX).await else {
        // Not reachable for an in-memory body of a known size; the answer is lost either way.
        return (Response::from_parts(parts, Body::empty()), None);
    };
    let Ok(Json::Object(mut object)) = serde_json::from_slice::<Json>(&bytes) else {
        return (Response::from_parts(parts, Body::from(bytes)), None);
    };
    let code = object.get("code").and_then(Json::as_str).map(str::to_owned);
    let trace = String::from_utf8_lossy(trace).into_owned();
    object.insert("request".to_owned(), Json::String(trace));
    match serde_json::to_vec(&Json::Object(object)) {
        Ok(body) => {
            parts.headers.remove(CONTENT_LENGTH);
            (Response::from_parts(parts, Body::from(body)), code)
        }
        Err(_) => (Response::from_parts(parts, Body::from(bytes)), code),
    }
}

/// Route middleware: names the matched route template.
pub async fn route(req: Request, next: Next) -> Response {
    if let Some(id) = req
        .extensions()
        .get::<MatchedPath>()
        .and_then(|p| route_id(req.method(), p.as_str()))
    {
        zn_obs::set_route(id);
    }
    next.run(req).await
}

/// Middleware inside the tenant layer: names the tenant it resolved.
pub async fn tenant(req: Request, next: Next) -> Response {
    if let Some(TenantId(id)) = req.extensions().get::<TenantId>() {
        zn_obs::set_tenant(*id);
    }
    next.run(req).await
}

/// Route middleware behind the auth layer: names the signed-in user, their company and tenant.
pub async fn principal(req: Request, next: Next) -> Response {
    if let Some(p) = req.extensions().get::<std::sync::Arc<Principal>>() {
        zn_obs::set_tenant(p.tenant.0);
        zn_obs::set_user(p.user);
        zn_obs::set_company(p.company);
    }
    next.run(req).await
}

// ── the aggregate share | docs/decisions.md 8 "Aggregate share" (#606) ──

/// The aggregate families of a request that read one: its reads by outcome and its wait.
fn aggregate_samples(h: &Http, route: usize, a: zn_obs::Aggregates) {
    if let Some(c) = &h.aggregate_reads {
        for (outcome, n) in [a.admitted, a.refused_tenant, a.refused_total]
            .into_iter()
            .enumerate()
        {
            if n > 0 {
                c.add(&[route, outcome], u64::from(n));
            }
        }
    }
    if let Some(w) = &h.aggregate_wait {
        w.observe_duration(&[], a.waited);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_resolve_by_method_and_template() {
        let search = route_id(&Method::POST, "/api/v1/models/{model}/search");
        assert_eq!(search, Some(RouteId(2)));
        assert_eq!(
            route_id(&Method::HEAD, "/health/live"),
            route_id(&Method::GET, "/health/live")
        );
        assert_eq!(
            route_id(&Method::GET, "/api/v1/models/{model}/search"),
            None
        );
        assert_eq!(route_id(&Method::GET, "/api/v1/models/x/records/4"), None);
        assert_eq!(route_id(&Method::GET, UNMATCHED), None);
        assert_eq!(ROUTES[unmatched()], UNMATCHED);
        assert!(u16::try_from(ROUTES.len()).is_ok());
    }

    #[test]
    fn classes_methods_and_codes_are_closed_sets() {
        assert_eq!(CLASSES[class(StatusCode::CONTINUE)], "1xx");
        assert_eq!(CLASSES[class(StatusCode::OK)], "2xx");
        assert_eq!(CLASSES[class(StatusCode::FOUND)], "3xx");
        assert_eq!(CLASSES[class(StatusCode::NOT_FOUND)], "4xx");
        assert_eq!(CLASSES[class(StatusCode::SERVICE_UNAVAILABLE)], "5xx");
        assert_eq!(CLASSES[CUT], "cut");
        for (m, name) in [
            (Method::GET, "GET"),
            (Method::POST, "POST"),
            (Method::PATCH, "PATCH"),
            (Method::PUT, "PUT"),
            (Method::DELETE, "DELETE"),
            (Method::HEAD, "HEAD"),
            (Method::OPTIONS, "OPTIONS"),
            (Method::TRACE, "other"),
        ] {
            assert_eq!(method_name(&m), name);
        }
        let codes = codes();
        assert_eq!(codes[code_index(Some("ZN-H406"))], "ZN-H406");
        assert_eq!(codes[code_index(Some("ZN-A501"))], "ZN-A501");
        assert_eq!(codes[code_index(Some("ZN-F200"))], "ZN-F200");
        let unregistered = ["ZN-H", "999"].concat();
        assert_eq!(codes[code_index(Some(&unregistered))], OTHER);
        assert_eq!(codes[code_index(Some("not-a-code"))], OTHER);
        assert_eq!(codes[code_index(Some(OTHER))], OTHER);
        assert_eq!(codes[code_index(None)], OTHER);
    }

    #[test]
    fn the_codes_are_read_from_the_register() {
        let doc = "| Code | Meaning |\n|---|---|\n| `ZN-H401` | x |\n| `ZN-A502` | y |\n\
                   | `ZN-H401` | again |\n| `ZN-F200` | z |\n| `ZN-S316` | not an answer |\n\
                   | `ZN-H4x1` | malformed |\n| `ZN-H40` | short |\n  | `ZN-H402` | indented |\n";
        assert_eq!(
            answer_codes(doc),
            ["ZN-A502", "ZN-F200", "ZN-H401", OTHER],
            "sorted, unique, answer kinds only, then other"
        );
        let codes = codes();
        assert!(
            codes.len() >= 80,
            "the register was not read: {}",
            codes.len()
        );
        assert_eq!(codes.last(), Some(&OTHER));
        let known = &codes[..codes.len() - 1];
        assert!(known.windows(2).all(|w| w[0] < w[1]), "sorted and unique");
        assert!(known.iter().all(|c| {
            c.len() == 7 && c.starts_with("ZN-") && ANSWER_KINDS.contains(&c.as_bytes()[3])
        }));
        for code in ["ZN-H406", "ZN-H419", "ZN-A501", "ZN-F200"] {
            assert!(known.contains(&code), "{code}");
        }
        assert!(codes.len() <= zn_obs::MAX_LABEL_VALUES, "the label's limit");
    }

    #[test]
    fn the_line_follows_the_setting() {
        let ok = Some(StatusCode::OK);
        let bad = Some(StatusCode::BAD_REQUEST);
        assert!(logged(Requests::All, ok, false));
        assert!(!logged(Requests::Off, bad, true));
        assert!(!logged(Requests::Slow, bad, false));
        assert!(logged(Requests::Slow, ok, true));
        assert!(!logged(Requests::Errors, ok, false));
        assert!(logged(Requests::Errors, ok, true));
        assert!(logged(Requests::Errors, bad, false));
        assert!(logged(Requests::Errors, None, false), "a cut request");
    }

    #[test]
    fn the_families_register_within_the_limits() {
        let h = http();
        assert!(h.requests.is_some() && h.duration.is_some() && h.statements.is_some());
        assert!(h.round_trips.is_some() && h.db.is_some() && h.errors.is_some());
        assert!(h.in_flight.is_some());
        assert!(h.aggregate_reads.is_some() && h.aggregate_wait.is_some());
        assert!(h.walk_rows.is_some() && h.walk_pages.is_some());
        let series = registry().series();
        assert!(series < zn_obs::MAX_SERIES / 2, "{series} series");
    }

    #[tokio::test]
    async fn an_error_answer_gets_the_request_member() {
        let trace = *b"0123456789abcdef0123456789abcdef";
        assert!(!is_json(&Response::new(Body::empty())));
        let answer = crate::error::ApiError::no_record(4);
        let response = axum::response::IntoResponse::into_response(answer);
        let (response, code) = with_request(response, &trace).await;
        assert_eq!(code.as_deref(), Some("ZN-H406"));
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        let body = to_bytes(response.into_body(), ERROR_BODY_MAX).await;
        let json: Json = body
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        assert_eq!(json["request"], "0123456789abcdef0123456789abcdef");
        assert_eq!(json["code"], "ZN-H406");
        let json_answer = |body: Vec<u8>, content_type: &'static str| {
            let mut r = Response::new(Body::from(body));
            r.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
            r
        };
        // Not JSON, or not an object: unchanged, no code.
        for text in ["plain", "[1]"] {
            let (r, code) =
                with_request(json_answer(text.into(), "application/json"), &trace).await;
            assert_eq!(code, None);
            let b = to_bytes(r.into_body(), ERROR_BODY_MAX).await.ok();
            assert_eq!(b.as_deref(), Some(text.as_bytes()));
        }
        // A JSON object of another content type: unchanged, no code.
        let object = br#"{"code":"ZN-H406"}"#.to_vec();
        for other in [
            "text/plain",
            "application/jsonx",
            "text/html; charset=utf-8",
        ] {
            let (r, code) = with_request(json_answer(object.clone(), other), &trace).await;
            assert_eq!(code, None, "{other}");
            let b = to_bytes(r.into_body(), ERROR_BODY_MAX).await.ok();
            assert_eq!(b.as_deref(), Some(&object[..]), "{other}");
        }
        // Parameters and case are allowed.
        let (_, code) = with_request(
            json_answer(object.clone(), "Application/JSON; charset=utf-8"),
            &trace,
        )
        .await;
        assert_eq!(code.as_deref(), Some("ZN-H406"));
        // Exactly at the bound: read and extended.
        let mut at = object.clone();
        at.resize(ERROR_BODY_MAX, b' ');
        let (r, code) = with_request(json_answer(at, "application/json"), &trace).await;
        assert_eq!(
            code.as_deref(),
            Some("ZN-H406"),
            "a body of exactly the bound"
        );
        let b = to_bytes(r.into_body(), ERROR_BODY_MAX).await.ok();
        let v: Json = b
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        assert_eq!(v["request"], "0123456789abcdef0123456789abcdef");
        // One above the bound: passed on without reading it.
        let mut big = object;
        big.resize(ERROR_BODY_MAX + 1, b' ');
        let (r, code) = with_request(json_answer(big, "application/json"), &trace).await;
        assert_eq!(code, None);
        assert_eq!(
            r.body().size_hint().exact(),
            Some(ERROR_BODY_MAX as u64 + 1)
        );
    }
}
