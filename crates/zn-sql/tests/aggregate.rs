//! The aggregate share against Postgres 18, as `zn_app` (`docs/decisions.md` section 8 "Aggregate
//! share", #606): a group or an exact count takes a slot of the request pool's share before
//! anything is sent, a page never does; a tenant at its share is refused with nothing sent while
//! another tenant's aggregate and every tenant's pages go on; a dropped read gives its slot back.
//! Proved by counters and zero waits, never by a wall-clock bound.
mod common;

use std::error::Error;
use std::time::Duration;

use common::{col, items, setup, table};
use zn_sql::db::{AggregateSetting, AggregateShare};
use zn_sql::query::{Agg, Aggregate, Cond, Names, Read, TenantId, Value};
use zn_sql::{Db, DbConfig, DbError};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The shared schema plus a view whose every row sleeps 20 s, so an aggregate over it holds its
/// slot until the test drops it.
fn schema() -> String {
    setup()
        + r"
CREATE FUNCTION slow(seconds float8) RETURNS int8 LANGUAGE sql VOLATILE
  AS 'SELECT 1::int8 FROM pg_sleep(seconds)';
CREATE VIEW demo_stuck WITH (security_invoker = true) AS
  SELECT i.tenant_id, i.id, slow(20) AS waited FROM demo_item AS i;
"
}

/// A request pool of 4 scanners with a share of 2 slots, 1 per tenant, refusing at once.
async fn pool(t: &TestDb) -> Result<Db> {
    let mut c = DbConfig::requests(t.app_url());
    c.aggregates = AggregateSetting::Share(AggregateShare {
        in_flight: 2,
        per_tenant: 1,
        wait: Duration::ZERO,
    });
    Ok(Db::connect(&c).await?)
}

/// `count(*)` of `tenant`'s rows of `view`: an exact count.
fn count(tenant: i64, view: &str) -> Aggregate {
    Aggregate {
        tenant: TenantId(tenant),
        from: table(view, "l"),
        group_by: vec![],
        measures: vec![(Agg::Count, None)],
        filter: Cond::True,
        limit: None,
        masks: Vec::new(),
    }
}

/// A first page of `tenant`'s items with its capped count.
fn page(tenant: i64) -> Read {
    Read {
        root: zn_sql::query::Select {
            limit: Some(10),
            ..items(tenant, &["id"], Cond::True)
        },
        refs: vec![],
        files: vec![],
        nested: vec![],
        count: Some(100),
        names: Names::default(),
        keyset: None,
        arms: vec![],
        masks: Vec::new(),
    }
}

/// Starts an exact count over the stuck view for `tenant` and waits until the share holds `held`
/// slots, so the count holds one.
async fn hold(db: &Db, tenant: i64, held: u32) -> Result<tokio::task::JoinHandle<()>> {
    let task = tokio::spawn({
        let db = db.clone();
        async move {
            let _ = db.aggregate(&count(tenant, "demo_stuck")).await;
        }
    });
    // A hang guard, never a bound on time: a count that never takes its slot fails the test.
    for _ in 0..4_000 {
        if db.aggregates().is_some_and(|s| s.in_use >= held) {
            return Ok(task);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    task.abort();
    Err("the exact count never took a slot of the share".into())
}

fn busy(e: Option<&DbError>) -> Option<bool> {
    match e {
        Some(DbError::AggregateBusy { tenant_share, .. }) => Some(*tenant_share),
        _ => None,
    }
}

#[tokio::test]
async fn a_tenant_at_its_share_is_refused_while_others_go_on() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t).await?;
    let one = hold(&db, 1, 1).await?;
    // Tenant 1 holds its share: its next exact count and its next group are refused, nothing sent.
    let (refused, sent) = measure(db.aggregate(&count(1, "demo_item"))).await;
    let refused = refused.err();
    assert_eq!(busy(refused.as_ref()), Some(true), "{refused:?}");
    assert_eq!(refused.as_ref().map(DbError::code), Some("ZN-S337"));
    Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("a refused exact count", sent)?;
    let answers = db.answers().in_use;
    let group = Aggregate {
        group_by: vec![col("l", "active")],
        ..count(1, "demo_item")
    };
    let (refused, sent) = measure(db.groups(&group)).await;
    assert_eq!(busy(refused.err().as_ref()), Some(true));
    assert_eq!(sent.statements, 0);
    assert_eq!(db.answers().in_use, answers, "no answer memory taken");
    // Tenant 2's exact count takes the other slot at once.
    let counted = db.aggregate(&count(2, "demo_item")).await?;
    assert_eq!(counted, vec![vec![Some(Value::Int(2))]]);
    // Tenant 1's page goes on beside its own aggregate: a page takes no slot.
    let (rows, sent) = measure(db.read(&page(1))).await;
    assert_eq!(rows?.count.map(|c| c.n), Some(3));
    assert_eq!(sent.statements, 1);
    let s = db.aggregates().ok_or("a share")?;
    assert_eq!(
        (s.in_use, s.waiters, s.busy_key, s.busy_total),
        (1, 0, 2, 0)
    );
    one.abort();
    let _ = one.await;
    Ok(())
}

