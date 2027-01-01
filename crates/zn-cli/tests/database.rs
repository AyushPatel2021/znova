//! `zn plan` and `zn migrate` against the dev Postgres: a fresh database shows its pending framework
//! migrations and nothing installed; `zn migrate` applies them and installs `modules/`; then nothing
//! is pending.

mod common;

use common::{Result, database, env, modules, zn};
use serde_json::Value;

#[test]
fn plan_then_migrate_then_nothing_is_pending() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;

        let (status, out, err) = zn(&["plan"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert!(out.starts_with("framework migrations: "), "{out}");
        assert!(out.contains(" pending ("), "a fresh database: {out}");
        assert!(out.contains("installed: nothing"), "{out}");

        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert!(out.starts_with("framework migrations applied: "), "{out}");

        let (status, out, err) = zn(&["plan", "--json"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let plan: Value = serde_json::from_str(&out)?;
        assert_eq!(plan["framework_pending"], serde_json::json!([]), "{out}");
        assert_eq!(plan["installed"], true, "{out}");
        assert_eq!(plan["steps"], serde_json::json!([]), "{out}");
        let (status, out, _) = zn(&["plan"], &env).await;
        assert_eq!(status, 0);
        assert!(
            out.starts_with("framework migrations: up to date\n"),
            "{out}"
        );
        assert!(out.contains("installed: base "), "{out}");
        Ok(())
    })?
}

// ── zn serve logs like the server binary | review 2026-12-19 ──

/// `zn serve` logs through the server's log queue in `ZN_LOG_FORMAT`, like the server binary: with
/// `json` the notice it logs before any database (no `ZN_KEY_FILE`) is one JSON object. The line
/// reaching stderr although the process exits at once on the start error (the control URL's port
/// refuses) shows the queue drained before exit; the lost-lines path (`ZN-V906`) is not tested here.
#[test]
fn serve_logs_in_the_configured_format() -> Result {
    let url =
        |user: &str| format!("host=127.0.0.1 port=1 user={user} dbname=none connect_timeout=2");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_zn"))
        .arg("serve")
        .env_clear()
        .env("ZN_LOG_FORMAT", "json")
        .env("ZN_DATABASE_URL", url("zn_app"))
        .env("ZN_CONTROL_DATABASE_URL", url("zn_control"))
        .env("ZN_MODULE_PATH", modules())
        .env("ZN_BREACHED_FILE", "off")
        .output()?;
    let err = String::from_utf8(out.stderr)?;
    assert_ne!(out.status.code(), Some(0), "{err}");
    let lines: Vec<Value> = err
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(Value::is_object)
        .collect();
    let notice = lines
        .iter()
        .find(|v| v["msg"].as_str().is_some_and(|m| m.contains("ZN-G840")))
        .unwrap_or_else(|| panic!("no JSON line with the key file notice: {err}"));
    assert_eq!(notice["level"], "INFO", "{err}");
    Ok(())
}

// ── The CLI's control connection is the control role alone | review 2026-12-19b ──

/// Every command opening the control connection checks it as a server start does (rule 19, proven
/// per path): with the owner as `ZN_CONTROL_DATABASE_URL`, `zn migrate` applies the framework
/// migrations as the owner, then refuses the control connection with `ZN-H520` before it reads
/// through it; with the control role the same command passes.
#[test]
fn the_owner_as_the_control_url_is_refused() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let good = env(&db, &modules())?;
        let vars = good
            .vars()
            .map(|(k, v)| {
                let v = if k == "ZN_CONTROL_DATABASE_URL" {
                    db.owner_url().to_owned()
                } else {
                    v.clone()
                };
                (k.clone(), v)
            })
            .collect();
        let owner = zn_cli::Env::new(modules(), vars);
        let (status, out, err) = zn(&["migrate"], &owner).await;
        assert_eq!(status, 1, "{out}");
        assert!(
            err.starts_with("ZN-H520") && err.contains("not ZN_CONTROL_ROLE"),
            "{err}"
        );
        let (status, out, err) = zn(&["migrate"], &good).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        Ok(())
    })?
}

// ── Only the start needs the breached-list choice | review of PR #403, M1 ──

