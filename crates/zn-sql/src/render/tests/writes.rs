//! Insert, update and delete rendering.

use super::*;

fn ins() -> Insert {
    Insert {
        tenant: TenantId(7),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("name"), id("amount")],
        computed: Vec::new(),
        rows: vec![
            vec![
                Some(Value::Text("a".into())),
                Some(Value::Decimal("1.50".into())),
            ],
            vec![Some(Value::Text("b".into())), None],
        ],
        returning: vec![id("id"), id("version")],
        money: Vec::new(),
    }
}

#[test]
fn inserts() {
    let mut q = ins();
    q.returning.clear();
    let s = insert(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"INSERT INTO "demo_item" ("tenant_id", "name", "amount") VALUES ($1::int8, $2::text, $3::numeric),"#,
            r#" ($1::int8, $4::text, NULL)"#
        )
    );
    assert_eq!(s.params.len(), 4);
    let mut q = ins();
    q.columns.clear();
    q.rows = vec![vec![], vec![]];
    q.returning.clear();
    assert_eq!(
        insert(&q).unwrap().sql,
        r#"INSERT INTO "demo_item" ("tenant_id") VALUES ($1::int8), ($1::int8)"#
    );
}

#[test]
fn inserts_with_returning_number_their_rows() {
    // Postgres does not document the order of RETURNING rows: each row comes back with its number.
    let s = insert(&ins()).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"MERGE INTO "demo_item" USING (VALUES (1::int8, $2::text, $3::numeric), (2::int8, $4::text, NULL))"#,
            r#" AS "zn$rows" ("zn$n", "name", "amount") ON FALSE WHEN NOT MATCHED THEN INSERT"#,
            r#" ("tenant_id", "name", "amount") VALUES ($1::int8, "zn$rows"."name", "zn$rows"."amount")"#,
            r#" RETURNING "zn$rows"."zn$n", "demo_item"."id", "demo_item"."version""#
        )
    );
    assert_eq!(s.params.len(), 4);
    // A column NULL in every row is inserted as NULL, never as a text-typed VALUES column.
    let mut q = ins();
    q.rows[0][1] = None;
    assert_eq!(
        insert(&q).unwrap().sql,
        concat!(
            r#"MERGE INTO "demo_item" USING (VALUES (1::int8, $2::text), (2::int8, $3::text))"#,
            r#" AS "zn$rows" ("zn$n", "name") ON FALSE WHEN NOT MATCHED THEN INSERT"#,
            r#" ("tenant_id", "name", "amount") VALUES ($1::int8, "zn$rows"."name", NULL)"#,
            r#" RETURNING "zn$rows"."zn$n", "demo_item"."id", "demo_item"."version""#
        )
    );
    // No columns at all: only the numbers.
    let mut q = ins();
    q.columns.clear();
    q.rows = vec![vec![], vec![]];
    assert_eq!(
        insert(&q).unwrap().sql,
        concat!(
            r#"MERGE INTO "demo_item" USING (VALUES (1::int8), (2::int8)) AS "zn$rows" ("zn$n") ON FALSE"#,
            r#" WHEN NOT MATCHED THEN INSERT ("tenant_id") VALUES ($1::int8)"#,
            r#" RETURNING "zn$rows"."zn$n", "demo_item"."id", "demo_item"."version""#
        )
    );
}

#[test]
fn a_single_row_insert_with_returning_stays_a_plain_insert() {
    // One row has only one order: no MERGE, the number is the constant 1.
    let mut q = ins();
    q.rows.truncate(1);
    let s = insert(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"INSERT INTO "demo_item" ("tenant_id", "name", "amount") VALUES ($1::int8, $2::text, $3::numeric)"#,
            r#" RETURNING 1::int8 AS "zn$n", "id", "version""#
        )
    );
    assert_eq!(s.params.len(), 3);
    let mut q = ins();
    q.columns.clear();
    q.rows = vec![vec![]];
    assert_eq!(
        insert(&q).unwrap().sql,
        r#"INSERT INTO "demo_item" ("tenant_id") VALUES ($1::int8) RETURNING 1::int8 AS "zn$n", "id", "version""#
    );
}

