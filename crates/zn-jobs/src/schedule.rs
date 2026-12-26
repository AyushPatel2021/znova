//! Schedules and the tick that turns their firings into jobs (docs/decisions.md 2.3).
//!
//! One tick runs per tenant at a time, under the tenant's advisory lock: a missing state gets the next
//! firing after now (a new schedule never fires for the past), a due one enqueues its job with a key
//! per firing and moves on to the next firing after now (missed firings fire once), a due one whose
//! kind still has a job waiting or running skips the firing, and a changed cron is recomputed.
//!
//! Firings are spread (audit 3 X2): the worker's tick ([`tick_spread`]) moves each tenant's firing of a
//! schedule a fixed [`offset`] past the cron time, at most a sixth of the cron's interval and at most
//! the worker's spread setting, so `zn:sweep` at minute 17 does not make every tenant due in the same
//! second. The offset depends only on the tenant and the schedule's name: the same tenant fires at the
//! same moment every time.

use std::time::Duration;

use zn_engine::cron::Cron;
use zn_sql::query::TenantId;
use zn_sql::queue;
use zn_sql::{Db, End, Item, Opening, TxId, Wave};

use crate::error::JobsError;
use crate::handler::Handlers;
use crate::job::{NewJob, queue_rows};
use crate::worker::Admit;

/// Something that fires on a timetable: a module schedule (`sales:expire_quotations`) or a framework
/// one (`zn:sweep`).
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    /// The key of its state and of its jobs' idempotency keys.
    pub name: String,
    /// The cron as written; a changed text recomputes the next firing.
    pub cron_text: String,
    pub cron: Cron,
    /// The job each firing enqueues (its idempotency key is set per firing).
    pub job: NewJob,
}

/// What one tick did for a tenant.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ticked {
    /// The tick lock was free and the tick ran.
    pub ran: bool,
    /// Ids of the jobs it enqueued.
    pub enqueued: Vec<i64>,
    /// Schedules whose firing was due but skipped: a job of their kind was still waiting or
    /// running (a firing never piles up behind a slow run).
    pub skipped: Vec<String>,
}

/// The idempotency key of `schedule`'s firing at `at` (epoch seconds).
#[must_use]
pub fn firing_key(schedule: &str, at: i64) -> String {
    format!("schedule:{schedule}:{}", at.div_euclid(60))
}

/// Runs the tick of `tenant` over `schedules`, unless another transaction holds its lock; firings at
/// their exact cron times (no spread).
///
/// # Errors
/// `ZN-J701`; nothing of the tick is kept.
pub async fn tick(db: &Db, tenant: TenantId, schedules: &[Schedule]) -> Result<Ticked, JobsError> {
    tick_spread(
        db,
        tenant,
        schedules,
        Duration::ZERO,
        Admit::All,
        &Handlers::new(),
    )
    .await
}

/// The most a firing is spread: a day (`ZN-J719` above it).
pub const MAX_SPREAD: Duration = Duration::from_hours(24);

/// A firing is spread over at most this part of its cron's interval, so it always comes before the
/// next one.
const SPREAD_PART: i64 = 6;

/// After a failed tick, the tenant's due schedules wait this long before the next try, so no row
/// stays overdue in the cross-tenant listing's window (docs/decisions.md 2.3, 7.1).
pub const TICK_RETRY: Duration = Duration::from_secs(60);

/// The longest a tick (and its deferral) waits for a lock, set in its `BEGIN`: well below a visit's
/// bound (10 s by default), so a held schedule row makes the tick fail with `55P03` and its
/// deferral run, instead of the visit running out with the tick's transaction dropped.
pub const TICK_LOCK_WAIT: Duration = Duration::from_secs(2);

/// The opening of a tick's transactions: [`TICK_LOCK_WAIT`] for every lock. A tick checks no
/// record (the jobs it adds check theirs when they run), so it takes its transaction id at its first
/// write and a tick with nothing due uses none (docs/decisions.md 2.2 "Deletes too big for one
/// request").
const TICK_OPENING: Opening = Opening {
    statement: None,
    lock: Some(TICK_LOCK_WAIT),
    id: TxId::OnWrite,
};

