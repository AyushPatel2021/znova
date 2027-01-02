#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::*;
use crate::error::RenderError;
use crate::query::{CmpOp, Cond, Dir, Exists, OrderBy, TableRef};

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

fn col(a: &str, c: &str) -> Col {
    Col {
        alias: id(a),
        column: id(c),
    }
}

fn shape(tz: bool) -> UserShape {
    UserShape {
        table: id("base_user"),
        active: id("active"),
        login: id("login"),
        company: id("company"),
        tz: tz.then(|| id("tz")),
        companies: id("base_user__companies"),
        roles: id("base_user__roles"),
        role_table: id("base_role"),
        role_key: id("key"),
        source: id("source"),
        target: id("target"),
    }
}

/// A session select: its token and a live credential epoch.
fn session() -> Start {
    Start::Row {
        select: Box::new(Select {
            tenant: TenantId(7),
            from: TableRef {
                table: id("zn_session"),
                alias: id("s"),
            },
            columns: vec![col("s", "id"), col("s", "user")],
            filter: Cond::And(vec![
                Cond::Cmp {
                    col: col("s", "token_sha256"),
                    op: CmpOp::Eq,
                    value: Value::Text("ab".into()),
                },
                Cond::Exists(Box::new(Exists {
                    from: TableRef {
                        table: id("zn_credential"),
                        alias: id("c"),
                    },
                    join: vec![(col("c", "user"), col("s", "user"))],
                    filter: Cond::True,
                })),
            ]),
            order: vec![],
            limit: Some(1),
            offset: None,
        }),
        user: col("s", "user"),
    }
}

const HEAD: &str = "SELECT \"zn$q\".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, \
     true) AS \"t\") AS \"zn$t\" CROSS JOIN LATERAL (SELECT ";

const ARRAYS: &str = "to_jsonb(ARRAY(SELECT \"zn$c\".\"target\" FROM \"base_user__companies\" AS \
     \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"tenant_id\" = \
     \"zn$u\".\"tenant_id\" AND \"zn$c\".\"source\" = \"zn$u\".\"id\" ORDER BY \"zn$c\".\"target\" \
     ASC NULLS LAST))";

const ROLES: &str = "to_jsonb(ARRAY(SELECT \"zn$r\".\"key\" FROM \"base_role\" AS \"zn$r\" WHERE \
     \"zn$r\".\"tenant_id\" = $1::int8 AND EXISTS (SELECT 1 FROM \"base_user__roles\" AS \"zn$l\" \
     WHERE \"zn$l\".\"tenant_id\" = $1::int8 AND \"zn$l\".\"tenant_id\" = \"zn$r\".\"tenant_id\" \
     AND \"zn$l\".\"target\" = \"zn$r\".\"id\" AND \"zn$l\".\"source\" = \"zn$u\".\"id\") ORDER BY \
     \"zn$r\".\"key\" ASC NULLS LAST))";

#[test]
fn a_session_read_joins_the_user_and_its_arrays_in_one_statement() {
    let s = shape(true);
    let st = render::scoped_principal(&PrincipalRead {
        shape: &s,
        start: session(),
    })
    .unwrap();
    let want = format!(
        "{HEAD}\"s\".\"id\" AS \"c0\", \"s\".\"user\" AS \"c1\", \"zn$u\".\"active\" AS \"c2\", \
         \"zn$u\".\"company\" AS \"c3\", \"zn$u\".\"tz\" AS \"c4\", {ARRAYS} AS \"c5\", {ROLES} AS \
         \"c6\" FROM \"zn_session\" AS \"s\" LEFT JOIN \"base_user\" AS \"zn$u\" ON \
         \"zn$u\".\"tenant_id\" = $1::int8 AND \"zn$u\".\"tenant_id\" = \"s\".\"tenant_id\" AND \
         \"zn$u\".\"id\" = \"s\".\"user\" AND \"zn$u\".\"active\" IS TRUE WHERE \"zn$t\".\"t\" IS \
         NOT NULL AND \"s\".\"tenant_id\" = $1::int8 AND (\"s\".\"token_sha256\" = $2::text AND \
         EXISTS (SELECT 1 FROM \"zn_credential\" AS \"c\" WHERE \"c\".\"tenant_id\" = $1::int8 AND \
         \"c\".\"tenant_id\" = \"s\".\"tenant_id\" AND \"c\".\"user\" = \"s\".\"user\")) LIMIT 1 \
         OFFSET 0) AS \"zn$q\""
    );
    assert_eq!(st.sql, want);
    assert_eq!(
        st.params,
        vec![Some(Value::Int(7)), Some(Value::Text("ab".into()))]
    );
}

