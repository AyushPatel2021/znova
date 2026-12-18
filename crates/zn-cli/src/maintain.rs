//! `zn maintain`: a one-shot command the operator schedules (docs/decisions.md 7.7 slice 1, section 8
//! "Partition maintenance"). On the owner connection (rule 19: with the planner and the install
//! executor, the only owner paths) it waits for the migration lock like a migration
//! (`ZN_MIGRATION_LOCK_WAIT_MS`), then for every partitioned framework table finishes a pending
//! detach, makes the current month and `ZN_PARTITIONS_AHEAD` months ahead, and detaches and drops
//! the partitions wholly past the table's retention, oldest first, one at a time
//! ([`zn_sql::control::Migrator::partitions`]).
//!
//! What it did goes to stderr, one line per object; stdout stays empty (the audit anchors of 7.7
//! slice 2 go there, as JSON lines). Any failure exits non-zero (`ZN-C721`, naming the partition
//! error) after reporting what was done before it.

use std::io::Write;

use zn_sql::control::Migrator;
use zn_sql::control::migrator::{Report, Work};
use zn_sql::partition::{KeepMonths, Month, TABLES, Table};

use crate::args;
use crate::database::{config, owner};
use crate::error::CliError;
use crate::{Env, Io};

/// `zn maintain` over [`TABLES`].
///
/// # Errors
/// `ZN-C701`, `ZN-H430` (with `ZN-M150` inside for `ZN_PARTITIONS_AHEAD`), `ZN-M152` for a retention
/// setting, `ZN-C720`, `ZN-S320`, `ZN-S395`, and `ZN-C721` when a partition step fails.
pub async fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    run_with(TABLES, rest, env, io).await
}

/// `zn maintain` over `tables` (tests, whose tables are their own).
///
/// # Errors
/// As [`run`].
pub async fn run_with(
    tables: &[Table],
    rest: &[String],
    env: &Env,
    io: &mut Io<'_>,
) -> Result<u8, CliError> {
    let a = args::parse(rest, &[], "maintain")?;
    a.at_most(0, "maintain")?;
    let config = config(env)?;
    // Every setting is refused before anything connects.
    let keep = keep(tables, env)?;
    let owner = owner(&config, "maintain")?;
    let m = Migrator::connect(owner, zn_server::migrate::LOCK_TIMEOUT_MS)
        .await?
        .with_lock_wait(config.install.lock_wait);
    m.lock().await?;
    let work = Work {
        tables,
        app_role: &config.app_role,
        ahead: config.partitions_ahead,
        now: Month::now(),
        keep: &keep,
    };
    let mut report = Report::default();
    let result = m.partitions(&work, &mut report).await;
    // Ending the connection releases the lock as well; unlocking first lets a waiter go sooner.
    let unlocked = m.unlock().await;
    if result.is_ok() || !report.is_empty() {
        write_report(io.err, &report)?;
    }
    if let Err(e) = result {
        return Err(CliError::Maintain(format!(
            "zn maintain stopped: {e}; the steps reported above stay done and the next run goes \
             on from there"
        )));
    }
    unlocked?;
    Ok(0)
}

/// The retention of every table that has one, from its setting.
fn keep(tables: &[Table], env: &Env) -> Result<Vec<(&'static str, KeepMonths)>, CliError> {
    tables
        .iter()
        .filter_map(|t| t.keep.map(|k| (t.name, k)))
        .map(|(name, k)| Ok((name, k.from_vars(|v| env.var(v))?)))
        .collect()
}

/// One stderr line per object the run touched, or one saying nothing was needed.
///
/// # Errors
/// `ZN-C710`.
pub fn write_report(out: &mut dyn Write, r: &Report) -> Result<(), CliError> {
    if r.is_empty() {
        writeln!(out, "partitions: up to date")?;
        return Ok(());
    }
    for (what, names) in [
        ("finished the pending detach of", &r.finalized),
        ("made partition", &r.made),
        ("made index", &r.indexed),
        ("detached partition", &r.detached),
        ("dropped", &r.dropped),
    ] {
        for name in names {
            writeln!(out, "{what} {name}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Scratch, zn};

    #[test]
    fn the_report_names_every_object_and_says_when_nothing_was_needed() -> Result<(), CliError> {
        let mut out = Vec::new();
        write_report(&mut out, &Report::default())?;
        assert_eq!(String::from_utf8_lossy(&out), "partitions: up to date\n");
        let r = Report {
            finalized: vec!["t_p202001".into()],
            made: vec!["t_p202701".into()],
            indexed: vec!["t__ix_p202612".into()],
            detached: vec!["t_p202002".into()],
            dropped: vec!["t_p202001".into(), "t_p202002".into()],
        };
        let mut out = Vec::new();
        write_report(&mut out, &r)?;
        assert_eq!(
            String::from_utf8_lossy(&out),
            "finished the pending detach of t_p202001\nmade partition t_p202701\nmade index \
             t__ix_p202612\ndetached partition t_p202002\ndropped t_p202001\ndropped t_p202002\n"
        );
        Ok(())
    }

    #[test]
    fn maintain_needs_its_configuration_and_takes_no_arguments() {
        let s = Scratch::new("maintaincfg");
        let (status, out, err) = zn(&["maintain"], s.path(), &[]);
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(err.starts_with("ZN-H430: ZN_DATABASE_URL"), "{err}");
        let (status, _, err) = zn(&["maintain", "x"], s.path(), &[]);
        assert_eq!(status, 2);
        assert!(
            err.starts_with("ZN-C701: zn maintain takes at most 0"),
            "{err}"
        );
    }
}
