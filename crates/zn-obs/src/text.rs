//! The Prometheus text exposition format, version 0.0.4: `# HELP`, `# TYPE`, then one line per series,
//! families sorted by name so the output is stable. Help text escapes `\` and newlines; label values
//! also escape `"`.
//!
//! A scrape allocates a fixed handful of blocks whatever the number of series: each tuple's labels are
//! written once into one reused buffer, bucket bounds are formatted at registration, and integers are
//! written digit by digit ([`push_u64`]).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use crate::registry::{Entry, Family, Metric, Registry, Unit};
use crate::source::{Collect, Kind, Sample, Source};

/// The content type of [`render`]'s output.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

const REFUSED: Family = Family {
    name: "zn_obs_samples_refused_total",
    help: "Scrape samples dropped for a forbidden or malformed name, or a family named twice.",
};

enum Body {
    Entry(Entry),
    Samples(Vec<Sample>),
}

struct Block {
    help: &'static str,
    kind: &'static str,
    body: Body,
}

/// Renders `registry`, the registry of each source that has one ([`Source::registry`]) and what
/// `sources` collect now into `out`.
pub fn render(registry: &Registry, sources: &[&dyn Source], out: &mut String) {
    let mut samples = Vec::new();
    let mut refused = 0u64;
    for s in sources {
        s.collect(&mut Collect {
            samples: &mut samples,
            refused: &mut refused,
        });
    }
    let mut blocks: BTreeMap<&'static str, Block> = BTreeMap::new();
    // The process registry first, then each source's own (a job worker's families by kind); a family
    // a registry before already named is refused.
    let own = sources.iter().filter_map(|s| s.registry());
    for r in std::iter::once(registry).chain(own) {
        for entry in r.entries() {
            if blocks.contains_key(entry.family.name) {
                refused += 1;
                continue;
            }
            let kind = match entry.metric {
                Metric::Counter(_) => "counter",
                Metric::Gauge(_) => "gauge",
                Metric::Histogram(_) => "histogram",
            };
            blocks.insert(
                entry.family.name,
                Block {
                    help: entry.family.help,
                    kind,
                    body: Body::Entry(entry),
                },
            );
        }
    }
    for sample in samples {
        let name = sample.family.name;
        match blocks.get_mut(name) {
            Some(Block {
                body: Body::Samples(list),
                kind,
                help,
            }) if *kind == sample.kind.name() && *help == sample.family.help => list.push(sample),
            Some(_) => refused += 1,
            None => {
                blocks.insert(
                    name,
                    Block {
                        help: sample.family.help,
                        kind: sample.kind.name(),
                        body: Body::Samples(vec![sample]),
                    },
                );
            }
        }
    }
    if !blocks.contains_key(REFUSED.name) {
        blocks.insert(
            REFUSED.name,
            Block {
                help: REFUSED.help,
                kind: Kind::Counter.name(),
                body: Body::Samples(vec![Sample {
                    family: REFUSED,
                    kind: Kind::Counter,
                    labels: Vec::new(),
                    // Exact up to 2^53 refusals per scrape.
                    #[allow(clippy::cast_precision_loss)]
                    value: refused as f64,
                }]),
            },
        );
    }
    let mut labels = String::with_capacity(256);
    for (name, block) in blocks {
        out.push_str("# HELP ");
        out.push_str(name);
        out.push(' ');
        escape(out, block.help, false);
        out.push_str("\n# TYPE ");
        out.push_str(name);
        out.push(' ');
        out.push_str(block.kind);
        out.push('\n');
        match block.body {
            Body::Entry(entry) => write_entry(out, name, &entry, &mut labels),
            Body::Samples(mut list) => {
                list.sort_by(|a, b| a.labels.cmp(&b.labels));
                for s in list {
                    label_text(&mut labels, s.labels.iter().copied());
                    line(out, name, "", &labels, None);
                    float(out, s.value);
                    out.push('\n');
                }
            }
        }
    }
}

