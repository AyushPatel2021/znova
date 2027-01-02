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
        locked: vec![],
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

/// The lock's tail after its walk at `cap`: the capped count, the gated mark and the locked reads'
/// count, up to the first locked read.
fn counts(cap: u32) -> String {
    format!(
        "), \"zn$n\" (\"n\") AS MATERIALIZED (SELECT count(*) FROM (SELECT 1 FROM \"zn$w\" LIMIT \
         {}) AS \"zn$k\") SELECT (SELECT \"n\" FROM \"zn$n\"), (SELECT \
         coalesce(bit_xor(hashint8extended(\"id\", \"tag\")), 0) FROM \"zn$w\" WHERE (SELECT \"n\" \
         FROM \"zn$n\") <= {cap}), (SELECT count(*) FROM (",
        u64::from(cap) + 1
    )
}

/// The locked read of `table`'s rows under `tag`, gated on `cap`.
fn locked(table: &str, tag: i64, cap: u32) -> String {
    format!(
        "SELECT 1 FROM (SELECT 1 FROM \"{table}\" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = \
         $1::int8 AND (SELECT \"n\" FROM \"zn$n\") <= {cap} AND \"zn$c\".\"id\" IN (SELECT \"id\" \
         FROM \"zn$w\" WHERE \"tag\" = {tag}) ORDER BY \"zn$c\".\"id\" FOR UPDATE OF \"zn$c\") AS \
         \"zn$l{tag}\""
    )
}

#[test]
fn the_lock_takes_the_roots_and_every_tag_with_rows_below_it() -> Result<(), RenderError> {
    // `q`'s tree: orders (the roots) and their lines are locked, the notes below the lines (a tag
    // no edge leaves from) are not; the lock's walk stops at the lines.
    let s = lock_reach(&q(), 10_000)?;
    let walk = "WITH \"zn$t0\" (\"id\") AS (SELECT DISTINCT \"zn$r\".\"id\" FROM \
                unnest($2::int8[]) AS \"zn$r\" (\"id\")), \"zn$t1\" (\"id\") AS (SELECT \
                \"zn$c\".\"id\" FROM \"sales_order_line\" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = \
                $1::int8 AND \"zn$c\".\"order\" IN (SELECT \"id\" FROM \"zn$t0\")) SELECT 0::int8 AS \
                \"tag\", \"id\" FROM \"zn$t0\" UNION ALL SELECT 1::int8 AS \"tag\", \"id\" FROM \"zn$t1\"";
    assert_eq!(
        s.sql,
        format!(
            "WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED ({walk}{}{} UNION ALL {}) AS \"zn$l\")",
            counts(10_000),
            locked("sales_order", 0, 10_000),
            locked("sales_order_line", 1, 10_000),
        )
    );
    // The walk's own parameters, the same as its declare's.
    assert_eq!(s.params, declare_reach(&q(), 0)?.params);
    assert_eq!(locked_tags(&q()), BTreeSet::from([0, 1]));
    // The cap is the pool's: at its least and its largest.
    assert!(lock_reach(&q(), 1)?.sql.contains(&counts(1)));
    assert!(
        lock_reach(&q(), crate::db::MAX_LOCK_CAP)?
            .sql
            .contains("LIMIT 1000001) AS \"zn$k\"")
    );
    // A tag reached over two edges of one table is locked once.
    let twice = Reach {
        edges: vec![
            edge(Reach::ROOT, "line", "order", 1),
            edge(Reach::ROOT, "line", "first_order", 1),
            edge(1, "note", "line", 2),
        ],
        ..q()
    };
    assert_eq!(
        lock_reach(&twice, 5)?.sql.matches("FOR UPDATE OF").count(),
        2
    );
    // One level only: the roots alone, read as the walk reads them.
    let flat = Reach {
        edges: vec![edge(Reach::ROOT, "sales_note", "order", 1)],
        ..q()
    };
    let s = lock_reach(&flat, 3)?;
    assert_eq!(
        s.sql,
        format!(
            "WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED (SELECT DISTINCT 0::int8, \
             \"zn$r\".\"id\" FROM unnest($2::int8[]) AS \"zn$r\" (\"id\"){}{}) AS \"zn$l\")",
            counts(3),
            locked("sales_order", 0, 3),
        )
    );
    assert_eq!(s.params, declare_reach(&flat, 0)?.params);
    // A cycle: the recursive walk inside, its one tag locked; and the recursive form forced.
    assert!(
        lock_reach(&cycle(), 5)?
            .sql
            .starts_with("WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED (WITH RECURSIVE")
    );
    assert!(
        lock(&q(), &[], true, 5)?
            .sql
            .starts_with("WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED (WITH RECURSIVE")
    );
    // What the walk refuses, the lock refuses.
    let empty = Reach {
        edges: vec![],
        ..q()
    };
    // No edges is no walk: the declare refuses it, the lock takes the roots alone.
    assert_eq!(
        declare_reach(&empty, 5),
        Err(RenderError::Empty("reach edges"))
    );
    assert!(lock_reach(&empty, 5).is_ok());
    let unknown = Reach {
        edges: vec![edge(5, "a", "x", 6)],
        ..q()
    };
    assert_eq!(
        lock_reach(&unknown, 5),
        Err(RenderError::UnknownAlias("reach tag 5".to_owned()))
    );
    Ok(())
}

