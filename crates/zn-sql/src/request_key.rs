//! Request keys (`Idempotency-Key`; docs/decisions.md 3
//! "Request keys"): the table `zn_request_key` and its fixed statements, in the framework migration
//! `sql-0003-request-keys`. The query model has no `ON CONFLICT`, so the statements live here,
//! next to their table, as the queue's do (CLAUDE.md rule 7).
//!
//! A key is unique per `(tenant_id, principal, key)` (the primary key: exact, never per period).
//! The claim is the first statement of the write's transaction ([`claim`], item 0 of its first
//! wave): a new key, or an expired one, becomes the caller's; a live one is returned unchanged for
//! the caller to replay or refuse; one held by a transaction still running is waited for, bounded
//! by the `lock_timeout` the opening gives the claim (`55P03`), which the claim then sets back. The finish ([`finish`]) is the last statement before
//! `COMMIT`: it stores the answer on the row the claim took, and a claim that is not there (a bug)
//! fails the transaction in SQL with `zn_guard` (`ZNV01`, `ZN-S330`), so a key never commits
//! unfinished. A write that fails rolls its claim back with it: only committed outcomes are kept.
//!
//! Salt, fingerprint and claim are `bytea` of fixed lengths; they cross as hex text (`\x...` in,
//! `encode(.., 'hex')` out), so the value codecs stay text. Expired rows are deleted per tenant by
//! the framework sweep ([`sweep`]) in keyset batches through `(tenant_id, expires_at)`; an expired
//! row it has not reached yet is inert (the next claim takes it over).

use std::time::Duration;

use serde_json::Value as Json;

use crate::IdentError;
use crate::db::{Answer, Db, Fixed, Tx};
use crate::ddl::{
    AppRole, Check, Column, ColumnType, CreateTable, DdlOp, FrameworkMigration, Index, NamedCheck,
    PrimaryKey, TENANT_COLUMN, TableColumn,
};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{Statement, TenantId, Value};

/// The table.
pub const TABLE: &str = "zn_request_key";
/// The migration that creates it.
pub const MIGRATION: &str = "sql-0003-request-keys";
/// Most bytes of a key the table holds (the server's `ZN_IDEMPOTENCY_KEY_MAX` is at most this).
pub const KEY_BYTES_MAX: u32 = 255;
/// Bytes of a row's salt.
pub const SALT_BYTES: usize = 16;
/// Bytes of a fingerprint (SHA-256).
pub const FINGERPRINT_BYTES: usize = 32;
/// Bytes of a claim token.
pub const CLAIM_BYTES: usize = 16;

/// Which key: the caller's tenant and user, and the key it sent. Its `Debug` never shows the key
/// (a client may put meaning in it), only its length.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct KeyRef<'a> {
    pub tenant: TenantId,
    pub principal: i64,
    pub key: &'a str,
}

impl std::fmt::Debug for KeyRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyRef")
            .field("tenant", &self.tenant)
            .field("principal", &self.principal)
            .field("key_bytes", &self.key.len())
            .finish()
    }
}

/// A new claim: the random parts the caller drew and the fingerprint of its request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewClaim {
    pub salt: [u8; SALT_BYTES],
    pub fingerprint: [u8; FINGERPRINT_BYTES],
    pub claim: [u8; CLAIM_BYTES],
    /// How long the key lives (`ZN_IDEMPOTENCY_TTL_S`).
    pub ttl: Duration,
}

/// The row a claim returned, or a lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// The row is this request's claim (new, or an expired one taken over).
    pub ours: bool,
    pub salt: [u8; SALT_BYTES],
    pub fingerprint: [u8; FINGERPRINT_BYTES],
    /// The HTTP status of the stored answer; 0 while the claim is not finished.
    pub status: u16,
    pub answer: Json,
}

