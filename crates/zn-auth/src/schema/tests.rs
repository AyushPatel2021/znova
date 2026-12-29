use super::*;

fn role() -> AppRole {
    AppRole::new(Ident::new("zn_app").expect("valid")).expect("not special")
}

fn sql(op: &DdlOp) -> String {
    op.statements().join(";\n")
}

#[test]
fn five_migrations_with_stable_ids() {
    let m = framework_migrations(&role()).expect("constant names are valid");
    let ids: Vec<&str> = m.iter().map(|m| m.id).collect();
    assert_eq!(
        ids,
        [
            "auth-0001-credential",
            "auth-0002-session",
            "auth-0003-login-failure",
            "auth-0004-session-breached",
            "auth-0008-credential-setup"
        ]
    );
    let shapes: Vec<usize> = m.iter().map(|m| m.ops.len()).collect();
    assert_eq!(shapes, [2, 4, 3, 1, 1]);
    assert!(m[0].ops[0].in_transaction());
    assert!(
        !m[0].ops[1].in_transaction(),
        "the unique index builds concurrently"
    );
}

#[test]
fn the_credential_table_is_isolated_and_keyed_by_login() {
    let m = framework_migrations(&role()).expect("valid");
    let sql = sql(&m[0].ops[0]);
    for part in [
        "CREATE TABLE \"zn_credential\"",
        "\"id\" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME \"zn_credential__id__seq\" \
         START WITH 1 MAXVALUE 9007199254740991)",
        "\"tenant_id\" bigint NOT NULL",
        "\"user\" bigint NOT NULL",
        "\"auth_epoch\" bigint NOT NULL,",
        "\"failed_since\" timestamptz,",
        "\"locked_until\" timestamptz,",
        "\"updated_at\" timestamptz NOT NULL DEFAULT now()",
        "CONSTRAINT \"zn_credential__login__pk\" PRIMARY KEY (\"tenant_id\", \"login\")",
        "CONSTRAINT \"zn_credential__login__ck\" CHECK (char_length(\"login\") <= 254)",
        "FORCE ROW LEVEL SECURITY",
        "TO \"zn_app\"",
    ] {
        assert!(sql.contains(part), "missing {part:?} in\n{sql}");
    }
    let index = m[0].ops[1].statements().join(";");
    assert!(
        index
            .contains("CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS \"zn_credential__user__uq\""),
        "{index}"
    );
    assert!(index.contains("(\"tenant_id\", \"user\")"), "{index}");
}

#[test]
fn the_session_table_stores_only_the_token_hash_and_cascades() {
    let m = framework_migrations(&role()).expect("valid");
    let create = sql(&m[1].ops[0]);
    for part in [
        "CREATE TABLE \"zn_session\"",
        "CONSTRAINT \"zn_session__token_sha256__pk\" PRIMARY KEY (\"tenant_id\", \"token_sha256\")",
        "CHECK (char_length(\"token_sha256\") <= 64)",
        "\"expires_at\" timestamptz NOT NULL",
        "FORCE ROW LEVEL SECURITY",
        "GRANT USAGE, SELECT ON SEQUENCE \"zn_session__id__seq\" TO \"zn_app\"",
    ] {
        assert!(create.contains(part), "missing {part:?} in\n{create}");
    }
    assert!(!create.contains("\"token\" "), "{create}");
    let index = sql(&m[1].ops[1]);
    assert!(index.contains("\"zn_session__user__ix\""), "{index}");
    let fk = sql(&m[1].ops[2]);
    for part in [
        "\"zn_session__user__fk\"",
        "FOREIGN KEY (\"tenant_id\", \"user\") REFERENCES \"zn_credential\" (\"tenant_id\", \"user\")",
        "ON DELETE CASCADE",
        "NOT VALID",
    ] {
        assert!(fk.contains(part), "missing {part:?} in\n{fk}");
    }
    assert!(sql(&m[1].ops[3]).contains("VALIDATE CONSTRAINT \"zn_session__user__fk\""));
}

#[test]
fn the_failure_table_is_keyed_by_user_and_prefix() {
    let m = framework_migrations(&role()).expect("valid");
    let create = sql(&m[2].ops[0]);
    for part in [
        "CREATE TABLE \"zn_login_failure\"",
        "CONSTRAINT \"zn_login_failure__prefix__pk\" PRIMARY KEY (\"tenant_id\", \"user\", \"prefix\")",
        "\"window_start\" timestamptz NOT NULL",
        "FORCE ROW LEVEL SECURITY",
    ] {
        assert!(create.contains(part), "missing {part:?} in\n{create}");
    }
    let fk = sql(&m[2].ops[1]);
    assert!(fk.contains("ON DELETE CASCADE"), "{fk}");
    assert!(sql(&m[2].ops[2]).contains("VALIDATE CONSTRAINT \"zn_login_failure__user__fk\""));
}

#[test]
fn names_are_valid() {
    let n = Names::new().expect("valid");
    assert_eq!(n.credential.as_str(), "zn_credential");
    assert_eq!(
        object(&n.session, "id", "seq").map(|i| i.as_str().to_owned()),
        Ok("zn_session__id__seq".to_owned())
    );
}

#[test]
fn the_breached_mark_is_a_column_with_a_constant_default() {
    let m = framework_migrations(&role()).expect("valid");
    let add = sql(&m[3].ops[0]);
    assert!(
        add.contains(
            "ALTER TABLE \"zn_session\" ADD COLUMN \"breached\" boolean NOT NULL DEFAULT false"
        ),
        "{add}"
    );
    assert!(m[3].ops[0].in_transaction());
}

#[test]
fn the_setup_mark_is_a_column_with_a_constant_default() {
    let m = framework_migrations(&role()).expect("valid");
    let setup = &m[4];
    assert_eq!(setup.id, "auth-0008-credential-setup");
    let add = sql(&setup.ops[0]);
    assert!(
        add.contains(
            "ALTER TABLE \"zn_credential\" ADD COLUMN \"setup\" boolean NOT NULL DEFAULT false"
        ),
        "{add}"
    );
    assert!(setup.ops[0].in_transaction());
}