#[test]
fn a_lock_takes_the_linked_tags_too_and_the_roots_alone_with_no_edges() -> Result<(), RenderError> {
    // The notes below the lines are a leaf, but a link targets them: locked and counted.
    let linked = Reach {
        locked: vec![2],
        ..q()
    };
    let s = lock_reach(&linked, 9)?;
    assert!(
        s.sql.ends_with(&format!(
            "{} UNION ALL {} UNION ALL {}) AS \"zn$l\")",
            locked("sales_order", 0, 9),
            locked("sales_order_line", 1, 9),
            locked("sales_note", 2, 9),
        )),
        "{}",
        s.sql
    );
    // Its walk now goes down to the notes, as the declare's.
    assert!(s.sql.contains("\"zn$t2\""), "{}", s.sql);
    assert_eq!(locked_tags(&linked), BTreeSet::from([0, 1, 2]));
    // The root among them changes nothing.
    let root_too = Reach {
        locked: vec![0],
        ..q()
    };
    assert_eq!(lock_reach(&root_too, 9)?, lock_reach(&q(), 9)?);
    // No edges: the roots alone, as the flat walk reads them.
    let alone = Reach {
        edges: vec![],
        ..q()
    };
    assert_eq!(
        lock_reach(&alone, 4)?.sql,
        format!(
            "WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED (SELECT DISTINCT 0::int8, \
             \"zn$r\".\"id\" FROM unnest($2::int8[]) AS \"zn$r\" (\"id\"){}{}) AS \"zn$l\")",
            counts(4),
            locked("sales_order", 0, 4),
        )
    );
    // A locked tag no edge reaches is refused, with edges or without.
    for edges in [q().edges, vec![]] {
        let stray = Reach {
            edges,
            locked: vec![7],
            ..q()
        };
        assert_eq!(
            lock_reach(&stray, 4),
            Err(RenderError::UnknownAlias("locked reach tag 7".to_owned()))
        );
    }
    Ok(())
}

#[test]
fn a_lock_reads_its_rows_by_their_pick_column_in_its_order() -> Result<(), RenderError> {
    // An edge answering another column than `id` names and orders its rows by that column.
    let picked = Reach {
        edges: vec![
            ReachEdge {
                pick: id("code"),
                ..edge(Reach::ROOT, "line", "order", 1)
            },
            edge(1, "note", "line", 2),
        ],
        ..q()
    };
    let s = lock_reach(&picked, 5)?;
    assert!(
        s.sql.contains(
            "AND \"zn$c\".\"code\" IN (SELECT \"id\" FROM \"zn$w\" WHERE \"tag\" = 1) ORDER BY \
             \"zn$c\".\"code\" FOR UPDATE OF \"zn$c\") AS \"zn$l1\""
        ),
        "{}",
        s.sql
    );
    Ok(())
}

#[test]
fn a_cursor_counts_only_the_tags_its_lock_took() {
    let reached = Tally::of(0, 3);
    let cursor = ReachCursor {
        tenant: TenantId(7),
        n: 0,
        reached: Some(reached),
        counted: locked_tags(&q()),
    };
    assert_eq!(cursor.reached(), Some(reached));
    // Tag 2 is not one the lock took (no edge leaves from it): its rows are not counted.
    let mut want = Tally::of(0, 3);
    want += Tally::of(1, 10);
    let read = cursor.counted(&[(0, 3), (2, 100), (1, 10), (2, 101)]);
    assert_eq!(read, want);
    assert_eq!(cursor.counted(&[]), Tally::default());
    // Settled only on the lock's own tally.
    assert!(cursor.settled(cursor.counted(&[(0, 3), (2, 100)])));
    assert!(!cursor.settled(read));
    assert!(!cursor.settled(Tally::default()));
    // Past the cap nothing was locked or counted: any walk is settled.
    let unlocked = ReachCursor {
        reached: None,
        ..cursor
    };
    assert_eq!(unlocked.reached(), None);
    assert!(unlocked.settled(read));
    assert!(unlocked.settled(Tally::default()));
}