const CLAIM: &str = "WITH c AS (INSERT INTO \"zn_request_key\" AS k (\"tenant_id\", \"principal\", \"key\", \
     \"salt\", \"fingerprint\", \"claim\", \"status\", \"answer\", \"expires_at\") \
     VALUES ($1::int8, $2::int8, $3::text, $4::bytea, $5::bytea, $6::bytea, 0, '{}'::jsonb, \
     now() + make_interval(secs => $7::float8)) \
     ON CONFLICT (\"tenant_id\", \"principal\", \"key\") DO UPDATE SET \
     \"salt\" = CASE WHEN k.\"expires_at\" <= now() THEN EXCLUDED.\"salt\" ELSE k.\"salt\" END, \
     \"fingerprint\" = CASE WHEN k.\"expires_at\" <= now() THEN EXCLUDED.\"fingerprint\" \
     ELSE k.\"fingerprint\" END, \
     \"claim\" = CASE WHEN k.\"expires_at\" <= now() THEN EXCLUDED.\"claim\" ELSE k.\"claim\" END, \
     \"status\" = CASE WHEN k.\"expires_at\" <= now() THEN 0 ELSE k.\"status\" END, \
     \"answer\" = CASE WHEN k.\"expires_at\" <= now() THEN '{}'::jsonb ELSE k.\"answer\" END, \
     \"expires_at\" = CASE WHEN k.\"expires_at\" <= now() THEN EXCLUDED.\"expires_at\" \
     ELSE k.\"expires_at\" END \
     RETURNING k.\"claim\" = $6::bytea AS \"ours\", encode(k.\"salt\", 'hex') AS \"salt\", \
     encode(k.\"fingerprint\", 'hex') AS \"fingerprint\", k.\"status\", k.\"answer\") \
     SELECT c.\"ours\", c.\"salt\", c.\"fingerprint\", c.\"status\", c.\"answer\", \
     set_config('lock_timeout', (SELECT s.\"reset_val\" FROM pg_settings AS s \
     WHERE s.\"name\" = 'lock_timeout'), true) FROM c";

/// The claim's row is updated (its own transaction holds it since the claim, so nothing else can
/// have changed it); any other count than one raises `ZNV01` through `zn_guard`, so a `COMMIT` in
/// the same pipeline rolls back instead of keeping a key without its answer.
const FINISH: &str = "WITH u AS (UPDATE \"zn_request_key\" AS k SET \"status\" = $5::int8, \
     \"answer\" = $6::jsonb WHERE k.\"tenant_id\" = $1::int8 AND k.\"principal\" = $2::int8 \
     AND k.\"key\" = $3::text AND k.\"claim\" = $4::bytea RETURNING 1) \
     SELECT zn_guard(CASE WHEN count(*) = 1 THEN '{}'::int8[] ELSE ARRAY[count(*)] END, \
     'ZNV01', 0, 0) FROM u";

/// A live, finished key on a point reader, with the tenant set in the statement (as every
/// scoped read, docs/decisions.md 3).
const LOOKUP: &str = "SELECT \"zn$q\".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, \
     true) AS \"t\") AS \"zn$t\" CROSS JOIN LATERAL (SELECT encode(k.\"salt\", 'hex') AS \"salt\", \
     encode(k.\"fingerprint\", 'hex') AS \"fingerprint\", k.\"status\", k.\"answer\" \
     FROM \"zn_request_key\" AS k WHERE \"zn$t\".\"t\" IS NOT NULL AND k.\"tenant_id\" = $1::int8 \
     AND k.\"principal\" = $2::int8 AND k.\"key\" = $3::text AND k.\"expires_at\" > now() \
     AND k.\"status\" <> 0 OFFSET 0) AS \"zn$q\"";

/// One batch of the tenant's expired keys, oldest first, read once (a materialized CTE, as the
/// queue's lease) through `(tenant_id, expires_at)`; rows a claim is taking over right now are
/// skipped, never waited for.
const SWEEP: &str = "WITH d AS MATERIALIZED (SELECT x.\"principal\", x.\"key\" \
     FROM \"zn_request_key\" AS x WHERE x.\"tenant_id\" = $1::int8 AND x.\"expires_at\" <= now() \
     ORDER BY x.\"expires_at\" LIMIT $2::int8 FOR UPDATE SKIP LOCKED) \
     DELETE FROM \"zn_request_key\" AS r USING d WHERE r.\"tenant_id\" = $1::int8 \
     AND r.\"principal\" = d.\"principal\" AND r.\"key\" = d.\"key\"";

/// `\x` and the lowercase hex of `bytes`: the text form `bytea` input reads.
fn bytea(bytes: &[u8]) -> Value {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 + 2 * bytes.len());
    out.push_str("\\x");
    for b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    Value::Text(out)
}

