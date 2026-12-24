//! What a task that did not finish says: fixed text, never the task's own words.
//!
//! A `tokio::task::JoinError` prints a panicked task's payload (`task 7 panicked with message
//! "..."`), and a panic message may carry a value, a token or a statement (CLAUDE.md rule 11). Every
//! crate that joins a task (`spawn_blocking`, `spawn`) words the failure through [`stopped`], so the
//! payload never reaches an error, an answer or a log line. The panic's location is logged by the
//! process's panic hook (zn-server `logging::panic_hook`).

use tokio::task::JoinError;

/// Why a joined task gave no result, without its payload: `"the task panicked"` or `"the task was
/// cancelled"`.
#[must_use]
pub fn stopped(e: &JoinError) -> &'static str {
    if e.is_panic() {
        "the task panicked"
    } else {
        "the task was cancelled"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panicked_task_never_shows_its_payload() {
        let canary = format!("canary-join-{}-bearer", std::process::id());
        let ran = crate::block_on(async {
            let payload = canary.clone();
            let panicked = tokio::task::spawn_blocking(move || {
                assert!(payload.is_empty(), "a task broke holding {payload}");
            })
            .await;
            let pending = tokio::spawn(std::future::pending::<()>());
            pending.abort();
            (panicked, pending.await)
        });
        let Ok((Err(panicked), Err(cancelled))) = ran else {
            panic!("both tasks fail");
        };
        // The happy path of the hazard: the error's own text holds the payload.
        assert!(panicked.to_string().contains(&canary));
        assert_eq!(stopped(&panicked), "the task panicked");
        assert_eq!(stopped(&cancelled), "the task was cancelled");
    }
}