#[test]
fn insert_errors() {
    let mut q = ins();
    q.rows.clear();
    assert_eq!(insert(&q), Err(RenderError::Empty("insert rows")));
    let mut q = ins();
    q.rows[1].pop();
    assert_eq!(
        insert(&q),
        Err(RenderError::RowWidth {
            row: 1,
            expected: 2,
            got: 1
        })
    );
    // No insert supplies an `id`, so no row ever has id 0: the cascade's being-deleted guard
    // (`zn_sql::cascade::InsertGuard`, `CASE ... THEN 0`) relies on it (docs/decisions.md 2.2).
    for sys in ["tenant_id", "id"] {
        let mut q = ins();
        q.columns[0] = id(sys);
        assert_eq!(insert(&q), Err(RenderError::SystemColumn(sys.into())));
    }
    let mut q = ins();
    q.columns[1] = id("name");
    assert_eq!(insert(&q), Err(RenderError::DuplicateName("name".into())));
    let mut q = ins();
    q.rows[1][1] = Some(Value::Int(1));
    assert_eq!(
        insert(&q),
        Err(RenderError::MixedKinds("column amount".into()))
    );
    let mut q = ins();
    q.columns = vec![id("name")];
    q.rows = vec![vec![Some(Value::Text(String::new()))]; MAX_PARAMS];
    assert_eq!(insert(&q), Err(RenderError::TooManyParams(MAX_PARAMS + 1)));
    q.rows.pop();
    assert!(insert(&q).is_ok());
}

fn upd() -> Update {
    Update {
        tenant: TenantId(7),
        from: table("demo_item", "l"),
        columns: vec![id("name"), id("note"), id("amount")],
        computed: Vec::new(),
        rows: vec![
            (10, vec![Some(Value::Text("a".into())), None, None]),
            (11, vec![None, None, Some(Value::Decimal("2".into()))]),
        ],
        filter: cmp("owner", CmpOp::Eq, Value::Int(3)),
        old: Vec::new(),
        money: Vec::new(),
    }
}

#[test]
fn updates() {
    let s = update(&upd()).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"UPDATE "demo_item" AS "l" SET "name" = "zn$rows"."name", "note" = NULL, "amount" = "zn$rows"."amount""#,
            r#" FROM (VALUES ($2::int8, $3::text, NULL), ($4::int8, NULL, $5::numeric)) AS "zn$rows" ("id", "name", "amount")"#,
            r#" WHERE "l"."tenant_id" = $1::int8 AND "l"."id" = "zn$rows"."id" AND "l"."owner" = $6::int8"#
        )
    );
    assert_eq!(s.params[5], Some(Value::Int(3)));
}

#[test]
fn update_errors() {
    let mut q = upd();
    q.rows.clear();
    assert_eq!(update(&q), Err(RenderError::Empty("update rows")));
    let mut q = upd();
    q.columns.clear();
    assert_eq!(update(&q), Err(RenderError::Empty("update columns")));
    let mut q = upd();
    q.columns[2] = id("id");
    assert_eq!(update(&q), Err(RenderError::SystemColumn("id".into())));
    let mut q = upd();
    q.rows[0].1.push(None);
    assert!(matches!(
        update(&q),
        Err(RenderError::RowWidth { row: 0, .. })
    ));
    let mut q = upd();
    q.rows[1].0 = 10;
    assert_eq!(update(&q), Err(RenderError::DuplicateId(10)));
    let mut q = upd();
    q.rows[1].1[0] = Some(Value::Bool(true));
    assert_eq!(
        update(&q),
        Err(RenderError::MixedKinds("column name".into()))
    );
    let mut q = upd();
    q.filter = Cond::IsNull {
        col: col("z", "x"),
        negated: false,
    };
    assert_eq!(update(&q), Err(RenderError::UnknownAlias("z".into())));
}

#[test]
fn deletes() {
    let q = Delete {
        tenant: TenantId(7),
        from: table("demo_item", "l"),
        ids: vec![3, 1, 3],
        filter: Cond::True,
    };
    let s = delete(&q).unwrap();
    assert_eq!(
        s.sql,
        r#"DELETE FROM "demo_item" AS "l" WHERE "l"."tenant_id" = $1::int8 AND "l"."id" = ANY($2::int8[])"#
    );
    assert_eq!(s.params[1], Some(Value::Text("{3,1,3}".into())));
    let mut q = q;
    q.filter = Cond::False;
    assert!(delete(&q).unwrap().sql.ends_with(" AND FALSE"));
    q.ids.clear();
    assert_eq!(delete(&q), Err(RenderError::Empty("delete ids")));
}

