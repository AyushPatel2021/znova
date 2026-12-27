//! Prepared statements for point lookups on the shared readers (`docs/decisions.md` 8,
//! "Round-trip budgets as built").
//!
//! A read whose root rows are picked by id (`t0.id = $n` or `t0.id = ANY($n)` at the top of its
//! filter) is a primary-key probe for every tenant, so a generic plan is as good as a custom one and
//! the planning can be skipped. Each reader connection keeps those statements by SQL text (the
//! access predicates are part of the text, so one entry is one shape for one role set), at most
//! [`CAPACITY`]. Range shapes (searches, lists, counts) stay unnamed and are planned per call, so a
//! skewed tenant never runs on a plan costed for another.
//!
//! The cache is keyed by a 64-bit hash of the text, computed once per call, and keeps the text to
//! compare on a hit (two texts with one hash: the second is never cached). It is a segmented LRU in
//! O(1) per call: a text enters a probation segment and moves to a protected one (at most
//! [`PROTECTED`] entries) when it is used again; eviction takes the least recently used probation
//! entry first, so a run of one-off texts (a caller cycling field lists) churns only probation and
//! never pushes out the statements in steady use.
//!
//! A miss runs the statement unnamed and prepares it in the same wave (pipelined on the connection),
//! so it costs no extra round trip; the next call with the same text skips the parse and the plan. A
//! hit the server refuses with `0A000` (a migration changed a result type under the cached plan) or
//! `26000` (the statement is gone: `DEALLOCATE`, or a pooler that does not keep prepared statements
//! per client) is dropped and run again as a miss, once. The cache lives and dies with its
//! connection.

use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::hash::{BuildHasher, BuildHasherDefault, Hasher, RandomState};
use std::pin::pin;
use std::sync::Mutex;
use std::task::Poll;

use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::{Row as PgRow, RowStream, Statement as Prepared};

use super::{Owned, lock};
use crate::error::DbError;
use crate::meter;
use crate::param::{texts, typed, untyped};
use crate::query::{CmpOp, Cond, Select, Statement, TenantId};

/// Most statements one reader connection keeps prepared.
pub const CAPACITY: usize = 256;
/// Most of them in the protected segment (used at least twice): four fifths.
pub const PROTECTED: usize = CAPACITY * 4 / 5;

/// One reader connection and the statements prepared on it.
pub(crate) struct Reader {
    pub(crate) client: Owned,
    cache: Mutex<Cache<Prepared>>,
    /// The cache's own random hash keys, so no text's key can be known ahead (a crafted set of
    /// texts sharing keys would only evict each other: a hit compares the text).
    hasher: RandomState,
}

/// The cache key of a text under fixed hash keys (the tests' caches).
#[cfg(test)]
fn key(sql: &str) -> u64 {
    BuildHasherDefault::<std::hash::DefaultHasher>::default().hash_one(sql)
}

/// Hashes a `u64` key to itself: the key is already a hash.
#[derive(Default)]
struct Pass(u64);

impl Hasher for Pass {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(*b);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

/// No slot.
const NIL: usize = usize::MAX;
const PROBATION: usize = 0;
const PROTECT: usize = 1;

struct Slot<T> {
    key: u64,
    sql: String,
    value: T,
    prev: usize,
    next: usize,
    segment: usize,
}

/// A list of slots, most recently used at the head.
#[derive(Clone, Copy)]
struct Segment {
    head: usize,
    tail: usize,
    len: usize,
}

impl Default for Segment {
    fn default() -> Self {
        Self {
            head: NIL,
            tail: NIL,
            len: 0,
        }
    }
}

/// Statements by text hash, at most `capacity`, in two segments (see the module comment).
struct Cache<T> {
    by_key: HashMap<u64, usize, BuildHasherDefault<Pass>>,
    slots: Vec<Option<Slot<T>>>,
    free: Vec<usize>,
    segments: [Segment; 2],
    capacity: usize,
    protected: usize,
    /// Text bytes compared and slots touched, for the cost gate of the tests.
    #[cfg(test)]
    work: u64,
}

impl<T: Clone> Default for Cache<T> {
    fn default() -> Self {
        Self::with_capacity(CAPACITY, PROTECTED)
    }
}

impl<T: Clone> Cache<T> {
    fn with_capacity(capacity: usize, protected: usize) -> Self {
        Self {
            by_key: HashMap::with_capacity_and_hasher(capacity, BuildHasherDefault::default()),
            slots: Vec::with_capacity(capacity),
            free: Vec::new(),
            segments: [Segment::default(); 2],
            capacity: capacity.max(1),
            protected: protected.min(capacity),
            #[cfg(test)]
            work: 0,
        }
    }

