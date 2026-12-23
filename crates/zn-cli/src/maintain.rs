//! `zn maintain`: a one-shot command the operator schedules (docs/decisions.md 7.7 slice 1, section 8
//! "Partition maintenance"). On the owner connection (rule 19: with the planner and the install
//! executor, the only owner paths) it waits for the migration lock like a migration
//! (`ZN_MIGRATION_LOCK_WAIT_MS`), then makes the current month and `ZN_PARTITIONS_AHEAD` months
//! ahead of every partitioned framework table, and then for each table finishes a pending detach,
//! makes its indexes, and detaches and drops the partitions wholly past the table's retention,
//! oldest first, one at a time ([`zn_sql::control::Migrator::partitions`]). The concurrent steps wait
//! for their locks up to `ZN_INSTALL_CONCURRENT_LOCK_MS`. The audit log's retention is held ([`HELD`]):
//! its setting is still checked, but none of its partitions is dropped until its part 2 records each
//! drop, and one stderr line says so.
//!
//! Then, with the lock released, it writes every tenant's audit anchor (7.7 "Anchors") to stdout,
//! one JSON line each, for the operator to ship off the database host: each head read under its own
//! tenant's row-level security, [`zn_sql::control::migrator::AUDIT_TENANT_PAGE`] tenants a round
//! trip ([`Migrator::audit_anchors`]).
//!
//! What it did goes to stderr, one line per object and one per failed step, then how many anchors
//! it wrote; stdout holds the anchors only. A failed step does not stop the others; any failure
//! exits non-zero after the report: `ZN-C721` naming the first partition error, else `ZN-C723` when
//! the anchors could not all be written.

use std::io::Write;

use zn_sql::control::Migrator;
use zn_sql::control::migrator::{Report, Work};
use zn_sql::partition::{KeepMonths, Month, TABLES, Table};

use crate::args;
use crate::database::{config, owner};
use crate::error::CliError;
use crate::{Env, Io};

/// The tables whose retention `zn maintain` holds back: their setting is checked, their partitions
/// are never dropped. The audit log keeps every month until its part 2 writes a drop record per
/// dropped partition (docs/decisions.md 7.7): before that, `zn audit verify` would report `ZN-A578`
/// for every tenant whose oldest records went, which looks the same as tampering.
pub const HELD: &[&str] = &[zn_sql::audit::LOG_TABLE];

/// `zn maintain` over [`TABLES`], then the audit anchors.
///
/// # Errors
/// `ZN-C701`, `ZN-H430` (with `ZN-M150` inside for `ZN_PARTITIONS_AHEAD`), `ZN-M152` for a retention
/// setting, `ZN-C720`, `ZN-S320`, `ZN-S395`, `ZN-C721` when a partition step fails and `ZN-C723`
/// when the anchors could not all be written.
pub async fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    maintain(TABLES, true, rest, env, io).await
}

/// `zn maintain` over `tables` (tests, whose tables are their own), without the audit anchors,
/// which need the framework's audit log.
///
/// # Errors
/// As [`run`], without `ZN-C723`.
pub async fn run_with(
    tables: &[Table],
    rest: &[String],
    env: &Env,
    io: &mut Io<'_>,
) -> Result<u8, CliError> {
    maintain(tables, false, rest, env, io).await
}

async fn maintain(
    tables: &[Table],
    anchors: bool,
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
        .with_lock_wait(config.install.lock_wait)
        .with_concurrent_lock(config.install.concurrent_lock);
    m.lock().await?;
    let work = Work {
        tables,
        app_role: &config.app_role,
        ahead: config.partitions_ahead,
        now: Month::now(),
        keep: &keep,
        parent_lock: config.install.lock.get(),
        statement: config.partition_statement,
    };
    let mut report = Report::default();
    let result = m.partitions(&work, &mut report).await;
    // Ending the connection releases the lock as well; unlocking first lets a waiter go sooner.
    let unlocked = m.unlock().await;
    if result.is_ok() || !report.is_empty() || !report.failed.is_empty() {
        write_report(io.err, &report)?;
    }
    write_held(io.err, tables)?;
    // The anchors are written whatever the partitions did: a failed step leaves every head as it
    // was, and an operator who ships them daily should not miss a day for it.
    let anchored = if anchors {
        write_anchors(&m, config.partition_statement, io).await
    } else {
        Ok(())
    };
    // Only the first failure is the command's error; a failed anchor step behind a failed partition
    // step is still reported.
    if let Err(e) = &anchored
        && (result.is_err() || !report.failed.is_empty())
    {
        writeln!(io.err, "{e}")?;
    }
    if let Err(e) = result {
        return Err(CliError::Maintain(format!(
            "zn maintain stopped: {e}; the steps reported above stay done and the next run goes \
             on from there"
        )));
    }
    if let Some(first) = report.failed.first() {
        return Err(CliError::Maintain(format!(
            "zn maintain: {} partition step(s) failed, each reported above (the first: {first}); \
             the other steps ran, and the next run tries the failed ones again",
            report.failed.len()
        )));
    }
    anchored?;
    unlocked?;
    Ok(0)
}

