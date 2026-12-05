//! Write transactions on a leased connection.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::OwnedSemaphorePermit;
use tokio_postgres::Client;

use super::{Inner, ReadRows, Row, execute, lock, open, run, run_raw};
use crate::error::{DbError, RenderError};
use crate::meter;
use crate::query::{
    Aggregate, Delete, DeleteLinks, Insert, Read, Select, Statement, TenantId, Update, Value,
};
use crate::render;

/// An open transaction for one tenant, on a connection no one else uses until it ends.
///
/// Statements for another tenant are refused (`ZN-S323`). After any statement fails the transaction
/// is aborted: further statements fail and [`Tx::commit`] reports the failure instead of silently
/// rolling back. Dropping a `Tx` without [`Tx::commit`] or [`Tx::rollback`] closes its connection,
/// which rolls the transaction back on the server.
///
/// A statement future dropped before it completes (a cancelled request) may still run, and fail, on
/// the server, so it marks the transaction failed as well: [`Tx::commit`] then rolls back and errs.
pub struct Tx {
    inner: Arc<Inner>,
    client: Option<Client>,
    tenant: TenantId,
    failed: AtomicBool,
    _permit: OwnedSemaphorePermit,
}

pub(super) async fn begin(inner: Arc<Inner>, tenant: TenantId) -> Result<Tx, DbError> {
    let permit = inner
        .permits
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| DbError::Connect("the connection set is closed".to_owned()))?;
    let begin = render::begin(tenant);
    let pooled = lock(&inner.idle).pop().filter(|c| !c.is_closed());
    let client = match pooled {
        // Nothing has happened on this connection yet, so a connection lost since its last use is
        // replaced and `BEGIN` retried once.
        Some(c) => match batch(&c, &begin, 2).await {
            Ok(()) => c,
            Err(_) if c.is_closed() => fresh(&inner, &begin).await?,
            Err(e) => return Err(e.into()),
        },
        None => fresh(&inner, &begin).await?,
    };
    Ok(Tx {
        inner,
        client: Some(client),
        tenant,
        failed: AtomicBool::new(false),
        _permit: permit,
    })
}

/// A simple-protocol request of `statements` statements, counted by the meter.
async fn batch(client: &Client, sql: &str, statements: u32) -> Result<(), tokio_postgres::Error> {
    let _sent = meter::send(statements);
    client.batch_execute(sql).await
}

async fn fresh(inner: &Inner, begin: &str) -> Result<Client, DbError> {
    let c = open(&inner.config).await?;
    batch(&c, begin, 2).await?;
    Ok(c)
}

impl Tx {
    #[must_use]
    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    fn client(&self, tenant: TenantId) -> Result<&Client, DbError> {
        if tenant != self.tenant {
            return Err(DbError::TenantMismatch {
                transaction: self.tenant.0,
                statement: tenant.0,
            });
        }
        if self.failed.load(Ordering::Acquire) {
            return Err(aborted());
        }
        // `client` is `None` only inside `finish` and `drop`, which consume the transaction.
        self.client.as_ref().ok_or_else(aborted)
    }

    pub(crate) async fn rows(
        &self,
        tenant: TenantId,
        st: Result<Statement, RenderError>,
    ) -> Result<Vec<Row>, DbError> {
        let client = self.client(tenant)?;
        let st = st?;
        let guard = Pending::arm(&self.failed);
        let r = run(client, &st).await;
        guard.settle(r.is_ok());
        r
    }

    pub(crate) async fn count(
        &self,
        tenant: TenantId,
        st: Result<Statement, RenderError>,
    ) -> Result<u64, DbError> {
        let client = self.client(tenant)?;
        let st = st?;
        let guard = Pending::arm(&self.failed);
        let r = execute(client, &st).await;
        guard.settle(r.is_ok());
        r
    }

    /// Reads inside the transaction (sees its own uncommitted writes).
    ///
    /// # Errors
    /// `ZN-S323`, render errors, `ZN-S321`, `ZN-S322`.
    pub async fn select(&self, q: &Select) -> Result<Vec<Row>, DbError> {
        self.rows(q.tenant, render::select(q)).await
    }

    /// # Errors
    /// As [`Tx::select`].
    pub async fn aggregate(&self, q: &Aggregate) -> Result<Vec<Row>, DbError> {
        self.rows(q.tenant, render::aggregate(q)).await
    }

    /// Inserts rows; returns the `returning` columns of each, in insert order: the statement numbers
    /// its rows ([`render::insert`]) and the answer is put back in that order by number, never by the
    /// order Postgres returns rows in, which it does not document.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S322` when the numbers returned are not each inserted row's once.
    pub async fn insert(&self, q: &Insert) -> Result<Vec<Row>, DbError> {
        let rows = self.rows(q.tenant, render::insert(q)).await?;
        if q.returning.is_empty() {
            return Ok(rows);
        }
        in_insert_order(rows, q.rows.len())
    }

    /// Updates rows; returns how many matched both their id and the filter.
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn update(&self, q: &Update) -> Result<u64, DbError> {
        self.count(q.tenant, render::update(q)).await
    }

    /// Deletes rows; returns how many matched both their id and the filter.
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn delete(&self, q: &Delete) -> Result<u64, DbError> {
        self.count(q.tenant, render::delete(q)).await
    }

    /// Commits. A transaction in which a statement failed is rolled back and reported as failed.
    ///
    /// # Errors
    /// `ZN-S321` with SQLSTATE `25P02` after an earlier failure, or the server's commit error
    /// (for example a deferred constraint).
    pub async fn commit(mut self) -> Result<(), DbError> {
        if self.failed.load(Ordering::Acquire) {
            self.finish("ROLLBACK").await?;
            return Err(aborted());
        }
        self.finish("COMMIT").await
    }

