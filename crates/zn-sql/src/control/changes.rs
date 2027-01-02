//! Which hosts changed, for the server's host cache (docs/decisions.md 7.1 "Host changes"): a
//! tenant suspended or made active again, a host added, removed or pointed at another tenant all
//! happen in another process (`zn tenant ...`, the operator's own SQL), so a serving process reads
//! them from the change log instead of waiting for its cache's TTL.
//!
//! - [`tenant_changes`]: the ops of `server-0003-tenant-changes`: the control table
//!   [`CHANGE_TABLE`] `(txid, host, at)`, primary key `(txid, host)`, an index on `at` for the
//!   retention, the trigger function [`CHANGED_FUNCTION`] and its row triggers on `zn_tenant` (a
//!   status change records every host of the tenant) and `zn_tenant_host` (an added, removed or
//!   changed host records itself, before and after). Triggers, so every writer is seen: the CLI, an
//!   older binary, the operator's hand edit and the cascade of a deleted tenant. The triggers only
//!   insert; the first page of every read drops at most [`PRUNE_PAGE`] rows older than
//!   [`CHANGES_KEPT_SECONDS`], skipping locked rows. An index on `zn_tenant_host (tenant_id)` serves
//!   the trigger's read of a tenant's hosts.
//! - [`Control::host_changes`]: one keyset page of the hosts whose change committed after a
//!   [`ChangeMark`] (a `pg_snapshot`), with the mark of the statement's own snapshot, in one
//!   statement. Exact under concurrent writers: a change is read once its transaction committed,
//!   whatever order transactions commit in, and never again (a sequence or a time stamp would skip a
//!   transaction that committed after a later one was read).

use super::{Control, HOST_TABLE, TENANT_TABLE};
use crate::ddl::{
    self, AppRole, ColumnType, CreateControlTable, DdlOp, DefaultExpr, Function, FunctionBody,
    FunctionError, FunctionSpec, Index, Language, PrimaryKey, Returns, Security, TableColumn,
    Trigger, TriggerEvent, Volatility,
};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{Statement, Value};

/// `zn_tenant_change (txid, host, at)`: one row per host a committed transaction changed.
pub const CHANGE_TABLE: &str = "zn_tenant_change";
/// The trigger function both control tables run.
pub const CHANGED_FUNCTION: &str = "zn_tenant_changed";
/// The migration that creates the change log.
pub const CHANGES_MIGRATION: &str = "server-0003-tenant-changes";
/// How long a change is kept: twice the longest host cache TTL (`ZN_TENANT_CACHE_SECONDS`, at most
/// 3,600), so a process that could not read the log for longer has refreshed every host it cached
/// before the change through its TTL anyway.
pub const CHANGES_KEPT_SECONDS: u32 = 7_200;
/// Most hosts one page of [`Control::host_changes`] carries.
pub const MAX_CHANGE_PAGE: u32 = 10_000;
/// Most rows past [`CHANGES_KEPT_SECONDS`] the first page of a read deletes: rows are operator
/// actions, and a pass of 1,000 every refresh of every process (2 s by default) drops 30,000 a minute
/// per process, far more than operators write.
pub const PRUNE_PAGE: u32 = 1_000;

/// The trigger function: the hosts a row write changed, recorded under the writer's transaction id
/// (`pg_current_xact_id`, as `int8`). It only inserts: the retention runs in the reader's statement
/// ([`HOST_CHANGES`]), so a writer never locks, waits for or deletes another writer's rows. The
/// tables are named through `TG_TABLE_SCHEMA` (the schema of the table that fired), since the fixed
/// search path holds only the system schemas. A status change of a tenant records each of its hosts;
/// a deleted tenant's hosts go by the cascade and record themselves.
const CHANGED_BODY: &str = "DECLARE
  hosts text[];
BEGIN
  IF TG_TABLE_NAME = 'zn_tenant' THEN
    IF NEW.status IS NOT DISTINCT FROM OLD.status THEN
      RETURN NULL;
    END IF;
    EXECUTE format('SELECT coalesce(array_agg(h.host), ''{}'') FROM %I.zn_tenant_host AS h '
      'WHERE h.tenant_id = $1', TG_TABLE_SCHEMA) INTO hosts USING NEW.id;
  ELSIF TG_OP = 'INSERT' THEN
    hosts := ARRAY[NEW.host];
  ELSIF TG_OP = 'DELETE' THEN
    hosts := ARRAY[OLD.host];
  ELSE
    hosts := ARRAY[OLD.host, NEW.host];
  END IF;
  EXECUTE format('INSERT INTO %I.zn_tenant_change (txid, host) SELECT DISTINCT '
    'pg_current_xact_id()::text::int8, h FROM unnest($1::text[]) AS h ON CONFLICT DO NOTHING',
    TG_TABLE_SCHEMA) USING hosts;
  RETURN NULL;
END;";