    fn len(&self) -> usize {
        self.by_key.len()
    }

    fn slot(&self, i: usize) -> Option<&Slot<T>> {
        self.slots.get(i).and_then(Option::as_ref)
    }

    fn slot_mut(&mut self, i: usize) -> Option<&mut Slot<T>> {
        #[cfg(test)]
        {
            self.work += 1;
        }
        self.slots.get_mut(i).and_then(Option::as_mut)
    }

    /// Takes slot `i` out of its segment.
    fn unlink(&mut self, i: usize) {
        let Some((prev, next, seg)) = self.slot(i).map(|s| (s.prev, s.next, s.segment)) else {
            return;
        };
        match self.slot_mut(prev) {
            Some(p) => p.next = next,
            None => self.segments[seg].head = next,
        }
        match self.slot_mut(next) {
            Some(n) => n.prev = prev,
            None => self.segments[seg].tail = prev,
        }
        self.segments[seg].len -= 1;
    }

    /// Puts slot `i` at the head of segment `seg`.
    fn push_front(&mut self, i: usize, seg: usize) {
        let head = self.segments[seg].head;
        if let Some(s) = self.slot_mut(i) {
            s.prev = NIL;
            s.next = head;
            s.segment = seg;
        }
        match self.slot_mut(head) {
            Some(h) => h.prev = i,
            None => self.segments[seg].tail = i,
        }
        self.segments[seg].head = i;
        self.segments[seg].len += 1;
    }

    /// The slot of `sql`, comparing the text kept against it.
    fn find(&mut self, key: u64, sql: &str) -> Option<usize> {
        let i = *self.by_key.get(&key)?;
        #[cfg(test)]
        {
            self.work += u64::try_from(sql.len()).unwrap_or(u64::MAX);
        }
        (self.slot(i)?.sql == sql).then_some(i)
    }

    /// The statement for `sql`, now the most recently used of the protected segment.
    fn get(&mut self, key: u64, sql: &str) -> Option<T> {
        let i = self.find(key, sql)?;
        self.unlink(i);
        self.push_front(i, PROTECT);
        if self.segments[PROTECT].len > self.protected {
            let tail = self.segments[PROTECT].tail;
            self.unlink(tail);
            self.push_front(tail, PROBATION);
        }
        self.slot(i).map(|s| s.value.clone())
    }

    /// Keeps `value` for `sql` in probation, evicting the least recently used probation entry (a
    /// protected one when probation is empty) when full. A text already cached, or another text
    /// with the same hash, keeps its entry.
    fn insert(&mut self, key: u64, sql: String, value: T) {
        if self.by_key.contains_key(&key) {
            return;
        }
        if self.len() >= self.capacity {
            let seg = if self.segments[PROBATION].len > 0 {
                PROBATION
            } else {
                PROTECT
            };
            let tail = self.segments[seg].tail;
            self.drop_slot(tail);
        }
        let slot = Slot {
            key,
            sql,
            value,
            prev: NIL,
            next: NIL,
            segment: PROBATION,
        };
        let i = if let Some(i) = self.free.pop() {
            self.slots[i] = Some(slot);
            i
        } else {
            self.slots.push(Some(slot));
            self.slots.len() - 1
        };
        self.by_key.insert(key, i);
        self.push_front(i, PROBATION);
    }

    fn drop_slot(&mut self, i: usize) {
        self.unlink(i);
        if let Some(s) = self.slots.get_mut(i).and_then(Option::take) {
            self.by_key.remove(&s.key);
            self.free.push(i);
        }
    }

    fn remove(&mut self, key: u64, sql: &str) {
        if let Some(i) = self.find(key, sql) {
            self.drop_slot(i);
        }
    }
}

impl Reader {
    pub(crate) fn new(client: Owned) -> Self {
        Self {
            client,
            cache: Mutex::new(Cache::default()),
            hasher: RandomState::new(),
        }
    }