/// The retention of every table that has one, from its setting, every setting checked; a table of
/// [`HELD`] is left out, so nothing of it is dropped.
fn keep(tables: &[Table], env: &Env) -> Result<Vec<(&'static str, KeepMonths)>, CliError> {
    let mut keep = Vec::new();
    for table in tables {
        let Some(k) = table.keep else {
            continue;
        };
        let months = k.from_vars(|v| env.var(v))?;
        if !HELD.contains(&table.name) {
            keep.push((table.name, months));
        }
    }
    Ok(keep)
}

/// One stderr line per object the run touched and per step that failed, or one saying nothing was
/// needed.
///
/// # Errors
/// `ZN-C710`.
pub fn write_report(out: &mut dyn Write, r: &Report) -> Result<(), CliError> {
    if r.is_empty() && r.failed.is_empty() {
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
    write_failures(out, r)
}

/// One line per failed partition step, and one per table left without the partition of the current
/// or the next month; nothing when every step ran.
///
/// # Errors
/// `ZN-C710`.
pub fn write_failures(out: &mut dyn Write, r: &Report) -> Result<(), CliError> {
    for e in &r.failed {
        writeln!(out, "failed: {e}")?;
    }
    for table in &r.short {
        writeln!(
            out,
            "short: {table} has no partition for the current or the next month"
        )?;
    }
    Ok(())
}

// ── The audit anchors (docs/decisions.md 7.7 "Anchors") ──

/// Every tenant's audit anchor on stdout, one line each, page after page to the last tenant (never
/// capped), then `anchors: N written` on stderr.
///
/// # Errors
/// `ZN-C723` naming the database error (the anchors written before it stay written), `ZN-C710`.
async fn write_anchors(
    m: &Migrator,
    statement: zn_sql::partition::StatementLimit,
    io: &mut Io<'_>,
) -> Result<(), CliError> {
    let mut after = 0;
    let mut written = 0_u64;
    loop {
        let (anchors, next) = m.audit_anchors(after, statement).await.map_err(|e| {
            CliError::Anchors(format!(
                "zn maintain wrote {written} audit anchor(s), then stopped: {e}; run it again"
            ))
        })?;
        for anchor in &anchors {
            writeln!(io.out, "{}", anchor.line())?;
            written += 1;
        }
        match next {
            Some(n) => after = n,
            None => break,
        }
    }
    writeln!(io.err, "anchors: {written} written")?;
    Ok(())
}

// ── Held retention (docs/decisions.md 7.7, until the audit log's part 2) ──

/// One stderr line per table of `tables` whose retention is held ([`HELD`]), naming its setting.
///
/// # Errors
/// `ZN-C710`.
pub fn write_held(out: &mut dyn Write, tables: &[Table]) -> Result<(), CliError> {
    for table in tables.iter().filter(|t| HELD.contains(&t.name)) {
        if let Some(k) = table.keep {
            writeln!(
                out,
                "retention held: {} drops no partition past {} yet; the audit log's retention \
                 arrives with its drop records (part 2)",
                table.name, k.var
            )?;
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
            ..Report::default()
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
    fn failed_steps_and_short_tables_are_reported_even_when_nothing_changed() -> Result<(), CliError>
    {
        let r = Report {
            failed: vec![zn_sql::partition::PartitionError::Shape {
                table: "t".into(),
                why: "w".into(),
            }],
            short: vec!["t".into()],
            ..Report::default()
        };
        let mut out = Vec::new();
        write_report(&mut out, &r)?;
        assert_eq!(
            String::from_utf8_lossy(&out),
            "failed: ZN-M153: partitioned table t: w\nshort: t has no partition for the current or \
             the next month\n"
        );
        let mut out = Vec::new();
        write_failures(&mut out, &Report::default())?;
        assert!(out.is_empty(), "{out:?}");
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

    #[test]
    fn the_audit_logs_retention_is_held_but_its_setting_still_checked() -> Result<(), CliError> {
        let env = |keep: &str| {
            Env::new(
                std::path::PathBuf::from("."),
                std::collections::BTreeMap::from([(
                    "ZN_AUDIT_KEEP_MONTHS".to_owned(),
                    keep.to_owned(),
                )]),
            )
        };
        let names = |kept: Vec<(&'static str, KeepMonths)>| {
            kept.iter().map(|(t, k)| (*t, k.get())).collect::<Vec<_>>()
        };
        assert_eq!(names(keep(TABLES, &env("1"))?), vec![]);
        let err = keep(TABLES, &env("0")).map_err(|e| e.to_string());
        assert!(
            err.as_ref()
                .is_err_and(|e| e.starts_with("ZN-M152: ZN_AUDIT_KEEP_MONTHS")),
            "{err:?}"
        );
        // Another table keeps its retention.
        let other = Table {
            name: "zn_t_other",
            ..zn_sql::audit::TABLE
        };
        let kept = keep(&[other, zn_sql::audit::TABLE], &env("2"))?;
        assert_eq!(names(kept), vec![("zn_t_other", 2)]);
        let mut out = Vec::new();
        write_held(&mut out, &[other, zn_sql::audit::TABLE])?;
        assert_eq!(
            String::from_utf8_lossy(&out),
            "retention held: zn_audit drops no partition past ZN_AUDIT_KEEP_MONTHS yet; the audit \
             log's retention arrives with its drop records (part 2)\n"
        );
        Ok(())
    }
}
