#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::*;
use crate::db::{Item, Row};

fn key() -> KeyRef<'static> {
    KeyRef {
        tenant: TenantId(7),
        principal: 42,
        key: "a1b2-c3",
    }
}

fn new() -> NewClaim {
    NewClaim {
        salt: [0xab; SALT_BYTES],
        fingerprint: [0x01; FINGERPRINT_BYTES],
        claim: [0xf0; CLAIM_BYTES],
        ttl: Duration::from_hours(24),
    }
}

#[test]
fn the_claim_binds_the_key_its_parts_as_bytea_and_the_life_in_seconds() {
    let f = claim(&key(), &new());
    assert_eq!(f.tenant, TenantId(7));
    assert!(f.rows);
    assert_eq!(f.what, "request key claim");
    let p = &f.statement.params;
    assert_eq!(p.len(), 7);
    assert_eq!(p[0], Some(Value::Int(7)));
    assert_eq!(p[1], Some(Value::Int(42)));
    assert_eq!(p[2], Some(Value::Text("a1b2-c3".into())));
    assert_eq!(p[3], Some(Value::Text(format!("\\x{}", "ab".repeat(16)))));
    assert_eq!(p[4], Some(Value::Text(format!("\\x{}", "01".repeat(32)))));
    assert_eq!(p[5], Some(Value::Text(format!("\\x{}", "f0".repeat(16)))));
    assert_eq!(p[6], Some(Value::Int(86_400)));
    let sql = &f.statement.sql;
    assert!(
        sql.starts_with("WITH c AS (INSERT INTO \"zn_request_key\" AS k"),
        "{sql}"
    );
    assert!(
        sql.contains("ON CONFLICT (\"tenant_id\", \"principal\", \"key\") DO UPDATE"),
        "{sql}"
    );
    // A live row is returned unchanged: every column keeps its value unless the row expired.
    for c in [
        "salt",
        "fingerprint",
        "claim",
        "status",
        "answer",
        "expires_at",
    ] {
        assert!(
            sql.contains(&format!(
                "\"{c}\" = CASE WHEN k.\"expires_at\" <= now() THEN"
            )),
            "{c}: {sql}"
        );
    }
    assert!(
        sql.contains(
            "RETURNING k.\"claim\" = $6::bytea AS \"ours\", encode(k.\"salt\", 'hex') AS \"salt\", \
             encode(k.\"fingerprint\", 'hex') AS \"fingerprint\", k.\"status\", k.\"answer\")"
        ),
        "{sql}"
    );
    // After its row is taken, the claim sets `lock_timeout` back to the session's own value: the
    // opening's shorter bound is the claim's only.
    assert!(
        sql.ends_with(
            "set_config('lock_timeout', (SELECT s.\"reset_val\" FROM pg_settings AS s \
             WHERE s.\"name\" = 'lock_timeout'), true) FROM c"
        ),
        "{sql}"
    );
}

#[test]
fn a_key_never_reaches_debug_output() {
    let shown = format!("{:?}", key());
    assert!(!shown.contains("a1b2-c3"), "{shown}");
    assert!(shown.contains("key_bytes: 7"), "{shown}");
    let shown = format!("{:?}", claim(&key(), &new()));
    assert!(!shown.contains("a1b2-c3"), "{shown}");
    assert!(shown.contains("request key claim"), "{shown}");
    let shown = format!(
        "{:?}",
        finish(
            &key(),
            &[0x0f; CLAIM_BYTES],
            201,
            &json!({"made": "x-canary"})
        )
    );
    assert!(
        !shown.contains("x-canary") && !shown.contains("a1b2-c3"),
        "{shown}"
    );
}

#[test]
fn the_finish_guards_its_one_row_in_sql() {
    let f = finish(&key(), &[0x0f; CLAIM_BYTES], 201, &json!({"id": 5}));
    assert!(f.rows);
    let p = &f.statement.params;
    assert_eq!(p.len(), 6);
    assert_eq!(p[3], Some(Value::Text(format!("\\x{}", "0f".repeat(16)))));
    assert_eq!(p[4], Some(Value::Int(201)));
    assert_eq!(p[5], Some(Value::Json(json!({"id": 5}))));
    let sql = &f.statement.sql;
    assert!(sql.contains("k.\"claim\" = $4::bytea RETURNING 1"), "{sql}");
    assert!(
        sql.ends_with(
            "SELECT zn_guard(CASE WHEN count(*) = 1 THEN '{}'::int8[] ELSE ARRAY[count(*)] END, \
             'ZNV01', 0, 0) FROM u"
        ),
        "{sql}"
    );
    // A wave item like any other, for its tenant.
    let item = Item::Fixed(f);
    assert_eq!(item.kind(), "request key finish");
}

