//! A start that does not migrate (`ZN_MIGRATE_ON_START=off`, the default; docs/decisions.md section 5
//! "Migrations run outside server startup"): the server holds no owner credentials, reads the
//! installed schema version in one statement on the control connection ([`check`]) and serves only a
//! schema this release can run against ([`zn_install::fit`]). Until then it answers from a waiting
//! router ([`waiting`]: `/health/live` `200`, everything else `503 ZN-H495`, or `ZN-H502` while the
//! version cannot be read) and checks again with backoff ([`wait`]); it never takes the migration
//! lock and never waits on DDL. While a migration run holds the lock its own target is not served
//! (the release is recorded before the run's data half), a newer one is. The answers name no module and no migration (the readiness route is
//! unauthenticated); the log says what is behind.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::Response;
use axum::routing::get;
use zn_engine::manifest::Manifest;
use zn_install::{Behind, Fit, Newer, NewerCause, State};
use zn_sql::DbError;
use zn_sql::control::Control;

use crate::error::{ApiError, code, json as respond};
use crate::{harden, health};

/// SQLSTATE `undefined_table`: a database never migrated.
const UNDEFINED_TABLE: &str = "42P01";
/// SQLSTATE `undefined_column`: the release table lacks a column this release reads, so the
/// framework migration that adds it is pending.
const UNDEFINED_COLUMN: &str = "42703";
/// SQLSTATE `insufficient_privilege`: the control role's reads are not granted yet.
const NO_PRIVILEGE: &str = "42501";
/// The first pause between two checks; it doubles up to `ZN_SCHEMA_CHECK_MAX_MS`.
pub const FIRST_PAUSE: Duration = Duration::from_secs(1);

/// What a start serves against once the schema fits.
#[derive(Debug, Clone)]
pub struct Served {
    /// The installed state (the settled release's): its catalog resolves the registry.
    pub state: State,
    /// The bridges of this release that wait, with what the database keeps of them
    /// (docs/decisions.md 5 "A held bridge").
    pub waiting: Vec<zn_schema::Held>,
    pub dev: bool,
    /// This release is the one directly before the installed one (a rolling deploy).
    pub older: bool,
    /// How many tenants have no finished install run (a held one among them), up to
    /// [`zn_sql::control::UNSYNCED_CAP`]: the others serve on the data steps they last finished,
    /// which the start logs. The holds themselves are listed in one statement
    /// ([`crate::holds::read`]).
    pub unsynced: zn_sql::db::Counted,
    /// The framework migrations of the ledger this binary does not know: a newer release migrated.
    /// While there is one, the start's across role check tolerates the reviewed functions it added
    /// ([`crate::startup::check_across_role`]).
    pub newer: Vec<String>,
}

/// The outcome of one check.
#[derive(Debug, Clone)]
pub enum Check {
    /// The schema fits: serve.
    Ready(Served),
    /// Not servable yet (`ZN-H495`): why, and what to run.
    Behind(String),
    /// The version could not be read (`ZN-H502`), and why; checked again.
    Failed(String),
}

/// One check, one statement on `control`: which of `ids` (this binary's framework migrations) are
/// applied, and how the installed release fits `target` (the module path's manifests). A database
/// never migrated (`42P01`), one whose release table lacks a column this release reads (`42703`) or
/// whose control role was not granted its reads yet (`42501`) is behind.
pub async fn check(control: &Control, ids: &[&str], target: &[Manifest]) -> Check {
    match control.schema_version(ids).await {
        Ok(version) => judge(version, target),
        Err(e) => unreadable(&e),
    }
}

fn unreadable(e: &DbError) -> Check {
    match e.sqlstate() {
        Some(UNDEFINED_TABLE) => Check::Behind(format!(
            "the framework tables do not exist ({e}); run zn migrate"
        )),
        Some(UNDEFINED_COLUMN) => Check::Behind(format!(
            "the release table lacks a column of a pending framework migration ({e}); run zn migrate"
        )),
        Some(NO_PRIVILEGE) => Check::Behind(format!(
            "the control role cannot read the schema version ({e}); the framework migrations grant \
             it to the ZN_CONTROL_ROLE they ran with; run zn migrate"
        )),
        _ => Check::Failed(e.to_string()),
    }
}