    /// How many statements this connection keeps prepared.
    pub(crate) fn prepared(&self) -> usize {
        lock(&self.cache).len()
    }

    /// Runs `st`, prepared when `point` and planned per call otherwise.
    pub(crate) async fn run(&self, st: &Statement, point: bool) -> Result<Vec<PgRow>, DbError> {
        let texts = texts(&st.params);
        if !point {
            let refs = typed(&texts, &st.sql);
            let _sent = meter::send(1);
            return Ok(self.client.query_typed(&st.sql, &refs).await?);
        }
        let key = self.hasher.hash_one(st.sql.as_str());
        let cached = lock(&self.cache).get(key, &st.sql);
        if let Some(prepared) = cached {
            // The prepared statement carries its declared types: no scan of the SQL.
            let params = untyped(&texts);
            let _sent = meter::send(1);
            match self.client.query(&prepared, &params).await {
                Err(e) if e.code().is_some_and(stale) => {
                    lock(&self.cache).remove(key, &st.sql);
                }
                done => return Ok(done?),
            }
        }
        let refs = typed(&texts, &st.sql);
        let types: Vec<Type> = refs.iter().map(|(_, ty)| ty.clone()).collect();
        let (rows, prepared) = {
            let _sent = meter::send(1);
            let _prepare = meter::prepare();
            // Boxed: two client futures side by side would make every caller's future twice as large.
            Box::pin(both(
                self.client.query_typed(&st.sql, &refs),
                self.client.prepare_typed(&st.sql, &types),
            ))
            .await
        };
        let rows = rows?;
        // The read succeeded; a prepare that did not only means the next call is planned again.
        if let Ok(prepared) = prepared {
            lock(&self.cache).insert(key, st.sql.clone(), prepared);
        }
        Ok(rows)
    }

    /// Starts `st` and returns its rows as they come, prepared when `point` like [`Reader::run`],
    /// with the meter's mark of the statement in flight (held until the rows are read). On a miss
    /// the prepare is sent first: its answer then comes before the rows, which the caller reads
    /// only once both have answered (a prepare queued behind unread rows would never be answered,
    /// the connection holding at most one batch of an unread answer).
    pub(crate) async fn stream(
        &self,
        st: &Statement,
        point: bool,
    ) -> Result<(RowStream, meter::Sent), DbError> {
        let texts = texts(&st.params);
        if !point {
            let refs = typed(&texts, &st.sql);
            let sent = meter::send(1);
            let rows = self.client.query_typed_raw(&st.sql, refs).await?;
            return Ok((rows, sent));
        }
        let key = self.hasher.hash_one(st.sql.as_str());
        let cached = lock(&self.cache).get(key, &st.sql);
        if let Some(prepared) = cached {
            // The prepared statement carries its declared types: no scan of the SQL.
            let params = untyped(&texts);
            let sent = meter::send(1);
            match self.client.query_raw(&prepared, params).await {
                Err(e) if e.code().is_some_and(stale) => {
                    lock(&self.cache).remove(key, &st.sql);
                }
                done => return Ok((done?, sent)),
            }
        }
        let refs = typed(&texts, &st.sql);
        let types: Vec<Type> = refs.iter().map(|(_, ty)| ty.clone()).collect();
        let sent = meter::send(1);
        let (prepared, rows) = {
            let _prepare = meter::prepare();
            Box::pin(both(
                self.client.prepare_typed(&st.sql, &types),
                self.client.query_typed_raw(&st.sql, refs),
            ))
            .await
        };
        let rows = rows?;
        if let Ok(prepared) = prepared {
            lock(&self.cache).insert(key, st.sql.clone(), prepared);
        }
        Ok((rows, sent))
    }
}

/// The server no longer runs this prepared statement as it is: a result type changed under it
/// (`0A000`), or it does not exist on the connection (`26000`).
fn stale(code: &SqlState) -> bool {
    *code == SqlState::FEATURE_NOT_SUPPORTED || *code == SqlState::INVALID_SQL_STATEMENT_NAME
}

/// Awaits both futures together; the client sends both requests on the first poll, so they ride
/// one round trip.
pub(super) async fn both<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let mut a = pin!(a);
    let mut b = pin!(b);
    let (mut ra, mut rb) = (None, None);
    poll_fn(|cx| {
        if ra.is_none()
            && let Poll::Ready(v) = a.as_mut().poll(cx)
        {
            ra = Some(v);
        }
        if rb.is_none()
            && let Poll::Ready(v) = b.as_mut().poll(cx)
        {
            rb = Some(v);
        }
        match (ra.take(), rb.take()) {
            (Some(x), Some(y)) => Poll::Ready((x, y)),
            (x, y) => {
                ra = x;
                rb = y;
                Poll::Pending
            }
        }
    })
    .await
}

