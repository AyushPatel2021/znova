//! What observability adds to one request (docs/decisions.md section 8 "Observability", the overhead
//! budget): a scope opened and closed with its ids, the route, tenant and user named, three database
//! waves, then the HTTP series recorded (two counters, a gauge up and down, four histograms).
//!
//! `request <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations and
//! divides the difference by N, so start-up cancels out.

use std::hint::black_box;
use std::time::Duration;

use zn_obs::{Begin, Channel, Family, Label, Registry, RegistryLimits, RouteId, Unit};

const ROUTES: Label = Label {
    name: "route",
    values: &[
        "a",
        "b",
        "c",
        "d",
        "e",
        "f",
        "g",
        "h",
        "i",
        "j",
        "k",
        "l",
        "m",
        "n",
        "unmatched",
    ],
};
const CLASS: Label = Label {
    name: "class",
    values: &["2xx", "3xx", "4xx", "5xx", "cut"],
};
const SECONDS: &[f64] = &[
    0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5,
    5.0, 10.0, 30.0,
];
const COUNTS: &[f64] = &[1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 32.0, 64.0, 128.0];

fn family(name: &'static str) -> Family {
    Family {
        name,
        help: "bench",
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let registry = Registry::new(RegistryLimits::default());
    let requests = registry.counter(family("zn_requests_total"), &[ROUTES, CLASS])?;
    let in_flight = registry.gauge(family("zn_in_flight"), &[])?;
    let duration = registry.histogram(family("zn_seconds"), &[ROUTES], SECONDS, Unit::Seconds)?;
    let statements = registry.histogram(family("zn_statements"), &[ROUTES], COUNTS, Unit::Count)?;
    let trips = registry.histogram(family("zn_trips"), &[ROUTES], COUNTS, Unit::Count)?;
    let db = registry.histogram(family("zn_db_seconds"), &[ROUTES], SECONDS, Unit::Seconds)?;
    let errors = registry.counter(family("zn_errors_total"), &[ROUTES])?;
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    runtime.block_on(async {
        for i in 0..n {
            in_flight.add(&[], 1);
            let ((), done) = zn_obs::scope(Begin::new(Channel::Http), async {
                zn_obs::set_route(RouteId(3));
                zn_obs::set_tenant(black_box(41));
                zn_obs::set_user(black_box(7));
                for _ in 0..3 {
                    drop(black_box(zn_obs::db::sent(1, false)));
                }
            })
            .await;
            let route = usize::from(done.route.unwrap_or_default().0);
            requests.add(&[route, 0], 1);
            duration.observe_duration(&[route], done.elapsed);
            statements.observe(&[route], u64::from(done.stats.statements));
            trips.observe(&[route], u64::from(done.stats.round_trips));
            db.observe_duration(&[route], done.stats.db.max(Duration::from_nanos(i % 7)));
            if i % 50 == 0 {
                errors.add(&[route], 1);
            }
            in_flight.add(&[], -1);
            black_box(done.ids);
        }
    });
    Ok(())
}