#[test]
fn a_tally_adds_pages_and_tells_moved_rows_from_attached_ones() {
    let mut read = Tally::default();
    read += Tally::of(0, 1);
    read += Tally::of(1, 10);
    assert_eq!(read.rows, 2);
    assert_eq!(
        read.mark,
        hash_int8_extended(1, 0) ^ hash_int8_extended(10, 1)
    );
    // Child 10 moved away and child 11 attached: the same count, another mark.
    let mut other = Tally::of(0, 1);
    other += Tally::of(1, 11);
    assert_eq!(other.rows, read.rows);
    assert_ne!(other, read);
    // Two rows swapped for two whose raw ids exclusive-or alike (2 ^ 3 = 4 ^ 5): the hashes differ.
    let mut gone = Tally::of(1, 2);
    gone += Tally::of(1, 3);
    let mut came = Tally::of(1, 4);
    came += Tally::of(1, 5);
    assert_eq!(2 ^ 3, 4 ^ 5);
    assert_ne!(gone, came);
    // The same id under another tag marks otherwise too.
    assert_ne!(Tally::of(1, 10), Tally::of(2, 10));
}

#[test]
fn the_hash_is_postgres_hashint8extended() {
    // `SELECT hashint8extended(value, seed)` on Postgres 18, both halves of the value and of the
    // seed, negative values (the high half inverted) and a seed of zero (no first mix).
    for (value, seed, want) in [
        (0, 0, 4_154_612_158_245_552_303),
        (1, 0, -3_670_598_878_359_251_130),
        (1, 1, -7_620_678_293_940_249_823),
        (10, 2, -7_985_297_509_084_234_765),
        (-5, 3, 4_566_310_048_417_840_633),
        (1_099_511_627_783, 1, -6_936_225_698_059_423_088),
        (-4_611_686_018_427_387_904, 9, 8_639_363_648_825_056_621),
        (123_456_789, 255, -41_178_423_411_564_447),
        (i64::MAX, 128, 3_400_046_620_576_647_282),
        (-i64::MAX, -1, -7_068_394_026_547_714_130),
    ] {
        assert_eq!(hash_int8_extended(value, seed), want, "{value}, {seed}");
    }
}

#[test]
fn the_lock_answers_one_row_of_three_numbers() {
    let row = |cells: Vec<Option<Value>>| -> Row { cells };
    let three = |walk: i64| {
        vec![row(vec![
            Some(Value::Int(walk)),
            Some(Value::Int(-9)),
            Some(Value::Int(5)),
        ])]
    };
    assert_eq!(
        reached(&three(6), 10),
        Ok((Some(Tally { rows: 6, mark: -9 }), false))
    );
    // At the cap the walk is locked and checked; one row past it (the lock counts at most cap + 1),
    // nothing was locked.
    assert_eq!(
        reached(&three(10), 10),
        Ok((Some(Tally { rows: 10, mark: -9 }), false))
    );
    assert_eq!(reached(&three(11), 10), Ok((None, false)));
    assert_eq!(
        reached(&three(0), 10),
        Ok((Some(Tally { rows: 0, mark: -9 }), false))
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
        assert_eq!(reached(&rows, 10), Err(DbError::Decode(why.to_owned())));
    }
}

// ── rows the caller judges | locked beside the walk's own (#1060) ──

/// The rows judged of `q`'s notes, below the lines, and their count, as the lock reads them at `cap`.
fn beside(cap: u32) -> String {
    format!(
        ", \"zn$j\" (\"tag\", \"id\") AS MATERIALIZED ((SELECT 2::int8, \"zn$c\".\"id\" FROM \
         \"sales_note\" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = $1::int8 AND (SELECT \"n\" FROM \
         \"zn$n\") <= {cap} AND \"zn$c\".\"line\" IN (SELECT \"id\" FROM \"zn$w\" WHERE \"tag\" = 1))), \
         \"zn$m\" (\"n\") AS MATERIALIZED (SELECT count(*) FROM (SELECT 1 FROM \"zn$j\" LIMIT {}) AS \
         \"zn$k\")",
        u64::from(cap) + 1
    )
}

