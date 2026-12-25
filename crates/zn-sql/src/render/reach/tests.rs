use super::*;
use crate::Ident;
use crate::query::ReachEdge;

fn id(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{e}"))
}

fn q() -> Reach {
    Reach {
        tenant: TenantId(7),
        roots: vec![3, 1],
        edges: vec![
            ReachEdge {
                from: Reach::ROOT,
                table: id("sales_order_line"),
                column: id("order"),
                pick: id("id"),
                tag: 1,
            },
            ReachEdge {
                from: 1,
                table: id("sales_note"),
                column: id("line"),
                pick: id("id"),
                tag: 2,
            },
        ],
    }
}

const WALK: &str = "WITH RECURSIVE \"zn$reach\" (\"tag\", \"id\") AS (SELECT 0::int8, \"zn$r\".\"id\" \
    FROM unnest($2::int8[]) AS \"zn$r\" (\"id\") UNION SELECT \"zn$e\".\"tag\", \"zn$e\".\"id\" FROM \
    \"zn$reach\" AS \"zn$p\" CROSS JOIN LATERAL (SELECT 1::int8 AS \"tag\", \"zn$c\".\"id\" AS \"id\" \
    FROM \"sales_order_line\" AS \"zn$c\" WHERE \"zn$p\".\"tag\" = 0 AND \"zn$c\".\"tenant_id\" = \
    $1::int8 AND \"zn$c\".\"order\" = \"zn$p\".\"id\" UNION ALL SELECT 2::int8 AS \"tag\", \
    \"zn$c\".\"id\" AS \"id\" FROM \"sales_note\" AS \"zn$c\" WHERE \"zn$p\".\"tag\" = 1 AND \
    \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"line\" = \"zn$p\".\"id\") AS \"zn$e\") SELECT \
    \"tag\", \"id\" FROM \"zn$reach\"";

#[test]
fn one_statement_over_every_edge_capped() -> Result<(), RenderError> {
    let s = reach(&q(), 10_001)?;
    assert_eq!(s.sql, format!("{WALK} LIMIT 10001"));
    assert_eq!(
        s.params,
        vec![Some(Value::Int(7)), Some(Value::Text("{3,1}".into()))]
    );
    Ok(())
}

#[test]
fn the_cursor_runs_the_same_walk_and_its_pages_and_close_bind_nothing() -> Result<(), RenderError> {
    let d = declare_reach(&q(), 4)?;
    assert_eq!(
        d.sql,
        format!("DECLARE \"zn$reach4\" NO SCROLL CURSOR FOR {WALK}")
    );
    assert_eq!(d.params, reach(&q(), 1)?.params);
    let f = fetch_reach(4, 500);
    assert_eq!(f.sql, "FETCH FORWARD 500 FROM \"zn$reach4\"");
    assert_eq!(f.params, Vec::<Option<Value>>::new());
    let c = close_reach(4);
    assert_eq!(c.sql, "CLOSE \"zn$reach4\"");
    assert_eq!(c.params, Vec::<Option<Value>>::new());
    Ok(())
}

#[test]
fn no_edges_is_refused() {
    let none = Reach {
        edges: Vec::new(),
        ..q()
    };
    assert_eq!(reach(&none, 1), Err(RenderError::Empty("reach edges")));
    assert_eq!(
        declare_reach(&none, 1),
        Err(RenderError::Empty("reach edges"))
    );
}

#[test]
fn rows_decode_as_tags_and_ids_and_refuse_any_other_shape() {
    assert_eq!(
        tagged(&[vec![Some(Value::Int(0)), Some(Value::Int(9))]]).ok(),
        Some(vec![(0, 9)])
    );
    for bad in [
        vec![Some(Value::Int(0))],
        vec![Some(Value::Int(0)), None],
        vec![Some(Value::Text("0".into())), Some(Value::Int(9))],
    ] {
        assert!(matches!(tagged(&[bad]), Err(DbError::Decode(_))));
    }
}
