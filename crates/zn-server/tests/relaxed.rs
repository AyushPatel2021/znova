//! A field made optional while an old instance serves (docs/decisions.md section 3 "A field made
//! optional during a rolling deploy"), against Postgres 18 as `zn_app`. The test server is the old
//! instance: its manifests say `demo:item.title` is required.
//!
//! 1. With a fresh view that does not list `title`, a continued page trusts it (the row comparison
//!    goes out); the install run records the column, the view's refresh reads it in one statement,
//!    `NOT NULL` goes and rows without a title arrive: a walk in either direction still reads every
//!    row once, the new ones included.
//! 2. A view too old to trust on this machine, or none at all, fails closed: the walk reads every
//!    row, and no row comparison goes out. One this machine still trusts but the database's clock
//!    does not is refused by the database, and the same page goes out closed.
//! 3. A server whose G is larger than the stored one trusts only the stored one; no mark, no trust.
//! 4. A full page of relaxed columns asks once more (10,000 in two statements); a failed refresh
//!    keeps the last view (`ZN-H538`).
mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{ACME, Result, Server, USER, control_role, relaxed_reading};
use serde_json::{Value as Json, json};
use zn_server::relaxed::{self, Reading, Relaxed};
use zn_sql::control::MAX_RELAXED_LIMIT;
use zn_testkit::{Budget, measure};

const ONE: Budget = Budget {
    statements: 1,
    round_trips: 1,
};

/// A page the database refused and sent again closed.
const TWO: Budget = Budget {
    statements: 2,
    round_trips: 2,
};

/// The test server (the relaxed columns, their mark and guard migrated, the view read as a start
/// does), its view read once more in one statement, and 30 items of user 7 under 5 titles.
async fn old_instance() -> Result<Server> {
    let s = Server::new().await?;
    let (read, sent) = measure(relaxed::start(&s.state, &relaxed_reading())).await;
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
    let (count, sent) = measure(relaxed::refresh(&s.state, &relaxed_reading())).await;
    ONE.check(what, sent)?;
    Ok(count?)
}

fn ids(list: &Json) -> Vec<i64> {
    list.as_array().map_or_else(Vec::new, |l| {
        l.iter().filter_map(|r| r["id"].as_i64()).collect()
    })
}

/// Every id from `order`'s walk in pages of 7, each page one statement and each continued page
/// `continued`.
async fn walk(s: &Server, order: &Json, continued: Budget) -> Result<Vec<i64>> {
    let mut body = json!({ "order": order, "fields": ["title"], "limit": 7 });
    let mut all = Vec::new();
    loop {
        let (answer, sent) = measure(s.post(ACME, USER, "demo:item", "search", &body)).await;
        let (status, found) = answer?;
        if status != StatusCode::OK {
            return Err(format!("{body}: {status} {found}").into());
        }
        let budget = if body.get("after").is_some() {
            continued
        } else {
            ONE
        };
        budget.check("a page", sent)?;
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
    walked_in(s, order, want, ONE).await
}

/// [`walked`], each continued page within `continued`.
async fn walked_in(s: &Server, order: &Json, want: usize, continued: Budget) -> Result<bool> {
    s.owner("SELECT pg_stat_statements_reset()").await?;
    once(&walk(s, order, continued).await?, want)?;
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
        // Read before the record, its refreshes failing since: this machine's trust has passed
        // (a trust of 0 ms ends at the read's own instant).
        s.state.replace_relaxed(Relaxed::read(
            [],
            Instant::now(),
            Some(("infinity".to_owned(), 0)),
        ));
        let before = s.state.relaxed_stats();
        assert!(!walked(&s, &up, 30).await?, "stale: closed");
        relax(&s).await?;
        drop_not_null(&s).await?;
        assert!(!walked(&s, &up, 35).await?, "stale, across the relax");
        s.state.replace_relaxed(Relaxed::none());
        assert!(!walked(&s, &up, 35).await?, "no view: closed");
        let after = s.state.relaxed_stats();
        assert_eq!(after.trusted, before.trusted, "nothing trusted");
        assert!(
            after.closed >= before.closed + 3 * 4,
            "every continued page closed"
        );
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
        let (count, sent) = measure(relaxed::refresh(&s.state, &relaxed_reading())).await;
        two.check("a full page", sent)?;
        assert_eq!(count?, MAX_RELAXED_LIMIT as usize);
        let before = s.state.relaxed();
        let control = control_role()?;
        s.owner(&format!(
            "REVOKE SELECT ON zn_relaxed_column FROM \"{}\"",
            control.ident().as_str()
        ))
        .await?;
        let failed = relaxed::refresh(&s.state, &relaxed_reading()).await.err();
        let text = failed.map_or_else(String::new, |e| e.to_string());
        assert!(
            text.starts_with("ZN-H538: the relaxed columns could not be read"),
            "{text}"
        );
        assert_eq!(*s.state.relaxed(), *before, "the last view stays");
        Ok(())
    })?
}

