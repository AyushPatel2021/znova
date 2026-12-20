//! The metrics registry: counters, gauges and histograms with labels from closed sets fixed at
//! startup (`&'static str` values only, so no request, record or tenant setting can become a label).
//! A set is the code's own or read once at start from what is installed (the job worker's kinds,
//! from its handlers, at most `ZN_JOBS_METRIC_KINDS` of them, the rest `other`), never grown later.
//!
//! Storage is allocated once at registration: a family is an array indexed by its label tuple, every
//! cell an atomic. Recording is an index computation and a relaxed `fetch_add`: no hashing, no lock,
//! no allocation. Histograms keep integer base units (nanoseconds for seconds, the value itself for
//! counts and bytes), so the sum is an integer add too.
//!
//! Refused with `ZN-V902` ([`ObsError::Registration`]), each at its limit and one above in the tests:
//! a label named in [`FORBIDDEN_LABELS`] (a tenant, user, company, host, address, path, URL, email,
//! session, model or record id is never a label: series would multiply with tenants and name
//! customers), a malformed name, a label with no values or more than
//! [`RegistryLimits::max_label_values`], a label naming one value twice, a repeated label, bucket
//! bounds that do
//! not strictly increase, a duplicate family, and a registry past [`RegistryLimits::max_series`].

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::error::ObsError;

/// Most series one process exposes (every label tuple of every family; a histogram tuple counts its
/// buckets, `+Inf`, `_sum` and `_count`).
pub const MAX_SERIES: usize = 5_000;

/// Most values one label may take.
pub const MAX_LABEL_VALUES: usize = 256;

/// Label names never allowed: their values grow with tenants, users or data.
pub const FORBIDDEN_LABELS: [&str; 12] = [
    "tenant",
    "tenant_id",
    "user",
    "host",
    "ip",
    "model",
    "id",
    "company",
    "path",
    "url",
    "email",
    "session",
];

/// A metric family's name and help text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Family {
    pub name: &'static str,
    pub help: &'static str,
}

/// A label and every value it may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label {
    pub name: &'static str,
    pub values: &'static [&'static str],
}

/// What a histogram measures, which fixes its base unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Bounds in seconds, observations as durations (kept in nanoseconds).
    Seconds,
    /// Bounds and observations as whole numbers (statements, bytes).
    Count,
}

/// The registry's bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistryLimits {
    pub max_series: usize,
    pub max_label_values: usize,
}

impl Default for RegistryLimits {
    fn default() -> Self {
        Self {
            max_series: MAX_SERIES,
            max_label_values: MAX_LABEL_VALUES,
        }
    }
}

/// The label tuples of a family: strides for the flat index.
#[derive(Debug)]
pub(crate) struct Shape {
    pub(crate) labels: &'static [Label],
    strides: Box<[usize]>,
    pub(crate) tuples: usize,
}

impl Shape {
    fn new(labels: &'static [Label]) -> Self {
        let mut strides = vec![0; labels.len()].into_boxed_slice();
        let mut tuples = 1usize;
        for (i, l) in labels.iter().enumerate().rev() {
            strides[i] = tuples;
            tuples = tuples.saturating_mul(l.values.len());
        }
        Self {
            labels,
            strides,
            tuples,
        }
    }

    /// The flat index of the tuple `at` (one value index per label), `None` when it is outside.
    fn index(&self, at: &[usize]) -> Option<usize> {
        if at.len() != self.labels.len() {
            return None;
        }
        let mut i = 0;
        for ((v, l), s) in at.iter().zip(self.labels).zip(&self.strides) {
            if *v >= l.values.len() {
                return None;
            }
            i += v * s;
        }
        Some(i)
    }

    /// The value index of each label for the flat index `i`.
    pub(crate) fn tuple(&self, mut i: usize) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.labels.iter().zip(&self.strides).map(move |(l, s)| {
            let v = i / s;
            i %= s;
            (l.name, l.values[v])
        })
    }
}

/// A counter family. Cheap to clone; clones share the cells.
#[derive(Debug, Clone)]
pub struct Counter {
    pub(crate) shape: Arc<Shape>,
    pub(crate) cells: Arc<[AtomicU64]>,
}