#[test]
fn a_user_read_starts_from_the_user_table() {
    let s = shape(false);
    let st = render::scoped_principal(&PrincipalRead {
        shape: &s,
        start: Start::User {
            tenant: TenantId(3),
            id: 42,
        },
    })
    .unwrap();
    let want = format!(
        "{HEAD}\"zn$u\".\"active\" AS \"c0\", \"zn$u\".\"company\" AS \"c1\", {ARRAYS} AS \"c2\", \
         {ROLES} AS \"c3\" FROM \"base_user\" AS \"zn$u\" WHERE \"zn$t\".\"t\" IS NOT NULL AND \
         \"zn$u\".\"tenant_id\" = $1::int8 AND \"zn$u\".\"id\" = $2::int8 AND \"zn$u\".\"active\" \
         IS TRUE LIMIT 1 OFFSET 0) AS \"zn$q\""
    );
    assert_eq!(st.sql, want);
    assert_eq!(st.params, vec![Some(Value::Int(3)), Some(Value::Int(42))]);
}

#[test]
fn the_start_order_is_kept_and_its_limit_is_one() {
    let s = shape(false);
    let Start::Row { mut select, user } = session() else {
        panic!("a row start");
    };
    select.order = vec![OrderBy {
        col: col("s", "id"),
        dir: Dir::Desc,
        nulls_first: false,
    }];
    select.limit = Some(50);
    let st = render::scoped_principal(&PrincipalRead {
        shape: &s,
        start: Start::Row { select, user },
    })
    .unwrap();
    assert!(
        st.sql
            .ends_with(" ORDER BY \"s\".\"id\" DESC NULLS LAST LIMIT 1 OFFSET 0) AS \"zn$q\""),
        "{}",
        st.sql
    );
}

#[test]
fn a_start_without_columns_or_with_a_stray_alias_is_refused() {
    let s = shape(false);
    let Start::Row { mut select, user } = session() else {
        panic!("a row start");
    };
    select.columns.clear();
    let empty = render::scoped_principal(&PrincipalRead {
        shape: &s,
        start: Start::Row {
            select: select.clone(),
            user: user.clone(),
        },
    });
    assert_eq!(empty, Err(RenderError::Empty("principal start columns")));
    select.columns = vec![col("s", "id")];
    let stray = render::scoped_principal(&PrincipalRead {
        shape: &s,
        start: Start::Row {
            select,
            user: col("x", "user"),
        },
    });
    assert_eq!(stray, Err(RenderError::UnknownAlias("x".into())));
}

fn read(tz: bool) -> (UserShape, Start) {
    (shape(tz), session())
}

#[test]
fn a_row_splits_into_the_start_and_its_user() {
    let (s, start) = read(true);
    let q = PrincipalRead { shape: &s, start };
    let row = vec![
        Some(Value::Int(5)),
        Some(Value::Int(9)),
        Some(Value::Bool(true)),
        Some(Value::Int(2)),
        Some(Value::Text("Europe/Brussels".into())),
        Some(Value::Json(json!([2, null, 3]))),
        Some(Value::Json(json!(["contacts:user", null]))),
    ];
    assert_eq!(
        decode(&q, row),
        Ok(Found {
            row: vec![Some(Value::Int(5)), Some(Value::Int(9))],
            user: Some(UserRow {
                company: Some(2),
                tz: Some("Europe/Brussels".into()),
                companies: vec![2, 3],
                roles: vec!["contacts:user".into()],
            }),
        })
    );
}

