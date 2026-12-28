//! Counting what one unit of work sends to Postgres: statements, protocol syncs, prepares and round
//! trips (CLAUDE.md rule 17: round trips are a budget, and a test counts them).
//!
//! Every request this crate sends to a server passes through [`send`]: a query or command with its
//! Sync, a simple-protocol batch (`BEGIN; SELECT set_config(...)` counts two statements, one sync),
//! a prepare (one sync, no statement). Round trips are waves: a request sent while another one of the
//! same unit is still in flight rides the same wave (the client pipelines them), so three reads
//! awaited together with `try_join!` are three statements, three syncs and one round trip.
//!
//! A wave's requests ([`hold`], MR-5) are sent without waiting for each other, so they are one round
//! trip even when the first one's answer is read before the next is queued: the wave itself is in
//! flight from before its first request until its last answer is read, so its requests always ride
//! it. Counting by the requests alone could see two round trips where nothing waited, when the client
//! task was preempted between two requests of one wave while the server answered the first.
//!
//! The same choke point feeds the observability context (`zn_obs::db::sent`, and
//! `zn_obs::db::hold` for a wave, by the same rule), always on: the production numbers per request
//! and per channel (docs/decisions.md section 8 "Observability").
//!
//! The counter exists only with the `meter` feature, which only `zn-testkit` (a dev-dependency)
//! enables: a release build compiles [`send`] to nothing. [`measure`] scopes a future: everything it
//! awaits on its own task is counted; work it spawns onto other tasks is not.
//!
//! With the same feature, [`capture`] returns the rendered statements a future sent, with their
//! parameters, so a plan test EXPLAINs the statements as built, never a copy (#897).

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

    /// A wave opens: a round trip unless something is in flight already, and in flight itself
    /// (no statement, no sync) until [`end`].
    pub(super) fn hold() -> bool {
        METER
            .try_with(|m| {
                if m.in_flight.get() == 0 {
                    let mut c = m.counts.get();
                    c.round_trips += 1;
                    m.counts.set(c);
                }
                m.in_flight.set(m.in_flight.get() + 1);
            })
            .is_ok()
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

/// One wave in flight ([`hold`]); dropping it ends the wave.
pub(crate) struct Held {
    #[cfg(feature = "meter")]
    counted: bool,
    /// The same wave in the observability context (always on), so the per-request and per-channel
    /// round trips count a wave as the meter does.
    _observed: zn_obs::db::InFlight,
}

impl Drop for Held {
    fn drop(&mut self) {
        #[cfg(feature = "meter")]
        if self.counted {
            on::end();
        }
    }
}

/// Opens a wave: one round trip (none when it joins requests already in flight), in flight until the
/// guard drops, so every request started meanwhile rides it however soon the first of them is
/// answered. Hold it from before the wave's first request until its last answer is read; only for
/// requests sent without waiting for each other's answers (`db/wave.rs`). A wave of another job in
/// the same measured task is its own guard: it never hides that one's wait.
#[must_use]
pub(crate) fn hold() -> Held {
    Held {
        #[cfg(feature = "meter")]
        counted: on::hold(),
        _observed: zn_obs::db::hold(),
    }
}

// ── The statements a unit of work sent, as sent (#897) ──

/// Records `st` as sent, for [`capture`]: every rendered statement passes here on its way to the
/// client (`db::run_raw`, `db::execute`, `db::stream_raw`, a wave's statement). Nothing without the
/// `meter` feature.
pub(crate) fn record(st: &crate::query::Statement) {
    #[cfg(feature = "meter")]
    seen::record(st);
    #[cfg(not(feature = "meter"))]
    let _ = st;
}

#[cfg(feature = "meter")]
mod seen {
    use std::cell::RefCell;
    use std::future::Future;

    use crate::query::Statement;

    tokio::task_local! {
        static SEEN: RefCell<Vec<Statement>>;
    }

    /// Runs `f` and returns every rendered statement it sent on its own task, in order, with its
    /// parameters: the text a test EXPLAINs is the text the code sends (rules 8 and 17, #897).
    /// Simple-protocol batches (`BEGIN` with its settings, the end) carry no rendered statement and
    /// are not in the list.
    pub async fn capture<F: Future>(f: F) -> (F::Output, Vec<Statement>) {
        SEEN.scope(RefCell::new(Vec::new()), async move {
            let out = f.await;
            (out, SEEN.with(RefCell::take))
        })
        .await
    }

    pub(super) fn record(st: &Statement) {
        // Outside a capture there is nothing to record.
        let _ = SEEN.try_with(|s| s.borrow_mut().push(st.clone()));
    }
}

#[cfg(feature = "meter")]
pub use seen::capture;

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
    async fn a_wave_is_one_round_trip_even_when_its_first_request_is_answered_first() {
        let ((), c) = measure(async {
            {
                let _wave = hold();
                // Answered before the next one is queued: still the same wave.
                drop(send(2));
                drop(send(1));
            }
            // After the wave: a request alone is a round trip of its own.
            drop(send(1));
            // A wave that starts while a request is in flight joins it.
            let open = send(1);
            {
                let _wave = hold();
                drop(send(1));
            }
            drop(open);
            // Nested waves count once.
            let outer = hold();
            {
                let _inner = hold();
                drop(send(1));
            }
            drop(send(1));
            drop(outer);
            // Waves one after another each wait on their own.
            let first = hold();
            drop(send(1));
            drop(first);
            let second = hold();
            drop(send(1));
            drop(second);
        })
        .await;
        assert_eq!(
            c,
            Counts {
                statements: 10,
                syncs: 9,
                prepares: 0,
                round_trips: 6,
            }
        );
        // Outside a measure a wave is nothing.
        drop(hold());
    }

    #[tokio::test]
    async fn outside_a_measure_nothing_counts() {
        let early = send(1);
        let ((), c) = measure(async { drop(send(1)) }).await;
        drop(early);
        assert_eq!((c.statements, c.round_trips), (1, 1));
    }
}