/// The due schedule states of schedules this worker does not run (a newer release's, during a
/// rolling deploy) move this far ahead each tick, so they never stay overdue; a worker that runs
/// them fires them on their next tick after that.
pub const UNKNOWN_RETRY: Duration = Duration::from_secs(600);

/// When a schedule whose cron never fires again (`zn check` refuses such a cron, `ZN-E189`; a cron
/// that stops within its horizon) waits: 9999-12-31, past any due listing, until its cron changes.
pub const PARKED_AT: i64 = 253_402_300_799;

/// The tenant's firing of `schedule` is this many seconds after the cron time, below `spread`
/// seconds. A Weyl sequence over the tenant id (multiplied by 2^64 over the golden ratio), shifted
/// by a hash of the schedule's name: consecutive tenant ids land evenly over the spread (at most two
/// above the even share in any second), and the result never changes between runs or releases.
#[must_use]
pub fn offset(tenant: TenantId, schedule: &str, spread: u64) -> i64 {
    // FNV-1a over the name: stable, unlike the standard library's hasher.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in schedule.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let point = u64::from_ne_bytes(tenant.0.to_ne_bytes())
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(h);
    let scaled = (u128::from(point) * u128::from(spread)) >> 64;
    i64::try_from(scaled).unwrap_or(0)
}

/// When `schedule` fires next for `tenant` after `now`: its next cron time plus the tenant's offset
/// within the spread (a sixth of the interval to the firing after it, at most `spread_max`).
fn next_firing(
    schedule: &Schedule,
    tenant: TenantId,
    now: i64,
    spread_max: Duration,
) -> Option<i64> {
    let at = schedule.cron.next_after(now)?;
    let interval = schedule.cron.next_after(at).map_or(0, |after| after - at);
    let max = i64::try_from(spread_max.as_secs()).unwrap_or(i64::MAX);
    let spread = u64::try_from((interval / SPREAD_PART).min(max)).unwrap_or(0);
    Some(at + offset(tenant, &schedule.name, spread))
}

