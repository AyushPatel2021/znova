use serde_json::json;

use super::*;
use crate::db::Row;

const T: TenantId = TenantId(7);

fn role(name: &str) -> AppRole {
    match Ident::new(name).ok().and_then(|i| AppRole::new(i).ok()) {
        Some(r) => r,
        None => panic!("role {name}"),
    }
}

#[test]
fn hex_round_trips_and_refuses_what_is_not_hex() {
    let bytes = [0_u8, 1, 0x7f, 0x80, 0xff];
    let Value::Text(text) = bytea(&bytes) else {
        panic!("bytea is text");
    };
    assert_eq!(text, "\\x00017f80ff");
    assert_eq!(unhex("00017f80ff", "x"), Ok(bytes.to_vec()));
    assert_eq!(unhex("00017F80FF", "x"), Ok(bytes.to_vec()));
    assert_eq!(unhex("", "x"), Ok(Vec::new()));
    for bad in ["0", "0g", "zz", "\\x00"] {
        assert!(unhex(bad, "x").is_err(), "{bad}");
    }
}

#[test]
fn the_data_key_statement_inserts_only_a_first_key_and_reads_the_newest() {
    let f = ensure_key(T, &[0xab; 61], 1);
    assert_eq!((f.tenant, f.rows, f.what), (T, true, "secret data key"));
    let p = &f.statement.params;
    assert_eq!(p[0], Some(Value::Int(7)));
    assert_eq!(p[1], Some(Value::Text(format!("\\x{}", "ab".repeat(61)))));
    assert_eq!(p[2], Some(Value::Int(1)));
    let sql = &f.statement.sql;
    assert!(
        sql.contains("SELECT $1::int8, 1, $2::bytea, $3::int8"),
        "{sql}"
    );
    assert!(
        sql.contains("WHERE NOT EXISTS (SELECT 1 FROM \"zn_tenant_key\" AS e WHERE e.\"tenant_id\" = $1::int8)"),
        "{sql}"
    );
    assert!(
        sql.contains("ON CONFLICT (\"tenant_id\", \"version\") DO NOTHING"),
        "{sql}"
    );
    assert!(sql.contains("ORDER BY k.\"version\" DESC LIMIT 1"), "{sql}");
    let row = |v: i64| -> Row {
        vec![
            Some(Value::Int(v)),
            Some(Value::Text("0a0b".into())),
            Some(Value::Int(2)),
        ]
    };
    let got = ensured(Some(&Answer::Rows(vec![row(3)])));
    assert_eq!(
        got,
        Ok(Some(StoredKey {
            version: 3,
            wrapped: vec![10, 11],
            master_version: 2
        }))
    );
    assert_eq!(ensured(Some(&Answer::Rows(vec![]))), Ok(None));
    assert!(ensured(Some(&Answer::Rows(vec![row(1), row(2)]))).is_err());
    assert!(ensured(Some(&Answer::Count(1))).is_err());
    assert!(ensured(None).is_err());
    assert!(ensured(Some(&Answer::Rows(vec![vec![Some(Value::Int(1))]]))).is_err());
}

