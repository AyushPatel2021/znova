//! The readable ones of listed ids of several tables in one statement ([`Listed`], #955), against
//! Postgres as `zn_app` (row-level security applies): each table's filter and tenant hold in its own
//! branch, a number column comes back with its rows, another tenant's ids are never answered, and
//! the read is one statement in one round trip whatever the ids.
#![allow(clippy::unwrap_used)]
mod common;

use std::error::Error;

use common::{col, setup, table};
use zn_sql::query::{CmpOp, Cond, Listed, ListedRow, ListedTable, TenantId, Value};
use zn_sql::{Db, DbConfig};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Groups named `red` among `groups`, and items among `items` with their `small` column.
fn groups_and_items(tenant: i64, groups: Vec<i64>, items: Vec<i64>) -> Listed {
    Listed {
        tenant: TenantId(tenant),
        tables: vec![
            ListedTable {
                from: table("demo_group", "r"),
                filter: Cond::Cmp {
                    col: col("r", "name"),
                    op: CmpOp::Eq,
                    value: Value::Text("red".into()),
                },
                ids: groups,
                number: None,
            },
            ListedTable {
                from: table("demo_item", "r"),
                filter: Cond::True,
                ids: items,
                number: Some(col("r", "small")),
            },
        ],
    }
}

/// [`setup`] with each item's `small` ten times its id, but item 2's.
fn numbered() -> String {
    format!(
        "{}\nUPDATE demo_item SET small = id * 10 WHERE id <> 2;",
        setup()
    )
}

fn sorted(mut rows: Vec<ListedRow>) -> Vec<(usize, i64, Option<i64>)> {
    rows.sort_by_key(|r| (r.table, r.id));
    rows.iter().map(|r| (r.table, r.id, r.number)).collect()
}

#[tokio::test]
async fn each_table_answers_the_listed_ids_its_filter_passes() -> Result {
    let t = TestDb::new("sql", &numbered()).await?;
    // Groups 1 (red) and 2 (blue) of tenant 1, 3 of tenant 2, 99 of nobody; items 1 and 2 of
    // tenant 1 (2 without a number), 4 of tenant 2, and a repeat.
    let q = groups_and_items(1, vec![1, 2, 3, 99], vec![2, 1, 4, 1]);
    let (rows, sent) = measure(t.db().listed(&q)).await;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("a listed read", sent)?;
    assert_eq!(
        sorted(rows?),
        vec![(0, 1, None), (1, 1, Some(10)), (1, 2, None)]
    );
    // Tenant 2 sees its own rows only, through the same ids.
    let rows = t
        .db()
        .listed(&groups_and_items(2, vec![1, 3], vec![1, 4]))
        .await?;
    assert_eq!(sorted(rows), vec![(0, 3, None), (1, 4, Some(40))]);
    Ok(())
}

#[tokio::test]
async fn many_ids_still_send_one_statement() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let ids: Vec<i64> = (1..=2_000).collect();
    let (rows, sent) = measure(t.db().listed(&groups_and_items(1, ids.clone(), ids))).await;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("a listed read of many ids", sent)?;
    assert_eq!(sorted(rows?).len(), 4, "group 1 and items 1 to 3");
    Ok(())
}

#[tokio::test]
async fn a_listed_read_over_the_cell_bound_is_refused_before_it_is_sent() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let mut c = DbConfig::requests(t.app_url());
    let q = groups_and_items(1, vec![1, 2], vec![1]);
    c.answer_cells = q.cells() - 1;
    let db = Db::connect(&c).await?;
    let (refused, sent) = measure(db.listed(&q)).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-S332"));
    assert_eq!(sent.statements, 0, "nothing sent");
    c.answer_cells = q.cells();
    assert_eq!(Db::connect(&c).await?.listed(&q).await?.len(), 2);
    Ok(())
}

/// One table alone, the action with one `ref` argument: its read is fenced like every scoped read,
/// so the policy's tenant term never runs before the tenant is set.
#[tokio::test]
async fn one_table_alone_answers_its_rows() -> Result {
    let t = TestDb::new("sql", &numbered()).await?;
    for (keep, want) in [(0, vec![(0, 1, None)]), (1, vec![(0, 1, Some(10))])] {
        let mut q = groups_and_items(1, vec![1, 2], vec![1]);
        let table = q.tables.remove(keep);
        q.tables = vec![table];
        assert_eq!(sorted(t.db().listed(&q).await?), want, "{keep}");
    }
    Ok(())
}