/// [`tick`] with each firing spread by at most `spread_max` (see [`offset`]). Two round trips
/// (#664): the tick lock and the states with the `BEGIN`, then with the `COMMIT` the firings in one
/// statement (their kinds checked for pending jobs in the same statement, one probe per kind), the
/// new states in one and the deferral of unknown schedules: a tick sends the same statements for one
/// schedule as for fifty. A schedule `admit` does not let run by its kind's registration in
/// `handlers` (a module or tenant-work schedule of a suspended or held tenant) never enqueues: its state moves
/// to the next firing, so the tenant leaves the due listing, and is marked `missed`. When the tenant
/// is admitted again ([`queue::wake_missed`] on a hold's release, or its next firing) the schedule
/// fires once, however many firings it missed, and the mark is cleared.
///
/// # Errors
/// `ZN-J719` for a `spread_max` above [`MAX_SPREAD`] (no statement sent); `ZN-J701`; nothing of the
/// tick is kept.
pub async fn tick_spread(
    db: &Db,
    tenant: TenantId,
    schedules: &[Schedule],
    spread_max: Duration,
    admit: Admit,
    handlers: &Handlers,
) -> Result<Ticked, JobsError> {
    if spread_max > MAX_SPREAD {
        return Err(JobsError::Spread(spread_max));
    }
    // Two round trips (#664): the lock and the states with the `BEGIN`, then everything the tick
    // writes with the `COMMIT`.
    let mut opening = Wave::new();
    let lock = opening.push(Item::Fixed(queue::tick_item(tenant)));
    let read = opening.push(Item::Fixed(queue::schedules_item(tenant)));
    let (tx, answers) = db
        .open(tenant, TICK_OPENING, opening)
        .await
        .map_err(|e| e.error)?;
    let Some(now) = queue::tick_of(answers.get(lock))? else {
        tx.rollback().await?;
        return Ok(Ticked::default());
    };
    let states = queue::schedules_of(answers.get(read))?;
    // Per schedule: the firing due now, if any (`None` when new or its cron changed: start from now),
    // and whether it had missed one.
    let mut plan: Vec<(&Schedule, Option<i64>, bool)> = Vec::new();
    for s in schedules {
        let state = states.iter().find(|st| st.name == s.name);
        match state {
            Some(st) if st.cron == s.cron_text && st.next_at > now => {}
            Some(st) if st.cron == s.cron_text => plan.push((s, Some(st.next_at), st.missed)),
            _ => plan.push((s, None, state.is_some_and(|st| st.missed))),
        }
    }
    // The firings (their kinds checked for pending jobs in the same statement) and the new states
    // are each written in one statement, whatever the number of schedules (rule 17).
    let mut firings = Vec::new();
    let mut next_states = Vec::with_capacity(plan.len());
    // Per due schedule in order: its name, and the kind it fires (`None`: not admitted, skipped).
    let mut due_order: Vec<(&str, Option<&str>)> = Vec::new();
    for (s, due, had_missed) in plan {
        let admitted = admit.kind(&s.job.kind, handlers);
        // A due firing clears the mark when it may run and sets it when it may not; a state only
        // recomputed keeps it.
        let missed = if due.is_some() { !admitted } else { had_missed };
        if let Some(at) = due {
            if admitted {
                firings.push(s.job.clone().key(firing_key(&s.name, at)));
                due_order.push((&s.name, Some(&s.job.kind)));
            } else {
                tracing::debug!(schedule = %s.name, "not admitted for this tenant; the firing runs once on admission");
                due_order.push((&s.name, None));
            }
        }
        // A cron with no next firing is parked rather than left due (it would stay overdue).
        next_states.push(queue::ScheduleState {
            name: s.name.clone(),
            cron: s.cron_text.clone(),
            next_at: next_firing(s, tenant, now, spread_max).unwrap_or(PARKED_AT),
            missed,
        });
    }
    let rows = match queue_rows(&firings) {
        Ok(rows) => rows,
        Err(e) => {
            // Nothing was sent; the tick's lock goes with its transaction.
            tx.rollback().await?;
            return Err(e);
        }
    };
    let mut closing = Wave::new();
    let fired = queue::firings_item(tenant, &rows).map(|item| closing.push(Item::Fixed(item)));
    if let Some(item) = queue::set_schedules_item(tenant, &next_states) {
        closing.push(Item::Fixed(item));
    }
    // States of schedules this worker does not run never stay overdue either.
    let known: Vec<String> = schedules.iter().map(|s| s.name.clone()).collect();
    let unknown = states
        .iter()
        .any(|st| st.next_at <= now && !known.contains(&st.name));
    if unknown {
        closing.push(Item::Fixed(queue::defer_unknown_item(
            tenant,
            &known,
            secs(UNKNOWN_RETRY),
        )));
    }
    let answers = tx.finish(closing, End::Commit).await.map_err(|e| e.error)?;
    let fired = match fired {
        Some(at) => queue::firings_of(answers.get(at))?,
        None => queue::Firings::default(),
    };
    let skipped = due_order
        .into_iter()
        .filter(|(name, kind)| match kind {
            None => true,
            Some(kind) if fired.busy.iter().any(|b| b == kind) => {
                tracing::info!(schedule = %name, "a job of this schedule is still pending; skipping the firing");
                true
            }
            Some(_) => false,
        })
        .map(|(name, _)| name.to_owned())
        .collect();
    Ok(Ticked {
        ran: true,
        enqueued: fired.enqueued,
        skipped,
    })
}

fn secs(d: Duration) -> u32 {
    u32::try_from(d.as_secs()).unwrap_or(u32::MAX)
}

