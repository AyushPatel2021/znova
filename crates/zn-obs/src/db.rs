//! The database hook: zn-sql calls [`sent`] at the one choke point every request to Postgres passes
//! (the same place as `zn_sql::meter`), and holds the guard until the answer is in. Inside a scope it
//! counts into the unit of work's [`Stats`](crate::Stats); always it moves the process-wide counters
//! per channel ([`counts`]), with work outside any scope under `other`.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::context::{CTX, Channel};

const CHANNELS: usize = Channel::LABELS.len();

static STATEMENTS: [AtomicU64; CHANNELS] = [const { AtomicU64::new(0) }; CHANNELS];
static ROUND_TRIPS: [AtomicU64; CHANNELS] = [const { AtomicU64::new(0) }; CHANNELS];

/// One request in flight; dropping it ends it, also when its future is cancelled.
#[derive(Debug)]
#[must_use]
pub struct InFlight {
    scoped: bool,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if self.scoped {
            // Outside the scope (a future dropped after it ended) there is nothing to end.
            let _ = CTX.try_with(crate::context::Ctx::end_send);
        }
    }
}

/// Records a request of `statements` statements ending with one sync (`prepare`: a prepare, no
/// statement run).
pub fn sent(statements: u32, prepare: bool) -> InFlight {
    let scoped = CTX.try_with(|c| c.start_send(statements, prepare)).ok();
    let (index, opens) = match scoped {
        Some((channel, opens)) => (channel.index(), opens),
        // Outside a scope there are no waves to join: every request is its own round trip.
        None => (Channel::OTHER, true),
    };
    STATEMENTS[index].fetch_add(u64::from(statements), Ordering::Relaxed);
    if opens {
        ROUND_TRIPS[index].fetch_add(1, Ordering::Relaxed);
    }
    InFlight {
        scoped: scoped.is_some(),
    }
}

/// Opens a wave (MR-5): the requests `zn_sql` sends together without waiting for each other's
/// answers, held from before the first until the last answer is read. Inside a scope the wave is one
/// round trip (none when it joins requests already in flight) however soon its first answer is read,
/// the same rule as `zn_sql::meter::hold`; its requests count their statements and syncs through
/// [`sent`]. Outside a scope it counts nothing (each request there is its own round trip).
pub fn hold() -> InFlight {
    let scoped = CTX.try_with(crate::context::Ctx::start_hold).ok();
    if let Some((channel, true)) = scoped {
        ROUND_TRIPS[channel.index()].fetch_add(1, Ordering::Relaxed);
    }
    InFlight {
        scoped: scoped.is_some(),
    }
}

/// The process-wide totals per channel, in [`Channel::LABELS`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub statements: [u64; CHANNELS],
    pub round_trips: [u64; CHANNELS],
}

/// The process-wide totals since start.
#[must_use]
pub fn counts() -> Counts {
    Counts {
        statements: std::array::from_fn(|i| STATEMENTS[i].load(Ordering::Relaxed)),
        round_trips: std::array::from_fn(|i| ROUND_TRIPS[i].load(Ordering::Relaxed)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Begin, scope};

    #[tokio::test]
    async fn waves_count_round_trips_and_time() {
        let before = counts();
        let ((), done) = scope(Begin::new(Channel::Local), async {
            drop(sent(1, false));
            let a = sent(2, false);
            let b = sent(1, false);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            drop((a, b));
            drop(sent(0, true));
        })
        .await;
        let s = done.stats;
        assert_eq!(
            (s.statements, s.syncs, s.prepares, s.round_trips),
            (4, 4, 1, 3)
        );
        assert!(s.slowest_wave >= std::time::Duration::from_millis(5));
        assert!(s.db >= s.slowest_wave);
        let after = counts();
        let local = Channel::Local.index();
        // Other tests run in parallel: the local channel is only used here.
        assert_eq!(after.statements[local] - before.statements[local], 4);
        assert_eq!(after.round_trips[local] - before.round_trips[local], 3);
    }

    #[tokio::test]
    async fn outside_a_scope_the_process_counters_still_move() {
        let before = counts();
        drop(sent(3, false));
        let after = counts();
        assert!(after.statements[Channel::OTHER] >= before.statements[Channel::OTHER] + 3);
        assert!(after.round_trips[Channel::OTHER] > before.round_trips[Channel::OTHER]);
    }

    #[tokio::test]
    async fn a_wave_is_one_round_trip_even_when_its_first_request_is_answered_first() {
        let before = counts();
        let ((), done) = scope(Begin::new(Channel::Schedule), async {
            {
                let _wave = hold();
                // Answered before the next one is queued: still the same wave.
                drop(sent(2, false));
                drop(sent(1, false));
            }
            // After the wave: a request alone is a round trip of its own.
            drop(sent(1, false));
            // A wave that starts while a request is in flight joins it.
            let open = sent(1, false);
            {
                let _wave = hold();
                drop(sent(1, false));
            }
            drop(open);
            // Waves one after another each wait on their own.
            let first = hold();
            drop(sent(1, false));
            drop(first);
            let second = hold();
            drop(sent(1, false));
            drop(second);
        })
        .await;
        let s = done.stats;
        assert_eq!(
            (s.statements, s.syncs, s.prepares, s.round_trips),
            (8, 7, 0, 5)
        );
        let after = counts();
        let at = Channel::Schedule.index();
        // Other tests run in parallel: the schedule channel is only used here.
        assert_eq!(after.statements[at] - before.statements[at], 8);
        assert_eq!(after.round_trips[at] - before.round_trips[at], 5);
        // Outside a scope a wave counts nothing; its requests count as before.
        let other = counts().round_trips[Channel::OTHER];
        drop(hold());
        assert!(counts().round_trips[Channel::OTHER] >= other);
    }

    #[tokio::test]
    async fn a_guard_dropped_after_its_scope_is_harmless() {
        let (held, done) = scope(Begin::new(Channel::Boot), async { sent(1, false) }).await;
        drop(held);
        assert_eq!(done.stats.statements, 1);
    }
}