#[test]
fn a_session_without_an_active_user_has_no_user() {
    let (s, start) = read(false);
    let q = PrincipalRead { shape: &s, start };
    let row = vec![
        Some(Value::Int(5)),
        Some(Value::Int(9)),
        None,
        None,
        Some(Value::Json(json!([]))),
        Some(Value::Json(json!([]))),
    ];
    assert_eq!(
        decode(&q, row),
        Ok(Found {
            row: vec![Some(Value::Int(5)), Some(Value::Int(9))],
            user: None,
        })
    );
}

#[test]
fn null_company_and_tz_read_as_none() {
    let s = shape(true);
    let q = PrincipalRead {
        shape: &s,
        start: Start::User {
            tenant: TenantId(1),
            id: 4,
        },
    };
    let row = vec![
        Some(Value::Bool(true)),
        None,
        None,
        Some(Value::Json(json!([7]))),
        Some(Value::Json(json!([]))),
    ];
    assert_eq!(
        decode(&q, row),
        Ok(Found {
            row: vec![],
            user: Some(UserRow {
                company: None,
                tz: None,
                companies: vec![7],
                roles: vec![],
            }),
        })
    );
}

#[test]
fn another_shape_is_a_decode_error() {
    let (s, start) = read(false);
    let q = PrincipalRead { shape: &s, start };
    let base = || {
        vec![
            Some(Value::Int(5)),
            Some(Value::Int(9)),
            Some(Value::Bool(true)),
            Some(Value::Int(1)),
            Some(Value::Json(json!([1]))),
            Some(Value::Json(json!(["a"]))),
        ]
    };
    let fails = |row: Row, what: &str| {
        assert_eq!(
            decode(&q, row),
            Err(DbError::Decode(format!(
                "a principal read has another shape: {what}"
            )))
        );
    };
    let mut short = base();
    short.pop();
    fails(short, "the column count");
    let mut marker = base();
    marker[2] = Some(Value::Bool(false));
    fails(marker, "the active marker");
    let mut companies = base();
    companies[4] = Some(Value::Json(json!(["one"])));
    fails(companies, "a company id");
    let mut not_array = base();
    not_array[4] = Some(Value::Int(1));
    fails(not_array, "the companies array");
    let mut roles = base();
    roles[5] = Some(Value::Json(json!([1])));
    fails(roles, "a role key");
    let mut roles_array = base();
    roles_array[5] = None;
    fails(roles_array, "the roles array");
}

#[test]
fn the_tenant_is_the_starts() {
    assert_eq!(session().tenant(), TenantId(7));
    assert_eq!(
        Start::User {
            tenant: TenantId(2),
            id: 1
        }
        .tenant(),
        TenantId(2)
    );
}

#[test]
fn debug_never_shows_the_start_filter() {
    let Start::Row { mut select, user } = session() else {
        panic!("a row start");
    };
    select.filter = Cond::Cmp {
        col: col("s", "token_sha256"),
        op: CmpOp::Eq,
        value: Value::Text("canary-token-hash".into()),
    };
    let s = shape(true);
    let q = PrincipalRead {
        shape: &s,
        start: Start::Row { select, user },
    };
    let shown = format!("{q:?}");
    assert!(
        !shown.contains("canary-token-hash") && shown.contains("zn_session"),
        "{shown}"
    );
    let by_user = format!(
        "{:?}",
        Start::User {
            tenant: TenantId(2),
            id: 5
        }
    );
    assert_eq!(by_user, "User { tenant: TenantId(2), id: 5 }");
}

/// The principal read only reads, so a negated `EXISTS` in its start filter is an anti join (#989).
#[test]
fn a_negated_exists_of_the_start_filter_is_not_exists() {
    let Start::Row { mut select, user } = session() else {
        panic!("a row start");
    };
    select.filter = Cond::Not(Box::new(Cond::Exists(Box::new(Exists {
        from: TableRef {
            table: id("zn_credential"),
            alias: id("c"),
        },
        join: vec![(col("c", "user"), col("s", "user"))],
        filter: Cond::True,
    }))));
    let s = shape(true);
    let sql = render::scoped_principal(&PrincipalRead {
        shape: &s,
        start: Start::Row { select, user },
    })
    .unwrap()
    .sql;
    assert!(
        sql.contains(" AND NOT EXISTS (SELECT 1 FROM \"zn_credential\""),
        "{sql}"
    );
    assert!(!sql.contains("IS NOT TRUE"), "{sql}");
}