#[test]
fn a_view_the_database_no_longer_trusts_sends_the_closed_page() -> Result {
    zn_sql::block_on(async {
        let s = old_instance().await?;
        let up = json!([{ "field": "title" }]);
        relax(&s).await?;
        drop_not_null(&s).await?;
        // This machine still trusts it for a day; the database's instant has long passed (a host
        // clock running behind, or a page queued in a pooler past the instant).
        s.state.replace_relaxed(Relaxed::read(
            [],
            Instant::now(),
            Some(("-infinity".to_owned(), 86_400_000)),
        ));
        let before = s.state.relaxed_stats();
        // Every continued page: the trusted statement, refused, then the closed one.
        assert!(!walked_in(&s, &up, 35, TWO).await?, "refused: closed");
        let after = s.state.relaxed_stats();
        assert!(
            after.refused >= before.refused + 4,
            "every continued page refused"
        );
        assert_eq!(after.trusted, before.trusted);
        Ok(())
    })?
}

/// The trust (ms) a server of G `wait` reads under the stored mark.
async fn trust_ms(s: &Server, wait: Duration) -> Result<Option<i64>> {
    let reading = Reading {
        wait,
        ..relaxed_reading()
    };
    let (_, trust) = relaxed::read(s.state.control(), &reading).await?;
    Ok(trust.map(|(_, ms)| ms))
}

#[test]
fn a_server_trusts_the_lesser_of_its_wait_and_the_stored_one() -> Result {
    zn_sql::block_on(async {
        let s = old_instance().await?;
        s.owner("UPDATE zn_relaxed_mark SET wait_ms = 20000")
            .await?;
        // A server with a larger G than the run's trusts only the stored one: 20 s less the
        // statement timeout (8 s) and the margin (1 s).
        assert_eq!(trust_ms(&s, Duration::from_mins(1)).await?, Some(11_000));
        // A smaller one trusts its own.
        assert_eq!(trust_ms(&s, Duration::from_secs(15)).await?, Some(6_000));
        // The page carries the database's instant: the read's transaction start plus the trust.
        let reading = Reading {
            wait: Duration::from_mins(1),
            ..relaxed_reading()
        };
        // 11 s of trust is short of 3.2 refreshes of 10 s: logged (ZN-H660) and counted.
        let short = s.state.relaxed_stats().short_trusts;
        relaxed::start(&s.state, &reading)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(s.state.relaxed_stats().short_trusts, short + 1);
        let view = s.state.relaxed();
        let until = view.trust().ok_or("a trust")?.until_db.to_owned();
        s.owner(&format!(
            "DO $zn$ BEGIN IF NOT ('{until}'::timestamptz - now() BETWEEN interval '5 s' \
             AND interval '11 s') THEN RAISE EXCEPTION 'until %', '{until}'; END IF; END $zn$"
        ))
        .await?;
        // A trust long enough is not counted.
        s.owner("UPDATE zn_relaxed_mark SET wait_ms = 50000")
            .await?;
        relaxed::start(&s.state, &reading)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(s.state.relaxed_stats().short_trusts, short + 1, "41 s");
        // No mark (no run of a framework with the view): no trust, every page closed.
        s.owner("DELETE FROM zn_relaxed_mark").await?;
        assert_eq!(trust_ms(&s, Duration::from_mins(1)).await?, None);
        relaxed::start(&s.state, &reading)
            .await
            .map_err(|e| e.to_string())?;
        assert!(s.state.relaxed().trust().is_none());
        assert!(
            !walked(&s, &json!([{ "field": "title" }]), 30).await?,
            "no mark: closed"
        );
        Ok(())
    })?
}

/// The continued pages of `path` (`body` first, then its `next` cursors), each one statement;
/// returns how many pages continued.
async fn pages_of(s: &Server, path: &str, body: &Json) -> Result<u64> {
    let mut body = body.clone();
    let mut continued = 0;
    loop {
        let (answer, sent) =
            measure(s.call(Method::POST, ACME, path, Some(USER), Some(&body))).await;
        let (status, page) = answer?;
        if status != StatusCode::OK {
            return Err(format!("{path} {body}: {status} {page}").into());
        }
        ONE.check("a page", sent)?;
        match &page["next"] {
            Json::String(next) => {
                body["after"] = json!(next);
                continued += 1;
            }
            _ => return Ok(continued),
        }
    }
}

/// Continued pages that never trust a view: groups by a required field count as closed; a related
/// list ordered by id has no key a view could loosen, so its pages are not counted.
#[test]
fn continued_group_pages_count_as_closed_and_id_ordered_lists_not_at_all() -> Result {
    zn_sql::block_on(async {
        let s = old_instance().await?;
        assert!(s.state.relaxed().trust().is_some(), "a fresh view");
        let before = s.state.relaxed_stats();
        // 5 titles in pages of 2: two continued pages.
        let groups = pages_of(
            &s,
            "/api/v1/models/demo:item/group",
            &json!({ "group_by": ["title"], "limit": 2 }),
        )
        .await?;
        assert_eq!(groups, 2);
        let after = s.state.relaxed_stats();
        assert_eq!(
            (after.closed, after.trusted, after.refused),
            (before.closed + 2, before.trusted, before.refused)
        );
        // An item with 5 notes, listed 2 at a time by id.
        let id = s
            .create(ACME, USER, "demo:item", &json!({ "title": "Noted" }))
            .await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_note (tenant_id, item, text)
               SELECT {t}, {id}, 'n' || g FROM generate_series(1, 5) AS g"
        ))
        .await?;
        let notes = pages_of(
            &s,
            &format!("/api/v1/models/demo:item/records/{id}/related/notes"),
            &json!({ "limit": 2 }),
        )
        .await?;
        assert_eq!(notes, 2);
        assert_eq!(
            s.state.relaxed_stats().closed,
            after.closed,
            "by id: not counted"
        );
        Ok(())
    })?
}