impl Counter {
    /// Adds `n` to the tuple `at` (one value index per label); nothing for a tuple outside the
    /// family (a caller bug, caught by its tests).
    pub fn add(&self, at: &[usize], n: u64) {
        if let Some(i) = self.shape.index(at) {
            self.cells[i].fetch_add(n, Ordering::Relaxed);
        }
    }

    /// The value of the tuple `at`.
    #[must_use]
    pub fn get(&self, at: &[usize]) -> Option<u64> {
        self.shape
            .index(at)
            .map(|i| self.cells[i].load(Ordering::Relaxed))
    }
}

/// A gauge family. Cheap to clone; clones share the cells.
#[derive(Debug, Clone)]
pub struct Gauge {
    pub(crate) shape: Arc<Shape>,
    pub(crate) cells: Arc<[AtomicI64]>,
}

impl Gauge {
    /// Adds `n` (negative to lower) to the tuple `at`.
    pub fn add(&self, at: &[usize], n: i64) {
        if let Some(i) = self.shape.index(at) {
            self.cells[i].fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Sets the tuple `at` to `n`.
    pub fn set(&self, at: &[usize], n: i64) {
        if let Some(i) = self.shape.index(at) {
            self.cells[i].store(n, Ordering::Relaxed);
        }
    }

    /// The value of the tuple `at`.
    #[must_use]
    pub fn get(&self, at: &[usize]) -> Option<i64> {
        self.shape
            .index(at)
            .map(|i| self.cells[i].load(Ordering::Relaxed))
    }
}

/// A histogram family with fixed buckets. Cheap to clone; clones share the cells.
#[derive(Debug, Clone)]
pub struct Histogram {
    pub(crate) shape: Arc<Shape>,
    /// Upper bounds in base units.
    bounds: Arc<[u64]>,
    /// The same bounds as declared, for the `le` label.
    pub(crate) le: &'static [f64],
    /// Those bounds as the `le` label writes them, formatted once at registration.
    pub(crate) le_text: Arc<[Box<str>]>,
    pub(crate) unit: Unit,
    /// Per tuple: one count per bucket, `+Inf`, the sum, the count.
    pub(crate) cells: Arc<[AtomicU64]>,
}

impl Histogram {
    pub(crate) fn stride(&self) -> usize {
        self.bounds.len() + 3
    }

    /// Records `v` base units (nanoseconds for [`Unit::Seconds`]) in the tuple `at`.
    pub fn observe(&self, at: &[usize], v: u64) {
        let Some(i) = self.shape.index(at) else {
            return;
        };
        let base = i * self.stride();
        // The first bucket whose bound is at least `v`; past the last one, `+Inf`.
        let bucket = self.bounds.partition_point(|b| *b < v);
        self.cells[base + bucket].fetch_add(1, Ordering::Relaxed);
        let n = self.bounds.len();
        self.cells[base + n + 1].fetch_add(v, Ordering::Relaxed);
        self.cells[base + n + 2].fetch_add(1, Ordering::Relaxed);
    }

    /// Records a duration (for a [`Unit::Seconds`] histogram).
    pub fn observe_duration(&self, at: &[usize], d: Duration) {
        self.observe(at, u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    }

    /// The observations of the tuple `at` so far.
    #[must_use]
    pub fn count(&self, at: &[usize]) -> Option<u64> {
        let i = self.shape.index(at)?;
        Some(self.cells[i * self.stride() + self.bounds.len() + 2].load(Ordering::Relaxed))
    }

    /// The per-bucket counts of the tuple `at` (not cumulative; the last is `+Inf`).
    #[must_use]
    pub fn buckets(&self, at: &[usize]) -> Option<Vec<u64>> {
        let i = self.shape.index(at)?;
        let base = i * self.stride();
        Some(
            (0..=self.bounds.len())
                .map(|b| self.cells[base + b].load(Ordering::Relaxed))
                .collect(),
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Metric {
    Counter(Counter),
    Gauge(Gauge),
    Histogram(Histogram),
}

#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub(crate) family: Family,
    pub(crate) metric: Metric,
}

#[derive(Debug, Default)]
struct Inner {
    entries: Vec<Entry>,
    series: usize,
}

/// The metric families of a process, registered at startup.
#[derive(Debug)]
pub struct Registry {
    limits: RegistryLimits,
    inner: Mutex<Inner>,
}

/// Whether `name` is a valid metric or label name (`[a-zA-Z_][a-zA-Z0-9_]*`; colons are reserved for
/// recording rules).
pub(crate) fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Why the label `name` is refused, if it is.
pub(crate) fn refused_label(name: &str) -> Option<&'static str> {
    if FORBIDDEN_LABELS.contains(&name) {
        Some("is forbidden: its values grow with tenants, users or data")
    } else if !valid_name(name) || name.starts_with("__") || name == "le" {
        Some("is not a valid label name")
    } else {
        None
    }
}

impl Registry {
    #[must_use]
    pub fn new(limits: RegistryLimits) -> Self {
        Self {
            limits,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Series registered so far.
    #[must_use]
    pub fn series(&self) -> usize {
        self.lock().series
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn entries(&self) -> Vec<Entry> {
        self.lock().entries.clone()
    }

    /// Checks `family` with `labels`, `per_tuple` series per label tuple, and adds it.
    fn register(
        &self,
        family: Family,
        labels: &'static [Label],
        per_tuple: usize,
        make: impl FnOnce(Arc<Shape>) -> Metric,
    ) -> Result<Metric, ObsError> {
        let refuse = |m: String| Err(ObsError::Registration(format!("{}: {m}", family.name)));
        if !valid_name(family.name) {
            return refuse("not a valid metric name".into());
        }
        for (i, l) in labels.iter().enumerate() {
            if let Some(why) = refused_label(l.name) {
                return refuse(format!("label {:?} {why}", l.name));
            }
            if labels[..i].iter().any(|o| o.name == l.name) {
                return refuse(format!("label {:?} is repeated", l.name));
            }
            if l.values.is_empty() || l.values.len() > self.limits.max_label_values {
                return refuse(format!(
                    "label {:?} has {} values (1 to {})",
                    l.name,
                    l.values.len(),
                    self.limits.max_label_values
                ));
            }
            // At most 256 values: the quadratic scan runs once per family at startup.
            if let Some(v) = l
                .values
                .iter()
                .enumerate()
                .find_map(|(j, v)| l.values[..j].contains(v).then_some(v))
            {
                return refuse(format!("label {:?} names the value {v:?} twice", l.name));
            }
        }
        let shape = Arc::new(Shape::new(labels));
        let series = shape.tuples.saturating_mul(per_tuple);
        let mut inner = self.lock();
        if inner.entries.iter().any(|e| e.family.name == family.name) {
            return refuse("registered twice".into());
        }
        let total = inner.series.saturating_add(series);
        if total > self.limits.max_series {
            return refuse(format!(
                "{series} series would bring the registry to {total}, above {}",
                self.limits.max_series
            ));
        }
        let metric = make(shape);
        inner.series = total;
        inner.entries.push(Entry {
            family,
            metric: metric.clone(),
        });
        Ok(metric)
    }

    /// A counter family.
    ///
    /// # Errors
    /// `ZN-V902` as the module explains.
    pub fn counter(&self, family: Family, labels: &'static [Label]) -> Result<Counter, ObsError> {
        let metric = self.register(family, labels, 1, |shape| {
            let cells = (0..shape.tuples).map(|_| AtomicU64::new(0)).collect();
            Metric::Counter(Counter { shape, cells })
        })?;
        match metric {
            Metric::Counter(c) => Ok(c),
            _ => Err(ObsError::Registration(family.name.to_owned())),
        }
    }

    /// A gauge family.
    ///
    /// # Errors
    /// `ZN-V902` as the module explains.
    pub fn gauge(&self, family: Family, labels: &'static [Label]) -> Result<Gauge, ObsError> {
        let metric = self.register(family, labels, 1, |shape| {
            let cells = (0..shape.tuples).map(|_| AtomicI64::new(0)).collect();
            Metric::Gauge(Gauge { shape, cells })
        })?;
        match metric {
            Metric::Gauge(g) => Ok(g),
            _ => Err(ObsError::Registration(family.name.to_owned())),
        }
    }

    /// A histogram family with the upper bounds `bounds` (in seconds for [`Unit::Seconds`]).
    ///
    /// # Errors
    /// `ZN-V902` as the module explains, and for bounds that are empty, not finite and positive, or
    /// not strictly increasing in base units.
    pub fn histogram(
        &self,
        family: Family,
        labels: &'static [Label],
        bounds: &'static [f64],
        unit: Unit,
    ) -> Result<Histogram, ObsError> {
        let base = base_bounds(bounds, unit).ok_or_else(|| {
            ObsError::Registration(format!(
                "{}: bucket bounds must be finite, positive and strictly increasing",
                family.name
            ))
        })?;
        let n = base.len();
        let le_text: Arc<[Box<str>]> = bounds
            .iter()
            .map(|b| {
                let mut text = String::new();
                crate::text::float(&mut text, *b);
                text.into_boxed_str()
            })
            .collect();
        let metric = self.register(family, labels, n + 3, move |shape| {
            let cells = (0..shape.tuples * (n + 3))
                .map(|_| AtomicU64::new(0))
                .collect();
            Metric::Histogram(Histogram {
                shape,
                bounds: base.into(),
                le: bounds,
                le_text,
                unit,
                cells,
            })
        })?;
        match metric {
            Metric::Histogram(h) => Ok(h),
            _ => Err(ObsError::Registration(family.name.to_owned())),
        }
    }
}

/// The bounds in base units: nanoseconds for seconds, whole numbers for counts.
fn base_bounds(bounds: &[f64], unit: Unit) -> Option<Vec<u64>> {
    let scale = match unit {
        Unit::Seconds => 1e9,
        Unit::Count => 1.0,
    };
    let mut out: Vec<u64> = Vec::with_capacity(bounds.len());
    for b in bounds {
        let v = (b * scale).round();
        // Below 2^63 in base units: about 292 years of nanoseconds.
        if !(v.is_finite() && v > 0.0 && v < 9.2e18) {
            return None;
        }
        // In range by the check above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let v = v as u64;
        if out.last().is_some_and(|l| *l >= v) {
            return None;
        }
        out.push(v);
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAMILY: Family = Family {
        name: "zn_test_total",
        help: "a test",
    };
    const ROUTE: Label = Label {
        name: "route",
        values: &["a", "b", "c"],
    };
    const CLASS: Label = Label {
        name: "class",
        values: &["2xx", "5xx"],
    };

    fn named(name: &'static str) -> Family {
        Family { name, help: "x" }
    }

    #[test]
    fn a_counter_indexes_its_tuples() -> Result<(), ObsError> {
        let r = Registry::new(RegistryLimits::default());
        let c = r.counter(FAMILY, &[ROUTE, CLASS])?;
        c.add(&[2, 1], 3);
        c.add(&[0, 0], 1);
        c.add(&[3, 0], 9);
        c.add(&[0], 9);
        assert_eq!(c.get(&[2, 1]), Some(3));
        assert_eq!(c.get(&[0, 0]), Some(1));
        assert_eq!(c.get(&[2, 0]), Some(0));
        assert_eq!(c.get(&[3, 0]), None);
        assert_eq!(r.series(), 6);
        let tuple: Vec<_> = c.shape.tuple(5).collect();
        assert_eq!(tuple, [("route", "c"), ("class", "5xx")]);
        let g = r.gauge(named("zn_test_gauge"), &[])?;
        g.add(&[], 2);
        g.add(&[], -3);
        assert_eq!(g.get(&[]), Some(-1));
        g.set(&[], 7);
        assert_eq!(g.get(&[]), Some(7));
        g.set(&[1], 7);
        Ok(())
    }

    #[test]
    fn histogram_buckets_include_their_upper_edge() -> Result<(), ObsError> {
        const B: &[f64] = &[0.001, 0.01, 1.0];
        let r = Registry::new(RegistryLimits::default());
        let h = r.histogram(named("zn_test_seconds"), &[], B, Unit::Seconds)?;
        for d in [
            Duration::from_millis(1),
            Duration::from_micros(1001),
            Duration::from_millis(10),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::ZERO,
        ] {
            h.observe_duration(&[], d);
        }
        assert_eq!(h.buckets(&[]), Some(vec![2, 2, 1, 1]));
        assert_eq!(h.count(&[]), Some(6));
        assert_eq!(r.series(), 6);
        let c = r.histogram(
            named("zn_test_statements"),
            &[ROUTE],
            &[1.0, 2.0],
            Unit::Count,
        )?;
        c.observe(&[1], 2);
        c.observe(&[1], 3);
        c.observe(&[5], 3);
        assert_eq!(c.buckets(&[1]), Some(vec![0, 1, 1]));
        assert_eq!(c.count(&[0]), Some(0));
        assert_eq!(c.count(&[9]), None);
        Ok(())
    }

    #[test]
    fn bad_bounds_are_refused() {
        let r = Registry::new(RegistryLimits::default());
        for b in [
            &[][..],
            &[1.0, 1.0][..],
            &[2.0, 1.0][..],
            &[0.0][..],
            &[-1.0][..],
            &[f64::NAN][..],
            &[f64::INFINITY][..],
        ] {
            let leaked: &'static [f64] = Box::leak(b.to_vec().into_boxed_slice());
            let e = r.histogram(named("zn_test_bad"), &[], leaked, Unit::Count);
            assert_eq!(e.err().map(|e| e.code()), Some("ZN-V902"), "{b:?}");
        }
        // 0.5 ns rounds to 1 ns and 0.4 ns to 0: not increasing in base units.
        let e = r.histogram(named("zn_test_bad"), &[], &[1e-9, 1.4e-9], Unit::Seconds);
        assert!(e.is_err());
    }

    #[test]
    fn forbidden_and_malformed_labels_are_refused() {
        let r = Registry::new(RegistryLimits::default());
        for name in FORBIDDEN_LABELS
            .iter()
            .copied()
            .chain(["le", "__x", "1a", "a-b", ""])
        {
            let labels: &'static [Label] = Box::leak(Box::new([Label {
                name,
                values: &["v"],
            }]));
            let e = r.counter(FAMILY, labels);
            assert_eq!(e.err().map(|e| e.code()), Some("ZN-V902"), "{name}");
        }
        assert!(r.counter(named("zn bad"), &[]).is_err());
        assert!(r.counter(named(""), &[]).is_err());
        assert!(r.counter(FAMILY, &[ROUTE, ROUTE]).is_err());
        let twice = r.counter(
            FAMILY,
            &[Label {
                name: "kind",
                values: &["a", "b", "a"],
            }],
        );
        assert!(
            twice
                .as_ref()
                .err()
                .is_some_and(|e| e.to_string().contains("names the value \"a\" twice")),
            "{twice:?}"
        );
        assert!(
            r.counter(
                FAMILY,
                &[Label {
                    name: "empty",
                    values: &[]
                }]
            )
            .is_err()
        );
        assert!(r.counter(FAMILY, &[]).is_ok());
        assert!(r.counter(FAMILY, &[]).is_err(), "a duplicate family");
    }

    #[test]
    fn label_values_stop_at_their_limit() {
        let values: Vec<&'static str> = (0..=MAX_LABEL_VALUES)
            .map(|i| &*Box::leak(format!("v{i}").into_boxed_str()))
            .collect();
        let values: &'static [&'static str] = Box::leak(values.into_boxed_slice());
        let r = Registry::new(RegistryLimits::default());
        let at = Label {
            name: "kind",
            values: &values[..MAX_LABEL_VALUES],
        };
        let over = Label {
            name: "kind",
            values,
        };
        let at: &'static [Label] = Box::leak(Box::new([at]));
        let over: &'static [Label] = Box::leak(Box::new([over]));
        assert!(r.counter(named("zn_at"), at).is_ok());
        let e = r.counter(named("zn_over"), over);
        assert_eq!(e.err().map(|e| e.code()), Some("ZN-V902"));
    }

    #[test]
    fn series_stop_at_their_limit() {
        let r = Registry::new(RegistryLimits {
            max_series: 10,
            max_label_values: MAX_LABEL_VALUES,
        });
        // 3 x 2 = 6, then a histogram tuple of 1 bound is 4 series: exactly 10.
        assert!(r.counter(FAMILY, &[ROUTE, CLASS]).is_ok());
        assert!(r.histogram(named("zn_h"), &[], &[1.0], Unit::Count).is_ok());
        assert_eq!(r.series(), 10);
        let e = r.gauge(named("zn_one_more"), &[]);
        assert_eq!(e.err().map(|e| e.code()), Some("ZN-V902"));
        assert_eq!(r.series(), 10, "a refused family adds nothing");
        assert_eq!(MAX_SERIES, RegistryLimits::default().max_series);
    }
}