#[test]
fn set_replaces_the_whole_row_and_delete_names_one() {
    let origins = ["https://a.example:443".to_owned()];
    let uses = ["contacts".to_owned(), "zn.call".to_owned()];
    let s = SetSecret {
        tenant: T,
        name: "api",
        origins: &origins,
        uses: &uses,
        sealed: &[1, 2, 3],
        key_version: 1,
        set_by: "ops on host",
    };
    let f = set(&s);
    assert_eq!((f.rows, f.what), (false, "secret set"));
    let p = &f.statement.params;
    assert_eq!(p[1], Some(Value::Text("api".into())));
    assert_eq!(p[2], Some(Value::Json(json!(["https://a.example:443"]))));
    assert_eq!(p[3], Some(Value::Json(json!(["contacts", "zn.call"]))));
    assert_eq!(p[4], Some(Value::Text("\\x010203".into())));
    assert_eq!(p[5], Some(Value::Int(1)));
    assert_eq!(p[6], Some(Value::Text("ops on host".into())));
    let sql = &f.statement.sql;
    assert!(
        sql.contains("ON CONFLICT (\"tenant_id\", \"name\") DO UPDATE SET"),
        "{sql}"
    );
    for c in [
        "origins",
        "uses",
        "sealed",
        "key_version",
        "set_at",
        "set_by",
    ] {
        assert!(
            sql.contains(&format!("\"{c}\" = EXCLUDED.\"{c}\"")),
            "{c}: {sql}"
        );
    }
    let shown = format!("{s:?}");
    assert!(
        shown.contains("sealed_bytes: 3") && !shown.contains("[1, 2, 3]"),
        "{shown}"
    );
    let d = delete(T, "api");
    assert_eq!((d.rows, d.what), (true, "secret delete"));
    assert_eq!(
        d.statement.params,
        vec![Some(Value::Int(7)), Some(Value::Text("api".into()))]
    );
    assert!(
        d.statement
            .sql
            .contains("s.\"tenant_id\" = $1::int8 AND s.\"name\" = $2::text")
    );
    // Nothing deleted raises the missing verdict, so a record after it never commits alone.
    assert!(d.statement.sql.contains("RETURNING 1) SELECT zn_guard("));
    assert!(d.statement.sql.ends_with("'ZNV01', 0, 0)"));
}

#[test]
fn the_list_never_selects_the_value_and_pages_by_name() {
    assert!(!LIST.contains("sealed"), "{LIST}");
    assert!(LIST.contains("s.\"name\" > $2::text ORDER BY s.\"name\" LIMIT $3::int8"));
    assert!(LIST.contains("set_config('zn.tenant_id', ($1::int8)::text, true)"));
}

#[test]
fn the_fetch_reads_every_name_in_one_statement() -> Result<(), DbError> {
    let names: Vec<String> = (0..100).map(|i| format!("s{i}")).collect();
    let f = fetch(T, &names);
    assert_eq!((f.rows, f.what), (true, "secret fetch"));
    assert_eq!(f.statement.params.len(), 2);
    let Some(Some(Value::Json(Json::Array(sent)))) = f.statement.params.get(1) else {
        panic!("names as a JSON array");
    };
    assert_eq!(sent.len(), 100);
    assert!(FETCH.contains("ANY (ARRAY(SELECT jsonb_array_elements_text($2::jsonb)))"));
    assert!(FETCH.contains("k.\"version\" = s.\"key_version\""));
    let row: Row = vec![
        Some(Value::Text("api".into())),
        Some(Value::Json(json!(["https://a.example:443"]))),
        Some(Value::Json(json!(["contacts"]))),
        Some(Value::Text("01ff".into())),
        Some(Value::Int(1)),
        Some(Value::Text("aa".into())),
        Some(Value::Int(1)),
    ];
    let got = fetched(Some(&Answer::Rows(vec![row.clone()])))?;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].sealed, vec![1, 0xff]);
    assert_eq!(got[0].key.wrapped, vec![0xaa]);
    assert_eq!(got[0].origins, ["https://a.example:443"]);
    let shown = format!("{:?}", got[0]);
    assert!(
        shown.contains("sealed_bytes: 2") && shown.contains("wrapped_bytes: 1"),
        "{shown}"
    );
    let mut bad = row;
    bad[1] = Some(Value::Json(json!([1])));
    assert!(fetched(Some(&Answer::Rows(vec![bad]))).is_err());
    assert!(fetched(Some(&Answer::Count(0))).is_err());
    Ok(())
}