/// One page of changes after the mark `$1` (null: none, only the mark), each committed after it
/// (not visible in it) and, on a later page, before the first page's mark `$2` (visible in it), after
/// the keyset `($3, $4)` (null: from the start), at most `$5`, by `(txid, host)` (the primary key).
/// The first column of every row is the mark of the statement's own snapshot; with no change the
/// one row carries nulls besides. In the same statement, the retention: at most `$7` rows recorded
/// more than `$6` seconds ago are deleted, oldest first through the index on `at`, skipping any row
/// another session holds locked (`SKIP LOCKED`), so it never waits and never blocks a writer; the
/// fourth column counts them. The deletion does not change what the page reads (one snapshot).
const HOST_CHANGES: &str = "WITH gone AS (DELETE FROM \"zn_tenant_change\" WHERE ctid = ANY (ARRAY \
     (SELECT o.ctid FROM \"zn_tenant_change\" AS o WHERE o.\"at\" < now() - make_interval(secs => $6::int8) \
     ORDER BY o.\"at\" LIMIT $7::int8 FOR UPDATE SKIP LOCKED)) RETURNING 1) \
     SELECT s.\"mark\"::text, x.\"txid\", x.\"host\", (SELECT count(*) FROM gone) \
     FROM (SELECT pg_current_snapshot() AS \"mark\") AS s \
     LEFT JOIN LATERAL (SELECT c.\"txid\", c.\"host\" FROM \"zn_tenant_change\" AS c \
     WHERE (c.\"txid\", c.\"host\") > (coalesce($3::int8, \
     pg_snapshot_xmin($1::text::pg_snapshot)::text::int8 - 1), coalesce($4::text, '')) \
     AND NOT pg_visible_in_snapshot(c.\"txid\"::text::xid8, $1::text::pg_snapshot) \
     AND ($2::text IS NULL OR pg_visible_in_snapshot(c.\"txid\"::text::xid8, $2::text::pg_snapshot)) \
     ORDER BY c.\"txid\", c.\"host\" LIMIT $5::int8) AS x ON true";

/// A point in the commit order of the database (a `pg_snapshot` as text): the changes committed
/// before it are visible in it, the others are not. Opaque: only [`Control::host_changes`] makes
/// one and reads it back.
#[derive(Clone, PartialEq, Eq)]
pub struct ChangeMark(String);

impl std::fmt::Debug for ChangeMark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChangeMark({})", self.0)
    }
}

/// One changed host, with the transaction that changed it (the keyset of the next page).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostChange {
    pub txid: i64,
    pub host: String,
}

/// A page of [`Control::host_changes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangePage {
    /// The mark of the statement's snapshot: the next refresh reads after it.
    pub mark: ChangeMark,
    /// The changed hosts, by `(txid, host)`.
    pub hosts: Vec<HostChange>,
    /// Rows past [`CHANGES_KEPT_SECONDS`] the statement deleted (at most [`PRUNE_PAGE`], on the first
    /// page of a read only).
    pub pruned: u64,
}

/// Where a later page of one read goes on: the first page's mark and the last change read.
#[derive(Debug, Clone, Copy)]
pub struct NextPage<'a> {
    pub upto: &'a ChangeMark,
    pub after: &'a HostChange,
}

impl Control {
    /// The hosts changed by transactions that committed after `since` (`None`: only the mark),
    /// at most `limit` (1 to [`MAX_CHANGE_PAGE`]) by `(txid, host)`; a later page of the same read
    /// passes `next` (the first page's mark and its last change), so it reads exactly what the
    /// first page's snapshot saw. One statement; the mark comes back even with no change. The next
    /// read starts after the first page's mark. A first page (`next` is `None`) also deletes at most
    /// [`PRUNE_PAGE`] rows older than [`CHANGES_KEPT_SECONDS`], skipping rows other sessions lock.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_CHANGE_PAGE`]; `ZN-S320`,
    /// `ZN-S321` (`42P01` before [`CHANGES_MIGRATION`] is applied); `ZN-S322` for an answer of
    /// another shape.
    pub async fn host_changes(
        &self,
        since: Option<&ChangeMark>,
        next: Option<NextPage<'_>>,
        limit: u32,
    ) -> Result<ChangePage, DbError> {
        if !(1..=MAX_CHANGE_PAGE).contains(&limit) {
            return Err(DbError::Listing {
                what: "host changes limit",
                asked: limit,
                min: 1,
                max: MAX_CHANGE_PAGE,
            });
        }
        let text = |s: &str| Some(Value::Text(s.to_owned()));
        let st = Statement {
            sql: HOST_CHANGES.to_owned(),
            params: vec![
                since.and_then(|m| text(&m.0)),
                next.and_then(|n| text(&n.upto.0)),
                next.map(|n| Value::Int(n.after.txid)),
                next.and_then(|n| text(&n.after.host)),
                Some(Value::Int(i64::from(limit))),
                Some(Value::Int(i64::from(CHANGES_KEPT_SECONDS))),
                Some(Value::Int(if next.is_none() {
                    i64::from(PRUNE_PAGE)
                } else {
                    0
                })),
            ],
        };
        page_rows(self.read(&st).await?)
    }
}