#[tokio::test]
async fn with_every_slot_held_pages_still_get_a_scanner_without_waiting() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t).await?;
    let one = hold(&db, 1, 1).await?;
    let two = hold(&db, 2, 2).await?;
    // A third tenant's aggregate: every slot is in use.
    let refused = db.aggregate(&count(3, "demo_item")).await.err();
    assert_eq!(busy(refused.as_ref()), Some(false), "{refused:?}");
    // The other half of the scanners serves every tenant's pages, none of them waiting.
    let before = db.lanes().range;
    assert_eq!(before.in_use, 2, "the two aggregates' scanners");
    for tenant in [1, 2, 3] {
        let rows = db.read(&page(tenant)).await?;
        assert!(rows.count.is_some());
        db.select(&items(tenant, &["id"], Cond::True)).await?;
    }
    let after = db.lanes().range;
    assert_eq!(
        (after.waits, after.busy),
        (before.waits, before.busy),
        "no page waited for a scanner"
    );
    let s = db.aggregates().ok_or("a share")?;
    assert_eq!((s.in_use, s.busy_total), (2, 1));
    // Dropping the holders gives every slot back; the next aggregate is let through at once.
    one.abort();
    two.abort();
    let _ = (one.await, two.await);
    let s = db.aggregates().ok_or("a share")?;
    assert_eq!((s.in_use, s.waiters, s.keys), (0, 0, 0));
    let counted = db.aggregate(&count(1, "demo_item")).await?;
    assert_eq!(counted, vec![vec![Some(Value::Int(3))]]);
    Ok(())
}

#[tokio::test]
async fn only_whole_statements_meet_the_share() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = t.db();
    let scope = || zn_obs::Begin::new(zn_obs::Channel::Local);
    // The request pool shares by its lane: the test pool's 3 scanners give 1 slot.
    let s = db.aggregates().ok_or("the request pool has a share")?;
    assert_eq!((s.total, s.per_key), (1, 1));
    let (counted, done) = zn_obs::scope(scope(), db.aggregate(&count(1, "demo_item"))).await;
    assert_eq!(counted?, vec![vec![Some(Value::Int(3))]]);
    assert_eq!(done.aggregates.admitted, 1, "an exact count");
    let group = Aggregate {
        group_by: vec![col("l", "active")],
        limit: Some(1),
        ..count(1, "demo_item")
    };
    let (groups, done) = zn_obs::scope(scope(), db.groups(&group)).await;
    assert_eq!(groups?.rows.len(), 1);
    assert_eq!(done.aggregates.admitted, 1, "a page of groups");
    let (rows, done) = zn_obs::scope(scope(), db.read(&page(1))).await;
    assert_eq!(rows?.count.map(|c| c.n), Some(3));
    let (_, point) = zn_obs::scope(
        scope(),
        db.select(&items(
            1,
            &["id"],
            Cond::Cmp {
                col: col("l", "id"),
                op: zn_sql::query::CmpOp::Eq,
                value: Value::Int(1),
            },
        )),
    )
    .await;
    assert!(
        !done.aggregates.any() && !point.aggregates.any(),
        "a page with its capped count, and a point read"
    );
    // A pool without a share lets every aggregate through without counting it.
    let mut c = DbConfig::requests(t.app_url());
    c.aggregates = AggregateSetting::Off;
    let off = Db::connect(&c).await?;
    assert!(off.aggregates().is_none());
    let (_, done) = zn_obs::scope(scope(), off.aggregate(&count(1, "demo_item"))).await;
    assert!(!done.aggregates.any());
    Ok(())
}
