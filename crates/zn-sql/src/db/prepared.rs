//! Prepared statements for point lookups on the shared readers (`docs/decisions.md` 8,
//! "Round-trip budgets as built").
//!
//! A read whose root rows are picked by id (`t0.id = $n` or `t0.id = ANY($n)` at the top of its
//! filter) is a primary-key probe for every tenant, so a generic plan is as good as a custom one and
//! the planning can be skipped. Each reader connection keeps those statements by SQL text (the
//! access predicates are part of the text, so one entry is one shape for one role set), at most
//! [`CAPACITY`], the least recently used dropped first. Range shapes (searches, lists, counts) stay unnamed and are
//! planned per call, so a skewed tenant never runs on a plan costed for another.
//!
//! A miss runs the statement unnamed and prepares it in the same wave (pipelined on the connection),
//! so it costs no extra round trip; the next call with the same text skips the parse and the plan. A
//! hit the server refuses with `0A000` (a migration changed a result type under the cached plan) or
//! `26000` (the statement is gone: `DEALLOCATE`, or a pooler that does not keep prepared statements
//! per client) is dropped and run again as a miss, once. The cache lives and dies with its
//! connection.

use std::collections::{HashMap, VecDeque};
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Mutex;
use std::task::Poll;

use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::{Row as PgRow, Statement as Prepared};

use super::{Owned, lock, text_params};
use crate::error::DbError;
use crate::meter;
use crate::param::texts;
use crate::query::{CmpOp, Cond, Select, Statement, TenantId};

/// Most statements one reader connection keeps prepared.
pub const CAPACITY: usize = 256;

/// One reader connection and the statements prepared on it.
pub(crate) struct Reader {
    pub(crate) client: Owned,
    cache: Mutex<Cache<Prepared>>,
}

/// Statements by SQL text, at most [`CAPACITY`].
struct Cache<T> {
    by_sql: HashMap<String, T>,
    /// Insertion order, oldest first.
    order: VecDeque<String>,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self {
            by_sql: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T: Clone> Cache<T> {
    /// The statement for `sql`, now the most recently used.
    fn get(&mut self, sql: &str) -> Option<T> {
        let found = self.by_sql.get(sql).cloned()?;
        if self.order.back().is_none_or(|s| s != sql) {
            self.order.retain(|s| s != sql);
            self.order.push_back(sql.to_owned());
        }
        Some(found)
    }

    fn insert(&mut self, sql: String, st: T) {
        if self.by_sql.contains_key(&sql) {
            return;
        }
        while self.order.len() >= CAPACITY {
            if let Some(old) = self.order.pop_front() {
                self.by_sql.remove(&old);
            }
        }
        self.order.push_back(sql.clone());
        self.by_sql.insert(sql, st);
    }

    fn remove(&mut self, sql: &str) {
        self.by_sql.remove(sql);
        self.order.retain(|s| s != sql);
    }
}

impl Reader {
    pub(crate) fn new(client: Owned) -> Self {
        Self {
            client,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// How many statements this connection keeps prepared.
    pub(crate) fn prepared(&self) -> usize {
        lock(&self.cache).by_sql.len()
    }

    /// Runs `st`, prepared when `point` and planned per call otherwise.
    pub(crate) async fn run(&self, st: &Statement, point: bool) -> Result<Vec<PgRow>, DbError> {
        let texts = texts(&st.params);
        let refs = text_params(&texts);
        if !point {
            let _sent = meter::send(1);
            return Ok(self.client.query_typed(&st.sql, &refs).await?);
        }
        let cached = lock(&self.cache).get(&st.sql);
        if let Some(prepared) = cached {
            let params: Vec<_> = refs.iter().map(|(p, _)| *p).collect();
            let _sent = meter::send(1);
            match self.client.query(&prepared, &params).await {
                Err(e) if e.code().is_some_and(stale) => {
                    lock(&self.cache).remove(&st.sql);
                }
                done => return Ok(done?),
            }
        }
        let types = vec![Type::TEXT; st.params.len()];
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
            lock(&self.cache).insert(st.sql.clone(), prepared);
        }
        Ok(rows)
    }
}

/// The server no longer runs this prepared statement as it is: a result type changed under it
/// (`0A000`), or it does not exist on the connection (`26000`).
fn stale(code: &SqlState) -> bool {
    *code == SqlState::FEATURE_NOT_SUPPORTED || *code == SqlState::INVALID_SQL_STATEMENT_NAME
}

/// Awaits both futures together; the client sends both requests on the first poll, so they ride
/// one round trip.
async fn both<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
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
/// (`<root>.id = v`, or `<root>.id IN (...)`, alone or as one part of a top-level `And`), else a
/// range read.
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
            Cond::And(vec![scope]),
        ] {
            assert_eq!(
                is_point(&sel(range.clone())),
                Shape::Range(TenantId(1)),
                "{range:?}"
            );
        }
    }

    #[test]
    fn the_cache_drops_its_oldest_entry_when_full() {
        let mut c: Cache<usize> = Cache::default();
        for i in 0..=CAPACITY {
            c.insert(format!("q{i}"), i);
        }
        assert_eq!(c.by_sql.len(), CAPACITY);
        assert!(!c.by_sql.contains_key("q0") && c.by_sql.contains_key("q1"));
        // A text already cached keeps its first statement and its place.
        c.insert("q1".into(), 99);
        assert_eq!(c.by_sql.get("q1"), Some(&1));
        assert_eq!(c.order.len(), CAPACITY);
        c.remove("q1");
        assert!(!c.by_sql.contains_key("q1"));
        assert_eq!(c.order.len(), CAPACITY - 1);
        c.insert("q1".into(), 5);
        assert_eq!(c.order.back().map(String::as_str), Some("q1"));
    }

    #[test]
    fn a_hit_is_the_last_to_go() {
        let mut c: Cache<usize> = Cache::default();
        for i in 0..CAPACITY {
            c.insert(format!("q{i}"), i);
        }
        assert_eq!(c.get("q0"), Some(0));
        assert_eq!(c.get("nope"), None);
        c.insert("new".into(), 1);
        assert!(c.by_sql.contains_key("q0"), "used last, so kept");
        assert!(!c.by_sql.contains_key("q1"), "the least recently used went");
        assert_eq!(c.order.len(), CAPACITY);
        assert!(stale(&SqlState::FEATURE_NOT_SUPPORTED));
        assert!(stale(&SqlState::INVALID_SQL_STATEMENT_NAME));
        assert!(!stale(&SqlState::UNIQUE_VIOLATION));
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
}