/// The bytes of lowercase or uppercase hex `text`, exactly `N` of them.
fn unhex<const N: usize>(text: &str, what: &str) -> Result<[u8; N], DbError> {
    let bad = || DbError::Decode(format!("a request key's {what} is not {N} bytes of hex"));
    let digits = text.as_bytes();
    if digits.len() != 2 * N {
        return Err(bad());
    }
    let nibble = |c: u8| {
        char::from(c)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let mut out = [0_u8; N];
    let (pairs, _) = digits.as_chunks::<2>();
    for (slot, [a, b]) in out.iter_mut().zip(pairs) {
        let (Some(hi), Some(lo)) = (nibble(*a), nibble(*b)) else {
            return Err(bad());
        };
        *slot = hi << 4 | lo;
    }
    Ok(out)
}

fn key_params(key: &KeyRef<'_>) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int(key.tenant.0)),
        Some(Value::Int(key.principal)),
        Some(Value::Text(key.key.to_owned())),
    ]
}

/// The claim of `key` for `new`: item 0 of the write's first wave. Its answer is read back with
/// [`claimed`].
///
/// The claim's wait for a key in flight is bounded by the transaction's `lock_timeout`, which the
/// caller sets for it in the opening ([`crate::Opening::lock`], in the `BEGIN` text: no statement
/// more). Once its row is taken, the claim sets `lock_timeout` back to the session's own value
/// (the lane's, from `pg_settings.reset_val`) in the same statement, so the write after it waits
/// for its locks with the lane's bound, not the claim's.
#[must_use]
pub fn claim(key: &KeyRef<'_>, new: &NewClaim) -> Fixed {
    let mut params = key_params(key);
    params.extend([
        Some(bytea(&new.salt)),
        Some(bytea(&new.fingerprint)),
        Some(bytea(&new.claim)),
        Some(Value::Int(
            i64::try_from(new.ttl.as_secs()).unwrap_or(i64::MAX),
        )),
    ]);
    Fixed {
        tenant: key.tenant,
        statement: Statement {
            sql: CLAIM.to_owned(),
            params,
        },
        rows: true,
        what: "request key claim",
        audit: None,
    }
}

/// What a claim answered.
///
/// # Errors
/// `ZN-S322` when the answer is not the claim's one row.
pub fn claimed(answer: Option<&Answer>) -> Result<Stored, DbError> {
    let Some(Answer::Rows(rows)) = answer else {
        return Err(DbError::Decode(
            "a request key claim answered no rows".to_owned(),
        ));
    };
    match rows.as_slice() {
        // The last column is the `lock_timeout` the claim set back (see [`claim`]).
        [row] => match row.split_last() {
            Some((_, rest)) => stored(rest, true),
            None => Err(DbError::Decode(
                "a request key row has another shape".to_owned(),
            )),
        },
        _ => Err(DbError::Decode(format!(
            "a request key claim answered {} rows",
            rows.len()
        ))),
    }
}

/// A row: `ours` first when `with_ours`, then salt, fingerprint (hex), status and answer.
fn stored(row: &[Option<Value>], with_ours: bool) -> Result<Stored, DbError> {
    let shape = || DbError::Decode("a request key row has another shape".to_owned());
    let (ours, rest) = if with_ours {
        match row.split_first() {
            Some((Some(Value::Bool(b)), rest)) => (*b, rest),
            _ => return Err(shape()),
        }
    } else {
        (false, row)
    };
    let [
        Some(Value::Text(salt)),
        Some(Value::Text(fingerprint)),
        Some(Value::Int(status)),
        Some(Value::Json(answer)),
    ] = rest
    else {
        return Err(shape());
    };
    Ok(Stored {
        ours,
        salt: unhex(salt, "salt")?,
        fingerprint: unhex(fingerprint, "fingerprint")?,
        status: u16::try_from(*status).map_err(|_| shape())?,
        answer: answer.clone(),
    })
}

/// The finish of the claim `claim` of `key`: the last item before `COMMIT`, storing `status` and
/// `answer`. Any other count than one row fails the transaction with `ZN-S330` (`ZNV01`).
#[must_use]
pub fn finish(key: &KeyRef<'_>, claim: &[u8; CLAIM_BYTES], status: u16, answer: &Json) -> Fixed {
    let mut params = key_params(key);
    params.extend([
        Some(bytea(claim)),
        Some(Value::Int(status.into())),
        Some(Value::Json(answer.clone())),
    ]);
    Fixed {
        tenant: key.tenant,
        statement: Statement {
            sql: FINISH.to_owned(),
            params,
        },
        rows: true,
        what: "request key finish",
        audit: None,
    }
}