#[test]
fn the_migration_creates_tenant_led_tables_with_force_rls_and_a_control_check_table()
-> Result<(), IdentError> {
    let lists = framework_migrations(&role("zn_app"), &role("zn_control"))?;
    assert_eq!(lists.len(), 3);
    assert_eq!(lists[0].id, "sql-0005-secrets");
    let statements: Vec<String> = lists[0].ops.iter().flat_map(DdlOp::statements).collect();
    let all = statements.join(";\n");
    for t in ["zn_tenant_key", "zn_secret"] {
        assert!(
            all.contains(&format!(
                "ALTER TABLE \"{t}\" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"
            )),
            "{t}: {all}"
        );
        assert!(all.contains("TO \"zn_app\""), "{all}");
    }
    assert!(
        all.contains("PRIMARY KEY (\"tenant_id\", \"version\")"),
        "{all}"
    );
    assert!(
        all.contains("PRIMARY KEY (\"tenant_id\", \"name\")"),
        "{all}"
    );
    assert!(
        all.contains("FOREIGN KEY (\"tenant_id\", \"key_version\") REFERENCES \"zn_tenant_key\" (\"tenant_id\", \"version\")"),
        "{all}"
    );
    assert!(
        all.contains("ON \"zn_secret\" (\"tenant_id\", \"key_version\")"),
        "{all}"
    );
    // The check table is the control role's alone.
    let check: Vec<&String> = statements
        .iter()
        .filter(|s| s.contains("zn_secret_check"))
        .collect();
    assert!(
        check.iter().any(|s| s.contains("TO \"zn_control\"")),
        "{check:?}"
    );
    assert!(!check.iter().any(|s| s.contains("zn_app")), "{check:?}");
    assert!(
        !check.iter().any(|s| s.contains("ROW LEVEL SECURITY")),
        "{check:?}"
    );
    Ok(())
}

// ── data keys append-only for the application role | review 2026-12-18b ──
#[test]
fn the_second_migration_makes_the_data_keys_append_only_for_the_application_role()
-> Result<(), IdentError> {
    let lists = framework_migrations(&role("zn_app"), &role("zn_control"))?;
    let ids: Vec<&str> = lists.iter().map(|m| m.id).collect();
    assert_eq!(
        ids,
        [
            MIGRATION,
            KEYS_APPEND_ONLY_MIGRATION,
            CHECK_APPEND_ONLY_MIGRATION
        ]
    );
    assert_eq!(
        KEYS_APPEND_ONLY_MIGRATION,
        "sql-0006-secret-keys-append-only"
    );
    let statements: Vec<String> = lists[1].ops.iter().flat_map(DdlOp::statements).collect();
    assert_eq!(
        statements,
        ["REVOKE UPDATE, DELETE ON \"zn_tenant_key\" FROM \"zn_app\""]
    );
    // One transaction, and no lock that stops reads or writes of the table.
    assert!(lists[1].ops.iter().all(DdlOp::in_transaction));
    // The values table keeps UPDATE and DELETE: a set is an upsert and a delete removes a row.
    assert!(!statements.iter().any(|s| s.contains("\"zn_secret\"")));
    Ok(())
}

// ── The check table append-only for the control role | review 2026-12-19 ──
#[test]
fn the_third_migration_makes_the_check_append_only_for_the_control_role() -> Result<(), IdentError>
{
    let lists = framework_migrations(&role("zn_app"), &role("zn_control"))?;
    assert_eq!(lists[2].id, CHECK_APPEND_ONLY_MIGRATION);
    assert_eq!(
        CHECK_APPEND_ONLY_MIGRATION,
        "sql-0007-secret-check-append-only"
    );
    let statements: Vec<String> = lists[2].ops.iter().flat_map(DdlOp::statements).collect();
    assert_eq!(
        statements,
        ["REVOKE UPDATE, DELETE ON \"zn_secret_check\" FROM \"zn_control\""]
    );
    assert!(lists[2].ops.iter().all(DdlOp::in_transaction));
    Ok(())
}
