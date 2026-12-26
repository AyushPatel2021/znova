use super::*;
use crate::Ident;
use crate::query::ReachEdge;

fn id(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{e}"))
}

fn edge(from: i64, table: &str, column: &str, tag: i64) -> ReachEdge {
    ReachEdge {
        from,
        table: id(table),
        column: id(column),
        pick: id("id"),
        tag,
    }
}

/// Lines of the deleted orders, and notes of those lines: a tree.
fn q() -> Reach {
    Reach {
        tenant: TenantId(7),
        roots: vec![3, 1],
        edges: vec![
            edge(Reach::ROOT, "sales_order_line", "order", 1),
            edge(1, "sales_note", "line", 2),
        ],
    }
}

/// [`q`]'s walk: a CTE per tag, each joined on the one it is reached from, no dedup past the roots.
const LEVELS: &str = "WITH \"zn$t0\" (\"id\") AS (SELECT DISTINCT \"zn$r\".\"id\" FROM \
    unnest($2::int8[]) AS \"zn$r\" (\"id\")), \"zn$t1\" (\"id\") AS (SELECT \"zn$c\".\"id\" FROM \
    \"sales_order_line\" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"order\" \
    IN (SELECT \"id\" FROM \"zn$t0\")), \"zn$t2\" (\"id\") AS (SELECT \"zn$c\".\"id\" FROM \
    \"sales_note\" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"line\" IN \
    (SELECT \"id\" FROM \"zn$t1\")) SELECT 0::int8 AS \"tag\", \"id\" FROM \"zn$t0\" UNION ALL \
    SELECT 1::int8 AS \"tag\", \"id\" FROM \"zn$t1\" UNION ALL SELECT 2::int8 AS \"tag\", \"id\" \
    FROM \"zn$t2\"";

#[test]
fn a_walk_without_cycles_is_one_join_per_edge_in_level_order() -> Result<(), RenderError> {
    let s = declare_reach(&q(), 0)?;
    assert_eq!(
        s.sql,
        format!("DECLARE \"zn$reach0\" NO SCROLL CURSOR FOR {LEVELS}")
    );
    assert_eq!(
        s.params,
        vec![Some(Value::Int(7)), Some(Value::Text("{3,1}".into()))]
    );
    Ok(())
}

#[test]
fn a_tag_two_edges_reach_is_their_union_after_both_parents() -> Result<(), RenderError> {
    // Notes hang from orders and from lines (a diamond); lines are found after the edge to notes
    // from them was listed, so the level order is not the edges' order.
    let diamond = Reach {
        edges: vec![
            edge(Reach::ROOT, "sales_note", "order", 2),
            edge(1, "sales_note", "line", 2),
            edge(Reach::ROOT, "sales_order_line", "order", 1),
        ],
        ..q()
    };
    assert_eq!(levels(&diamond.edges), Some(vec![0, 1, 2]));
    let sql = declare_reach(&diamond, 0)?.sql;
    let notes = "\"zn$t2\" (\"id\") AS (SELECT \"zn$c\".\"id\" FROM \"sales_note\" AS \"zn$c\" \
        WHERE \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"order\" IN (SELECT \"id\" FROM \
        \"zn$t0\") UNION SELECT \"zn$c\".\"id\" FROM \"sales_note\" AS \"zn$c\" WHERE \
        \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"line\" IN (SELECT \"id\" FROM \"zn$t1\"))";
    assert!(sql.contains(notes), "{sql}");
    assert!(sql.find("\"zn$t1\" (\"id\")") < sql.find(notes), "{sql}");
    assert!(!sql.contains("RECURSIVE"), "{sql}");
    Ok(())
}

/// [`cycle`]'s walk: recursive, `UNION`, each branch gated on its tag.
const RECURSIVE: &str = "WITH RECURSIVE \"zn$reach\" (\"tag\", \"id\") AS (SELECT 0::int8, \
    \"zn$r\".\"id\" FROM unnest($2::int8[]) AS \"zn$r\" (\"id\") UNION SELECT \"zn$e\".\"tag\", \
    \"zn$e\".\"id\" FROM \"zn$reach\" AS \"zn$p\" CROSS JOIN LATERAL (SELECT 1::int8 AS \"tag\", \
    \"zn$c\".\"id\" AS \"id\" FROM \"part\" AS \"zn$c\" WHERE \"zn$p\".\"tag\" = 0 AND \
    \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"head\" = \"zn$p\".\"id\" UNION ALL SELECT \
    1::int8 AS \"tag\", \"zn$c\".\"id\" AS \"id\" FROM \"part\" AS \"zn$c\" WHERE \"zn$p\".\"tag\" = \
    1 AND \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"parent\" = \"zn$p\".\"id\") AS \"zn$e\") \
    SELECT \"tag\", \"id\" FROM \"zn$reach\"";

