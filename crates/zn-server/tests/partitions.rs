//! The partition headroom while serving (docs/decisions.md 7.7 "Headroom", CLAUDE.md rules 17 and
//! 20), against Postgres 18 as `zn_app`, over a test-only partitioned table (`zn_t_log`; no
//! framework table is partitioned yet):
//!
//! 1. a read sends exactly one catalog statement in one round trip, whatever the number of
//!    partitions;
//! 2. with no partition for next month readiness answers `200` with `"status": "degraded"` and the
//!    table's headroom is reported; once next month is made the next read makes it ready again;
//! 3. a table with no partition at all, or missing, is short too;
//! 4. a read that fails or runs past its deadline keeps the last view and is counted as failed.
mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::{ACME, Result, Server, app_role};
use zn_server::partitions;
use zn_sql::ddl::{Column, ColumnType, TableColumn};
use zn_sql::partition::{Month, Table, unix_now};
use zn_testkit::{Budget, measure};

const DEADLINE: Duration = Duration::from_secs(10);

const LOG: Table = Table {
    name: "zn_t_log",
    key: "at",
    primary_key: "zn_t_log__pk",
    key_columns: &["tenant_id", "at"],
    indexes: &[],
    keep: None,
};
const NONE: Table = Table {
    name: "zn_t_none",
    ..LOG
};
/// A name Postgres refuses in a JSON text (a NUL), so the read itself fails.
const BAD: Table = Table {
    name: "zn_t_bad\u{0}",
    ..LOG
};

fn column(name: &str, ty: ColumnType) -> Result<TableColumn> {
    Ok(TableColumn::Plain(Column {
        name: zn_sql::Ident::new(name)?,
        ty,
        not_null: true,
        default: None,
    }))
}

async fn ready(s: &Server) -> Result<(StatusCode, String)> {
    let (status, body) = s
        .call(Method::GET, ACME, "/health/ready", None, None)
        .await?;
    Ok((
        status,
        body["status"].as_str().unwrap_or_default().to_owned(),
    ))
}

/// One read of `tables`, measured: exactly one statement in one round trip.
async fn read(s: &Server, tables: &[Table], what: &str) -> Result<Vec<partitions::TableHeadroom>> {
    let (view, sent) = measure(partitions::refresh(&s.state, tables, DEADLINE, unix_now())).await;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check(what, sent)?;
    Ok(view?)
}

#[test]
fn under_a_month_of_headroom_readiness_is_degraded_and_one_statement_reads_it() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let app = app_role()?;
        let parent = LOG.create(
            vec![
                column("tenant_id", ColumnType::Bigint)?,
                column("at", ColumnType::Timestamptz)?,
            ],
            vec![],
            &app,
        )?;
        s.owner(&parent.unit()).await?;
        assert_eq!(
            ready(&s).await?,
            (StatusCode::OK, "ready".to_owned()),
            "never read"
        );

        let view = read(&s, &[LOG], "a read of a table without partitions").await?;
        assert!(view[0].short, "{view:?}");
        assert_eq!(ready(&s).await?, (StatusCode::OK, "degraded".to_owned()));

        let now = Month::now();
        // Months behind and the current one: still no partition for next month.
        for back in (0..=12).rev() {
            s.owner(&LOG.partition(now.minus(back), &app)?.unit())
                .await?;
        }
        let view = read(&s, &[LOG], "a read over 13 partitions").await?;
        assert!(view[0].short, "{view:?}");
        assert!(
            view[0].seconds > 0 && view[0].seconds <= 31 * 86_400,
            "{view:?}"
        );
        let (status, body) = s
            .call(Method::GET, ACME, "/health/ready", None, None)
            .await?;
        assert_eq!(status, StatusCode::OK, "degraded is still in rotation");
        assert_eq!(body["status"], "degraded");
        assert_eq!(
            body["reason"],
            "partition headroom under one month: run zn maintain"
        );

        // Next month made: ready at the next read, with a month or more of headroom.
        s.owner(&LOG.partition(now.plus(1), &app)?.unit()).await?;
        let view = read(&s, &[LOG], "a read with next month made").await?;
        assert!(!view[0].short, "{view:?}");
        assert!(view[0].seconds >= 28 * 86_400, "{view:?}");
        assert_eq!(ready(&s).await?, (StatusCode::OK, "ready".to_owned()));
        let counted = s.state.partition_stats();
        assert_eq!((counted.reads, counted.failures), (3, 0));
        assert_eq!(counted.tables[0].table, "zn_t_log");

        // A declared table missing from the database is short as well.
        let view = read(&s, &[LOG, NONE], "a read of two tables").await?;
        assert_eq!(
            view.iter().map(|t| (t.table, t.short)).collect::<Vec<_>>(),
            [("zn_t_log", false), ("zn_t_none", true)]
        );
        assert_eq!(ready(&s).await?, (StatusCode::OK, "degraded".to_owned()));
        Ok(())
    })?
}

#[test]
fn a_failed_or_late_read_keeps_the_last_view_and_counts_the_failure() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let view = read(&s, &[NONE], "a read of a missing table").await?;
        assert!(view[0].short, "{view:?}");
        let before = s.state.partition_stats();
        assert_eq!((before.reads, before.failures), (1, 0));
        // The database refuses the read: a table name Postgres cannot hold (NUL in its JSON).
        let failed = partitions::refresh(&s.state, &[BAD], DEADLINE, unix_now()).await;
        let Err(partitions::Failed::Db(e)) = failed else {
            return Err(format!("the read should have failed: {failed:?}").into());
        };
        assert_eq!(e.sqlstate(), Some("22P05"), "{e}");
        // No time at all: the read cannot answer within its deadline.
        let late = partitions::refresh(&s.state, &[LOG], Duration::ZERO, unix_now()).await;
        assert!(
            matches!(late, Err(partitions::Failed::Timeout(d)) if d.is_zero()),
            "{late:?}"
        );
        let after = s.state.partition_stats();
        assert_eq!((after.reads, after.failures), (1, 2));
        assert_eq!(after.tables, before.tables, "the last view stays");
        assert_eq!(ready(&s).await?, (StatusCode::OK, "degraded".to_owned()));
        Ok(())
    })?
}