fn page_rows(rows: Vec<Vec<Option<Value>>>) -> Result<ChangePage, DbError> {
    let shape = || DbError::Decode("a host change row has another shape".to_owned());
    let mut mark = None;
    let mut hosts = Vec::new();
    let mut pruned = 0;
    for row in rows {
        let Ok([Some(Value::Text(m)), txid, host, Some(Value::Int(gone))]) =
            <[_; 4]>::try_from(row)
        else {
            return Err(shape());
        };
        mark.get_or_insert(m);
        pruned = u64::try_from(gone).map_err(|_| shape())?;
        match (txid, host) {
            (Some(Value::Int(txid)), Some(Value::Text(host))) => {
                hosts.push(HostChange { txid, host });
            }
            (None, None) => {}
            _ => return Err(shape()),
        }
    }
    let mark = ChangeMark(mark.ok_or_else(shape)?);
    Ok(ChangePage {
        mark,
        hosts,
        pruned,
    })
}

fn id(name: &str) -> Result<Ident, FunctionError> {
    Ident::new(name).map_err(|e| FunctionError::name(CHANGED_FUNCTION, &e))
}

/// The trigger function ([`CHANGED_BODY`]).
///
/// # Errors
/// Never in practice: the name and the body are constants the tests prove valid.
pub fn changed_function() -> Result<Function, FunctionError> {
    Function::new(FunctionSpec {
        name: id(CHANGED_FUNCTION)?,
        args: vec![],
        returns: Returns::Trigger,
        body: FunctionBody::Fixed(CHANGED_BODY),
        language: Language::Plpgsql,
        volatility: Volatility::Volatile,
        security: Security::Invoker,
        execute: vec![],
        public: false,
        parallel_safe: false,
        strict: false,
    })
}

/// The ops of [`CHANGES_MIGRATION`]: the change log, granted to `control_role` as the other control
/// tables are (its writers record their changes through the triggers, and the server reads it),
/// its index on `at`, an index on `zn_tenant_host (tenant_id)` (built concurrently), the trigger
/// function and the two triggers. Expand only: a new table, two indexes, a new function, and two
/// triggers that take `SHARE ROW EXCLUSIVE` on the small control tables for a
/// moment (readers go on).
///
/// # Errors
/// Never in practice: the names and the body are constants.
pub fn tenant_changes(control_role: &AppRole) -> Result<Vec<DdlOp>, FunctionError> {
    let column = |name: &str, ty, default| -> Result<TableColumn, FunctionError> {
        Ok(TableColumn::Plain(ddl::Column {
            name: id(name)?,
            ty,
            not_null: true,
            default,
        }))
    };
    let table = CreateControlTable {
        table: id(CHANGE_TABLE)?,
        columns: vec![
            column("txid", ColumnType::Bigint, None)?,
            column("host", ColumnType::Text, None)?,
            column("at", ColumnType::Timestamptz, Some(DefaultExpr::Now))?,
        ],
        primary_key: PrimaryKey {
            name: id("zn_tenant_change__pk")?,
            columns: vec![id("txid")?, id("host")?],
        },
        checks: vec![],
        control_role: Some(control_role.clone()),
    };
    // The trigger reads a tenant's hosts on a status change (and the cascade of a deleted tenant
    // finds them): the host table's foreign key had no index.
    let tenant_hosts = Index {
        name: id("zn_tenant_host__tenant_id__ix")?,
        table: id(HOST_TABLE)?,
        columns: vec![id("tenant_id")?],
        unique: false,
        desc_nulls_last: vec![],
    };
    let at = Index {
        name: id("zn_tenant_change__at__ix")?,
        table: id(CHANGE_TABLE)?,
        columns: vec![id("at")?],
        unique: false,
        desc_nulls_last: vec![],
    };
    let function = changed_function()?;
    let tenant = Trigger::after_row(
        id("zn_tenant__changed__tg")?,
        id(TENANT_TABLE)?,
        &[TriggerEvent::Update],
        &function,
    )?;
    let host = Trigger::after_row(
        id("zn_tenant_host__changed__tg")?,
        id(HOST_TABLE)?,
        &[
            TriggerEvent::Insert,
            TriggerEvent::Update,
            TriggerEvent::Delete,
        ],
        &function,
    )?;
    Ok(vec![
        DdlOp::CreateControlTable(table),
        DdlOp::CreateIndex(at),
        DdlOp::CreateIndex(tenant_hosts),
        DdlOp::Function(function),
        DdlOp::Trigger(tenant),
        DdlOp::Trigger(host),
    ])
}

#[cfg(test)]
mod tests;