/// [`tick_spread`], and when it fails, the tenant's due schedules moved [`TICK_RETRY`] ahead in a
/// new transaction, so a tick that keeps failing never leaves a row overdue. The tick's error is
/// returned either way; a failed deferral is logged too.
///
/// # Errors
/// As [`tick_spread`].
pub async fn tick_or_defer(
    db: &Db,
    tenant: TenantId,
    schedules: &[Schedule],
    spread_max: Duration,
    admit: Admit,
    handlers: &Handlers,
) -> Result<Ticked, JobsError> {
    let ticked = tick_spread(db, tenant, schedules, spread_max, admit, handlers).await;
    if ticked.is_err() {
        // `BEGIN`, the deferral and `COMMIT` in one round trip.
        let deferred = async {
            let mut wave = Wave::new();
            wave.push(Item::Fixed(queue::defer_due_item(tenant, secs(TICK_RETRY))));
            db.write(tenant, TICK_OPENING, wave, End::Commit)
                .await
                .map_err(|e| e.error)
        };
        if let Err(e) = deferred.await {
            tracing::warn!(code = crate::error::code::DATABASE, tenant = tenant.0, error = %e, "a failed tick's schedules could not be deferred");
        }
    }
    ticked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_firing_key_names_the_schedule_and_the_minute() {
        assert_eq!(firing_key("zn:sweep", 3600), "schedule:zn:sweep:60");
        assert_eq!(firing_key("zn:sweep", 3659), firing_key("zn:sweep", 3600));
        assert_ne!(firing_key("zn:sweep", 3660), firing_key("zn:sweep", 3600));
    }

    fn hourly() -> Schedule {
        let cron = Cron::parse("17 * * * *").unwrap_or_else(|e| panic!("{e}"));
        Schedule {
            name: "zn:sweep".into(),
            cron_text: "17 * * * *".into(),
            cron,
            job: NewJob::new("zn.sweep", serde_json::json!({}), crate::RunAs::Framework),
        }
    }

    #[test]
    fn ten_thousand_tenants_spread_evenly_over_ten_minutes() {
        // Hourly: a spread of 10 minutes (a sixth of the hour), 600 one-second slots.
        let s = hourly();
        let max = Duration::from_hours(1);
        let base = s.cron.next_after(0).unwrap_or_else(|| panic!("fires"));
        let mut per_second = std::collections::HashMap::<i64, u32>::new();
        for t in 1..=10_000 {
            let at = next_firing(&s, TenantId(t), 0, max).unwrap_or_else(|| panic!("fires"));
            assert!((base..base + 600).contains(&at), "{at}");
            *per_second.entry(at).or_default() += 1;
        }
        // An even share is ceil(10,000 / 600) = 17; a stateless sequence stays within two of it.
        let most = per_second.values().copied().max().unwrap_or(0);
        assert!(most <= 17 + 2, "{most} firings in one second");
        assert_eq!(per_second.len(), 600, "every second of the spread is used");
    }

    #[test]
    fn a_tenant_fires_at_the_same_moment_every_time() {
        let s = hourly();
        let max = Duration::from_hours(1);
        let first = next_firing(&s, TenantId(42), 0, max);
        let again = next_firing(&s, TenantId(42), 0, max);
        assert_eq!(first, again);
        // An hour later the same offset into the hour.
        let later = next_firing(&s, TenantId(42), 3600, max);
        assert_eq!(later.zip(first).map(|(l, f)| l - f), Some(3600));
        assert_eq!(
            offset(TenantId(42), "zn:sweep", 600),
            offset(TenantId(42), "zn:sweep", 600)
        );
        assert_ne!(
            offset(TenantId(42), "zn:sweep", 600),
            offset(TenantId(43), "zn:sweep", 600),
            "neighbours apart"
        );
    }

    #[test]
    fn the_spread_is_capped_by_the_setting_and_the_interval() {
        let s = hourly();
        let base = s.cron.next_after(0).unwrap_or_else(|| panic!("fires"));
        // No spread: the exact cron time.
        assert_eq!(next_firing(&s, TenantId(7), 0, Duration::ZERO), Some(base));
        // A setting of one minute: within the minute.
        for t in 1..200 {
            let at = next_firing(&s, TenantId(t), 0, Duration::from_secs(60)).unwrap_or(0);
            assert!((base..base + 60).contains(&at));
        }
        // A daily cron: at most the setting (an hour), not a sixth of the day (4 h).
        let daily = Schedule {
            cron: Cron::parse("0 3 * * *").unwrap_or_else(|e| panic!("{e}")),
            ..hourly()
        };
        let day = daily.cron.next_after(0).unwrap_or(0);
        for t in 1..200 {
            let at = next_firing(&daily, TenantId(t), 0, Duration::from_hours(1)).unwrap_or(0);
            assert!((day..day + 3600).contains(&at));
        }
        assert_eq!(offset(TenantId(9), "x", 0), 0);
        assert_eq!(offset(TenantId(-9), "x", 1), 0, "any id, one slot");
    }
}
