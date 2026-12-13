//! One request through the observation layers (docs/decisions.md section 8 "Observability", the
//! overhead budget): `observe::layer` (scope, ids, metrics, the request line into the log queue, the
//! `zn-request-id` header) and `observe::route` (the route template) around a stub handler, on a
//! router of one route. The handler sends no statement, so this is what observation adds to the
//! router's own cost.
//!
//! `layer <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations and
//! divides the difference by N, so start-up cancels out. The queue holds every line (no drops).

use std::hint::black_box;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::get;
use tower::ServiceExt as _;
use zn_server::logging::{self, Format};
use zn_server::observe::{self, Settings};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let logs = logging::start(
        Some("info"),
        tracing::Level::INFO,
        Format::Json,
        zn_obs::queue::MAX_LINES,
        zn_obs::queue::MAX_BYTES,
        Box::new(std::io::sink()),
    )?;
    let app = Router::new()
        .route(
            "/api/v1/models/{model}/records/{id}",
            get(|| async { "ok" }),
        )
        .route_layer(from_fn(observe::route))
        .layer(from_fn_with_state(Settings::default(), observe::layer));
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    runtime.block_on(async {
        for _ in 0..n {
            let req = Request::builder()
                .uri("/api/v1/models/contacts.contact/records/7")
                .body(Body::empty())?;
            let answer = app.clone().oneshot(req).await?;
            black_box(answer);
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })?;
    if !logs.flush(Duration::from_secs(600)) {
        return Err("the log queue did not drain".into());
    }
    Ok(())
}