/// The decision of [`check`] on what it read.
fn judge(version: zn_sql::control::SchemaVersion, target: &[Manifest]) -> Check {
    if !version.missing.is_empty() {
        return behind(&if version.newer.is_empty() {
            Behind::Framework(version.missing)
        } else {
            // Its own zn migrate refuses two histories (ZN-M114), so the log never advises it.
            Behind::Newer(Newer {
                ids: version.newer,
                cause: NewerCause::Diverged {
                    pending: version.missing,
                },
            })
        });
    }
    match zn_install::fit(version.releases, target, &version.newer) {
        Ok((Fit::Behind(b), ..)) => behind(&b),
        // The executor records the release before its data half: while a run holds the lock this
        // target is not served yet. A newer release (an older binary in a rolling deploy) still
        // serves, so the pods of the previous release keep their capacity during the run.
        Ok((Fit::Same, ..)) if version.running => behind(&Behind::Running),
        Ok((fit, state, waiting)) => Check::Ready(Served {
            state,
            waiting,
            dev: version.dev,
            older: fit == Fit::Older,
            unsynced: version.unsynced,
            newer: version.newer,
        }),
        Err(e) => Check::Failed(e.to_string()),
    }
}

/// `b` as a check's answer: the reason, then what to run.
fn behind(b: &Behind) -> Check {
    Check::Behind(format!("{b}{}", b.advice()))
}

/// Logs `check` while waiting; marks `failed` for the waiting answers.
fn note(check: &Check, failed: &AtomicBool) {
    match check {
        Check::Ready(_) => {}
        Check::Behind(why) => {
            failed.store(false, Ordering::Relaxed);
            tracing::warn!(
                code = code::SCHEMA_BEHIND,
                "not ready: the database schema is not one this release serves: {why}"
            );
        }
        Check::Failed(why) => {
            failed.store(true, Ordering::Relaxed);
            tracing::warn!(
                code = code::SCHEMA_UNREAD,
                "not ready: the installed schema could not be read: {why}; trying again"
            );
        }
    }
}

/// The pause before the check after one that waited `pause`: doubled, at most `max`.
#[must_use]
pub fn next_pause(pause: Duration, max: Duration) -> Duration {
    pause.saturating_mul(2).min(max)
}

/// Checks again until the schema fits, after `first` (logged and marked in `failed`, as is every
/// check after it), pausing [`FIRST_PAUSE`] then doubling up to `max`, each pause jittered (half of
/// it fixed); returns what to serve against.
pub async fn wait(
    control: &Control,
    ids: &[&str],
    target: &[Manifest],
    max: Duration,
    first: &Check,
    failed: &AtomicBool,
) -> Served {
    note(first, failed);
    let mut pause = FIRST_PAUSE.min(max);
    loop {
        tokio::time::sleep(pause / 2 + zn_sql::db::jitter(pause / 2)).await;
        let checked = check(control, ids, target).await;
        if let Check::Ready(served) = checked {
            tracing::info!("the database schema fits this release: starting");
            return served;
        }
        note(&checked, failed);
        pause = next_pause(pause, max);
    }
}

/// The router of a start waiting for `zn migrate`: `/health/live` answers `200`; `/health/ready` and
/// every other path `503 ZN-H495` (`ZN-H502` while `failed`), behind the same hardening, request
/// deadline and body limit as the application.
pub fn waiting(deadline: Duration, body_limit: usize, failed: Arc<AtomicBool>) -> Router {
    Router::new()
        .route("/health/live", get(health::live))
        .fallback(move || {
            let failed = failed.load(Ordering::Relaxed);
            std::future::ready(not_ready(failed))
        })
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(from_fn_with_state(deadline, harden::layer))
}