/// Writes every series of `entry`; `labels` is a reused buffer.
fn write_entry(out: &mut String, name: &str, entry: &Entry, labels: &mut String) {
    match &entry.metric {
        Metric::Counter(c) => {
            for i in 0..c.shape.tuples {
                label_text(labels, c.shape.tuple(i));
                line(out, name, "", labels, None);
                push_u64(out, c.cells[i].load(Ordering::Relaxed));
                out.push('\n');
            }
        }
        Metric::Gauge(g) => {
            for i in 0..g.shape.tuples {
                label_text(labels, g.shape.tuple(i));
                line(out, name, "", labels, None);
                push_i64(out, g.cells[i].load(Ordering::Relaxed));
                out.push('\n');
            }
        }
        Metric::Histogram(h) => {
            let stride = h.stride();
            let n = h.le.len();
            for i in 0..h.shape.tuples {
                label_text(labels, h.shape.tuple(i));
                let base = i * stride;
                let mut cumulative = 0u64;
                for (b, le) in h.le_text.iter().enumerate() {
                    cumulative += h.cells[base + b].load(Ordering::Relaxed);
                    line(out, name, "_bucket", labels, Some(le));
                    push_u64(out, cumulative);
                    out.push('\n');
                }
                cumulative += h.cells[base + n].load(Ordering::Relaxed);
                line(out, name, "_bucket", labels, Some("+Inf"));
                push_u64(out, cumulative);
                out.push('\n');
                let sum = h.cells[base + n + 1].load(Ordering::Relaxed);
                line(out, name, "_sum", labels, None);
                match h.unit {
                    // Exact to the nanosecond up to about 104 days of summed time.
                    #[allow(clippy::cast_precision_loss)]
                    Unit::Seconds => float(out, sum as f64 / 1e9),
                    Unit::Count => push_u64(out, sum),
                }
                out.push('\n');
                // The `+Inf` bucket, so `_count` always equals it within one scrape.
                line(out, name, "_count", labels, None);
                push_u64(out, cumulative);
                out.push('\n');
            }
        }
    }
}

/// Replaces `buf` with `k="v",...` for `labels` (values escaped).
fn label_text(buf: &mut String, labels: impl Iterator<Item = (&'static str, &'static str)>) {
    buf.clear();
    for (i, (k, v)) in labels.enumerate() {
        if i > 0 {
            buf.push(',');
        }
        buf.push_str(k);
        buf.push_str("=\"");
        escape(buf, v, true);
        buf.push('"');
    }
}

/// `name<suffix>{labels,le="le"} ` (no braces without either); `labels` from [`label_text`].
fn line(out: &mut String, name: &str, suffix: &str, labels: &str, le: Option<&str>) {
    out.push_str(name);
    out.push_str(suffix);
    if !labels.is_empty() || le.is_some() {
        out.push('{');
        out.push_str(labels);
        if let Some(le) = le {
            if !labels.is_empty() {
                out.push(',');
            }
            out.push_str("le=\"");
            out.push_str(le);
            out.push('"');
        }
        out.push('}');
    }
    out.push(' ');
}

/// Writes `n` in decimal, digit by digit (the formatting machinery costs several times more).
pub fn push_u64(out: &mut String, mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + u8::try_from(n % 10).unwrap_or(0);
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for b in &buf[i..] {
        out.push(char::from(*b));
    }
}

/// Writes `n` in decimal, with a `-` when negative.
pub fn push_i64(out: &mut String, n: i64) {
    if n < 0 {
        out.push('-');
    }
    push_u64(out, n.unsigned_abs());
}

/// Writes `v` as Prometheus reads it: `NaN`, `+Inf`, `-Inf`, else the shortest decimal that reads
/// back as `v`.
pub(crate) fn float(out: &mut String, v: f64) {
    if v.is_nan() {
        out.push_str("NaN");
    } else if v.is_infinite() {
        out.push_str(if v > 0.0 { "+Inf" } else { "-Inf" });
    } else {
        let _ = write!(out, "{v}");
    }
}

