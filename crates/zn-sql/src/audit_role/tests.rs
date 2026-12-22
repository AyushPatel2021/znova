//! The audit role check's statement and the reading of its row, branch by branch; the statement
//! against Postgres is proved in `tests/audit_role.rs`.

use super::*;

/// A row of a fit role: every flag false, every name null, no tolerated definer.
fn fit() -> Vec<Option<Value>> {
    let mut row: Vec<Option<Value>> = (0..8).map(|_| Some(Value::Bool(false))).collect();
    row.extend((8..16).map(|_| None));
    row
}

fn with(i: usize, value: Value) -> Vec<Row> {
    let mut row = fit();
    row[i] = Some(value);
    vec![row]
}

fn name(s: &str) -> Value {
    Value::Text(s.to_owned())
}

#[test]
fn no_row_is_a_missing_role_and_a_fit_row_is_fit() {
    assert_eq!(audit_row(&[]).ok(), Some(AuditRole::Missing));
    assert_eq!(audit_row(&[fit()]).ok(), Some(AuditRole::Fit));
}

#[test]
fn each_flag_is_its_own_unfitness_in_column_order() {
    let expected = [
        AuditUnfit::Login,
        AuditUnfit::Superuser,
        AuditUnfit::BypassRls,
        AuditUnfit::CreateRole,
        AuditUnfit::CreateDb,
        AuditUnfit::Replication,
        AuditUnfit::IsApp,
        AuditUnfit::IsControl,
    ];
    for (i, unfit) in expected.into_iter().enumerate() {
        assert_eq!(
            audit_row(&with(i, Value::Bool(true))).ok(),
            Some(AuditRole::Unfit(unfit))
        );
    }
    // The first flag wins over a later name.
    let mut row = fit();
    row[1] = Some(Value::Bool(true));
    row[11] = Some(name("INSERT on zn_x"));
    assert_eq!(
        audit_row(&[row]).ok(),
        Some(AuditRole::Unfit(AuditUnfit::Superuser))
    );
}

#[test]
fn each_name_is_its_own_unfitness_or_writer_problem() {
    let cases = [
        (8, AuditRole::Unfit(AuditUnfit::MemberOf("x".to_owned()))),
        (9, AuditRole::Unfit(AuditUnfit::Member("x".to_owned()))),
        (10, AuditRole::Unfit(AuditUnfit::Owns("x".to_owned()))),
        (11, AuditRole::Unfit(AuditUnfit::Right("x".to_owned()))),
        (
            13,
            AuditRole::Writers(WriterProblem::Missing("x".to_owned())),
        ),
        (14, AuditRole::Writers(WriterProblem::Owns("x".to_owned()))),
    ];
    for (i, expected) in cases {
        assert_eq!(audit_row(&with(i, name("x"))).ok(), Some(expected), "{i}");
    }
    let unlike = with(
        12,
        Value::Json(serde_json::json!(["w(bytea)", "it is not plpgsql"])),
    );
    assert_eq!(
        audit_row(&unlike).ok(),
        Some(AuditRole::Writers(WriterProblem::Unlike {
            writer: "w(bytea)".to_owned(),
            why: "it is not plpgsql".to_owned(),
        }))
    );
    // Unfitness comes before a writer problem.
    let mut row = fit();
    row[11] = Some(name("DELETE on zn_tenant"));
    row[14] = Some(name("function f()"));
    assert!(matches!(
        audit_row(&[row]),
        Ok(AuditRole::Unfit(AuditUnfit::Right(_)))
    ));
}

#[test]
fn tolerated_definers_are_named_and_a_bad_shape_is_refused() {
    let newer = with(
        15,
        Value::Json(serde_json::json!([
            "public.zn_x(bytea)",
            "zn_y(int8) (missing)"
        ])),
    );
    assert_eq!(
        audit_row(&newer).ok(),
        Some(AuditRole::Newer(vec![
            "public.zn_x(bytea)".to_owned(),
            "zn_y(int8) (missing)".to_owned()
        ]))
    );
    for bad in [
        with(0, name("yes")),
        with(8, Value::Bool(true)),
        with(12, Value::Json(serde_json::json!(["only one"]))),
        with(12, name("x")),
        with(15, Value::Json(serde_json::json!([1]))),
        with(15, name("x")),
        vec![fit()[..10].to_vec()],
    ] {
        assert!(
            matches!(audit_row(&bad), Err(DbError::Decode(_))),
            "{bad:?}"
        );
    }
}

