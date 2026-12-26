#![allow(clippy::unwrap_used)]

use super::*;
use crate::query::{Select, TenantId};
use crate::render;

fn ops() -> Vec<DdlOp> {
    let role = AppRole::new(Ident::new("zn_app").unwrap()).unwrap();
    tables(&role).unwrap()
}

fn sql() -> String {
    ops()
        .iter()
        .flat_map(DdlOp::statements)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn both_tables_are_tenant_tables_keyed_by_the_tenant_first() {
    let created: Vec<(String, Vec<String>)> = ops()
        .iter()
        .filter_map(|op| match op {
            DdlOp::CreateTable(t) => Some((
                t.table.as_str().to_owned(),
                t.primary_key
                    .columns
                    .iter()
                    .map(|c| c.as_str().to_owned())
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        created,
        [
            (
                JOB_TABLE.to_owned(),
                vec![TENANT_COLUMN.to_owned(), "id".to_owned()]
            ),
            (
                WORK_TABLE.to_owned(),
                ["tenant_id", "model", "id", "job"]
                    .map(String::from)
                    .to_vec()
            ),
        ]
    );
    let sql = sql();
    for t in [JOB_TABLE, WORK_TABLE] {
        assert!(
            sql.contains(&format!(
                "ALTER TABLE \"{t}\" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"
            )),
            "{t}: {sql}"
        );
        assert!(
            sql.contains(&format!(
                "GRANT SELECT, INSERT, UPDATE, DELETE ON \"{t}\" TO \"zn_app\""
            )),
            "{t}: {sql}"
        );
    }
}

#[test]
fn every_index_and_the_foreign_key_lead_with_the_tenant() {
    let mut indexes = Vec::new();
    let mut keys = Vec::new();
    for op in ops() {
        match op {
            DdlOp::CreateIndex(i) => {
                assert_eq!(i.columns[0].as_str(), TENANT_COLUMN);
                indexes.push((i.name.as_str().to_owned(), None));
            }
            DdlOp::CreatePartialIndex(p) => {
                assert_eq!(p.index.columns[0].as_str(), TENANT_COLUMN);
                indexes.push((p.index.name.as_str().to_owned(), Some(p.filter)));
            }
            DdlOp::AddForeignKey(fk) => {
                assert_eq!(
                    fk.columns.iter().map(Ident::as_str).collect::<Vec<_>>(),
                    [TENANT_COLUMN, "job"]
                );
                assert_eq!(
                    fk.ref_columns.iter().map(Ident::as_str).collect::<Vec<_>>(),
                    [TENANT_COLUMN, "id"]
                );
                keys.push((fk.ref_table.as_str().to_owned(), fk.on_delete));
            }
            _ => {}
        }
    }
    let names: Vec<&str> = indexes.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "zn_cascade__deleting__ix",
            "zn_cascade__live__ix",
            "zn_cascade_work__job__ix",
            "zn_cascade_work__ready__ix",
        ]
    );
    assert_eq!(keys, [(JOB_TABLE.to_owned(), OnDelete::Cascade)]);
    let sql = sql();
    for part in [
        "ON \"zn_cascade\" (\"tenant_id\") WHERE \"state\" = E'deleting'",
        "ON \"zn_cascade\" (\"tenant_id\", \"model\") WHERE \"state\" IN (E'walking', E'fencing', E'checking', E'deleting', E'blocked')",
        "ON \"zn_cascade_work\" (\"tenant_id\", \"job\", \"model\", \"id\")",
        "(\"tenant_id\", \"job\", \"model\", \"id\") WHERE \"blockers\" = 0",
    ] {
        assert!(sql.contains(part), "{part}\n{sql}");
    }
}

#[test]
fn the_checks_bound_states_counts_and_names() {
    let sql = sql();
    for check in [
        "CONSTRAINT \"zn_cascade__model__ck\" CHECK (octet_length(\"model\") BETWEEN 1 AND 63)",
        "CONSTRAINT \"zn_cascade__state__ck\" CHECK (\"state\" IN (E'walking', E'fencing', E'checking', E'deleting', E'blocked', E'refused', E'done'))",
        "CONSTRAINT \"zn_cascade__round__ck\" CHECK (\"round\" >= 0)",
        "CONSTRAINT \"zn_cascade__fence_xid__ck\" CHECK (\"fence_xid\" >= 0)",
        "CONSTRAINT \"zn_cascade__deleted__ck\" CHECK (\"deleted\" >= 0)",
        "CONSTRAINT \"zn_cascade__code__ck\" CHECK (char_length(\"code\") <= 16)",
        "CONSTRAINT \"zn_cascade__edges__ck\" CHECK (octet_length(\"edges\") = 32)",
        "CONSTRAINT \"zn_cascade_work__model__ck\" CHECK (octet_length(\"model\") BETWEEN 1 AND 63)",
        "CONSTRAINT \"zn_cascade_work__round__ck\" CHECK (\"round\" >= 0)",
        "CONSTRAINT \"zn_cascade_work__blockers__ck\" CHECK (\"blockers\" >= 0)",
    ] {
        assert!(sql.contains(check), "{check}\n{sql}");
    }
    // Counted by the check pass: unknown until then.
    assert!(sql.contains("\"blockers\" bigint"), "{sql}");
    assert!(!sql.contains("\"blockers\" bigint NOT NULL"), "{sql}");
    assert!(sql.contains("\"edges\" bytea NOT NULL"), "{sql}");
}

#[test]
fn the_migration_is_one_entry_with_every_op() {
    let role = AppRole::new(Ident::new("zn_app").unwrap()).unwrap();
    let list = framework_migrations(&role).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, MIGRATION);
    assert_eq!(list[0].ops, ops());
}

fn probe_select(filter: Cond) -> String {
    let alias = Ident::new("t0").unwrap();
    render::select(&Select {
        tenant: TenantId(7),
        from: TableRef {
            table: Ident::new("demo_item").unwrap(),
            alias: alias.clone(),
        },
        columns: vec![Col {
            alias,
            column: Ident::new("id").unwrap(),
        }],
        filter,
        order: vec![],
        limit: None,
        offset: None,
    })
    .unwrap()
    .sql
}

#[test]
fn a_row_check_probes_the_work_key_of_the_row_itself() {
    let table = Ident::new("demo_item").unwrap();
    let id = Col {
        alias: Ident::new("t0").unwrap(),
        column: Ident::new("id").unwrap(),
    };
    let sql = probe_select(free_row(&table, id).unwrap());
    assert!(
        sql.contains(
            "(EXISTS (SELECT 1 FROM \"zn_cascade_work\" AS \"zn_cw\" WHERE \"zn_cw\".\"tenant_id\" = $1::int8 \
             AND \"zn_cw\".\"tenant_id\" = \"t0\".\"tenant_id\" AND \"zn_cw\".\"id\" = \"t0\".\"id\" \
             AND \"zn_cw\".\"model\" = $2::text)) IS NOT TRUE"
        ),
        "{sql}"
    );
    assert!(sql.contains(") IS NOT TRUE"), "{sql}");
}

#[test]
fn a_target_check_probes_every_id_at_once_and_folds_away_without_ids() {
    let table = Ident::new("demo_tag").unwrap();
    let sql = probe_select(free_targets(&table, &[3, 4]).unwrap());
    assert!(
        sql.contains("\"zn_cw\".\"model\" = $")
            && sql.contains("\"zn_cw\".\"id\" = ANY($")
            && sql.contains(") IS NOT TRUE"),
        "{sql}"
    );
    assert_eq!(free_targets(&table, &[]).unwrap(), Cond::True);
    assert_eq!(frozen_targets(&table, &[]).unwrap(), Cond::False);
    // Nothing to probe renders no subquery.
    assert!(!probe_select(free_targets(&table, &[]).unwrap()).contains("zn_cascade_work"));
}

#[test]
fn the_states_start_walking_and_name_deleting() {
    assert_eq!(STATES[0], "walking");
    assert!(STATES.contains(&DELETING));
    assert!(STATES.contains(&"fencing"));
    // The live states are every state but the two ends.
    assert!(LIVE.iter().all(|s| STATES.contains(s)));
    assert_eq!(LIVE.len() + 2, STATES.len());
    assert!(!LIVE.contains(&"refused") && !LIVE.contains(&"done"));
}
