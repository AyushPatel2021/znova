//! Counting what one unit of work sends to Postgres: statements, protocol syncs, prepares and round
//! trips (CLAUDE.md rule 17: round trips are a budget, and a test counts them).
//!
//! Every request this crate sends to a server passes through [`send`]: a query or command with its
//! Sync, a simple-protocol batch (`BEGIN; SELECT set_config(...)` counts two statements, one sync),
//! a prepare (one sync, no statement). Round trips are waves: a request sent while another one of the
//! same unit is still in flight rides the same wave (the client pipelines them), so three reads
//! awaited together with `try_join!` are three statements, three syncs and one round trip.
//!
//! The same choke point feeds the observability context (`zn_obs::db::sent`), always on: the
//! production numbers per request and per channel (docs/decisions.md section 8 "Observability").
//!
//! The counter exists only with the `meter` feature, which only `zn-testkit` (a dev-dependency)
//! enables: a release build compiles [`send`] to nothing. [`measure`] scopes a future: everything it
//! awaits on its own task is counted; work it spawns onto other tasks is not.

/// What a unit of work sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// SQL statements the server ran.
    pub statements: u32,
    /// Requests that each waited for the server's ready answer (a Sync or a simple query).
    pub syncs: u32,
    /// Statements prepared (named, one sync each, counted in `syncs` too).
    pub prepares: u32,
    /// Waits for the database: requests sent while nothing else of the unit was in flight.
    pub round_trips: u32,
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} statements, {} syncs, {} prepares, {} round trips",
            self.statements, self.syncs, self.prepares, self.round_trips
        )
    }
}

#[cfg(feature = "meter")]
mod on {
    use std::cell::Cell;
    use std::future::Future;

    use super::Counts;

    #[derive(Default)]
    pub(super) struct Meter {
        counts: Cell<Counts>,
        in_flight: Cell<u32>,
    }

    tokio::task_local! {
        pub(super) static METER: Meter;
    }

    /// Runs `f` and returns what it sent.
    pub async fn measure<F: Future>(f: F) -> (F::Output, Counts) {
        METER
            .scope(Meter::default(), async move {
                let out = f.await;
                (out, METER.with(|m| m.counts.get()))
            })
            .await
    }

    pub(super) fn start(statements: u32, prepare: bool) -> bool {
        METER
            .try_with(|m| {
                let mut c = m.counts.get();
                if m.in_flight.get() == 0 {
                    c.round_trips += 1;
                }
                c.statements += statements;
                c.syncs += 1;
                c.prepares += u32::from(prepare);
                m.counts.set(c);
                m.in_flight.set(m.in_flight.get() + 1);
            })
            .is_ok()
    }

    pub(super) fn end() {
        // Outside the measured task (a future dropped after its scope ended) there is nothing to end.
        let _ = METER.try_with(|m| m.in_flight.set(m.in_flight.get().saturating_sub(1)));
    }
}

#[cfg(feature = "meter")]
pub use on::measure;

/// One request in flight; dropping it ends it, also when its future is cancelled.
pub(crate) struct Sent {
    #[cfg(feature = "meter")]
    counted: bool,
    /// The same request in the observability context (always on, outside tests too).
    _observed: zn_obs::db::InFlight,
}

impl Drop for Sent {
    fn drop(&mut self) {
        #[cfg(feature = "meter")]
        if self.counted {
            on::end();
        }
    }
}

/// Records a request of `statements` statements that ends with one sync; hold the guard until the
/// answer is in.
#[must_use]
pub(crate) fn send(statements: u32) -> Sent {
    Sent {
        #[cfg(feature = "meter")]
        counted: on::start(statements, false),
        _observed: zn_obs::db::sent(statements, false),
    }
}

/// Records a prepare (one sync, no statement run); hold the guard until the answer is in.
#[must_use]
pub(crate) fn prepare() -> Sent {
    Sent {
        #[cfg(feature = "meter")]
        counted: on::start(0, true),
        _observed: zn_obs::db::sent(0, true),
    }
}

#[cfg(all(test, feature = "meter"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waves_count_round_trips() {
        let ((), c) = measure(async {
            drop(send(1));
            let a = send(2);
            let b = send(1);
            drop((a, b));
            drop(prepare());
        })
        .await;
        assert_eq!(
            c,
            Counts {
                statements: 4,
                syncs: 4,
                prepares: 1,
                round_trips: 3,
            }
        );
        assert_eq!(
            c.to_string(),
            "4 statements, 4 syncs, 1 prepares, 3 round trips"
        );
    }

    #[tokio::test]
    async fn outside_a_measure_nothing_counts() {
        let early = send(1);
        let ((), c) = measure(async { drop(send(1)) }).await;
        drop(early);
        assert_eq!((c.statements, c.round_trips), (1, 1));
    }
}