#[test]
fn judged_rows_are_counted_and_locked_beside_the_walks_own() -> Result<(), RenderError> {
    // What the lock takes without them stays as it is, in its text, its gate and its own count.
    let plain = lock_reach(&q(), 9)?;
    let s = lock(&q(), &[2], false, 9)?;
    let (head, reads) = plain
        .sql
        .split_once(" SELECT (SELECT \"n\"")
        .unwrap_or_default();
    let reads = reads.strip_suffix(") AS \"zn$l\")").unwrap_or_default();
    let fits = "(SELECT \"n\" FROM \"zn$n\") + (SELECT \"n\" FROM \"zn$m\") <= 9";
    let read = locked("sales_note", 2, 9)
        .replace("(SELECT \"n\" FROM \"zn$n\") <= 9", fits)
        .replace("\"zn$w\"", "\"zn$j\"");
    assert_eq!(
        s.sql,
        format!(
            "{head}{} SELECT (SELECT \"n\"{reads} UNION ALL {read}) AS \"zn$l\"), (SELECT \"n\" FROM \
             \"zn$m\"), (SELECT coalesce(bit_xor(hashint8extended(\"id\", \"tag\")), 0) FROM \"zn$j\" \
             WHERE {fits})",
            beside(9)
        )
    );
    assert_eq!(s.params, plain.params);
    // The recursive form takes them beside its walk too.
    let forced = lock(&q(), &[2], true, 9)?;
    assert!(forced.sql.contains(&beside(9)), "{}", forced.sql);
    // A tag the lock takes anyway is judged without a second count.
    assert_eq!(lock(&q(), &[0, 1], false, 9)?, plain);
    let linked = Reach {
        locked: vec![2],
        ..q()
    };
    assert_eq!(lock(&linked, &[2], false, 9)?, lock_reach(&linked, 9)?);
    // Two edges into one judged tag: a row comes once, and is locked once.
    let twice = Reach {
        edges: vec![
            edge(Reach::ROOT, "line", "order", 1),
            edge(1, "note", "line", 2),
            edge(Reach::ROOT, "note", "order", 2),
        ],
        ..q()
    };
    let sql = lock(&twice, &[2], false, 9)?.sql;
    assert!(
        sql.contains("WHERE \"tag\" = 1) UNION SELECT 2::int8"),
        "{sql}"
    );
    assert_eq!(sql.matches("FOR UPDATE OF").count(), 3, "{sql}");
    assert_eq!(
        lock(&q(), &[7], false, 9),
        Err(RenderError::UnknownAlias("locked reach tag 7".to_owned()))
    );
    Ok(())
}

#[test]
fn judged_rows_are_in_the_tally_only_when_they_fit_beside_the_walks_own() -> Result<(), DbError> {
    let row = |numbers: &[i64]| -> Vec<Row> {
        vec![numbers.iter().map(|n| Some(Value::Int(*n))).collect()]
    };
    let tally = |rows, mark| Some(Tally { rows, mark });
    // Without judged tags: the walk's own count and mark, none past the cap.
    assert_eq!(reached(&row(&[3, 9, 3]), 3)?, (tally(3, 9), false));
    assert_eq!(reached(&row(&[4, 0, 0]), 3)?, (None, false));
    // With them: both (their marks by xor, 9 and 12 to 5), while they fit together; the walk's own alone past that; none when it alone
    // is past the cap.
    assert_eq!(reached(&row(&[3, 9, 5, 2, 12]), 5)?, (tally(5, 5), true));
    assert_eq!(reached(&row(&[3, 9, 3, 2, 0]), 4)?, (tally(3, 9), false));
    assert_eq!(reached(&row(&[3, 9, 3, 0, 0]), 3)?, (tally(3, 9), true));
    assert_eq!(reached(&row(&[5, 0, 0, 0, 0]), 4)?, (None, false));
    for broken in [&[3, 9][..], &[3, 9, 3, 2], &[3, 9, 3, 2, 1, 1], &[-1, 0, 0]] {
        assert!(
            matches!(reached(&row(broken), 9), Err(DbError::Decode(_))),
            "{broken:?}"
        );
    }
    Ok(())
}