/// `zn serve` with `ZN_BREACHED_FILE` unset refuses before any database (the URLs point at a port
/// that refuses, so reaching one would fail with another code) with `ZN-A623` inside `ZN-H430`; the
/// same environment with `off` gets past the choice and stops at the database instead.
#[test]
fn serve_refuses_an_unset_breached_file_before_the_database() -> Result {
    let url =
        |user: &str| format!("host=127.0.0.1 port=1 user={user} dbname=none connect_timeout=2");
    let run = |breached: Option<&str>| -> Result<(Option<i32>, String)> {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zn"));
        command
            .arg("serve")
            .env_clear()
            .env("ZN_DATABASE_URL", url("zn_app"))
            .env("ZN_CONTROL_DATABASE_URL", url("zn_control"))
            .env("ZN_MODULE_PATH", modules());
        if let Some(value) = breached {
            command.env("ZN_BREACHED_FILE", value);
        }
        let out = command.output()?;
        Ok((out.status.code(), String::from_utf8(out.stderr)?))
    };
    let (status, err) = run(None)?;
    assert_ne!(status, Some(0), "{err}");
    assert!(
        err.contains("ZN-H430: ZN_BREACHED_FILE: ZN-A623: not set"),
        "{err}"
    );
    let (status, err) = run(Some("off"))?;
    assert_ne!(status, Some(0), "{err}");
    assert!(!err.contains("ZN-A623"), "{err}");
    Ok(())
}

// ── zn migrate --json | #345 ──

/// `--json` prints one object, with what the run sent; a run with nothing to do applies and moves
/// nothing.
#[test]
fn migrate_json_reports_what_the_run_did_and_sent() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;

        let (status, out, err) = zn(&["migrate", "--json"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let first: Value = serde_json::from_str(&out)?;
        assert_ne!(first["framework_applied"], serde_json::json!([]), "{out}");

        let (status, out, err) = zn(&["migrate", "--json"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let second: Value = serde_json::from_str(&out)?;
        assert_eq!(second["framework_applied"], serde_json::json!([]), "{out}");
        assert_eq!(second["tenants"], serde_json::json!([]), "{out}");
        assert_eq!(second["steps_ran"], 0, "{out}");
        assert!(
            second["statements"].as_u64().is_some_and(|n| n > 0),
            "{out}"
        );
        assert!(
            second["round_trips"].as_u64().is_some_and(|n| n > 0),
            "{out}"
        );
        Ok(())
    })?
}

// ── the pending contract | #985 ──

/// `zn plan` shows the release that waits for its contract, as it recorded its steps or planned
/// again, or why it cannot run; nothing once it ran.
#[test]
fn plan_shows_the_contract_a_release_waits_for() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let at = |version: u8| -> Result<zn_cli::Env> {
            let fixture = modules().join(format!("../spec/upgrade/fixture/{version}"));
            let path = std::env::join_paths([modules(), fixture])?;
            env(&db, std::path::Path::new(&path))
        };
        let (status, out, err) = zn(&["migrate", "--contract"], &at(1)?).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let two = at(2)?;
        let json = async || -> Result<Value> {
            let (status, out, err) = zn(&["plan", "--json"], &two).await;
            assert_eq!((status, err.as_str()), (0, ""), "{out}");
            Ok(serde_json::from_str::<Value>(&out)?["pending_contract"].clone())
        };
        assert_eq!(json().await?, Value::Null, "release 1 is contracted");
        let (status, out, err) = zn(&["migrate"], &two).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");

        let recorded = json().await?;
        assert_eq!(recorded["release"], 2, "{recorded}");
        let steps = recorded["steps"].as_array().ok_or("steps")?.clone();
        assert_eq!(steps.len(), 1, "{recorded}");
        assert_eq!(steps[0]["phase"], "contract");
        assert_eq!(steps[0]["stage"], "DropIndex");
        assert_eq!(steps[0]["subject"], "upgrade_fixture:item.note");
        assert_eq!(recorded["planned_again"], Value::Null, "{recorded}");
        assert_eq!(recorded["refused"], Value::Null, "{recorded}");
        let (_, out, _) = zn(&["plan"], &two).await;
        assert!(
            out.contains("pending contract of release 2: 1 step(s)\n  contract R"),
            "{out}"
        );

        // Without its steps the release is planned again, to the same step.
        let owner = zn_sql::admin::Admin::connect(db.owner_url()).await?;
        owner
            .script("UPDATE zn_schema_release SET steps = NULL WHERE id = 2")
            .await?;
        let again = json().await?;
        assert_eq!(again["steps"], recorded["steps"], "{again}");
        assert!(again["planned_again"].is_string(), "{again}");
        let (_, out, _) = zn(&["plan"], &two).await;
        assert!(out.contains("1 step(s), planned again: "), "{out}");

        // Another hash: no run of this zn can contract it, and the plan says so.
        owner
            .script("UPDATE zn_schema_release SET plan_sha256 = repeat('0', 64) WHERE id = 2")
            .await?;
        let refused = json().await?;
        assert_eq!(refused["steps"], serde_json::json!([]), "{refused}");
        assert!(
            refused["refused"]
                .as_str()
                .is_some_and(|t| t.contains("zn migrate --contract")),
            "{refused}"
        );
        let (_, out, _) = zn(&["plan"], &two).await;
        assert!(out.contains("release 2: cannot run: "), "{out}");
        Ok(())
    })?
}