/// Parts of the deleted heads, and parts of those parts (a model referencing itself).
fn cycle() -> Reach {
    Reach {
        edges: vec![
            edge(Reach::ROOT, "part", "head", 1),
            edge(1, "part", "parent", 1),
        ],
        ..q()
    }
}

#[test]
fn a_walk_with_a_cycle_is_recursive_and_keeps_each_row_once() -> Result<(), RenderError> {
    assert_eq!(levels(&cycle().edges), None);
    let s = declare_reach(&cycle(), 2)?;
    assert_eq!(
        s.sql,
        format!("DECLARE \"zn$reach2\" NO SCROLL CURSOR FOR {RECURSIVE}")
    );
    assert_eq!(
        s.params,
        vec![Some(Value::Int(7)), Some(Value::Text("{3,1}".into()))]
    );
    // A loop over two models, and the root's model referencing itself, are cycles too.
    let loops = [
        vec![
            edge(0, "a", "x", 1),
            edge(1, "b", "y", 2),
            edge(2, "a", "z", 1),
        ],
        vec![edge(0, "a", "parent", 0)],
    ];
    for edges in loops {
        assert_eq!(levels(&edges), None, "{edges:?}");
    }
    Ok(())
}

#[test]
fn pages_and_close_bind_nothing() {
    let f = fetch_reach(4, 500);
    assert_eq!(f.sql, "FETCH FORWARD 500 FROM \"zn$reach4\"");
    assert_eq!(f.params, Vec::<Option<Value>>::new());
    let c = close_reach(4);
    assert_eq!(c.sql, "CLOSE \"zn$reach4\"");
    assert_eq!(c.params, Vec::<Option<Value>>::new());
}

#[test]
fn no_edges_is_refused() {
    let none = Reach {
        edges: Vec::new(),
        ..q()
    };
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

#[test]
fn an_edge_from_a_tag_nothing_reaches_is_refused() {
    // Tag 5 is neither the root nor any edge's tag: its rows are not in scope, in either form.
    for edges in [
        vec![edge(Reach::ROOT, "a", "x", 1), edge(5, "b", "y", 2)],
        vec![
            edge(Reach::ROOT, "a", "x", 1),
            edge(1, "a", "parent", 1),
            edge(5, "b", "y", 2),
        ],
    ] {
        let bad = Reach { edges, ..q() };
        assert_eq!(
            declare_reach(&bad, 1),
            Err(RenderError::UnknownAlias("reach tag 5".to_owned()))
        );
    }
    // A tag reached only further down the list is in scope.
    let later = Reach {
        edges: vec![edge(1, "b", "y", 2), edge(Reach::ROOT, "a", "x", 1)],
        ..q()
    };
    assert!(declare_reach(&later, 1).is_ok());
}

#[test]
fn the_recursive_form_can_be_forced_on_a_walk_without_cycles() -> Result<(), RenderError> {
    // The tree of `q` in the recursive form: one branch per edge, gated on the tag it leaves from.
    let s = declare(&q(), 3, true)?;
    assert!(
        s.sql
            .starts_with("DECLARE \"zn$reach3\" NO SCROLL CURSOR FOR WITH RECURSIVE \"zn$reach\""),
        "{}",
        s.sql
    );
    assert!(s.sql.contains("\"zn$p\".\"tag\" = 0 AND"), "{}", s.sql);
    assert!(s.sql.contains("\"zn$p\".\"tag\" = 1 AND"), "{}", s.sql);
    assert_eq!(s.params, declare_reach(&q(), 3)?.params);
    // Unforced, the same edges take the level form.
    assert_eq!(declare(&q(), 3, false)?, declare_reach(&q(), 3)?);
    Ok(())
}
