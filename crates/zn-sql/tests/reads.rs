//! A screen's read in one statement ([`Read`]), against Postgres as `zn_app` (row-level security
//! applies): references joined under their scope, nested rows capped, the capped count beside the
//! page, both forms (scoped on a reader, plain in a transaction).
//!
//! Row-level security inside the joins: every joined and nested table's policy reads the tenant
//! setting through an init plan. Were one evaluated before the lateral `set_config`, that table would
//! show no rows and the joins below would come back empty; they come back full, for each tenant.
#![allow(clippy::unwrap_used)]
mod common;

use std::error::Error;

use common::{col, id, setup, table, text};
use zn_sql::db::{Counted, Joined, ReadRows};
use zn_sql::query::{
    CmpOp, Cond, Dir, Exists, Insert, Nested, OrderBy, Read, RefJoin, Select, TenantId, Value,
};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn asc(alias: &str, column: &str) -> OrderBy {
    OrderBy {
        col: col(alias, column),
        dir: Dir::Asc,
        nulls_first: false,
    }
}

fn eq(alias: &str, column: &str, v: Value) -> Cond {
    Cond::Cmp {
        col: col(alias, column),
        op: CmpOp::Eq,
        value: v,
    }
}

/// Items of `tenant` with their group joined (display `name`) under `scope` (on `t0`).
fn items_with_groups(tenant: i64, scope: &Cond) -> Read {
    Read {
        root: Select {
            tenant: TenantId(tenant),
            from: table("demo_item", "t0"),
            columns: vec![col("t0", "id"), col("t0", "name")],
            filter: Cond::True,
            order: vec![asc("t0", "id")],
            limit: None,
            offset: None,
        },
        refs: vec![RefJoin {
            column: col("t0", "group"),
            from: table("demo_group", "r1"),
            filter: scope.rebase(&id("t0"), &id("r1")),
            display: Some(id("name")),
            inner: false,
        }],
        nested: vec![],
        count: None,
    }
}

/// Groups of `tenant` with their items nested (at most `cap`), each item's group joined back.
fn groups_with_items(tenant: i64, cap: u32) -> Read {
    Read {
        root: Select {
            tenant: TenantId(tenant),
            from: table("demo_group", "t0"),
            columns: vec![col("t0", "id"), col("t0", "name")],
            filter: Cond::True,
            order: vec![asc("t0", "id")],
            limit: None,
            offset: None,
        },
        refs: vec![],
        nested: vec![Nested {
            from: table("demo_item", "n1"),
            columns: vec![col("n1", "id"), col("n1", "amount")],
            join: (col("n1", "group"), col("t0", "id")),
            filter: Cond::True,
            refs: vec![RefJoin {
                column: col("n1", "group"),
                from: table("demo_group", "r2"),
                filter: Cond::True,
                display: Some(id("name")),
                inner: true,
            }],
            order: vec![asc("n1", "id")],
            cap,
        }],
        count: Some(10),
    }
}

/// `(id, display)` of every row's first join.
fn joins(found: &ReadRows) -> Vec<(Option<i64>, Option<Value>)> {
    found
        .rows
        .iter()
        .map(|r| (r.refs[0].id, r.refs[0].display.clone()))
        .collect()
}

#[tokio::test]
async fn references_come_back_with_their_display_only_when_readable() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let all = t.db().read(&items_with_groups(1, &Cond::True)).await?;
    assert_eq!(
        joins(&all),
        vec![
            (Some(1), text("red")),
            (Some(2), text("blue")),
            (Some(2), text("blue"))
        ]
    );
    assert_eq!(all.rows[0].columns, vec![Some(Value::Int(1)), text("ada")]);
    assert_eq!(all.count, None);
    // The other tenant sees its own groups through the same joins.
    let other = t.db().read(&items_with_groups(2, &Cond::True)).await?;
    assert_eq!(
        joins(&other),
        vec![(Some(3), text("red")), (Some(4), text("blue"))]
    );
    // A scope on the target hides the records it excludes: no id, no display.
    let red = t
        .db()
        .read(&items_with_groups(
            1,
            &eq("t0", "name", Value::Text("red".into())),
        ))
        .await?;
    assert_eq!(
        joins(&red),
        vec![(Some(1), text("red")), (None, None), (None, None)]
    );
    // An `Exists` inside the target's scope correlates with the joined table: groups with an item
    // named bob (group 2 only).
    let with_bob = Cond::Exists(Box::new(Exists {
        from: table("demo_item", "t1"),
        join: vec![(col("t1", "group"), col("t0", "id"))],
        filter: eq("t1", "name", Value::Text("bob".into())),
    }));
    let bob = t.db().read(&items_with_groups(1, &with_bob)).await?;
    assert_eq!(
        joins(&bob),
        vec![
            (None, None),
            (Some(2), text("blue")),
            (Some(2), text("blue"))
        ]
    );
    Ok(())
}