/// Escapes `\` and newlines (help text), and `"` too in label values.
fn escape(out: &mut String, text: &str, quote: bool) {
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '"' if quote => out.push_str("\\\""),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::registry::{Label, RegistryLimits};

    struct Pools;

    impl Source for Pools {
        fn collect(&self, out: &mut Collect<'_>) {
            const SIZE: Family = Family {
                name: "zn_pool_size",
                help: "Connections.",
            };
            out.gauge(SIZE, &[("pool", "jobs")], 2.0);
            out.gauge(SIZE, &[("pool", "a\"b\\c\nd")], 0.5);
            out.counter(
                Family {
                    name: "zn_pool_size",
                    help: "Connections.",
                },
                &[("pool", "x")],
                1.0,
            );
            out.gauge(
                Family {
                    name: "zn_leak",
                    help: "x",
                },
                &[("tenant", "41")],
                1.0,
            );
            out.gauge(
                Family {
                    name: "zn_inf",
                    help: "x",
                },
                &[],
                f64::INFINITY,
            );
        }
    }

    #[test]
    fn the_text_is_sorted_escaped_and_cumulative() -> Result<(), crate::ObsError> {
        let r = Registry::new(RegistryLimits::default());
        let c = r.counter(
            Family {
                name: "zn_requests_total",
                help: "Requests \\ answered,\nby class.",
            },
            &[Label {
                name: "class",
                values: &["2xx", "5xx"],
            }],
        )?;
        c.add(&[1], 4);
        let h = r.histogram(
            Family {
                name: "zn_request_seconds",
                help: "Time.",
            },
            &[],
            &[0.001, 0.5],
            Unit::Seconds,
        )?;
        h.observe_duration(&[], Duration::from_micros(500));
        h.observe_duration(&[], Duration::from_millis(250));
        h.observe_duration(&[], Duration::from_secs(3));
        let mut out = String::new();
        render(&r, &[&Pools], &mut out);
        let expected = "\
# HELP zn_inf x
# TYPE zn_inf gauge
zn_inf +Inf
# HELP zn_obs_samples_refused_total Scrape samples dropped for a forbidden or malformed name, or a family named twice.
# TYPE zn_obs_samples_refused_total counter
zn_obs_samples_refused_total 2
# HELP zn_pool_size Connections.
# TYPE zn_pool_size gauge
zn_pool_size{pool=\"a\\\"b\\\\c\\nd\"} 0.5
zn_pool_size{pool=\"jobs\"} 2
# HELP zn_request_seconds Time.
# TYPE zn_request_seconds histogram
zn_request_seconds_bucket{le=\"0.001\"} 1
zn_request_seconds_bucket{le=\"0.5\"} 2
zn_request_seconds_bucket{le=\"+Inf\"} 3
zn_request_seconds_sum 3.2505
zn_request_seconds_count 3
# HELP zn_requests_total Requests \\\\ answered,\\nby class.
# TYPE zn_requests_total counter
zn_requests_total{class=\"2xx\"} 0
zn_requests_total{class=\"5xx\"} 4
";
        assert_eq!(out, expected);
        Ok(())
    }

    #[test]
    fn labelled_histograms_put_le_last_and_floats_are_written_plainly()
    -> Result<(), crate::ObsError> {
        let r = Registry::new(RegistryLimits::default());
        let h = r.histogram(
            Family {
                name: "zn_statements",
                help: "n",
            },
            &[Label {
                name: "route",
                values: &["a"],
            }],
            &[1.0],
            Unit::Count,
        )?;
        h.observe(&[0], 5);
        let mut out = String::new();
        render(&r, &[], &mut out);
        assert!(
            out.contains("zn_statements_bucket{route=\"a\",le=\"1\"} 0\n"),
            "{out}"
        );
        assert!(out.contains("zn_statements_sum{route=\"a\"} 5\n"), "{out}");
        let mut f = String::new();
        float(&mut f, f64::NAN);
        f.push(' ');
        float(&mut f, f64::NEG_INFINITY);
        f.push(' ');
        float(&mut f, 0.0001);
        assert_eq!(f, "NaN -Inf 0.0001");
        Ok(())
    }

    /// A source with a registry of its own.
    struct Own(Registry);

    impl Source for Own {
        fn collect(&self, _: &mut Collect<'_>) {}

        fn registry(&self) -> Option<&Registry> {
            Some(&self.0)
        }
    }

    #[test]
    fn a_sources_own_registry_is_rendered_and_a_family_named_twice_refused()
    -> Result<(), crate::ObsError> {
        let process = Registry::new(RegistryLimits::default());
        let taken = Family {
            name: "zn_taken_total",
            help: "Process.",
        };
        process.counter(taken, &[])?.add(&[], 3);
        let own = Registry::new(RegistryLimits::default());
        let kind = [Label {
            name: "kind",
            values: &["zn.sweep", "other"],
        }];
        let kinds: &'static [Label] = Box::leak(Box::new(kind));
        own.histogram(
            Family {
                name: "zn_job_seconds",
                help: "Run.",
            },
            kinds,
            &[1.0],
            Unit::Seconds,
        )?
        .observe_duration(&[0], Duration::from_millis(500));
        // The same name as the process registry's: refused, the process one kept.
        own.counter(
            Family {
                name: "zn_taken_total",
                help: "Own.",
            },
            &[],
        )?
        .add(&[], 9);
        let mut out = String::new();
        render(&process, &[&Own(own)], &mut out);
        assert!(
            out.contains("zn_job_seconds_bucket{kind=\"zn.sweep\",le=\"1\"} 1\n"),
            "{out}"
        );
        assert!(
            out.contains("zn_job_seconds_count{kind=\"other\"} 0\n"),
            "{out}"
        );
        assert!(out.contains("zn_taken_total 3\n"), "{out}");
        assert!(!out.contains("zn_taken_total 9"), "{out}");
        assert!(out.contains("zn_obs_samples_refused_total 1\n"), "{out}");
        Ok(())
    }
}