#[test]
fn deletes_links() {
    let q = DeleteLinks {
        tenant: TenantId(7),
        table: id("demo_item__tags"),
        source: id("source"),
        target: id("target"),
        source_id: 4,
        target_ids: vec![9, 2],
    };
    let s = delete_links(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"DELETE FROM "demo_item__tags" WHERE "tenant_id" = $1::int8"#,
            r#" AND "source" = $2::int8 AND "target" = ANY($3::int8[])"#
        )
    );
    assert_eq!(
        s.params,
        vec![
            Some(Value::Int(7)),
            Some(Value::Int(4)),
            Some(Value::Text("{9,2}".into()))
        ]
    );
    let mut q = q;
    q.target_ids.clear();
    assert_eq!(
        delete_links(&q),
        Err(RenderError::Empty("delete link targets"))
    );
}

/// An update binds the tenant and the filter's values once and each row's id and values: exactly
/// the rows [`update_rows_max`] names fit, one more is refused. NULLs bind nothing.
#[test]
fn update_rows_max_is_the_last_row_that_binds() {
    let mut q = upd();
    q.filter = Cond::And(vec![
        cmp("owner", CmpOp::Eq, Value::Int(3)),
        cmp("name", CmpOp::Eq, Value::Text("x".into())),
    ]);
    let row = |id| {
        (
            id,
            vec![
                Some(Value::Text("a".into())),
                Some(Value::Text("b".into())),
                Some(Value::Decimal("1".into())),
            ],
        )
    };
    q.rows = vec![row(1)];
    // The tenant and two filter values once; an id and three values per row.
    let max = update_rows_max(&q).unwrap();
    assert_eq!(max, (MAX_PARAMS - 3) / 4);
    q.rows = (1..=i64::try_from(max).unwrap()).map(row).collect();
    assert_eq!(update(&q).unwrap().params.len(), 3 + 4 * max);
    q.rows.push(row(i64::try_from(max).unwrap() + 1));
    assert!(matches!(update(&q), Err(RenderError::TooManyParams(n)) if n > MAX_PARAMS));
    // A first row with NULLs measures the same.
    q.rows = vec![(1, vec![None, Some(Value::Text("b".into())), None])];
    assert_eq!(update_rows_max(&q), Ok(max));
    q.rows.clear();
    assert_eq!(update_rows_max(&q), Err(RenderError::Empty("update rows")));
}

// ── An update's old values (docs/decisions.md 3.1, build step 1) ──

#[test]
fn an_update_returns_the_old_values_it_names_in_the_same_statement() {
    let mut q = upd();
    q.old = vec![id("name"), id("version")];
    let s = update(&q).unwrap();
    let plain = update(&upd()).unwrap();
    assert_eq!(
        s.sql,
        format!(
            "{}{}",
            plain.sql,
            r#" RETURNING WITH (OLD AS "zn$old") "zn$old"."id", "zn$old"."name", "zn$old"."version""#
        )
    );
    assert_eq!(s.params, plain.params, "no parameter more");
    // The output alias is ours: a table aliased `old` keeps its own name in the statement.
    q.from = table("demo_item", "old");
    q.filter = Cond::True;
    let s = update(&q).unwrap();
    assert!(
        s.sql.starts_with(r#"UPDATE "demo_item" AS "old" SET"#),
        "{}",
        s.sql
    );
    assert!(s.sql.ends_with(r#""zn$old"."version""#), "{}", s.sql);
    // A column twice is refused; the bind limit is unchanged by what comes back.
    let mut twice = upd();
    twice.old = vec![id("name"), id("name")];
    assert_eq!(
        update(&twice),
        Err(RenderError::DuplicateName("name".into()))
    );
    let mut back = upd();
    back.old = vec![id("name")];
    assert_eq!(update_rows_max(&back), update_rows_max(&upd()));
}

// ── Rows removed by a key column (#833 step 3) ──

#[test]
fn deletes_by_a_key_column_answering_the_keys_that_went() {
    let q = crate::query::DeleteKeyed {
        tenant: TenantId(7),
        from: table("zn_credential", "c"),
        key: id("user"),
        keys: vec![9, 3, 9, 1],
    };
    let s = crate::render::delete_keyed(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"DELETE FROM "zn_credential" AS "c" WHERE "c"."tenant_id" = $1::int8"#,
            r#" AND "c"."user" = ANY($2::int8[]) RETURNING "c"."user""#
        )
    );
    // Sorted and without repeats, one array parameter whatever the number of keys.
    assert_eq!(
        s.params,
        vec![Some(Value::Int(7)), Some(Value::Text("{1,3,9}".into()))]
    );
    let mut q = q;
    q.keys.clear();
    assert_eq!(
        crate::render::delete_keyed(&q),
        Err(RenderError::Empty("keyed delete keys"))
    );
}
