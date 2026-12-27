//! The request line (docs/decisions.md section 8 "Observability", the overhead budget): one line of a
//! finished request formatted as JSON and handed to the log queue, the writer thread draining it into
//! a sink that keeps nothing.
//!
//! `line <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations and
//! divides the difference by N, so start-up cancels out. The queue holds every line (no drops), so
//! each iteration does the same work.

use std::hint::black_box;
use std::time::Duration;

use zn_obs::{Ids, Sandbox, Stats};
use zn_server::logging::{self, Format, RequestLine};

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
    let line = RequestLine {
        ids: Ids {
            trace: zn_obs::ids::new_trace(),
            span: zn_obs::ids::new_span(),
            sampled: false,
        },
        route: "GET /api/v1/models/{model}/records/{id}",
        method: "GET",
        status: Some(200),
        class: "2xx",
        code: None,
        channel: "http",
        tenant: Some(41),
        company: Some(3),
        user: Some(7),
        elapsed: Duration::from_micros(512),
        stats: Stats::default(),
        sandbox: Sandbox::default(),
        slow: false,
        aggregates: zn_obs::Aggregates::default(),
        walk: zn_obs::Walk::default(),
    };
    for _ in 0..n {
        logging::request(black_box(&line));
    }
    if !logs.flush(Duration::from_secs(600)) {
        return Err("the log queue did not drain".into());
    }
    Ok(())
}
