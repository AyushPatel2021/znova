//! Answers read row by row within their budget (`docs/decisions.md` section 3 "Bytes and memory in
//! flight"), against Postgres as `zn_app`: a page ends before the row that would pass
//! `answer_bytes` (at the limit it passes, one byte under it the row waits for the next page); a
//! read cut on a shared reader leaves the reader answering right behind it; a range read cut on a
//! scanner stops on the server within the client check; a first row over the budget alone keeps its
//! sort keys and the related rows that fit and defers its largest values, charged to answer memory
//! while it is held; a read that gets no answer memory is refused with nothing sent, and one tenant
//! never takes more than half. Values count as the JSON they become (a control character six
//! bytes); a read stopped on this side (a row that does not decode, a caller gone mid-stream)
//! gives its memory back and its scanner is replaced.
#![allow(clippy::unwrap_used)]
mod common;

use std::error::Error;
use std::time::{Duration, Instant};

use common::{col, table};
use zn_sql::db::{Deferred, MIN_ANSWER_BYTES, PERMIT, ReadRows};
use zn_sql::query::{Cond, Dir, Nested, OrderBy, Read, Select, TenantId, Value};
use zn_sql::{Db, DbConfig, DbError};
use zn_testkit::{TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Ten notes of 40,000 characters, one of 200,000, one small note with lines of 20,000 and one with
/// lines of 100,000, for tenant 1; one small note for tenant 2. `demo_bulk`: 3,000 rows of 40,000
/// characters (120 MB to send, which a server is still sending when its reader stops reading).
const SCHEMA: &str = r"
CREATE TABLE demo_note (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  title text,
  body text,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE demo_line (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  note bigint NOT NULL,
  body text,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE demo_note ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_note FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_note USING ({policy}) WITH CHECK ({policy});
ALTER TABLE demo_line ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_line FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_line USING ({policy}) WITH CHECK ({policy});
CREATE TABLE demo_bulk (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  title text,
  body text,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE demo_bulk ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_bulk FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_bulk USING ({policy}) WITH CHECK ({policy});
INSERT INTO demo_bulk (tenant_id, title, body)
  SELECT 1, 'b' || g, repeat('x', 40000) FROM generate_series(1, 3000) AS g;
INSERT INTO demo_note (tenant_id, title, body)
  SELECT 1, 'n' || g, repeat('x', 40000) FROM generate_series(1, 10) AS g;
INSERT INTO demo_note (tenant_id, title, body) VALUES (1, 'big', repeat('y', 200000));
INSERT INTO demo_note (tenant_id, title, body) VALUES (1, 'lines', 'short');
INSERT INTO demo_line (tenant_id, note, body) SELECT 1, 12, repeat('z', 20000) FROM generate_series(1, 10);
INSERT INTO demo_note (tenant_id, title, body) VALUES (1, 'wide lines', 'short');
INSERT INTO demo_line (tenant_id, note, body) SELECT 1, 13, repeat('w', 100000) FROM generate_series(1, 3);
INSERT INTO demo_note (tenant_id, title, body) VALUES (2, 'other', 'small');
";

async fn database() -> Result<TestDb> {
    Ok(TestDb::new(
        "sqlstream",
        &SCHEMA.replace("{policy}", zn_sql::TENANT_POLICY_EXPR),
    )
    .await?)
}

/// A pool named `application` with `f` applied to the request defaults (one reader, one writer,
/// one scanner unless `f` changes them).
async fn pool(t: &TestDb, application: &str, f: impl FnOnce(&mut DbConfig)) -> Result<Db> {
    let mut c = DbConfig::requests(format!("{} application_name={application}", t.app_url()));
    c.readers = 1;
    c.writers = 1;
    c.scanners = 1;
    c.waits.per_tenant = 1;
    f(&mut c);
    Ok(Db::connect(&c).await?)
}

fn asc(alias: &str, column: &str) -> OrderBy {
    OrderBy {
        col: col(alias, column),
        dir: Dir::Asc,
        nulls_first: false,
    }
}

/// Notes of `tenant` from `table` (`id`, `title`, `body`) by id; `ids` picks them (a point read),
/// else a range read of `limit`.
fn notes(tenant: i64, from: &str, ids: Option<&[i64]>, limit: u32) -> Read {
    let filter = ids.map_or(Cond::True, |ids| Cond::In {
        col: col("t0", "id"),
        values: ids.iter().map(|i| Value::Int(*i)).collect(),
        negated: false,
    });
    Read {
        root: Select {
            tenant: TenantId(tenant),
            from: table(from, "t0"),
            columns: vec![col("t0", "id"), col("t0", "title"), col("t0", "body")],
            filter,
            order: vec![asc("t0", "id")],
            limit: Some(limit),
            offset: None,
        },
        refs: vec![],
        files: Vec::new(),
        nested: vec![],
        count: None,
        names: zn_sql::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
    }
}

/// Note `note` with its lines (`id`, `body`) nested, at most `cap`.
fn with_lines(note: i64, cap: u32) -> Read {
    let mut q = notes(1, "demo_note", Some(&[note]), 1);
    q.nested.push(Nested {
        from: table("demo_line", "n1"),
        columns: vec![col("n1", "id"), col("n1", "body")],
        join: (col("n1", "note"), col("t0", "id")),
        filter: Cond::True,
        refs: vec![],
        files: Vec::new(),
        order: vec![asc("n1", "id")],
        cap,
        masks: Vec::new(),
    });
    q
}

fn ids(found: &ReadRows) -> Vec<i64> {
    found
        .rows
        .iter()
        .filter_map(|r| match r.columns.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect()
}

/// The answer of note `n` alone, as JSON.
async fn size(db: &Db, n: i64) -> Result<u64> {
    Ok(db.read(&notes(1, "demo_note", Some(&[n]), 1)).await?.bytes)
}

#[tokio::test]
async fn a_page_ends_before_the_row_that_would_pass_the_byte_budget() -> Result {
    let t = database().await?;
    let whole = pool(&t, "bytes_whole", |_| {}).await?;
    let (one, two) = (size(&whole, 1).await?, size(&whole, 2).await?);
    assert!(one > 40_000 && two > 40_000, "{one} {two}");
    // All ten fit the default budget: nothing cut.
    let all = whole.read(&notes(1, "demo_note", None, 10)).await?;
    assert_eq!((ids(&all).len(), all.cut), (10, false));
    // At the limit: exactly the answer of the first two rows as JSON, so both come, and the page
    // says it ended early (the third would pass it).
    let both = whole
        .read(&notes(1, "demo_note", Some(&[1, 2]), 2))
        .await?
        .bytes;
    assert!(
        both > one.max(two) && both < one + two,
        "{both}: one envelope"
    );
    let at = pool(&t, "bytes_at", |c| c.answer_bytes = both).await?;
    let found = at.read(&notes(1, "demo_note", None, 10)).await?;
    assert_eq!(
        (ids(&found), found.cut, found.bytes),
        (vec![1, 2], true, both)
    );
    // One byte under it: the second row waits for the next page.
    let under = pool(&t, "bytes_under", |c| c.answer_bytes = both - 1).await?;
    let found = under.read(&notes(1, "demo_note", None, 10)).await?;
    assert_eq!((ids(&found), found.cut), (vec![1], true));
    // The scanner went back to its lane only when read to the end: a cut one was replaced, and
    // the next range read finds a scanner.
    assert_eq!(under.lanes().range.cut_drops, 1);
    let next = under.read(&notes(1, "demo_note", None, 1)).await?;
    assert_eq!((ids(&next), next.cut), (vec![1], false));
    assert_eq!(
        under.lanes().range.cut_drops,
        1,
        "a page read to its end keeps it"
    );
    // Groups take the same budget.
    let q = zn_sql::query::Aggregate {
        tenant: TenantId(1),
        from: table("demo_note", "t0"),
        group_by: vec![col("t0", "body")],
        measures: vec![(zn_sql::query::Agg::Count, None)],
        filter: Cond::True,
        limit: Some(100),
        masks: Vec::new(),
    };
    let groups = under.groups(&q).await?;
    // Three bodies: "short", forty thousand x, two hundred thousand y. The page after the x
    // group would end in a cursor holding its key again (as base64, 53 kB), which does not fit:
    // only the first group comes.
    assert!(
        groups.cut && groups.rows.len() == 1,
        "{} {}",
        groups.rows.len(),
        groups.cut
    );
    let groups = whole.groups(&q).await?;
    assert!(
        !groups.cut && groups.rows.len() == 3,
        "{}",
        groups.rows.len()
    );
    Ok(())
}

#[tokio::test]
async fn a_read_cut_on_a_shared_reader_leaves_it_answering() -> Result {
    let t = database().await?;
    let db = pool(&t, "bytes_point", |c| {
        c.answer_bytes = MIN_ANSWER_BYTES;
        c.scanners = 0;
    })
    .await?;
    let every: Vec<i64> = (1..=10).collect();
    // The cut read and a probe pipelined behind it on the one reader.
    let q = notes(1, "demo_note", Some(&every), 10);
    let (cut, probe) = tokio::join!(db.read(&q), db.ping());
    let cut = cut?;
    probe?;
    assert_eq!((ids(&cut), cut.cut), (vec![1], true));
    // The rest of the cut answer was read off and dropped: the next reads get their own rows.
    for _ in 0..3 {
        let next = db.read(&notes(2, "demo_note", Some(&[14]), 1)).await?;
        assert_eq!(ids(&next), [14]);
        let title = next.rows[0].columns.get(1).cloned().flatten();
        assert_eq!(title, Some(Value::Text("other".into())));
    }
    assert_eq!(db.lanes().point.reopens, 0, "the reader stayed open");
    Ok(())
}

#[tokio::test]
async fn a_range_read_cut_at_the_byte_budget_stops_on_the_server() -> Result {
    let t = database().await?;
    let db = pool(&t, "bytes_scan", |c| c.answer_bytes = MIN_ANSWER_BYTES).await?;
    let (watch, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    // 120 MB to send: the page ends at row 1 while the server is still sending the rest.
    let found = db.read(&notes(1, "demo_bulk", None, 10_000)).await?;
    assert_eq!((found.rows.len(), found.cut), (1, true));
    let started = Instant::now();
    let sql =
        "SELECT count(*) FROM pg_stat_activity WHERE application_name = $1 AND state = 'active'";
    let mut gone = false;
    // Within the client check (1 s here) on an idle machine; a generous deadline on a busy one.
    while started.elapsed() < Duration::from_secs(30) {
        let n: i64 = watch.query_one(sql, &[&"bytes_scan"]).await?.try_get(0)?;
        if n == 0 {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "the cut read still runs on the server");
    assert!(db.lanes().range.reopens <= 1);
    assert_eq!(db.lanes().range.cut_drops, 1);
    Ok(())
}

#[tokio::test]
async fn a_first_row_over_the_budget_is_kept_with_its_largest_values_deferred() -> Result {
    let t = database().await?;
    let db = pool(&t, "bytes_first", |c| {
        c.answer_bytes = MIN_ANSWER_BYTES;
        c.answer_memory = 4 << 20;
    })
    .await?;
    // The 200,000-character note: its id and title come, its body is deferred with its size.
    let found = db.read(&notes(1, "demo_note", None, 1)).await?;
    assert_eq!(ids(&found), [1]);
    let big = db.read(&notes(1, "demo_note", Some(&[11]), 1)).await?;
    let row = &big.rows[0];
    assert_eq!(
        row.deferred,
        [Deferred {
            column: 2,
            bytes: 200_000
        }]
    );
    assert_eq!(
        row.columns.get(1).cloned().flatten(),
        Some(Value::Text("big".into()))
    );
    assert_eq!(row.columns.get(2).cloned().flatten(), None);
    assert!(!big.cut && big.bytes < MIN_ANSWER_BYTES);
    // Its whole wire size was charged while it was decoded, and is held until the answer goes.
    let held = big.memory.bytes();
    assert!(held >= 3 * 200_000, "{held}");
    assert!(u64::from(db.answers().in_use) * PERMIT >= held);
    drop((found, big));
    assert_eq!(
        db.answers().in_use,
        0,
        "dropped answers give their memory back"
    );
    // Related rows: as many as fit, the rest named by `more`.
    let lines = db.read(&with_lines(12, 50)).await?;
    let list = &lines.rows[0].nested[0];
    assert_eq!((list.rows.len(), list.more), (3, true));
    assert!(lines.bytes <= MIN_ANSWER_BYTES);
    // Lines of 100,000: none fits beside the note, so the list is empty and named.
    let wide = db.read(&with_lines(13, 50)).await?;
    let list = &wide.rows[0].nested[0];
    assert_eq!((list.rows.len(), list.more), (0, true));
    // A page of one list keeps its first row and defers that row's body, so it moves on.
    // One tenant holds at most half the memory: the answers read so far go first.
    drop((lines, wide));
    let page = db.read_list(&with_lines(13, 50)).await?;
    let list = &page.rows[0].nested[0];
    assert_eq!((list.rows.len(), list.more), (1, true));
    assert_eq!(
        list.rows[0].deferred,
        [Deferred {
            column: 1,
            bytes: 100_000
        }]
    );
    assert!(matches!(
        list.rows[0].columns.first(),
        Some(Some(Value::Int(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn no_answer_memory_refuses_with_nothing_sent_and_a_tenant_holds_at_most_half() -> Result {
    let t = database().await?;
    // Six permits, three a tenant.
    let db = pool(&t, "memory", |c| {
        c.answer_bytes = MIN_ANSWER_BYTES;
        c.answer_memory = 6 * PERMIT;
    })
    .await?;
    let small = |tenant: i64, id: i64| {
        let mut q = notes(tenant, "demo_note", Some(&[id]), 1);
        q.root.columns.truncate(2);
        q
    };
    let mut held = Vec::new();
    for _ in 0..3 {
        held.push(db.read(&small(1, 12)).await?);
    }
    assert_eq!(db.answers().in_use, 3);
    let started = Instant::now();
    let (refused, sent) = measure(db.read(&small(1, 12))).await;
    assert!(
        matches!(
            refused,
            Err(DbError::AnswerMemory {
                tenant_share: true,
                ..
            })
        ),
        "{refused:?}"
    );
    assert_eq!(sent.statements, 0, "nothing was sent");
    assert!(started.elapsed() >= Duration::from_millis(900));
    // Another tenant still gets memory while the first holds its half.
    let other = db.read(&small(2, 14)).await?;
    assert_eq!(ids(&other), [14]);
    drop(held);
    assert_eq!(db.read(&small(1, 12)).await.map(|f| ids(&f))?, [12]);
    assert!(db.answers().busy_key >= 1);
    Ok(())
}

/// Runs `sql` as the owner of `t`.
async fn owner(t: &TestDb, sql: &str) -> Result {
    let (client, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client.batch_execute(sql).await?;
    Ok(())
}

/// Waits up to 30 s for `done`, polling every 20 ms.
async fn eventually(mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(30) {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done()
}

#[tokio::test]
async fn values_count_as_the_json_they_become() -> Result {
    let t = database().await?;
    // Tenant 3: three notes of 10,000 control characters (60,000 bytes as JSON each) and one of
    // 20,000 (120,000), on a budget of 64 KiB.
    owner(
        &t,
        "INSERT INTO demo_note (tenant_id, title, body)
           SELECT 3, 'c' || g, repeat(chr(1), 10000) FROM generate_series(1, 3) AS g;
         INSERT INTO demo_note (tenant_id, title, body) VALUES (3, 'wide', repeat(chr(1), 20000));",
    )
    .await?;
    let db = pool(&t, "bytes_json", |c| {
        c.answer_bytes = MIN_ANSWER_BYTES;
        c.answer_memory = 4 << 20;
    })
    .await?;
    // On the wire all three fit (30,000 bytes); as JSON only one does.
    let found = db.read(&notes(3, "demo_note", None, 3)).await?;
    assert_eq!((found.rows.len(), found.cut), (1, true));
    assert!(
        found.bytes > 60_000 && found.bytes <= MIN_ANSWER_BYTES,
        "{}",
        found.bytes
    );
    // The memory held covers the JSON the answer becomes.
    assert!(
        found.memory.bytes() >= found.bytes,
        "{}",
        found.memory.bytes()
    );
    // A value larger than the budget only as JSON is deferred, reporting its own bytes.
    let wide = db.read(&notes(3, "demo_note", None, 10)).await?;
    assert_eq!(wide.rows.len(), 1);
    let id = ids(&wide)[0];
    let alone = db.read(&notes(3, "demo_note", Some(&[id + 3]), 1)).await?;
    assert_eq!(
        alone.rows[0].deferred,
        [Deferred {
            column: 2,
            bytes: 20_000
        }]
    );
    assert!(alone.bytes <= MIN_ANSWER_BYTES);
    // Groups count the same way: one group of 10,000 control characters per page.
    let q = zn_sql::query::Aggregate {
        tenant: TenantId(3),
        from: table("demo_note", "t0"),
        group_by: vec![col("t0", "title"), col("t0", "body")],
        measures: vec![(zn_sql::query::Agg::Count, None)],
        filter: Cond::True,
        limit: Some(100),
        masks: Vec::new(),
    };
    let groups = db.groups(&q).await?;
    assert_eq!((groups.rows.len(), groups.cut), (1, true));
    assert!(groups.bytes > 60_000, "{}", groups.bytes);
    Ok(())
}

#[tokio::test]
async fn a_read_stopped_on_this_side_gives_back_its_memory_and_its_scanner() -> Result {
    let t = database().await?;
    // A column no answer decodes (a constant default: no table rewrite).
    owner(
        &t,
        "ALTER TABLE demo_bulk ADD COLUMN tag uuid DEFAULT '00000000-0000-0000-0000-000000000000'",
    )
    .await?;
    let db = pool(&t, "stopped", |_| {}).await?;
    let mut q = notes(1, "demo_bulk", None, 10_000);
    q.root.columns.push(col("t0", "tag"));
    let failed = db.read(&q).await;
    assert_eq!(failed.err().map(|e| e.code()), Some("ZN-S322"));
    assert_eq!(db.answers().in_use, 0, "the memory went back");
    assert_eq!(db.lanes().range.cut_drops, 1, "the scanner was dropped");
    // A statement error keeps its scanner (the connection has the statement behind it): 120 MB
    // under a 50 ms statement timeout and a budget that never cuts it.
    let slow = pool(&t, "timed_out", |c| {
        c.point.statement = Duration::from_millis(50);
        c.range.statement = Duration::from_millis(50);
        c.answer_bytes = 1 << 30;
        c.answer_memory = 8 << 30;
    })
    .await?;
    let timed_out = slow.read(&notes(1, "demo_bulk", None, 10_000)).await;
    assert_eq!(timed_out.err().map(|e| e.code()), Some("ZN-S321"));
    assert_eq!(slow.lanes().range.statement_timeouts, 1);
    assert_eq!(slow.lanes().range.cut_drops, 0);
    assert_eq!(slow.answers().in_use, 0);
    // A caller gone mid-stream: the read is dropped while its rows arrive.
    let reader = db.clone();
    let task = tokio::spawn(async move { reader.read(&notes(1, "demo_bulk", None, 10_000)).await });
    assert!(
        eventually(|| db.answers().in_use > 1).await,
        "the read never grew"
    );
    task.abort();
    assert!(task.await.is_err_and(|e| e.is_cancelled()));
    assert_eq!(db.answers().in_use, 0, "the memory went back");
    // The lane replaces the dropped scanner and the next range read gets one.
    assert!(eventually(|| db.lanes().range.reopens >= 2).await);
    let next = db.read(&notes(1, "demo_bulk", None, 1)).await?;
    assert_eq!(ids(&next), [1]);
    Ok(())
}
