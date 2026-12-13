#![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

use super::*;
use crate::render::{MAX_PARAMS, collisions};

fn id(name: &str) -> Ident {
    Ident::new(name).unwrap()
}

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.to_owned()))
}

/// `order_line (order, code)` with `n` rows.
fn line_rule(n: usize) -> RuleRows {
    RuleRows {
        table: id("order_line"),
        columns: vec![id("order"), id("code")],
        rows: (0..n)
            .map(|i| vec![Some(Value::Int(9)), text(&format!("c{}", i % 3))])
            .collect(),
    }
}

fn probe(rules: Vec<RuleRows>) -> Probe {
    Probe {
        tenant: TenantId(4),
        rules,
    }
}

#[test]
fn one_branch_per_rule_arrays_per_column_and_the_tenant_first() {
    let st = collisions(&probe(vec![line_rule(2)])).unwrap();
    assert_eq!(
        st.sql,
        "SELECT \"zn$q\".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS \"t\") \
         AS \"zn$t\" CROSS JOIN LATERAL (SELECT \"zn$c\".\"rule\", \"zn$c\".\"ord\", \
         \"zn$c\".\"taken\", \"zn$c\".\"first\" FROM ((SELECT 0 AS \"rule\", \"zn$r\".\"ord\", \
         EXISTS (SELECT 1 FROM \"order_line\" AS \"zn$u\" WHERE \"zn$u\".\"tenant_id\" = $1::int8 \
         AND \"zn$u\".\"order\" = \"zn$r\".\"c0\" AND \"zn$u\".\"code\" = \"zn$r\".\"c1\") AS \"taken\", \
         min(\"zn$r\".\"ord\") OVER \"zn$w\" AS \"first\" FROM unnest($2::int8[], $3::text[]) WITH \
         ORDINALITY AS \"zn$r\" (\"c0\", \"c1\", \"ord\") WHERE \"zn$t\".\"t\" IS NOT NULL AND \
         \"zn$r\".\"c0\" IS NOT NULL AND \"zn$r\".\"c1\" IS NOT NULL WINDOW \"zn$w\" AS (PARTITION BY \
         \"zn$r\".\"c0\", \"zn$r\".\"c1\"))) AS \"zn$c\" WHERE \"zn$c\".\"taken\" OR \"zn$c\".\"ord\" > \
         \"zn$c\".\"first\" ORDER BY \"zn$c\".\"rule\", \"zn$c\".\"ord\" OFFSET 0) AS \"zn$q\""
    );
    assert_eq!(
        st.params,
        vec![
            Some(Value::Int(4)),
            Some(Value::Text("{\"9\",\"9\"}".into())),
            Some(Value::Text("{\"c0\",\"c1\"}".into())),
        ]
    );
}

#[test]
fn the_text_and_parameters_do_not_grow_with_rows() {
    let two = collisions(&probe(vec![line_rule(2)])).unwrap();
    let thousand = collisions(&probe(vec![line_rule(1000)])).unwrap();
    assert_eq!(two.sql, thousand.sql);
    assert_eq!(two.params.len(), thousand.params.len());
    assert_eq!(thousand.params.len(), 3);
}

#[test]
fn rules_join_by_union_and_nulls_keep_their_place() {
    let codes = RuleRows {
        table: id("contact"),
        columns: vec![id("code")],
        rows: vec![vec![text("a\"b\\")], vec![None], vec![text("NULL")]],
    };
    let price = RuleRows {
        table: id("item"),
        columns: vec![id("price")],
        rows: vec![vec![Some(Value::Decimal("1.0".into()))], vec![None]],
    };
    let st = collisions(&probe(vec![codes, price])).unwrap();
    assert!(
        st.sql.contains(") UNION ALL (SELECT 1 AS \"rule\""),
        "{}",
        st.sql
    );
    assert!(st.sql.contains("unnest($3::numeric[])"), "{}", st.sql);
    assert_eq!(
        st.params[1],
        Some(Value::Text(r#"{"a\"b\\",NULL,"NULL"}"#.into()))
    );
    assert_eq!(st.params[2], Some(Value::Text("{\"1.0\",NULL}".into())));
    // A column with no value at all is cast as text: every row of it is skipped anyway.
    let empty = RuleRows {
        table: id("t"),
        columns: vec![id("c")],
        rows: vec![vec![None]],
    };
    let st = collisions(&probe(vec![empty])).unwrap();
    assert!(st.sql.contains("unnest($2::text[])"), "{}", st.sql);
}

#[test]
fn malformed_probes_are_refused_before_sending() {
    let code = |p: Probe| collisions(&p).unwrap_err().code();
    assert_eq!(code(probe(vec![])), "ZN-S302");
    let no_columns = RuleRows {
        table: id("t"),
        columns: vec![],
        rows: vec![],
    };
    assert_eq!(code(probe(vec![no_columns])), "ZN-S302");
    let mut narrow = line_rule(2);
    narrow.rows[1].pop();
    assert_eq!(code(probe(vec![narrow])), "ZN-S303");
    let mut mixed = line_rule(2);
    mixed.rows[1][0] = text("9");
    assert_eq!(code(probe(vec![mixed])), "ZN-S308");
    // One parameter per key column: past the protocol's limit the probe is refused.
    let at_limit = |n: usize| RuleRows {
        table: id("t"),
        columns: (0..n).map(|i| id(&format!("c{i}"))).collect(),
        rows: vec![(0..n).map(|_| text("x")).collect()],
    };
    assert!(collisions(&probe(vec![at_limit(MAX_PARAMS - 1)])).is_ok());
    assert_eq!(code(probe(vec![at_limit(MAX_PARAMS)])), "ZN-S306");
}

#[test]
fn answers_decode_into_rows_and_what_they_collide_with() {
    let row = |rule: i64, ord: i64, taken: bool, first: i64| {
        vec![
            Some(Value::Int(rule)),
            Some(Value::Int(ord)),
            Some(Value::Bool(taken)),
            Some(Value::Int(first)),
        ]
    };
    assert_eq!(
        collision(&row(1, 3, true, 3)).unwrap(),
        Collision {
            rule: 1,
            row: 2,
            with: With::Existing
        }
    );
    assert_eq!(
        collision(&row(0, 5, false, 2)).unwrap(),
        Collision {
            rule: 0,
            row: 4,
            with: With::Row(1)
        }
    );
    for bad in [
        row(0, 0, true, 1),
        row(0, 2, false, 2),
        row(0, 2, false, 3),
        row(-1, 2, true, 1),
        vec![Some(Value::Int(0))],
    ] {
        assert_eq!(collision(&bad).unwrap_err().code(), "ZN-S322", "{bad:?}");
    }
}
