//! A field made optional while an old instance serves (docs/decisions.md section 3 "A field made
//! optional during a rolling deploy"), against Postgres 18 as `zn_app`. The test server is the old
//! instance: its manifests say `demo:item.title` is required.
//!
//! 1. With a fresh view that does not list `title`, a continued page trusts it (the row comparison
//!    goes out); the install run records the column, the view's refresh reads it in one statement,
//!    `NOT NULL` goes and rows without a title arrive: a walk in either direction still reads every
//!    row once, the new ones included.
//! 2. A view too old to trust (its refreshes failed since before the record), or none at all, fails
//!    closed: the walk reads every row, and no row comparison goes out.
//! 3. A full page of relaxed columns asks once more (10,000 in two statements); a failed refresh
//!    keeps the last view (`ZN-H538`).
mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::{ACME, Result, Server, USER, control_role};
use serde_json::{Value as Json, json};
use zn_server::relaxed::{self, Relaxed};
use zn_sql::control::MAX_RELAXED_LIMIT;
use zn_sql::ddl::FrameworkMigration;
use zn_testkit::{Budget, measure};

const DEADLINE: Duration = Duration::from_secs(10);
/// G as the defaults have it.
const WAIT: Duration = Duration::from_secs(30);
/// The range statement timeout as the defaults have it.
const STATEMENT: Duration = Duration::from_secs(8);

/// How long a view is trusted under the defaults: G less the statement timeout and the margin.
fn trust() -> Duration {
    relaxed::trust(WAIT, STATEMENT)
}

const ONE: Budget = Budget {
    statements: 1,
    round_trips: 1,
};

