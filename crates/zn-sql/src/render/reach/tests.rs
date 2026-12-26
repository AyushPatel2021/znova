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
        root: id("sales_order"),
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

// ── the lock before the walk | rows attached during a walk (#741) ──

#[test]
fn the_lock_takes_the_roots_and_every_tag_with_rows_below_it() -> Result<(), RenderError> {
    // `q`'s tree: orders (the roots) and their lines are locked, the notes below the lines (a tag
    // no edge leaves from) are not; the lock's walk stops at the lines.
    let s = lock_reach(&q())?;
    let roots = "SELECT 1 FROM (SELECT 1 FROM \"sales_order\" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" \
                 = $1::int8 AND \"zn$c\".\"id\" IN (SELECT \"id\" FROM \"zn$w\" WHERE \"tag\" = 0) \
                 FOR UPDATE OF \"zn$c\") AS \"zn$l0\"";
    let lines = "SELECT 1 FROM (SELECT 1 FROM \"sales_order_line\" AS \"zn$c\" WHERE \
                 \"zn$c\".\"tenant_id\" = $1::int8 AND \"zn$c\".\"id\" IN (SELECT \"id\" FROM \
                 \"zn$w\" WHERE \"tag\" = 1) FOR UPDATE OF \"zn$c\") AS \"zn$l1\"";
    let counts = "SELECT (SELECT count(*) FROM \"zn$w\"), (SELECT \
                  coalesce(bit_xor(\"id\" # (\"tag\" << 56)), 0) FROM \"zn$w\"), (SELECT count(*) \
                  FROM (";
    let walk = "WITH \"zn$t0\" (\"id\") AS (SELECT DISTINCT \"zn$r\".\"id\" FROM \
                unnest($2::int8[]) AS \"zn$r\" (\"id\")), \"zn$t1\" (\"id\") AS (SELECT \
                \"zn$c\".\"id\" FROM \"sales_order_line\" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = \
                $1::int8 AND \"zn$c\".\"order\" IN (SELECT \"id\" FROM \"zn$t0\")) SELECT 0::int8 AS \
                \"tag\", \"id\" FROM \"zn$t0\" UNION ALL SELECT 1::int8 AS \"tag\", \"id\" FROM \"zn$t1\"";
    assert_eq!(
        s.sql,
        format!(
            "WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED ({walk}) {counts}{roots} UNION ALL \
             {lines}) AS \"zn$l\")"
        )
    );
    // The walk's own parameters, the same as its declare's.
    assert_eq!(s.params, declare_reach(&q(), 0)?.params);
    assert_eq!(locked_tags(&q()), BTreeSet::from([0, 1]));
    // A tag reached over two edges of one table is locked once.
    let twice = Reach {
        edges: vec![
            edge(Reach::ROOT, "line", "order", 1),
            edge(Reach::ROOT, "line", "first_order", 1),
            edge(1, "note", "line", 2),
        ],
        ..q()
    };
    assert_eq!(lock_reach(&twice)?.sql.matches("FOR UPDATE OF").count(), 2);
    // One level only: the roots alone, read as the walk reads them.
    let flat = Reach {
        edges: vec![edge(Reach::ROOT, "sales_note", "order", 1)],
        ..q()
    };
    let s = lock_reach(&flat)?;
    assert_eq!(
        s.sql,
        format!(
            "WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED (SELECT DISTINCT 0::int8, \
             \"zn$r\".\"id\" FROM unnest($2::int8[]) AS \"zn$r\" (\"id\")) {counts}{roots}) AS \
             \"zn$l\")"
        )
    );
    assert_eq!(s.params, declare_reach(&flat, 0)?.params);
    // A cycle: the recursive walk inside, its one tag locked; and the recursive form forced.
    assert!(
        lock_reach(&cycle())?
            .sql
            .starts_with("WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED (WITH RECURSIVE")
    );
    assert!(
        lock(&q(), true)?
            .sql
            .starts_with("WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED (WITH RECURSIVE")
    );
    // What the walk refuses, the lock refuses.
    let empty = Reach {
        edges: vec![],
        ..q()
    };
    assert_eq!(lock_reach(&empty), Err(RenderError::Empty("reach edges")));
    let unknown = Reach {
        edges: vec![edge(5, "a", "x", 6)],
        ..q()
    };
    assert_eq!(
        lock_reach(&unknown),
        Err(RenderError::UnknownAlias("reach tag 5".to_owned()))
    );
    Ok(())
}

#[test]
fn a_cursor_counts_only_the_tags_its_lock_took() {
    let reached = Tally {
        rows: 3,
        mark: 0x0300_0000_0000_006d,
    };
    let cursor = ReachCursor {
        tenant: TenantId(7),
        n: 0,
        reached,
        counted: locked_tags(&q()),
    };
    assert_eq!(cursor.reached(), reached);
    // Tag 2 is not one the lock took (no edge leaves from it): its rows are not counted.
    let read = cursor.counted(&[(0, 3), (2, 100), (1, 10), (2, 101)]);
    assert_eq!(read.rows, 2);
    assert_eq!(read.mark, 0x0100_0000_0000_0009);
    assert_eq!(cursor.counted(&[]), Tally::default());
}

#[test]
fn a_tally_adds_pages_and_tells_a_moved_row_from_an_attached_one() {
    let mut read = Tally::default();
    read += Tally::of(0, 1);
    read += Tally::of(1, 10);
    assert_eq!(
        read,
        Tally {
            rows: 2,
            mark: 0x0100_0000_0000_000b
        }
    );
    // Child 10 moved away and child 11 attached: the same count, another mark.
    let mut other = Tally::of(0, 1);
    other += Tally::of(1, 11);
    assert_eq!(other.rows, read.rows);
    assert_ne!(other, read);
    // The same id under another tag marks otherwise too.
    assert_ne!(Tally::of(1, 10), Tally::of(2, 10));
    // A tag past the top byte wraps as Postgres' shift does, never panics.
    assert_eq!(Tally::of(257, 0).mark, 1 << 56);
    // Postgres answers `5::int8 # (128::int8 << 56)` with the same sign bit.
    assert_eq!(Tally::of(128, 5).mark, i64::MIN ^ 5);
}

#[test]
fn the_lock_answers_one_row_of_three_numbers() {
    let row = |cells: Vec<Option<Value>>| -> Row { cells };
    assert_eq!(
        reached(&[row(vec![
            Some(Value::Int(6)),
            Some(Value::Int(-9)),
            Some(Value::Int(5))
        ])]),
        Ok(Tally { rows: 6, mark: -9 })
    );
    for (rows, why) in [
        (vec![], "a walk's lock that is not one row"),
        (
            vec![
                row(vec![
                    Some(Value::Int(1)),
                    Some(Value::Int(0)),
                    Some(Value::Int(1)),
                ]),
                row(vec![
                    Some(Value::Int(1)),
                    Some(Value::Int(0)),
                    Some(Value::Int(1)),
                ]),
            ],
            "a walk's lock that is not one row",
        ),
        (
            vec![row(vec![Some(Value::Int(1)), Some(Value::Int(1))])],
            "a walk's lock row that is not three numbers",
        ),
        (
            vec![row(vec![Some(Value::Int(1)), None, Some(Value::Int(1))])],
            "a walk's lock row that is not three numbers",
        ),
        (
            vec![row(vec![
                Some(Value::Int(-1)),
                Some(Value::Int(0)),
                Some(Value::Int(0)),
            ])],
            "a walk's lock counted below zero",
        ),
    ] {
        assert_eq!(reached(&rows), Err(DbError::Decode(why.to_owned())));
    }
}
