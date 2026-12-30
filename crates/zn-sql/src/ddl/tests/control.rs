//! Control tables: no tenant column, no row-level security, nothing for PUBLIC or the app role.

use super::*;

fn tenant_table(control_role: Option<AppRole>) -> DdlOp {
    DdlOp::CreateControlTable(CreateControlTable {
        table: id("zn_tenant"),
        columns: vec![
            TableColumn::Identity(Identity {
                column: id("id"),
                sequence: id("zn_tenant__id__seq"),
                start: 1,
                generated: Generated::Always,
            }),
            plain("name", ColumnType::Text, true, None),
            plain(
                "status",
                ColumnType::Text,
                true,
                Some(value(Literal::Text(text("active")))),
            ),
            plain(
                "created_at",
                ColumnType::Timestamptz,
                true,
                Some(DefaultExpr::Now),
            ),
        ],
        primary_key: PrimaryKey {
            name: id("zn_tenant__id__pk"),
            columns: vec![id("id")],
        },
        checks: vec![NamedCheck {
            name: id("zn_tenant__status__ck"),
            check: Check::OneOf {
                column: id("status"),
                values: vec![text("active"), text("suspended")],
            },
        }],
        control_role,
    })
}

const CREATE: &str = "CREATE TABLE \"zn_tenant\" (\n  \
     \"id\" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME \"zn_tenant__id__seq\" START WITH 1 \
     MAXVALUE 9007199254740991),\n  \
     \"name\" text NOT NULL,\n  \"status\" text NOT NULL DEFAULT E'active',\n  \
     \"created_at\" timestamptz NOT NULL DEFAULT now(),\n  \
     CONSTRAINT \"zn_tenant__id__pk\" PRIMARY KEY (\"id\"),\n  \
     CONSTRAINT \"zn_tenant__status__ck\" CHECK (\"status\" IN (E'active', E'suspended'))\n)";

#[test]
fn a_control_table_has_no_tenant_policy_and_no_public_access() {
    let op = tenant_table(None);
    assert_eq!(
        op.statements(),
        [
            CREATE,
            "REVOKE ALL ON \"zn_tenant\" FROM PUBLIC",
            "COMMENT ON TABLE \"zn_tenant\" IS 'znova control table'",
        ]
    );
    assert_eq!(op.lock(), Lock::NewObject);
    assert!(op.in_transaction());
    let unit = op.unit();
    assert!(
        unit.starts_with("BEGIN;\n") && unit.ends_with("COMMIT"),
        "{unit}"
    );
    assert!(
        !unit.contains("POLICY") && !unit.contains("ROW LEVEL"),
        "{unit}"
    );
}

#[test]
fn the_control_role_gets_the_table_and_its_sequence() {
    let role = AppRole::new(id("zn_control")).expect("a role");
    assert_eq!(
        tenant_table(Some(role)).statements(),
        [
            CREATE,
            "REVOKE ALL ON \"zn_tenant\" FROM PUBLIC",
            "COMMENT ON TABLE \"zn_tenant\" IS 'znova control table'",
            "GRANT SELECT, INSERT, UPDATE, DELETE ON \"zn_tenant\" TO \"zn_control\"",
            "GRANT USAGE, SELECT ON SEQUENCE \"zn_tenant__id__seq\" TO \"zn_control\"",
        ]
    );
}

#[test]
fn a_framework_migration_lists_its_ops_in_order() {
    let migration = FrameworkMigration {
        id: "server-0001-tenants",
        ops: vec![tenant_table(None), DdlOp::DropIndex { name: id("x") }],
    };
    assert_eq!(migration.clone(), migration);
    assert_eq!(migration.ops.len(), 2);
    assert!(!migration.ops[1].in_transaction());
}
