//! A `Not` directly around an `Exists`: `NOT EXISTS` in every statement that only reads, `IS NOT TRUE`
//! in every one that locks or writes rows (docs/decisions.md section 4 "Filters").

use super::*;
use crate::ddl::ColumnType;
use crate::query::{
    Aggregate, Check, Delete, Failing, FailingCheck, Guard, KeepLinks, Listed, ListedTable,
    Overlay, OverlaySelect, Probe, Read, Recompute, Reliance, RowLock, Update, Verdict,
};

/// The row's group is none of the tenant's: `Not` directly around an `Exists`.
fn no_group(alias: &str) -> Cond {
    Cond::Not(Box::new(Cond::Exists(Box::new(Exists {
        from: table("demo_group", "s"),
        join: vec![(col("s", "id"), col(alias, "group"))],
        filter: Cond::True,
    }))))
}

const PROBE: &str = r#"EXISTS (SELECT 1 FROM "demo_group" AS "s""#;

#[test]
fn every_statement_that_only_reads_writes_not_exists() {
    let plain = || sel(no_group("l"));
    let count = Aggregate {
        tenant: TenantId(7),
        from: table("demo_item", "l"),
        group_by: vec![],
        measures: vec![(Agg::Count, None)],
        filter: no_group("l"),
        limit: None,
    };
    let page = Read {
        root: plain(),
        refs: vec![],
        files: vec![],
        nested: vec![],
        count: Some(10),
        names: crate::query::Names::default(),
        keyset: None,
        arms: vec![],
    };
    let cases = [
        ("select", select(&plain())),
        ("scoped select", scoped_select(&plain())),
        ("aggregate", aggregate(&count)),
        ("scoped aggregate", scoped_aggregate(&count)),
        ("read", read(&page)),
        ("scoped read", scoped_read(&page)),
        (
            "guard",
            guard(&Guard {
                tenant: TenantId(7),
                checks: vec![Check {
                    verdict: Verdict::Missing,
                    op: 0,
                    rows: Probe::Rows {
                        from: table("demo_item", "l"),
                        ids: vec![1],
                        fail: no_group("l"),
                    },
                }],
            }),
        ),
        (
            "failing",
            failing(&Failing {
                tenant: TenantId(7),
                checks: vec![FailingCheck {
                    from: table("demo_item", "l"),
                    rows: vec![(1, 0)],
                    pass: no_group("l"),
                }],
            }),
        ),
        (
            "listed",
            listed(&Listed {
                tenant: TenantId(7),
                tables: vec![ListedTable {
                    from: table("demo_item", "l"),
                    filter: no_group("l"),
                    ids: vec![1],
                    number: None,
                }],
            }),
        ),
        (
            "overlay select",
            overlay_select(&OverlaySelect {
                select: plain(),
                overlay: Overlay {
                    job: 3,
                    columns: vec![(id("name"), ColumnType::Text)],
                },
            }),
        ),
        (
            "reliance",
            reliance(&Reliance {
                tenant: TenantId(7),
                from: table("demo_item", "l"),
                columns: vec![],
                ids: vec![1],
                own_job: None,
                filter: no_group("l"),
            }),
        ),
    ];
    for (what, statement) in cases {
        let sql = statement.unwrap().sql;
        assert!(sql.contains(&format!("NOT {PROBE}")), "{what}: {sql}");
        assert!(!sql.contains(&format!("({PROBE}")), "{what}: {sql}");
    }
}

/// A statement that waited for another writer judges the row's new version again, which an anti join
/// gets wrong (`tests/writes.rs` shows it on Postgres), so none of these may hold one.
#[test]
fn every_statement_that_locks_or_writes_keeps_the_subplan() {
    let plain = || sel(no_group("l"));
    let cases = [
        (
            "select for update",
            select_for_update(&plain(), RowLock::NoKeyUpdate),
        ),
        (
            "select for update skip locked",
            select_for_update_skip_locked(&plain()),
        ),
        (
            "select skip locked for a delete",
            select_skip_locked(&plain(), RowLock::Update),
        ),
        (
            "lock",
            lock(&crate::query::Lock {
                tenant: TenantId(7),
                from: table("demo_item", "l"),
                rows: no_group("l"),
                cap: 5,
            }),
        ),
        (
            "update",
            update(&Update {
                tenant: TenantId(7),
                from: table("demo_item", "l"),
                columns: vec![id("name")],
                computed: vec![],
                rows: vec![(1, vec![Some(Value::Text("x".into()))])],
                filter: no_group("l"),
                old: vec![],
                money: vec![],
            }),
        ),
        (
            "delete",
            delete(&Delete {
                tenant: TenantId(7),
                from: table("demo_item", "l"),
                ids: vec![1],
                filter: no_group("l"),
            }),
        ),
        (
            "recompute",
            recompute(&Recompute {
                tenant: TenantId(7),
                from: table("demo_item", "l"),
                set: vec![(id("amount"), crate::query::Expr::Lit("1".into()))],
                rows: no_group("l"),
            }),
        ),
        (
            "keep links",
            keep_links(&KeepLinks {
                tenant: TenantId(7),
                table: id("demo_item__tags"),
                source: id("source"),
                target: id("target"),
                source_id: 5,
                keep: vec![1],
                of: table("demo_item", "l"),
                readable: no_group("l"),
            }),
        ),
    ];
    for (what, statement) in cases {
        let sql = statement.unwrap().sql;
        assert!(sql.contains(&format!("({PROBE}")), "{what}: {sql}");
        assert!(sql.contains(")) IS NOT TRUE"), "{what}: {sql}");
        assert!(!sql.contains("NOT EXISTS"), "{what}: {sql}");
    }
}

/// Only directly around an `Exists`: anything else may be null, where `NOT` would drop the row.
#[test]
fn any_other_negation_keeps_is_not_true() {
    let Cond::Not(exists) = no_group("l") else {
        panic!("a negation");
    };
    let (sql, _) = where_of(Cond::Not(Box::new(Cond::And(vec![
        (*exists).clone(),
        cmp("owner", CmpOp::Eq, Value::Int(3)),
    ]))));
    assert!(sql.starts_with(&format!(" AND (({PROBE}")), "{sql}");
    assert!(
        sql.ends_with(r#" AND "l"."owner" = $2::int8)) IS NOT TRUE"#),
        "{sql}"
    );
    // Negated twice, the inner one is the `NOT EXISTS`.
    let (sql, _) = where_of(Cond::Not(Box::new(no_group("l"))));
    assert!(
        sql.starts_with(&format!(" AND (NOT {PROBE}")) && sql.ends_with(")) IS NOT TRUE"),
        "{sql}"
    );
}
