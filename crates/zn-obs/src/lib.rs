//! Observability for every framework crate (CLAUDE.md rule 20, docs/decisions.md section 8
//! "Observability"): request ids, the per-request context and its database counts, a metrics registry
//! with closed label sets, the Prometheus text writer, values pulled from `stats()` at scrape time,
//! the non-blocking log line queue and the process figures.
//!
//! A leaf crate: it depends on tokio only, every framework crate may depend on it. OpenTelemetry is the
//! standard we speak (W3C trace context; OTLP for traces later), written by our own small encoders
//! instead of the SDK crates (owner, 2026-12-08). No third-party type appears in this API.
//!
//! - [`ids`]: trace and span ids, `traceparent` parsed strictly and written.
//! - [`context`]: [`scope`] runs a unit of work with its ids, channel, route, tenant, user and
//!   company; [`Stats`] counts what it sent to the database.
//! - [`db`]: the hook zn-sql calls once per request to Postgres.
//! - [`registry`], [`text`], [`source`]: metrics, rendered as Prometheus text on the operator listener.
//! - [`queue`]: the bounded line queue behind the JSON logs.
//! - [`process`]: `/proc/self` figures.
//!
//! Secrets never reach a label, a log field this crate writes or a `Debug` output (rule 11): labels are
//! `&'static str` from closed sets, and the context holds numbers and ids only.

#![forbid(unsafe_code)]

pub mod context;
pub mod db;
pub mod error;
pub mod ids;
pub mod process;
pub mod queue;
pub mod registry;
pub mod source;
pub mod text;

pub use context::{
    Begin, Channel, Finished, RouteId, Sandbox, Stats, carry, current, sandbox, scope, set_company,
    set_route, set_tenant, set_user, snapshot,
};
// Appended: the aggregate share's answers per unit of work (#606).
pub use context::{Admission, Aggregates, aggregate};
// Appended: the delete walks per unit of work (#743).
pub use context::{Walk, walk};
pub use error::ObsError;
pub use ids::{Ids, SpanId, TraceId, parse_traceparent, traceparent};
pub use queue::LineQueue;
pub use registry::{
    Counter, Family, Gauge, Histogram, Label, MAX_LABEL_VALUES, MAX_SERIES, Registry,
    RegistryLimits, Unit,
};
pub use source::{Collect, Source};

const STATEMENTS: Family = Family {
    name: "zn_db_statements_total",
    help: "SQL statements sent to Postgres, by the channel of the work that sent them.",
};
const ROUND_TRIPS: Family = Family {
    name: "zn_db_round_trips_total",
    help: "Round trips to Postgres (waves of pipelined requests), by channel.",
};

/// The process-wide database counters per channel ([`db::counts`]) as a [`Source`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DbCounts;

impl Source for DbCounts {
    // Exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let c = db::counts();
        for (i, channel) in Channel::LABELS.iter().enumerate() {
            out.counter(STATEMENTS, &[("channel", channel)], c.statements[i] as f64);
            out.counter(
                ROUND_TRIPS,
                &[("channel", channel)],
                c.round_trips[i] as f64,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_database_counters_render_per_channel() {
        let registry = Registry::new(RegistryLimits::default());
        let mut out = String::new();
        text::render(&registry, &[&DbCounts], &mut out);
        for channel in Channel::LABELS {
            assert!(
                out.contains(&format!("zn_db_statements_total{{channel=\"{channel}\"}} ")),
                "{out}"
            );
            assert!(out.contains(&format!(
                "zn_db_round_trips_total{{channel=\"{channel}\"}} "
            )));
        }
    }
}
