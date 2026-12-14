//! One scrape of a nearly full registry (4,700 of the `MAX_SERIES` 5,000 series: histograms and
//! counters) rendered as Prometheus text into a reused buffer.
//!
//! `render <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations.

use std::hint::black_box;

use zn_obs::{Family, Label, MAX_SERIES, Registry, RegistryLimits, Unit};

const VALUES: &[&str] = &[
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s",
    "t", "u", "v", "w", "x", "y",
];
const ROUTES: Label = Label {
    name: "route",
    values: VALUES,
};
const CODES: Label = Label {
    name: "code",
    values: &[
        "ZN-H400", "ZN-H401", "ZN-H404", "ZN-H406", "ZN-H419", "ZN-H499", "ZN-H452", "ZN-H453",
    ],
};
const SECONDS: &[f64] = &[
    0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5,
    5.0, 10.0, 30.0,
];
const NAMES: [&str; 9] = [
    "zn_h00", "zn_h01", "zn_h02", "zn_h03", "zn_h04", "zn_h05", "zn_h06", "zn_h07", "zn_h08",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let registry = Registry::new(RegistryLimits::default());
    // Nine route histograms of 20 series per route (9 x 25 x 20 = 4,500), then 200 counters.
    for name in NAMES {
        let family = Family {
            name,
            help: "bench",
        };
        let h = registry.histogram(family, &[ROUTES], SECONDS, Unit::Seconds)?;
        for r in 0..VALUES.len() {
            h.observe(&[r], 1_000_000);
        }
    }
    let codes = registry.counter(
        Family {
            name: "zn_errors_total",
            help: "bench",
        },
        &[ROUTES, CODES],
    )?;
    codes.add(&[1, 1], 3);
    if registry.series() > MAX_SERIES {
        return Err("over the series limit".into());
    }
    let mut out = String::with_capacity(1 << 20);
    for _ in 0..n {
        out.clear();
        zn_obs::text::render(&registry, &[&zn_obs::DbCounts], &mut out);
        black_box(&out);
    }
    Ok(())
}