/// The test server with the relaxed columns' tables and the control role's read migrated, the view
/// read once as a start does, and 30 items of user 7 under 5 titles.
async fn old_instance() -> Result<Server> {
    let s = Server::new().await?;
    let lists = [
        vec![FrameworkMigration {
            id: zn_install::schema::RELAXED_MIGRATION,
            ops: zn_sql::control::relaxed_tables()?,
        }],
        zn_server::migrate::relaxed_reads(&control_role()?)?,
    ];
    let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
    assert_eq!(
        applied,
        ["install-0007-relaxed", "server-0005-relaxed-reads"]
    );
    let (read, sent) = measure(relaxed::start(&s.state, DEADLINE, trust())).await;
    ONE.check("the start's read", sent)?;
    assert_eq!(read?, 0);
    let t = s.acme.0;
    s.owner(&format!(
        "INSERT INTO demo_item (tenant_id, title, created_by)
           SELECT {t}, 'item ' || g % 5, 7 FROM generate_series(1, 30) AS g"
    ))
    .await?;
    s.owner("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await?;
    // The host and the caller's zone are read once, before the measured pages.
    s.post(ACME, USER, "demo:item", "search", &json!({ "limit": 1 }))
        .await?;
    Ok(s)
}

/// What an install run of the next release does while the old instance serves: records `title`,
/// then (G later) drops its `NOT NULL`; the new release's instances then save 5 items without one.
async fn relax(s: &Server) -> Result {
    s.owner(
        "INSERT INTO zn_relaxed_column (table_name, column_name, release_id) \
         VALUES ('demo_item', 'title', 2)",
    )
    .await
}

async fn drop_not_null(s: &Server) -> Result {
    let t = s.acme.0;
    s.owner(&format!(
        "ALTER TABLE demo_item ALTER COLUMN title DROP NOT NULL;
         INSERT INTO demo_item (tenant_id, title, created_by)
           SELECT {t}, NULL, 7 FROM generate_series(1, 5)"
    ))
    .await
}

/// One refresh in one statement; returns how many columns the view holds.
async fn refresh(s: &Server, what: &str) -> Result<usize> {
    let (count, sent) = measure(relaxed::refresh(&s.state, DEADLINE, trust())).await;
    ONE.check(what, sent)?;
    Ok(count?)
}

fn ids(list: &Json) -> Vec<i64> {
    list.as_array().map_or_else(Vec::new, |l| {
        l.iter().filter_map(|r| r["id"].as_i64()).collect()
    })
}

/// Every id from `order`'s walk in pages of 7, each page one statement.
async fn walk(s: &Server, order: &Json) -> Result<Vec<i64>> {
    let mut body = json!({ "order": order, "fields": ["title"], "limit": 7 });
    let mut all = Vec::new();
    loop {
        let (answer, sent) = measure(s.post(ACME, USER, "demo:item", "search", &body)).await;
        let (status, found) = answer?;
        if status != StatusCode::OK {
            return Err(format!("{body}: {status} {found}").into());
        }
        ONE.check("a page", sent)?;
        all.extend(ids(&found["records"]));
        match &found["next"] {
            Json::String(next) => body["after"] = json!(next),
            _ => return Ok(all),
        }
    }
}

/// Every id once, `want` in all.
fn once(found: &[i64], want: usize) -> Result {
    let unique: BTreeSet<i64> = found.iter().copied().collect();
    if unique.len() != found.len() || found.len() != want {
        return Err(format!(
            "{} rows, {} distinct, want {want}",
            found.len(),
            unique.len()
        )
        .into());
    }
    Ok(())
}

/// Whether a statement over `demo_item` holding `needle` ran since the last reset.
async fn ran_statement_with(s: &Server, needle: &str) -> bool {
    s.owner(&format!(
        "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stat_statements p JOIN pg_database d \
         ON d.oid = p.dbid WHERE d.datname = current_database() AND p.query LIKE 'SELECT%' \
         AND p.query LIKE '%demo_item%' AND strpos(p.query, '{needle}') > 0) \
         THEN RAISE EXCEPTION 'no such statement'; END IF; END $zn$"
    ))
    .await
    .is_ok()
}

/// A walk of `order`, every row once (`want`), and whether its pages sent the row comparison.
async fn walked(s: &Server, order: &Json, want: usize) -> Result<bool> {
    s.owner("SELECT pg_stat_statements_reset()").await?;
    once(&walk(s, order).await?, want)?;
    Ok(ran_statement_with(s, ") > (").await || ran_statement_with(s, ") < (").await)
}

#[test]
fn an_old_instance_reads_every_row_across_a_relax() -> Result {
    zn_sql::block_on(async {
        let s = old_instance().await?;
        let up = json!([{ "field": "title" }]);
        let down = json!([{ "field": "title", "desc": true }]);
        // A fresh view without `title`: the page trusts it.
        assert!(walked(&s, &up, 30).await?, "trusted: the row comparison");
        assert!(walked(&s, &down, 30).await?, "trusted, descending");
        // The run records the column; the refresh reads it before NOT NULL goes.
        relax(&s).await?;
        assert_eq!(refresh(&s, "the record").await?, 1);
        assert!(s.state.relaxed().contains("demo_item", "title"));
        drop_not_null(&s).await?;
        // Every row once, the 5 without a title included, both ways.
        assert!(
            !walked(&s, &up, 35).await?,
            "nullable now: no row comparison"
        );
        assert!(!walked(&s, &down, 35).await?, "nullable now, descending");
        Ok(())
    })?
}

#[test]
fn a_view_too_old_to_trust_or_none_fails_closed() -> Result {
    zn_sql::block_on(async {
        let s = old_instance().await?;
        let up = json!([{ "field": "title" }]);
        // Read before the record, its refreshes failing since: as old as its trust.
        let long_ago = Instant::now()
            .checked_sub(trust())
            .ok_or("an instant the trust ago")?;
        s.state
            .replace_relaxed(Relaxed::read([], long_ago, trust()));
        assert!(!walked(&s, &up, 30).await?, "stale: closed");
        relax(&s).await?;
        drop_not_null(&s).await?;
        assert!(!walked(&s, &up, 35).await?, "stale, across the relax");
        s.state.replace_relaxed(Relaxed::none());
        assert!(!walked(&s, &up, 35).await?, "no view: closed");
        Ok(())
    })?
}

#[test]
fn a_full_page_asks_again_and_a_failed_refresh_keeps_the_view() -> Result {
    zn_sql::block_on(async {
        let s = old_instance().await?;
        relax(&s).await?;
        assert_eq!(refresh(&s, "one column").await?, 1);
        s.owner(&format!(
            "INSERT INTO zn_relaxed_column (table_name, column_name, release_id)
               SELECT 'many', 'c' || g, 3 FROM generate_series(2, {MAX_RELAXED_LIMIT}) AS g"
        ))
        .await?;
        let two = Budget {
            statements: 2,
            round_trips: 2,
        };
        let (count, sent) = measure(relaxed::refresh(&s.state, DEADLINE, trust())).await;
        two.check("a full page", sent)?;
        assert_eq!(count?, MAX_RELAXED_LIMIT as usize);
        let before = s.state.relaxed();
        let control = control_role()?;
        s.owner(&format!(
            "REVOKE SELECT ON zn_relaxed_column FROM \"{}\"",
            control.ident().as_str()
        ))
        .await?;
        let failed = relaxed::refresh(&s.state, DEADLINE, trust()).await.err();
        let text = failed.map_or_else(String::new, |e| e.to_string());
        assert!(
            text.starts_with("ZN-H538: the relaxed columns could not be read"),
            "{text}"
        );
        assert_eq!(*s.state.relaxed(), *before, "the last view stays");
        Ok(())
    })?
}
