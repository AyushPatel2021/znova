//! Link tables of `ref_many` fields, as `zn_app`: links are added with a plain insert or with
//! `InsertLinks` (many sources in one statement) and removed with `DeleteLinks`, which never reaches
//! another tenant's links or other sources of the same tenant.
mod common;

use std::error::Error;

use common::{col, id, table};
use zn_sql::ddl::{AppRole, DdlOp};
use zn_sql::query::{
    Cond, DeleteLinks, Dir, Insert, InsertLinks, OrderBy, Select, TenantId, Value,
};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The link table as the planner creates it (forced row-level security, `zn_app` grants), with the
/// same links `1 -> 2, 3, 4` and `5 -> 2` in tenants 1 and 2.
fn setup() -> String {
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let op = DdlOp::CreateLinkTable {
        table: id("demo_item__tags"),
        source: id("source"),
        target: id("target"),
        primary_key: id("demo_item__tags__link__pk"),
        app_role: AppRole::new(id(&app)).unwrap_or_else(|e| panic!("{e}")),
    };
    let mut sql = op.unit();
    sql.push_str(
        ";\nINSERT INTO demo_item__tags (tenant_id, source, target) VALUES \
         (1, 1, 2), (1, 1, 3), (1, 1, 4), (1, 5, 2), (2, 1, 2), (2, 1, 3), (2, 1, 4), (2, 5, 2)",
    );
    sql
}

fn links(tenant: i64) -> Select {
    let by = |c: &str| OrderBy {
        col: col("l", c),
        dir: Dir::Asc,
        nulls_first: false,
    };
    Select {
        tenant: TenantId(tenant),
        from: table("demo_item__tags", "l"),
        columns: vec![col("l", "source"), col("l", "target")],
        filter: Cond::True,
        order: vec![by("source"), by("target")],
        limit: None,
        offset: None,
    }
}

fn pairs(rows: &[Vec<Option<Value>>]) -> Vec<(i64, i64)> {
    rows.iter()
        .filter_map(|r| match r.as_slice() {
            [Some(Value::Int(s)), Some(Value::Int(t))] => Some((*s, *t)),
            _ => None,
        })
        .collect()
}

fn remove(tenant: i64, source_id: i64, target_ids: Vec<i64>) -> DeleteLinks {
    DeleteLinks {
        tenant: TenantId(tenant),
        table: id("demo_item__tags"),
        source: id("source"),
        target: id("target"),
        source_id,
        target_ids,
    }
}

#[tokio::test]
async fn links_are_removed_for_one_source_and_tenant_only() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    // 99 is not linked: only existing links are counted.
    assert_eq!(tx.delete_links(&remove(1, 1, vec![2, 4, 99])).await?, 2);
    let added = tx
        .insert(&Insert {
            tenant: TenantId(1),
            table: id("demo_item__tags"),
            alias: id("demo_item__tags"),
            columns: vec![id("source"), id("target")],
            computed: Vec::new(),
            rows: vec![
                vec![Some(Value::Int(1)), Some(Value::Int(7))],
                vec![Some(Value::Int(1)), Some(Value::Int(8))],
            ],
            returning: vec![],
            money: Vec::new(),
        })
        .await?;
    assert_eq!(added.len(), 0, "no returning columns, no rows");
    tx.commit().await?;
    assert_eq!(
        pairs(&t.db().select(&links(1)).await?),
        [(1, 3), (1, 7), (1, 8), (5, 2)]
    );
    // Tenant 2 holds the same ids and keeps every link.
    assert_eq!(
        pairs(&t.db().select(&links(2)).await?),
        [(1, 2), (1, 3), (1, 4), (5, 2)]
    );
    Ok(())
}

#[tokio::test]
async fn a_statement_for_another_tenant_is_refused_and_empty_targets_render_nothing() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let err = tx.delete_links(&remove(2, 1, vec![2])).await.err();
    assert_eq!(err.as_ref().map(zn_sql::DbError::code), Some("ZN-S323"));
    let err = tx.delete_links(&remove(1, 1, vec![])).await.err();
    assert_eq!(err.as_ref().map(zn_sql::DbError::code), Some("ZN-S302"));
    tx.rollback().await?;
    assert_eq!(pairs(&t.db().select(&links(2)).await?).len(), 4);
    Ok(())
}

fn add(tenant: i64, pairs: Vec<(i64, i64)>) -> InsertLinks {
    InsertLinks {
        tenant: TenantId(tenant),
        table: id("demo_item__tags"),
        source: id("source"),
        target: id("target"),
        pairs,
    }
}

/// The links of several sources in one statement, as `zn_app`: only the tenant's own table rows
/// change, a link already held is the primary key's `23505`, another tenant's statement is refused
/// before anything is sent and no pairs render nothing.
#[tokio::test]
async fn links_of_many_sources_are_added_in_one_statement() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let new = vec![(7, 2), (6, 3), (7, 4), (6, 2)];
    assert_eq!(tx.insert_links(&add(1, new)).await?, 4);
    tx.commit().await?;
    assert_eq!(
        pairs(&t.db().select(&links(1)).await?),
        [
            (1, 2),
            (1, 3),
            (1, 4),
            (5, 2),
            (6, 2),
            (6, 3),
            (7, 2),
            (7, 4)
        ]
    );
    assert_eq!(
        pairs(&t.db().select(&links(2)).await?),
        [(1, 2), (1, 3), (1, 4), (5, 2)]
    );
    let tx = t.db().begin(TenantId(1)).await?;
    let err = tx.insert_links(&add(1, vec![(8, 1), (1, 2)])).await.err();
    assert_eq!(
        err.as_ref().and_then(zn_sql::DbError::sqlstate),
        Some("23505")
    );
    tx.rollback().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let err = tx.insert_links(&add(2, vec![(8, 1)])).await.err();
    assert_eq!(err.as_ref().map(zn_sql::DbError::code), Some("ZN-S323"));
    let err = tx.insert_links(&add(1, vec![])).await.err();
    assert_eq!(err.as_ref().map(zn_sql::DbError::code), Some("ZN-S302"));
    tx.rollback().await?;
    assert_eq!(pairs(&t.db().select(&links(1)).await?).len(), 8);
    Ok(())
}

/// Past `MAX_LINK_PAIRS` the pairs go in one statement more of the same transaction, every one
/// added, as `zn_app`.
#[tokio::test]
async fn links_past_the_bound_take_one_statement_more_and_none_is_cut() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let max = i64::try_from(zn_sql::render::MAX_LINK_PAIRS)?;
    let new: Vec<(i64, i64)> = (1..=max + 1).map(|target| (100, target)).collect();
    let tx = t.db().begin(TenantId(1)).await?;
    let (added, counts) = zn_sql::meter::measure(tx.insert_links(&add(1, new))).await;
    assert_eq!(added?, u64::try_from(max + 1)?);
    assert_eq!(counts.statements, 2, "{counts}");
    tx.commit().await?;
    let all = pairs(&t.db().select(&links(1)).await?);
    let of_100: Vec<i64> = all
        .iter()
        .filter(|(s, _)| *s == 100)
        .map(|(_, t)| *t)
        .collect();
    assert_eq!(of_100, (1..=max + 1).collect::<Vec<_>>());
    Ok(())
}