    /// Rolls back.
    ///
    /// # Errors
    /// `ZN-S321` when the server cannot be told; the connection is then closed, which also rolls back.
    pub async fn rollback(mut self) -> Result<(), DbError> {
        self.finish("ROLLBACK").await
    }

    /// Ends the transaction and returns the connection to the idle list, or closes it on failure.
    async fn finish(&mut self, verb: &str) -> Result<(), DbError> {
        let Some(client) = self.client.take() else {
            return Ok(());
        };
        batch(&client, verb, 1).await?;
        self.inner.give_back([client]);
        Ok(())
    }

    /// Removes links of a `ref_many` field; returns how many existed.
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn delete_links(&self, q: &DeleteLinks) -> Result<u64, DbError> {
        self.count(q.tenant, render::delete_links(q)).await
    }

    /// A [`Read`] inside the transaction (sees its own uncommitted writes).
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn read(&self, q: &Read) -> Result<ReadRows, DbError> {
        crate::budget::check(q)?;
        let client = self.client(q.root.tenant)?;
        let st = render::read(q)?;
        let guard = Pending::arm(&self.failed);
        let r = run_raw(client, &st).await;
        guard.settle(r.is_ok());
        super::read::decode(q, &r?)
    }
}

impl Drop for Tx {
    fn drop(&mut self) {
        // Closing the connection is the only rollback that needs no await. The permit is released
        // with this value, and the next lease opens a new connection.
        drop(self.client.take());
    }
}

fn aborted() -> DbError {
    DbError::Query {
        sqlstate: Some("25P02".to_owned()),
        constraint: None,
        message: "the transaction was aborted by an earlier error".to_owned(),
    }
}

/// Marks the transaction failed unless the statement it guards completes successfully: an error, or
/// the future being dropped mid-flight, leaves the flag set. The flag only ever goes false to true.
struct Pending<'a> {
    failed: &'a AtomicBool,
    armed: bool,
}

impl<'a> Pending<'a> {
    fn arm(failed: &'a AtomicBool) -> Self {
        Self {
            failed,
            armed: true,
        }
    }

    /// The statement finished; `ok` says whether it succeeded.
    fn settle(mut self, ok: bool) {
        self.armed = !ok;
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.failed.store(true, Ordering::Release);
        }
    }
}

/// The rows of a numbered insert ([`render::INSERT_ORDER`] first) in the order of their numbers,
/// without the number: exactly one row per number from 1 to `count`.
fn in_insert_order(rows: Vec<Row>, count: usize) -> Result<Vec<Row>, DbError> {
    let unmatched = |what: &str| {
        DbError::Decode(format!(
            "an insert of {count} rows returned {what}, so its rows cannot be matched to the \
             inserted ones"
        ))
    };
    if rows.len() != count {
        return Err(unmatched(&format!("{} rows", rows.len())));
    }
    let mut ordered: Vec<Option<Row>> = vec![None; count];
    for mut row in rows {
        let n = match row.first() {
            Some(Some(Value::Int(n))) => usize::try_from(*n)
                .ok()
                .filter(|&n| (1..=count).contains(&n)),
            _ => None,
        };
        let Some(slot) = n.and_then(|n| ordered.get_mut(n - 1)) else {
            return Err(unmatched("a row without its number"));
        };
        if slot.is_some() {
            return Err(unmatched("a row number twice"));
        }
        row.remove(0);
        *slot = Some(row);
    }
    // Every slot is filled: `count` rows, each in its own slot.
    Ok(ordered.into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(n: i64, id: i64) -> Row {
        vec![Some(Value::Int(n)), Some(Value::Int(id)), None]
    }

    #[test]
    fn inserted_rows_come_back_in_insert_order_whatever_order_postgres_returns() {
        let returned = vec![numbered(3, 30), numbered(1, 10), numbered(2, 20)];
        let rows = in_insert_order(returned, 3).ok();
        assert_eq!(
            rows,
            Some(vec![
                vec![Some(Value::Int(10)), None],
                vec![Some(Value::Int(20)), None],
                vec![Some(Value::Int(30)), None],
            ])
        );
    }

    #[test]
    fn rows_that_cannot_be_matched_are_refused() {
        let refused = |rows: Vec<Row>, count: usize| match in_insert_order(rows, count) {
            Ok(r) => panic!("matched {r:?}"),
            Err(e) => {
                assert_eq!(e.code(), "ZN-S322");
                e.to_string()
            }
        };
        assert!(refused(vec![numbered(1, 10)], 2).contains("returned 1 rows"));
        assert!(refused(vec![numbered(1, 10), numbered(1, 11)], 2).contains("number twice"));
        for bad in [0, 3, -1] {
            let text = refused(vec![numbered(1, 10), numbered(bad, 11)], 2);
            assert!(text.contains("without its number"), "{text}");
        }
        let text = refused(vec![vec![Some(Value::Text("1".into()))]], 1);
        assert!(text.contains("without its number"), "{text}");
        assert!(refused(vec![vec![]], 1).contains("without its number"));
        assert_eq!(in_insert_order(vec![], 0).ok(), Some(vec![]));
    }

    #[test]
    fn pending_sets_the_flag_unless_settled_ok() {
        let failed = AtomicBool::new(false);
        Pending::arm(&failed).settle(true);
        assert!(!failed.load(Ordering::Acquire));
        drop(Pending::arm(&failed)); // cancelled mid-flight
        assert!(failed.load(Ordering::Acquire));
        let failed = AtomicBool::new(false);
        Pending::arm(&failed).settle(false);
        assert!(failed.load(Ordering::Acquire));
        // Never reset: a later success leaves it set.
        Pending::arm(&failed).settle(true);
        assert!(failed.load(Ordering::Acquire));
    }
}
