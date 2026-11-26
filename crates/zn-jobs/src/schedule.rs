//! Schedules and the tick that turns their firings into jobs (docs/decisions.md 2.3).
//!
//! One tick runs per tenant at a time, under the tenant's advisory lock: a missing state gets the next
//! firing after now (a new schedule never fires for the past), a due one enqueues its job with a key
//! per firing and moves on to the next firing after now (missed firings fire once), a due one whose
//! kind still has a job waiting or running skips the firing, and a changed cron is recomputed.

use zn_engine::cron::Cron;
use zn_sql::Db;
use zn_sql::query::TenantId;
use zn_sql::queue;

use crate::error::JobsError;
use crate::job::{NewJob, enqueue};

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

/// Runs the tick of `tenant` over `schedules`, unless another transaction holds its lock.
///
/// # Errors
/// `ZN-J701`; nothing of the tick is kept.
pub async fn tick(db: &Db, tenant: TenantId, schedules: &[Schedule]) -> Result<Ticked, JobsError> {
    let tx = db.begin(tenant).await?;
    let Some(now) = queue::try_tick(&tx).await? else {
        tx.rollback().await?;
        return Ok(Ticked::default());
    };
    let states = queue::schedules(&tx).await?;
    let busy = queue::busy_kinds(&tx).await?;
    let mut enqueued = Vec::new();
    let mut skipped = Vec::new();
    for s in schedules {
        let state = states.iter().find(|st| st.name == s.name);
        let due = match state {
            Some(st) if st.cron == s.cron_text && st.next_at > now => continue,
            Some(st) if st.cron == s.cron_text => Some(st.next_at),
            // New, or the cron changed: start from now.
            _ => None,
        };
        if let Some(at) = due {
            if busy.contains(&s.job.kind) {
                tracing::info!(schedule = %s.name, "a job of this schedule is still pending; skipping the firing");
                skipped.push(s.name.clone());
            } else {
                let job = s.job.clone().key(firing_key(&s.name, at));
                enqueued.extend(enqueue(&tx, &job).await?);
            }
        }
        if let Some(next) = s.cron.next_after(now) {
            queue::set_schedule(&tx, &s.name, &s.cron_text, next).await?;
        }
    }
    tx.commit().await?;
    Ok(Ticked {
        ran: true,
        enqueued,
        skipped,
    })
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
}