/// Which lane a read runs on: a point lookup on the shared readers (prepared), or a range read on a
/// leased scanner, for the read's tenant (its share of the scanners).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    Point,
    Range(TenantId),
}

/// The shape of `q`: [`Shape::Point`] when it picks its rows by id at the top of its filter
/// (`<root>.id = v`, `<root>.id IN (...)`, or a row membership whose columns include `<root>.id`,
/// alone or as one part of a top-level `And`), else a range read.
pub(crate) fn is_point(q: &Select) -> Shape {
    if by_id(q) {
        Shape::Point
    } else {
        Shape::Range(q.tenant)
    }
}

fn by_id(q: &Select) -> bool {
    let by_id = |c: &Cond| match c {
        Cond::Cmp {
            col, op: CmpOp::Eq, ..
        }
        | Cond::In {
            col,
            negated: false,
            ..
        } => col.alias == q.from.alias && col.column.as_str() == "id",
        Cond::RowIn { cols, .. } => cols
            .iter()
            .any(|col| col.alias == q.from.alias && col.column.as_str() == "id"),
        _ => false,
    };
    match &q.filter {
        Cond::And(parts) => {
            parts.iter().any(by_id)
                || parts.iter().any(|p| match p {
                    Cond::And(inner) => inner.iter().any(by_id),
                    _ => false,
                })
        }
        c => by_id(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Ident;
    use crate::query::{Col, TableRef, Value};

    fn id(s: &str) -> Ident {
        Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
    }

    fn sel(filter: Cond) -> Select {
        Select {
            tenant: TenantId(1),
            from: TableRef {
                table: id("demo_item"),
                alias: id("t0"),
            },
            columns: vec![],
            filter,
            order: vec![],
            limit: None,
            offset: None,
        }
    }

    fn on(alias: &str, column: &str, op: CmpOp) -> Cond {
        Cond::Cmp {
            col: Col {
                alias: id(alias),
                column: id(column),
            },
            op,
            value: Value::Int(1),
        }
    }

    fn list(negated: bool) -> Cond {
        Cond::In {
            col: Col {
                alias: id("t0"),
                column: id("id"),
            },
            values: vec![Value::Int(1)],
            negated,
        }
    }

    fn versions(alias: &str, column: &str) -> Cond {
        Cond::RowIn {
            cols: vec![
                Col {
                    alias: id(alias),
                    column: id(column),
                },
                Col {
                    alias: id("t0"),
                    column: id("version"),
                },
            ],
            rows: vec![vec![Value::Int(1), Value::Int(2)]],
        }
    }

    #[test]
    fn point_shapes_pick_rows_by_id() {
        let scope = on("t0", "owner", CmpOp::Eq);
        for point in [
            on("t0", "id", CmpOp::Eq),
            list(false),
            Cond::And(vec![scope.clone(), list(false)]),
            Cond::And(vec![
                Cond::And(vec![scope.clone()]),
                on("t0", "id", CmpOp::Eq),
            ]),
            Cond::And(vec![
                Cond::And(vec![scope.clone(), list(false)]),
                Cond::True,
            ]),
            // A version guard names the root's id: a point read.
            versions("t0", "id"),
            Cond::And(vec![scope.clone(), versions("t0", "id")]),
        ] {
            assert_eq!(is_point(&sel(point.clone())), Shape::Point, "{point:?}");
        }
        for range in [
            Cond::True,
            scope.clone(),
            on("t0", "id", CmpOp::Gt),
            on("t1", "id", CmpOp::Eq),
            list(true),
            Cond::Or(vec![on("t0", "id", CmpOp::Eq), scope.clone()]),
            Cond::Not(Box::new(on("t0", "id", CmpOp::Eq))),
            Cond::And(vec![scope.clone()]),
            // A row membership without the root's id, or with another alias's, is a range read.
            versions("t0", "owner"),
            versions("t1", "id"),
            Cond::Or(vec![versions("t0", "id"), scope]),
        ] {
            assert_eq!(
                is_point(&sel(range.clone())),
                Shape::Range(TenantId(1)),
                "{range:?}"
            );
        }
    }

    fn filled(n: usize) -> Cache<usize> {
        let mut c: Cache<usize> = Cache::default();
        for i in 0..n {
            let sql = format!("q{i}");
            c.insert(key(&sql), sql, i);
        }
        c
    }

    fn has(c: &mut Cache<usize>, sql: &str) -> bool {
        c.find(key(sql), sql).is_some()
    }

    #[test]
    fn the_cache_drops_its_oldest_entry_when_full() {
        let mut c = filled(CAPACITY + 1);
        assert_eq!(c.len(), CAPACITY);
        assert!(!has(&mut c, "q0") && has(&mut c, "q1"));
        // A text already cached keeps its first statement and its place.
        c.insert(key("q1"), "q1".into(), 99);
        assert_eq!(c.get(key("q1"), "q1"), Some(1));
        c.remove(key("q1"), "q1");
        assert!(!has(&mut c, "q1"));
        assert_eq!(c.len(), CAPACITY - 1);
        c.insert(key("q1"), "q1".into(), 5);
        assert_eq!(c.get(key("q1"), "q1"), Some(5));
        // A removed slot is reused, so the slab never grows past the capacity.
        assert!(c.slots.len() <= CAPACITY + 1);
        assert!(stale(&SqlState::FEATURE_NOT_SUPPORTED));
        assert!(stale(&SqlState::INVALID_SQL_STATEMENT_NAME));
        assert!(!stale(&SqlState::UNIQUE_VIOLATION));
    }

    #[test]
    fn a_hit_is_the_last_to_go() {
        let mut c = filled(CAPACITY);
        assert_eq!(c.get(key("q0"), "q0"), Some(0));
        assert_eq!(c.get(key("nope"), "nope"), None);
        c.insert(key("new"), "new".into(), 1);
        assert!(has(&mut c, "q0"), "used again, so protected");
        assert!(
            !has(&mut c, "q1"),
            "the least recently used probation entry went"
        );
        assert_eq!(c.len(), CAPACITY);
    }

    #[test]
    fn another_text_with_the_same_hash_is_never_answered_from_the_cache() {
        let mut c: Cache<usize> = Cache::default();
        c.insert(7, "first".into(), 1);
        assert_eq!(c.get(7, "second"), None);
        c.insert(7, "second".into(), 2);
        assert_eq!(c.get(7, "first"), Some(1), "the first text keeps the entry");
        c.remove(7, "second");
        assert_eq!(c.len(), 1, "removing the other text leaves it");
    }

    #[test]
    fn one_off_texts_never_push_out_a_statement_in_use() {
        let mut c: Cache<usize> = Cache::default();
        c.insert(key("hot"), "hot".into(), 0);
        assert_eq!(c.get(key("hot"), "hot"), Some(0));
        // 1,000 texts each seen once (a caller cycling field lists) only churn probation.
        for i in 0..1000 {
            let sql = format!("one-off {i}");
            c.insert(key(&sql), sql, i);
        }
        assert_eq!(c.get(key("hot"), "hot"), Some(0));
        assert_eq!(c.len(), CAPACITY);
        // The protected segment holds at most its share; the rest goes back to probation.
        let mut p: Cache<usize> = Cache::with_capacity(4, 2);
        for i in 0..4 {
            let sql = format!("p{i}");
            p.insert(key(&sql), sql.clone(), i);
            p.get(key(&sql), &sql);
        }
        assert_eq!(p.segments[PROTECT].len, 2);
        assert_eq!(p.segments[PROBATION].len, 2);
        // A full cache with nothing in probation evicts the oldest protected entry.
        let mut q: Cache<usize> = Cache::with_capacity(2, 2);
        for sql in ["a", "b"] {
            q.insert(key(sql), sql.into(), 0);
            q.get(key(sql), sql);
        }
        q.insert(key("c"), "c".into(), 0);
        assert!(!has(&mut q, "a") && has(&mut q, "b") && has(&mut q, "c"));
    }

    /// The cost gate of a hit (rule 20, audit2 B2): on a full cache of 4 KiB texts a hit compares
    /// one text and touches a fixed handful of slots, whatever the capacity, and a miss compares
    /// none. Counted, not timed, so it is the same on every machine.
    #[test]
    fn a_hit_on_a_full_cache_costs_one_text_compare_and_a_few_slots() {
        const TEXT: usize = 4096;
        /// Slots touched by one hit at most: unlink (2), push to the head (2), and the protected
        /// segment's overflow moved back (4).
        const SLOTS: u64 = 8;
        let text = |i: usize| format!("{i:0>TEXT$}");
        let mut c: Cache<usize> = Cache::default();
        for i in 0..CAPACITY {
            let sql = text(i);
            c.insert(key(&sql), sql, i);
        }
        for i in 0..CAPACITY {
            let sql = text(i);
            c.get(key(&sql), &sql);
        }
        for round in 0..3 {
            for i in [0, CAPACITY / 2, CAPACITY - 1] {
                let sql = text(i);
                let k = key(&sql);
                c.work = 0;
                assert_eq!(c.get(k, &sql), Some(i));
                let bytes = u64::try_from(TEXT).unwrap_or(0);
                assert!(
                    c.work >= bytes && c.work <= bytes + SLOTS,
                    "round {round}, entry {i}: {} units",
                    c.work
                );
            }
        }
        c.work = 0;
        assert_eq!(c.get(key("absent"), "absent"), None);
        assert_eq!(c.work, 0, "a miss compares no text");
    }

    /// A connection to the test server's maintenance database (the same settings `zn-testkit` uses).
    async fn connect() -> Owned {
        let var = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_owned());
        let url = format!(
            "host={} port={} user={} dbname=postgres",
            var("ZN_TEST_PG_HOST", "127.0.0.1"),
            var("ZN_TEST_PG_PORT", "54318"),
            var("ZN_TEST_PG_OWNER", "znova"),
        );
        match super::super::open_owned(
            &super::super::parse_config(&url).unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        {
            Ok(c) => c,
            Err(e) => panic!("Postgres for tests: {e}"),
        }
    }

    #[tokio::test]
    async fn a_statement_dropped_on_the_server_is_prepared_again() {
        let r = Reader::new(connect().await);
        let st = Statement {
            sql: "SELECT $1::int8 + 1".to_owned(),
            params: vec![Some(Value::Int(1))],
        };
        let first = r.run(&st, true).await.map(|rows| rows.len());
        assert_eq!((first.ok(), r.prepared()), (Some(1), 1));
        // What a pooler without prepared statement support, or a DEALLOCATE, leaves behind.
        r.client
            .batch_execute("DEALLOCATE ALL")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let again = r.run(&st, true).await.map(|rows| rows.len());
        assert_eq!((again.ok(), r.prepared()), (Some(1), 1));
        // And the new statement is live.
        let third = r.run(&st, true).await.map(|rows| rows.len());
        assert_eq!(third.ok(), Some(1));
        // A range read is never kept.
        let other = Statement {
            sql: "SELECT 2".to_owned(),
            params: vec![],
        };
        assert!(r.run(&other, false).await.is_ok());
        assert_eq!(r.prepared(), 1);
    }

    // ── declared parameter types (#824) ──

    #[tokio::test]
    async fn a_statement_is_prepared_with_the_types_of_its_casts_and_a_hit_binds_them() {
        let r = Reader::new(connect().await);
        let st = Statement {
            sql: "SELECT $1::int8 + 1, $2::date, $3::text, $4".to_owned(),
            params: vec![
                Some(Value::Int(1)),
                Some(Value::Date("2026-01-31".into())),
                None,
                Some(Value::Text("x".into())),
            ],
        };
        for _ in 0..2 {
            let rows = r.run(&st, true).await.unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(rows.len(), 1);
        }
        assert_eq!(r.prepared(), 1);
        let types: String = r
            .client
            .query_one(
                "SELECT parameter_types::text FROM pg_prepared_statements WHERE statement = $1",
                &[&st.sql],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .get(0);
        assert_eq!(types, "{bigint,date,text,text}");
    }
}