#[test]
fn the_rights_are_the_designed_set_and_never_delete_or_the_sequence() {
    assert!(AUDIT_RIGHTS.iter().all(|r| r.right != "DELETE"));
    assert!(AUDIT_RIGHTS.iter().all(|r| r.table != "zn_tenant__id__seq"));
    let tenant: Vec<(&str, &[&str])> = AUDIT_RIGHTS
        .iter()
        .filter(|r| r.table == "zn_tenant")
        .map(|r| (r.right, r.columns))
        .collect();
    assert_eq!(
        tenant,
        [
            ("SELECT", &[][..]),
            ("INSERT", &["name"][..]),
            ("UPDATE", &TENANT_STATE_COLUMNS[..]),
        ]
    );
    assert!(!TENANT_STATE_COLUMNS.contains(&"name"));
    let json = rights_json();
    assert_eq!(json.as_array().map(Vec::len), Some(AUDIT_RIGHTS.len()));
    assert_eq!(
        json[7],
        serde_json::json!({"t": "zn_tenant", "r": "INSERT", "c": ["name"]})
    );
}

#[test]
fn the_writers_go_out_with_their_result_migration_and_holders() {
    let json = writers_json();
    assert_eq!(
        json,
        serde_json::json!([
            {"sig": "zn_audit_append(bytea)", "result": "bigint",
             "migration": "sql-0008-audit-log", "holders": ["app", "owner"]},
            {"sig": "zn_control_audit_append(bytea[])", "result": "bigint",
             "migration": "server-0006-control-audit", "holders": ["operator", "owner"]},
            {"sig": "zn_tenant_create(text, text, int4, bytea)", "result": "bigint",
             "migration": "server-0007-operator-writes", "holders": ["operator", "owner"]},
            {"sig": "zn_tenant_move(text, int8[], int4, bytea[])",
             "result": "TABLE(tenant_id bigint)", "migration": "server-0008-tenant-lifecycle",
             "holders": ["operator", "owner"]},
        ])
    );
    assert_eq!(
        [
            Holder::App,
            Holder::Control,
            Holder::Operator,
            Holder::Owner
        ]
        .map(holder_name),
        ["app", "control", "operator", "owner"],
        "every holder has the name the statement's CASE reads"
    );
    for name in ["'app'", "'control'", "'operator'", "'owner'"] {
        assert!(statement().contains(&format!("WHEN {name} THEN")), "{name}");
    }
    assert_eq!(
        writer_migrations(),
        [
            "server-0006-control-audit",
            "server-0007-operator-writes",
            "server-0008-tenant-lifecycle",
            "sql-0008-audit-log",
        ]
    );
}

#[test]
fn the_statement_binds_every_parameter_it_reads() {
    let sql = statement();
    for n in 1..=8 {
        assert!(sql.contains(&format!("${n}::")), "${n}: {sql}");
    }
    assert!(!sql.contains("$9"), "{sql}");
    assert!(sql.ends_with("FROM pg_roles AS r WHERE r.rolname = $1::text"));
}

#[test]
fn every_problem_reads_as_a_sentence_naming_it() {
    let unfit = [
        (AuditUnfit::Login, "it can log in"),
        (AuditUnfit::Superuser, "superuser"),
        (AuditUnfit::BypassRls, "BYPASSRLS"),
        (AuditUnfit::CreateRole, "CREATEROLE"),
        (AuditUnfit::CreateDb, "CREATEDB"),
        (AuditUnfit::Replication, "REPLICATION"),
        (AuditUnfit::IsApp, "application role"),
        (AuditUnfit::IsControl, "control role"),
        (
            AuditUnfit::MemberOf("zn_x".to_owned()),
            "member of \"zn_x\"",
        ),
        (
            AuditUnfit::Member("zn_op".to_owned()),
            "\"zn_op\" is its member",
        ),
        (
            AuditUnfit::Owns("relation zn_t".to_owned()),
            "owns relation zn_t",
        ),
        (
            AuditUnfit::Right("DELETE on zn_tenant".to_owned()),
            "holds DELETE on zn_tenant, outside its exact set",
        ),
    ];
    for (u, part) in unfit {
        assert!(u.to_string().contains(part), "{u}");
    }
    let problems = [
        (
            WriterProblem::Missing("w(bytea)".to_owned()),
            "w(bytea) is missing",
        ),
        (
            WriterProblem::Unlike {
                writer: "w(bytea)".to_owned(),
                why: "it is not plpgsql".to_owned(),
            },
            "w(bytea) is unlike its entry: it is not plpgsql",
        ),
        (
            WriterProblem::Owns("function f()".to_owned()),
            "owns function f()",
        ),
    ];
    for (p, part) in problems {
        assert!(p.to_string().contains(part), "{p}");
    }
}