#[test]
fn the_lookup_and_the_sweep_stay_inside_the_tenant() {
    assert!(LOOKUP.contains("set_config('zn.tenant_id', ($1::int8)::text, true)"));
    assert!(LOOKUP.contains("k.\"tenant_id\" = $1::int8 AND k.\"principal\" = $2::int8"));
    assert!(LOOKUP.contains("k.\"expires_at\" > now() AND k.\"status\" <> 0"));
    assert!(SWEEP.contains("x.\"tenant_id\" = $1::int8 AND x.\"expires_at\" <= now()"));
    assert!(SWEEP.contains("ORDER BY x.\"expires_at\" LIMIT $2::int8 FOR UPDATE SKIP LOCKED"));
    assert!(SWEEP.contains("r.\"tenant_id\" = $1::int8"));
}

/// A claim's answer row: [`row`] and the `lock_timeout` the claim set back.
fn claim_row(ours: Option<bool>, salt: &str, fp: &str, status: i64) -> Row {
    let mut r = row(ours, salt, fp, status);
    r.push(Some(Value::Text("2s".to_owned())));
    r
}

fn row(ours: Option<bool>, salt: &str, fp: &str, status: i64) -> Row {
    let mut r: Row = ours.map(|o| Some(Value::Bool(o))).into_iter().collect();
    r.extend([
        Some(Value::Text(salt.to_owned())),
        Some(Value::Text(fp.to_owned())),
        Some(Value::Int(status)),
        Some(Value::Json(json!({"id": 3}))),
    ]);
    r
}

#[test]
fn a_claim_answer_decodes_and_every_other_shape_is_refused() {
    let salt = "AB".repeat(16);
    let fp = "0f".repeat(32);
    let got = claimed(Some(&Answer::Rows(vec![claim_row(
        Some(false),
        &salt,
        &fp,
        201,
    )])))
    .unwrap();
    assert_eq!(
        got,
        Stored {
            ours: false,
            salt: [0xab; 16],
            fingerprint: [0x0f; 32],
            status: 201,
            answer: json!({"id": 3}),
        }
    );
    let refused = |a: Option<&Answer>| claimed(a).unwrap_err().code();
    assert_eq!(refused(None), "ZN-S322");
    assert_eq!(refused(Some(&Answer::Count(1))), "ZN-S322");
    assert_eq!(refused(Some(&Answer::Rows(vec![]))), "ZN-S322");
    let two = vec![
        claim_row(Some(true), &salt, &fp, 0),
        claim_row(Some(true), &salt, &fp, 0),
    ];
    assert_eq!(refused(Some(&Answer::Rows(two))), "ZN-S322");
    for bad in [
        claim_row(None, &salt, &fp, 0),
        claim_row(Some(true), &"ab".repeat(15), &fp, 0),
        claim_row(Some(true), &"zz".repeat(16), &fp, 0),
        claim_row(Some(true), &salt, &"ab".repeat(33), 0),
        claim_row(Some(true), &salt, &fp, -1),
        claim_row(Some(true), &salt, &fp, 70_000),
        // Without the trailing column, or with nothing at all.
        row(Some(true), &salt, &fp, 0),
        Vec::new(),
    ] {
        assert_eq!(refused(Some(&Answer::Rows(vec![bad]))), "ZN-S322");
    }
    // A lookup row has no `ours`.
    let found = stored(&row(None, &salt, &fp, 204), false).unwrap();
    assert!(!found.ours);
    assert_eq!(found.status, 204);
}

#[test]
fn hex_round_trips() {
    let bytes: Vec<u8> = (0..=255).collect();
    let Value::Text(text) = bytea(&bytes) else {
        panic!("text");
    };
    assert!(text.starts_with("\\x"));
    let back: [u8; 256] = unhex(&text[2..], "x").unwrap();
    assert_eq!(back.to_vec(), bytes);
    assert!(unhex::<1>("g0", "x").is_err());
    assert!(unhex::<1>("0", "x").is_err());
    assert!(unhex::<1>("é", "x").is_err());
}

#[test]
fn the_migration_creates_a_tenant_led_table_and_its_sweep_index() {
    let app = AppRole::new(Ident::new("zn_app").unwrap()).unwrap();
    let lists = framework_migrations(&app).unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].id, "sql-0003-request-keys");
    let [DdlOp::CreateTable(t), DdlOp::CreateIndex(ix)] = lists[0].ops.as_slice() else {
        panic!("a table and an index");
    };
    let sql = DdlOp::CreateTable(t.clone()).statements().join("\n");
    for part in [
        "\"salt\" bytea NOT NULL",
        "\"fingerprint\" bytea NOT NULL",
        "\"claim\" bytea NOT NULL",
        "\"answer\" jsonb NOT NULL",
        "PRIMARY KEY (\"tenant_id\", \"principal\", \"key\")",
        "CHECK (octet_length(\"key\") BETWEEN 1 AND 255)",
        "CHECK (octet_length(\"salt\") = 16)",
        "CHECK (octet_length(\"fingerprint\") = 32)",
        "CHECK (octet_length(\"claim\") = 16)",
        "FORCE ROW LEVEL SECURITY",
        "TO \"zn_app\"",
    ] {
        assert!(sql.contains(part), "{part}: {sql}");
    }
    assert_eq!(ix.columns[0].as_str(), "tenant_id");
    assert_eq!(ix.columns[1].as_str(), "expires_at");
    assert!(!ix.unique);
}