#[tokio::test]
async fn nested_rows_are_capped_exact_and_counted() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let found = t.db().read(&groups_with_items(1, 1)).await?;
    assert_eq!(
        found.count,
        Some(Counted {
            n: 2,
            capped: false
        })
    );
    let red = &found.rows[0].nested[0];
    assert!(!red.more);
    assert_eq!(
        red.rows[0].columns,
        vec![Some(Value::Int(1)), Some(Value::Decimal("10.5000".into()))]
    );
    assert_eq!(
        red.rows[0].refs,
        vec![Joined {
            id: Some(1),
            display: text("red")
        }]
    );
    // Group blue has two items; the cap of one keeps the first and says there were more.
    let blue = &found.rows[1].nested[0];
    assert!(blue.more);
    assert_eq!(blue.rows.len(), 1);
    assert_eq!(blue.rows[0].columns[0], Some(Value::Int(2)));
    let all = t.db().read(&groups_with_items(1, 5)).await?;
    let ids: Vec<_> = all.rows[1].nested[0]
        .rows
        .iter()
        .map(|r| r.columns[0].clone())
        .collect();
    assert_eq!(ids, vec![Some(Value::Int(2)), Some(Value::Int(3))]);
    assert!(!all.rows[1].nested[0].more);
    // The other tenant: its own groups and items only.
    let other = t.db().read(&groups_with_items(2, 5)).await?;
    let per_group: Vec<usize> = other.rows.iter().map(|r| r.nested[0].rows.len()).collect();
    assert_eq!(per_group, vec![1, 1]);
    Ok(())
}

#[tokio::test]
async fn the_count_stops_at_its_cap_and_survives_an_empty_page() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let mut q = items_with_groups(1, &Cond::True);
    q.count = Some(2);
    q.root.limit = Some(1);
    let found = t.db().read(&q).await?;
    assert_eq!(found.count, Some(Counted { n: 2, capped: true }));
    assert_eq!(found.rows.len(), 1);
    q.count = Some(3);
    q.root.limit = Some(0);
    let empty = t.db().read(&q).await?;
    assert_eq!(
        empty.count,
        Some(Counted {
            n: 3,
            capped: false
        })
    );
    assert_eq!(empty.rows, vec![]);
    // The count follows the root filter, not the page.
    q.root.filter = eq("t0", "name", Value::Text("nobody".into()));
    q.root.limit = None;
    let none = t.db().read(&q).await?;
    assert_eq!(
        none.count,
        Some(Counted {
            n: 0,
            capped: false
        })
    );
    assert_eq!(none.rows, vec![]);
    Ok(())
}

#[tokio::test]
async fn a_transaction_reads_its_own_writes_in_one_statement() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    tx.insert(&Insert {
        tenant: TenantId(1),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("name"), id("group")],
        computed: Vec::new(),
        rows: vec![vec![text("eve"), Some(Value::Int(1))]],
        returning: vec![],
    })
    .await?;
    let mut q = groups_with_items(1, 5);
    q.root.limit = Some(1);
    let found = tx.read(&q).await?;
    tx.rollback().await?;
    assert_eq!(
        found.count,
        Some(Counted {
            n: 2,
            capped: false
        })
    );
    assert_eq!(found.rows.len(), 1);
    assert_eq!(found.rows[0].nested[0].rows.len(), 2);
    // Another tenant's read in this transaction is refused.
    let tx = t.db().begin(TenantId(1)).await?;
    let refused = tx.read(&groups_with_items(2, 5)).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-S323"));
    tx.rollback().await?;
    Ok(())
}

/// Point lookups (rows by id) are prepared once per reader and shape, in the same round trip as
/// their first run; range reads never are; a cached plan whose result type changed is prepared again.
#[tokio::test]
async fn point_lookups_are_prepared_without_an_extra_round_trip() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let db = t.db();
    let mut point = items_with_groups(1, &Cond::True);
    point.root.filter = Cond::And(vec![Cond::True, eq("t0", "id", Value::Int(1))]);
    let (first, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(joins(&first?), vec![(Some(1), text("red"))]);
    assert_eq!(
        (sent.statements, sent.prepares, sent.round_trips),
        (1, 1, 1)
    );
    assert_eq!(db.prepared(), 1);
    let (again, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(joins(&again?), vec![(Some(1), text("red"))]);
    assert_eq!(
        (sent.statements, sent.prepares, sent.round_trips),
        (1, 0, 1)
    );
    // Another id is the same text (folded, bound): nothing new to prepare.
    point.root.filter = eq("t0", "id", Value::Int(2));
    let (_, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(sent.prepares, 0);
    assert_eq!(db.prepared(), 1);
    // The same prepared text for another tenant reads that tenant's rows, and only those: the
    // tenant is a parameter, and the policies read the setting at each run.
    let mut theirs = point.clone();
    theirs.root.tenant = TenantId(2);
    theirs.root.filter = eq("t0", "id", Value::Int(4));
    let (found, sent) = zn_testkit::measure(db.read(&theirs)).await;
    assert_eq!(joins(&found?), vec![(Some(3), text("red"))]);
    assert_eq!(sent.prepares, 0);
    theirs.root.filter = eq("t0", "id", Value::Int(1));
    assert_eq!(db.read(&theirs).await?.rows, vec![]);
    // An id list is another shape.
    point.root.filter = Cond::In {
        col: col("t0", "id"),
        values: vec![Value::Int(2)],
        negated: false,
    };
    let (_, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(sent.prepares, 1);
    assert_eq!(db.prepared(), 2);
    // A range read is planned per call.
    let (_, sent) = zn_testkit::measure(db.read(&items_with_groups(1, &Cond::True))).await;
    assert_eq!(sent.prepares, 0);
    assert_eq!(db.prepared(), 2);
    // A migration changes a result type under the cached plan: the read is prepared again.
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    owner
        .script("ALTER TABLE demo_group ALTER COLUMN name TYPE varchar(80)")
        .await?;
    let (after, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(joins(&after?), vec![(Some(2), text("blue"))]);
    assert_eq!(sent.prepares, 1);
    assert_eq!(db.prepared(), 2);
    Ok(())
}