/// A database with releases that still lacks a column of theirs (every upgrade to a `zn` that adds
/// one): the plan says that what is installed is unknown, never "nothing", and the next `zn
/// migrate` makes it known again.
#[test]
fn plan_says_unknown_while_a_release_column_is_pending() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;
        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        zn_sql::admin::Admin::connect(db.owner_url())
            .await?
            .script(
                "ALTER TABLE zn_schema_release DROP COLUMN steps;\
                 DELETE FROM zn_migration WHERE id = 'install-0013-steps'",
            )
            .await?;

        let (status, out, err) = zn(&["plan"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert_eq!(
            out,
            "framework migrations: 1 pending (install-0013-steps)\n\
             installed: unknown: the installed release and the contract it may still wait for \
             cannot be read until zn migrate has applied the framework migrations\n"
        );
        let (status, out, err) = zn(&["plan", "--json"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let unknown: Value = serde_json::from_str(&out)?;
        assert_eq!(
            unknown["framework_pending"],
            serde_json::json!(["install-0013-steps"])
        );
        assert!(unknown["unknown"].is_string(), "{out}");

        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let (status, out, err) = zn(&["plan", "--json"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let known: Value = serde_json::from_str(&out)?;
        assert_eq!(known["installed"], true, "{out}");
        assert_eq!(known["unknown"], Value::Null, "{out}");
        // The two answers have the same keys, and the unknown one no value but its reason.
        let keys = |v: &Value| -> Vec<String> {
            v.as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k.clone())
                .collect()
        };
        assert_eq!(keys(&unknown), keys(&known));
        for key in keys(&known) {
            if !["framework_pending", "unknown"].contains(&key.as_str()) {
                assert_eq!(unknown[&key], Value::Null, "{key}");
            }
        }
        Ok(())
    })?
}

// ── zn serve stops like the server binary | #1004 ──

/// `zn serve` in a process of its own, killed when the test ends before it did. What it logs goes to a
/// file, so no read of it can hang.
struct Served {
    process: std::process::Child,
    log: std::path::PathBuf,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_file(&self.log);
    }
}

/// SIGTERM while `zn serve` waits for `zn migrate` ends the process with status 0, and the line that
/// says so reaches stderr. Bounded attempts, no elapsed time asserted.
#[test]
fn serve_stopped_during_its_start_exits_clean() -> Result {
    const ATTEMPTS: usize = 1200;
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(50);
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;
        let log = std::env::temp_dir().join(format!("zn-cli-serve-{}.log", std::process::id()));
        let mut served = Served {
            process: std::process::Command::new(env!("CARGO_BIN_EXE_zn"))
                .arg("serve")
                .env_clear()
                .envs(env.vars().filter(|(k, _)| *k != "ZN_ADMIN_DATABASE_URL"))
                .env("ZN_LISTEN", "127.0.0.1:0")
                .stderr(std::fs::File::create(&log)?)
                .spawn()?,
            log,
        };
        let mut waits = false;
        for _ in 0..ATTEMPTS {
            waits = std::fs::read_to_string(&served.log)?
                .contains("not ready until the database schema fits");
            if waits {
                break;
            }
            tokio::time::sleep(PAUSE).await;
        }
        assert!(waits, "{}", std::fs::read_to_string(&served.log)?);
        let sent = std::process::Command::new("sh")
            .args(["-c", "kill -s TERM \"$1\"", "sh"])
            .arg(served.process.id().to_string())
            .status()?;
        assert!(sent.success());
        let mut ended = None;
        for _ in 0..ATTEMPTS {
            ended = served.process.try_wait()?;
            if ended.is_some() {
                break;
            }
            tokio::time::sleep(PAUSE).await;
        }
        let logged = std::fs::read_to_string(&served.log)?;
        assert_eq!(ended.and_then(|s| s.code()), Some(0), "{logged}");
        assert!(logged.contains("stopped during the start"), "{logged}");
        Ok(())
    })?
}