/// The waiting answer: generic, so the unauthenticated readiness route names no module or migration,
/// and no command: on a newer database this release's own `zn migrate` would refuse too.
#[must_use]
pub fn not_ready(failed: bool) -> Response {
    let (code, message) = if failed {
        (
            code::SCHEMA_UNREAD,
            "not ready: the installed database schema cannot be read yet",
        )
    } else {
        (
            code::SCHEMA_BEHIND,
            "not ready: the database schema is not one this release serves; the server's log says \
             what to run",
        )
    };
    let body = ApiError::new(StatusCode::SERVICE_UNAVAILABLE, code, message).body();
    respond(StatusCode::SERVICE_UNAVAILABLE, &body)
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use serde_json::{Value as Json, json};
    use tower::ServiceExt;
    use zn_sql::control::{Release, ReleasePhase, SchemaVersion};

    use super::*;

    fn manifest(version: &str) -> Manifest {
        serde_json::from_value(json!({
            "format": 1,
            "module": {"name": "shop", "version": version, "framework": "^0.1", "label": "Shop",
                       "summary": "Shop"}
        }))
        .unwrap_or_else(|e| panic!("{e}"))
    }

    fn release(id: i64, phase: ReleasePhase, target: &[Manifest]) -> Release {
        let state = State {
            target: target.to_vec().into(),
            installed: target.to_vec(),
            ..State::default()
        };
        Release {
            id,
            phase,
            plan_sha256: String::new(),
            state: state.to_json().unwrap_or_else(|e| panic!("{e}")),
            numbered_indexes: true,
            ids_always: true,
            steps: None,
            held: None,
            loose: None,
        }
    }

    /// `v2` installed over `v1`, its contract still to run.
    fn upgraded(v1: &[Manifest], v2: &[Manifest]) -> SchemaVersion {
        SchemaVersion {
            releases: vec![
                release(2, ReleasePhase::Expanded, v2),
                release(1, ReleasePhase::Contracted, v1),
            ],
            ..version(&[], None)
        }
    }

    fn version(missing: &[&str], target: Option<&[Manifest]>) -> SchemaVersion {
        let releases =
            target.map_or_else(Vec::new, |t| vec![release(1, ReleasePhase::Expanded, t)]);
        SchemaVersion {
            missing: missing.iter().map(|&m| m.to_owned()).collect(),
            dev: true,
            running: false,
            unsynced: zn_sql::db::Counted {
                n: 1,
                capped: false,
            },
            newer: vec![],
            releases,
        }
    }

    #[test]
    fn the_schema_is_judged_by_the_ledger_then_the_release() {
        let v1 = [manifest("1.0.0")];
        let v2 = [manifest("1.1.0")];
        let behind = |c: Check| match c {
            Check::Behind(why) => why,
            other => panic!("{other:?}"),
        };
        let why = behind(judge(
            version(&["server-0002-control-reads"], Some(&v1)),
            &v1,
        ));
        assert!(why.contains("server-0002-control-reads"), "{why}");
        assert!(why.ends_with("; run zn migrate"), "{why}");
        assert!(behind(judge(version(&[], None), &v1)).contains("no module is installed"));
        assert!(behind(judge(version(&[], Some(&v1)), &v2)).contains("not installed yet"));
        match judge(version(&[], Some(&v1)), &v1) {
            Check::Ready(s) => {
                assert!(s.dev && !s.older);
                assert_eq!(s.unsynced.n, 1);
                assert_eq!(s.state.target, v1);
            }
            other => panic!("{other:?}"),
        }
        match judge(upgraded(&v1, &v2), &v1) {
            Check::Ready(s) => assert!(s.older, "a newer release installed"),
            other => panic!("{other:?}"),
        }
        // Never installed here, so nothing says the schema still holds what it needs (#265).
        let why = behind(judge(version(&[], Some(&v2)), &v1));
        assert!(why.contains("not the release before"), "{why}");
        assert!(why.contains("zn migrate --downgrade"), "{why}");
        let mut bad = version(&[], Some(&v1));
        bad.releases[0].state = json!({"nope": true});
        assert!(matches!(judge(bad, &v1), Check::Failed(_)));
    }

    #[test]
    fn a_run_holding_the_lock_keeps_its_own_target_unserved_but_not_a_newer_one() {
        let v1 = [manifest("1.0.0")];
        let v2 = [manifest("1.1.0")];
        let running = |installed: &[Manifest]| SchemaVersion {
            running: true,
            ..version(&[], Some(installed))
        };
        match judge(running(&v1), &v1) {
            Check::Behind(why) => assert!(why.contains("holds the migration lock"), "{why}"),
            other => panic!("{other:?}"),
        }
        let deploying = SchemaVersion {
            running: true,
            ..upgraded(&v1, &v2)
        };
        match judge(deploying, &v1) {
            Check::Ready(s) => assert!(s.older, "the previous release keeps serving"),
            other => panic!("{other:?}"),
        }
        // Behind for another reason first: the lock adds nothing.
        assert!(
            matches!(judge(running(&v1), &v2), Check::Behind(w) if w.contains("not installed"))
        );
    }

    #[test]
    fn unreadable_tables_are_behind_and_other_errors_failed() {
        let query = |state: &str| DbError::Query {
            sqlstate: Some(state.to_owned()),
            constraint: None,
            message: "x".to_owned(),
        };
        assert!(
            matches!(unreadable(&query("42P01")), Check::Behind(w) if w.contains("do not exist"))
        );
        assert!(
            matches!(unreadable(&query("42501")), Check::Behind(w) if w.contains("ZN_CONTROL_ROLE"))
        );
        // A column this release reads is still to come: behind, never "could not be read".
        assert!(
            matches!(unreadable(&query("42703")), Check::Behind(w) if w.contains("pending framework"))
        );
        assert!(matches!(unreadable(&query("57014")), Check::Failed(_)));
        assert!(matches!(
            unreadable(&DbError::Connect("down".to_owned())),
            Check::Failed(_)
        ));
    }

    // ── an older binary on a newer database | #986 ──

    #[test]
    fn a_newer_database_serves_its_installed_release_and_never_advises_this_binarys_migrate() {
        let v1 = [manifest("1.0.0")];
        let v2 = [manifest("1.1.0")];
        let newer = |version: SchemaVersion| SchemaVersion {
            newer: vec!["later-0001-x".to_owned()],
            ..version
        };
        match judge(newer(version(&[], Some(&v1))), &v1) {
            Check::Ready(s) => {
                assert!(!s.older);
                assert_eq!(s.newer, ["later-0001-x"]);
            }
            other => panic!("{other:?}"),
        }
        match judge(newer(upgraded(&v1, &v2)), &v1) {
            Check::Ready(s) => assert!(s.older && !s.newer.is_empty()),
            other => panic!("{other:?}"),
        }
        let refused = [
            judge(newer(version(&[], Some(&v1))), &v2),
            judge(
                newer(version(&["server-0002-control-reads"], Some(&v1))),
                &v1,
            ),
        ];
        for check in refused {
            match check {
                Check::Behind(why) => {
                    assert!(why.starts_with("ZN-M114: "), "{why}");
                    assert!(why.contains("later-0001-x"), "{why}");
                    assert!(!why.contains("run zn migrate"), "{why}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn the_pause_doubles_up_to_its_ceiling() {
        let max = Duration::from_secs(30);
        let mut pause = FIRST_PAUSE;
        let mut seen = Vec::new();
        for _ in 0..7 {
            seen.push(pause.as_secs());
            pause = next_pause(pause, max);
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn noting_a_check_switches_the_waiting_answer() {
        let failed = AtomicBool::new(false);
        note(&Check::Failed("down".to_owned()), &failed);
        assert!(failed.load(Ordering::Relaxed));
        note(&Check::Behind("x".to_owned()), &failed);
        assert!(!failed.load(Ordering::Relaxed));
    }

    async fn answer(app: &Router, path: &str) -> (StatusCode, Json) {
        let req = Request::get(path)
            .body(Body::empty())
            .unwrap_or_else(|e| panic!("{e}"));
        let res = app
            .clone()
            .oneshot(req)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{e}")),
        )
    }

    #[test]
    fn the_waiting_router_is_live_and_not_ready_everywhere_else() {
        zn_sql::block_on(async {
            let failed = Arc::new(AtomicBool::new(false));
            let app = waiting(Duration::from_secs(5), 1024, Arc::clone(&failed));
            assert_eq!(answer(&app, "/health/live").await.0, StatusCode::OK);
            for path in ["/health/ready", "/api/v1/models/x/search", "/nowhere"] {
                let (status, body) = answer(&app, path).await;
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
                assert_eq!(body["code"], "ZN-H495", "{path}");
                let message = body["message"].as_str().unwrap_or_default();
                assert!(message.contains("the server's log says"), "{message}");
                assert!(!message.contains("zn migrate"), "{message}");
            }
            failed.store(true, Ordering::Relaxed);
            let (status, body) = answer(&app, "/health/ready").await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(body["code"], "ZN-H502");
        })
        .unwrap_or_else(|e| panic!("{e}"));
    }
}
