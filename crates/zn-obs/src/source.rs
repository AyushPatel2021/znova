//! Values read at scrape time from the `stats()` of pools, caches and fair shares, so they cost nothing
//! per request. A [`Source`] writes gauges and counters into a [`Collect`]; label names and values are
//! `&'static str` (closed sets), checked like registered families: a sample with a forbidden or
//! malformed name is dropped and counted in `zn_obs_samples_refused_total`.

use crate::registry::{Family, Registry, refused_label, valid_name};

/// Something read at scrape time.
pub trait Source: Send + Sync {
    fn collect(&self, out: &mut Collect<'_>);

    /// A registry of the source's own, rendered beside the process registry: families recorded on
    /// a hot path whose label values are fixed when the source starts (a job worker's kinds), so
    /// they need not exist before it does. A family another registry already names is refused and
    /// counted in `zn_obs_samples_refused_total`.
    fn registry(&self) -> Option<&Registry> {
        None
    }
}

/// The kind of a collected sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Counter,
    Gauge,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Gauge => "gauge",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Sample {
    pub(crate) family: Family,
    pub(crate) kind: Kind,
    pub(crate) labels: Vec<(&'static str, &'static str)>,
    pub(crate) value: f64,
}

/// Where a [`Source`] writes its samples.
#[derive(Debug)]
pub struct Collect<'a> {
    pub(crate) samples: &'a mut Vec<Sample>,
    pub(crate) refused: &'a mut u64,
}

impl Collect<'_> {
    /// A gauge sample.
    pub fn gauge(&mut self, family: Family, labels: &[(&'static str, &'static str)], value: f64) {
        self.push(family, Kind::Gauge, labels, value);
    }

    /// A counter sample (a total since start).
    pub fn counter(&mut self, family: Family, labels: &[(&'static str, &'static str)], value: f64) {
        self.push(family, Kind::Counter, labels, value);
    }

    fn push(
        &mut self,
        family: Family,
        kind: Kind,
        labels: &[(&'static str, &'static str)],
        value: f64,
    ) {
        let bad_label = labels.iter().enumerate().any(|(i, (n, _))| {
            refused_label(n).is_some() || labels[..i].iter().any(|(o, _)| o == n)
        });
        if !valid_name(family.name) || bad_label {
            *self.refused += 1;
            return;
        }
        self.samples.push(Sample {
            family,
            kind,
            labels: labels.to_vec(),
            value,
        });
    }
}