impl Db {
    /// The live, finished row of `key`, read on a point reader (a request refused before its
    /// claim replays a committed one through it).
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`; `ZN-S322` when the row has another shape.
    pub async fn request_key(&self, key: &KeyRef<'_>) -> Result<Option<Stored>, DbError> {
        let st = Statement {
            sql: LOOKUP.to_owned(),
            params: key_params(key),
        };
        let rows = self.run_read(&st).await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => stored(row, false).map(Some),
            _ => Err(DbError::Decode(
                "a request key lookup found more than one row".to_owned(),
            )),
        }
    }
}

/// Deletes at most `batch` of `tx`'s tenant's expired keys, oldest first; returns how many. The
/// server's sweep job runs it once per transaction and enqueues a follow-up while a batch comes back
/// full.
///
/// # Errors
/// `ZN-S321` and the transaction's other errors.
pub async fn sweep(tx: &Tx, batch: u32) -> Result<u64, DbError> {
    let st = Statement {
        sql: SWEEP.to_owned(),
        params: vec![
            Some(Value::Int(tx.tenant().0)),
            Some(Value::Int(batch.into())),
        ],
    };
    tx.count(tx.tenant(), Ok(st)).await
}

fn id(name: &str) -> Result<Ident, IdentError> {
    Ident::new(name)
}

/// `zn_request_key__<subject>__<kind>`, as `zn_engine::physical::object_name` names it.
fn object(subject: &str, kind: &str) -> Result<Ident, IdentError> {
    id(&format!("{TABLE}__{subject}__{kind}"))
}

fn column(name: &str, ty: ColumnType) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty,
        not_null: true,
        default: None,
    }))
}

fn octets(name: &str, min: u32, max: u32) -> Result<NamedCheck, IdentError> {
    Ok(NamedCheck {
        name: object(name, "ck")?,
        check: Check::Octets {
            column: id(name)?,
            min,
            max,
        },
    })
}

/// The table (FORCE RLS, the one tenant policy, DML to `app_role`) and its sweep index.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn table(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let fixed = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let table = CreateTable {
        table: id(TABLE)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint)?,
            column("principal", ColumnType::Bigint)?,
            column("key", ColumnType::Text)?,
            column("salt", ColumnType::Bytea)?,
            column("fingerprint", ColumnType::Bytea)?,
            column("claim", ColumnType::Bytea)?,
            column("status", ColumnType::Bigint)?,
            column("answer", ColumnType::Jsonb)?,
            column("expires_at", ColumnType::Timestamptz)?,
        ],
        primary_key: PrimaryKey {
            name: object("key", "pk")?,
            columns: vec![id(TENANT_COLUMN)?, id("principal")?, id("key")?],
        },
        checks: vec![
            octets("key", 1, KEY_BYTES_MAX)?,
            octets("salt", fixed(SALT_BYTES), fixed(SALT_BYTES))?,
            octets(
                "fingerprint",
                fixed(FINGERPRINT_BYTES),
                fixed(FINGERPRINT_BYTES),
            )?,
            octets("claim", fixed(CLAIM_BYTES), fixed(CLAIM_BYTES))?,
        ],
        app_role: app_role.clone(),
    };
    let expiry = Index {
        name: object("expires_at", "ix")?,
        table: id(TABLE)?,
        columns: vec![id(TENANT_COLUMN)?, id("expires_at")?],
        unique: false,
        desc_nulls_last: Vec::new(),
    };
    Ok(vec![DdlOp::CreateTable(table), DdlOp::CreateIndex(expiry)])
}

/// zn-sql's request key migration: `sql-0003-request-keys` (after `sql-0002-guard`,
/// [`crate::wave::framework_migrations`], whose `zn_guard` the finish calls).
///
/// # Errors
/// Never in practice (see [`table`]).
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, IdentError> {
    Ok(vec![FrameworkMigration {
        id: MIGRATION,
        ops: table(app_role)?,
    }])
}

#[cfg(test)]
mod tests;
