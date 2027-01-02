//! The audit log (docs/decisions.md 7.7 slice 2): one hash-chained log per tenant, on monthly
//! partitions, that only the writer definer `zn_audit_append` adds to.
//!
//! - [`TABLE`] declares `zn_audit (tenant_id, at, seq, kind, actor, via, subject, body, prev_hash,
//!   hash)`, keyed `(tenant_id, at, seq)` and partitioned by month on `at` ([`crate::partition`]);
//!   `zn_audit_head (tenant_id, seq, hash, last_at)` holds one row per tenant, the end of its chain.
//! - [`framework_migrations`] is `sql-0008-audit-log`: the hash function, both tables (the
//!   application role reads them and writes neither), the audit role's exact rights, the writer
//!   and the start ([`crate::ddl::DataStep::AuditStart`]): every tenant's released holds copied into
//!   its chain and its head made, in the same transaction, so no record can come before them; then
//!   `sql-0009-audit-drop-owner`, the writer's body that refuses an `audit.drop` record from any
//!   session but the database owner's.
//! - [`Body`] is a record as the caller states it; its bytes are the canonical JSON that is hashed.
//!   [`append`] is the one statement an action sends, pipelined last in its own wave.
//! - [`verify`] walks a tenant's chain in one snapshot and reports the first break; [`Anchor`] is a
//!   tenant's head as `zn maintain` ships it off the host, which a verification checks the chain
//!   still passes through.
//!
//! The hash is one function, `zn_audit_hash`: `sha256('zn-audit/1' || int8send(tenant_id) ||
//! int8send(seq) || int8send(at in microseconds since the Unix epoch) || int4send(octet_length(body))
//! || body || prev_hash)`, every piece of fixed or stated length, so no session setting changes it and
//! no two inputs collide. The append, the start and verification all call it; nothing hashes in
//! Rust.

mod body;
mod verify;
// Appended: the read model (docs/decisions.md 7.7 "Reading").
mod read;

#[cfg(test)]
mod tests;

use std::fmt;

pub use body::Body;
pub use body::{
    BodyLimit, GivenNumbers, HOLD_RELEASE_NAME_MAX, HOLD_RELEASE_TEXT_MAX, KINDS, Kind,
    MODEL_CHARS_MAX, MODULE_VERSION_MAX, ROLE_IDS_MAX, ROLES_BODY_MAX, RolesChange,
    SUBJECT_CHARS_MAX, VIA_CHARS_MAX, Via, append, appended, body_error,
};
pub use read::{After, Filter, MAX_MICROS, MIN_MICROS, Page, Record};
// Appended: the page statement, for the plan tests (#594).
pub use read::page_statement;
// Appended: how a requeue chose its jobs (#660).
pub use body::RequeuedBy;
pub use verify::{
    ANCHOR_LINE_MAX, Anchor, AnchorCheck, Break, Broken, Head, Verified, VerifyPage,
    VerifyStatement, verify,
};
pub(crate) use verify::{lower_hex, unhex32};

use crate::ddl::{
    AppRole, Check, Column, ColumnType, CreateTable, DataStep, DdlOp, DefaultExpr,
    FrameworkMigration, Function, FunctionBody, FunctionSpec, Language, NamedCheck, PrimaryKey,
    Returns, Security, SqlType, TableColumn, TableRight, Volatility,
};
use crate::error::DbError;
use crate::ident::Ident;
use crate::partition::{Keep, Month, PartitionError, Table, TableIndex};

/// The log.
pub const LOG_TABLE: &str = "zn_audit";
/// One row per tenant: the end of its chain.
pub const HEAD_TABLE: &str = "zn_audit_head";
/// The one hash function.
pub const HASH_FUNCTION: &str = "zn_audit_hash";
/// The writer definer, the only way a record is added ([`crate::ddl::WRITERS`]).
pub const APPEND_FUNCTION: &str = "zn_audit_append";
/// The framework migration that creates the log (reserved by W0 in [`crate::ddl::WRITERS`]).
pub const MIGRATION: &str = crate::ddl::AUDIT_LOG_MIGRATION;
/// The framework migration that replaces the writer's body so only the database owner (or a
/// superuser) writes an `audit.drop` record: same signature, R0, nothing to backfill or contract.
pub const DROP_OWNER_MIGRATION: &str = "sql-0009-audit-drop-owner";
/// A SHA-256 digest.
pub const HASH_BYTES: u32 = 32;
/// The largest body the table takes (the table's check): the top of `ZN_AUDIT_BODY_BYTES`. A body
/// above the setting is refused before it is sent ([`BodyLimit`]).
pub const BODY_CEILING: u32 = 1_048_576;
/// The longest `kind` (a framework name such as `tenant.hold_release`).
pub const KIND_CHARS_MAX: u32 = 64;

/// The audit log's indexes besides its key, one per filter of the read model (docs/decisions.md 7.7
/// "Reading"), each ending in `(at, seq)` so a keyset page needs no sort.
pub const INDEXES: &[TableIndex] = &[
    TableIndex {
        name: "zn_audit__kind__ix",
        columns: &["tenant_id", "kind", "at", "seq"],
        unique: false,
    },
    TableIndex {
        name: "zn_audit__actor__ix",
        columns: &["tenant_id", "actor", "at", "seq"],
        unique: false,
    },
    TableIndex {
        name: "zn_audit__subject__ix",
        columns: &["tenant_id", "subject", "at", "seq"],
        unique: false,
    },
];

/// `ZN_AUDIT_KEEP_MONTHS`: 84 months by default (a common bookkeeping period), 1 to 1,200. `zn
/// maintain` drops the partitions wholly older.
pub const KEEP: Keep = Keep {
    var: "ZN_AUDIT_KEEP_MONTHS",
    default: 84,
    min: 1,
    max: 1_200,
};

/// The audit log as a partitioned framework table ([`crate::partition::TABLES`]).
pub const TABLE: Table = Table {
    name: LOG_TABLE,
    key: "at",
    primary_key: "zn_audit__pk",
    key_columns: &["tenant_id", "at", "seq"],
    indexes: INDEXES,
    keep: Some(KEEP),
};

/// What went wrong with the audit log. Messages carry codes, sequence numbers, times and names,
/// never a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditError {
    /// `ZN-A560`: `ZN_AUDIT_BODY_BYTES` is not a whole number from 1,024 to 1,048,576.
    BodyLimit { given: String },
    /// `ZN-A561`: the tenant has no audit head, so the action is refused (no action commits without
    /// its record).
    MissingHead,
    /// `ZN-A562`: a body that is no record: a field too long, a NUL, or a shape the append refuses.
    Body(String),
    /// `ZN-A563`: the body is larger than `ZN_AUDIT_BODY_BYTES`; the action is refused and rolled
    /// back, never truncated.
    TooLarge { bytes: usize, limit: u32 },
    /// `ZN-A564`: no partition holds the record's time: the clock went past the months made ahead.
    NoPartition,
    /// `ZN-A565`: the append failed in the database.
    Append(DbError),
    /// `ZN-A566`: `ZN_AUDIT_VERIFY_PAGE` is not a whole number from 100 to 100,000.
    VerifyPage { given: String },
    /// `ZN-A567`: `ZN_AUDIT_VERIFY_STATEMENT_MS` is not a whole number from 1,000 to 3,600,000.
    VerifyStatement { given: String },
    /// `ZN-A575`: an anchor line is not one `zn maintain` writes.
    AnchorLine(String),
    /// `ZN-A576`: a verification could not read the chain.
    Read(DbError),
    /// `ZN-A577`: the audit log's declaration cannot be built (a framework bug).
    Declaration(String),
}

impl AuditError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::BodyLimit { .. } => "ZN-A560",
            Self::MissingHead => "ZN-A561",
            Self::Body(_) => "ZN-A562",
            Self::TooLarge { .. } => "ZN-A563",
            Self::NoPartition => "ZN-A564",
            Self::Append(_) => "ZN-A565",
            Self::VerifyPage { .. } => "ZN-A566",
            Self::VerifyStatement { .. } => "ZN-A567",
            Self::AnchorLine(_) => "ZN-A575",
            Self::Read(_) => "ZN-A576",
            Self::Declaration(_) => "ZN-A577",
        }
    }
}

impl fmt::Display for AuditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.code())?;
        match self {
            Self::BodyLimit { given } => write!(
                f,
                "{} must be a whole number of bytes from {} to {}, not {given:?}",
                BodyLimit::VAR,
                BodyLimit::MIN,
                BodyLimit::MAX
            ),
            Self::MissingHead => f.write_str(
                "the tenant has no audit head, so the action is refused (no action commits \
                 without its record); run zn migrate, whose install run makes every tenant's head",
            ),
            Self::Body(why) => write!(f, "the audit record is refused: {why}"),
            Self::TooLarge { bytes, limit } => write!(
                f,
                "the audit record is {bytes} bytes, above {} ({limit}); the action is refused \
                 and rolled back",
                BodyLimit::VAR
            ),
            Self::NoPartition => f.write_str(
                "no partition of the audit log holds the record's time: the database clock is \
                 past the months made ahead; run zn maintain, then the action again",
            ),
            Self::Append(e) => write!(f, "the audit record could not be written: {e}"),
            Self::VerifyPage { given } => write!(
                f,
                "{} must be a whole number of rows from {} to {}, not {given:?}",
                VerifyPage::VAR,
                VerifyPage::MIN,
                VerifyPage::MAX
            ),
            Self::VerifyStatement { given } => write!(
                f,
                "{} must be a whole number of milliseconds from {} to {}, not {given:?}",
                VerifyStatement::VAR,
                VerifyStatement::MIN_MS,
                VerifyStatement::MAX_MS
            ),
            Self::AnchorLine(why) => write!(f, "the anchor is not one zn maintain writes: {why}"),
            Self::Read(e) => write!(f, "the audit log could not be read: {e}"),
            Self::Declaration(why) => write!(f, "the audit log is declared wrongly: {why}"),
        }
    }
}

impl std::error::Error for AuditError {}

impl From<PartitionError> for AuditError {
    fn from(e: PartitionError) -> Self {
        Self::Declaration(e.to_string())
    }
}

impl From<crate::ident::IdentError> for AuditError {
    fn from(e: crate::ident::IdentError) -> Self {
        Self::Declaration(e.to_string())
    }
}

impl From<crate::ddl::FunctionError> for AuditError {
    fn from(e: crate::ddl::FunctionError) -> Self {
        Self::Declaration(e.to_string())
    }
}

/// The body of `zn_audit_hash(tenant_id, seq, at, body, prev_hash)`, a standard body bound when it
/// is created, so it reads nothing a caller could change. The microseconds come from `extract`,
/// which is exact (`numeric`) and the same under every time zone and date style.
const HASH_BODY: &str = "SELECT pg_catalog.sha256(pg_catalog.convert_to('zn-audit/1', 'UTF8') \
     || pg_catalog.int8send(p_tenant) || pg_catalog.int8send(p_seq) \
     || pg_catalog.int8send((EXTRACT(EPOCH FROM p_at) * 1000000)::int8) \
     || pg_catalog.int4send(pg_catalog.octet_length(p_body)) || p_body || p_prev);";

/// The body of the writer `zn_audit_append(body)` (docs/decisions.md 7.7 "One way in"). It runs as
/// the audit role with the fixed search path, so it finds its own schema (where the migration made
/// it and the tables) from its own oid and names every relation with it. It reads the tenant from
/// `zn.tenant_id` (row-level security scopes both tables to it as well), refuses a body that is not
/// printable ASCII JSON with a string `kind` and `via`, an integer or null `actor` and a string or
/// null `subject` (`ZA562`), locks the tenant's head (`ZA561` when missing), then sets `seq`, `at`
/// (never before the head's time) and the hash itself and moves the head: the caller chooses none
/// of them. `position(x IN y)` is grammar that Postgres itself maps to `pg_catalog.position`, so it
/// stays unqualified (the qualified name does not parse with `IN`), as does `GREATEST`, which is
/// grammar too.
macro_rules! append_body {
    ($between:literal) => {
        concat!(
            r"DECLARE
  routine oid;
  schema_name text;
  tenant int8 := NULLIF(pg_catalog.current_setting('zn.tenant_id', true), '')::int8;
  doc jsonb;
  head_seq int8;
  head_hash bytea;
  head_at timestamptz;
  rec_at timestamptz;
  rec_hash bytea;
BEGIN
  IF position(pg_catalog.decode('00', 'hex') IN body) > 0
     OR pg_catalog.convert_from(body, 'LATIN1') ~ '[^ -~]'
     OR NOT pg_catalog.pg_input_is_valid(pg_catalog.convert_from(body, 'LATIN1'), 'jsonb') THEN
    RAISE EXCEPTION 'an audit body is printable ASCII JSON' USING ERRCODE = 'ZA562';
  END IF;
  doc := pg_catalog.convert_from(body, 'LATIN1')::jsonb;
  IF pg_catalog.jsonb_typeof(doc) IS DISTINCT FROM 'object'
     OR pg_catalog.jsonb_typeof(doc -> 'kind') IS DISTINCT FROM 'string'
     OR (doc ->> 'kind') !~ '^[a-z][a-z_]*([.][a-z][a-z_]*)+$'
     OR pg_catalog.length(doc ->> 'kind') > 64
     OR pg_catalog.jsonb_typeof(doc -> 'via') IS DISTINCT FROM 'string'
     OR pg_catalog.length(doc ->> 'via') NOT BETWEEN 1 AND 2048
     OR NOT (doc ? 'actor') OR NOT (doc ? 'subject')
     OR pg_catalog.jsonb_typeof(doc -> 'actor') NOT IN ('null', 'number')
     OR (pg_catalog.jsonb_typeof(doc -> 'actor') = 'number'
         AND (doc ->> 'actor') !~ '^[1-9][0-9]{0,17}$')
     OR pg_catalog.jsonb_typeof(doc -> 'subject') NOT IN ('string', 'null')
     OR pg_catalog.length(doc ->> 'subject') > 256 THEN
    RAISE EXCEPTION 'an audit body states a kind, an actor, a via and a subject'
      USING ERRCODE = 'ZA562';
  END IF;
",
            $between,
            r"  GET DIAGNOSTICS routine = PG_ROUTINE_OID;
  SELECT n.nspname INTO schema_name FROM pg_catalog.pg_proc AS p
    JOIN pg_catalog.pg_namespace AS n ON n.oid = p.pronamespace WHERE p.oid = routine;
  EXECUTE pg_catalog.format('SELECT seq, hash, last_at FROM %I.zn_audit_head '
    'WHERE tenant_id = $1 FOR UPDATE', schema_name)
    INTO head_seq, head_hash, head_at USING tenant;
  IF head_seq IS NULL THEN
    RAISE EXCEPTION 'the tenant has no audit head' USING ERRCODE = 'ZA561';
  END IF;
  rec_at := GREATEST(pg_catalog.clock_timestamp(), head_at);
  head_seq := head_seq + 1;
  EXECUTE pg_catalog.format('SELECT %I.zn_audit_hash($1, $2, $3, $4, $5)', schema_name)
    INTO rec_hash USING tenant, head_seq, rec_at, body, head_hash;
  EXECUTE pg_catalog.format('INSERT INTO %I.zn_audit (tenant_id, at, seq, kind, actor, via, '
    'subject, body, prev_hash, hash) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)',
    schema_name)
    USING tenant, rec_at, head_seq, doc ->> 'kind', (doc ->> 'actor')::int8, doc ->> 'via',
      doc ->> 'subject', body, head_hash, rec_hash;
  EXECUTE pg_catalog.format('UPDATE %I.zn_audit_head SET seq = $2, hash = $3, last_at = $4 '
    'WHERE tenant_id = $1', schema_name)
    USING tenant, head_seq, rec_hash, rec_at;
  RETURN head_seq;
END"
        )
    };
}

/// The writer's body as `sql-0008-audit-log` made it: frozen, so that migration renders the same
/// text it always did ([`append_body`] holds the shared text).
const APPEND_BODY: &str = append_body!("");

/// The writer's body since `sql-0009-audit-drop-owner` ([`DROP_OWNER_MIGRATION`]): as
/// [`APPEND_BODY`], and an `audit.drop` record is refused (`ZA562`) unless the session logged in as
/// the database owner or a superuser, the roles `zn maintain`'s retention runs as. The application
/// role may append every other kind; a drop record states which records left the chain, so only the
/// role that drops partitions may write one (docs/decisions.md 7.7 "Drop records").
const APPEND_BODY_OWNER_DROP: &str = append_body!(
    r"  IF doc ->> 'kind' = 'audit.drop' AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles AS r
       WHERE r.rolname = SESSION_USER AND (r.rolsuper OR r.oid = (SELECT d.datdba
         FROM pg_catalog.pg_database AS d WHERE d.datname = pg_catalog.current_database()))) THEN
    RAISE EXCEPTION 'only the database owner writes an audit.drop record' USING ERRCODE = 'ZA562';
  END IF;
"
);

/// The start (`DataStep::AuditStart`): for every tenant, under its row-level security, its released
/// holds copied into its chain in release order, then its head made. A copied record's time is the
/// copy's (the partitions of other months are made later by the install run, and a migration makes
/// none by hand); the release's own time stays in the body (`released_at`), as do the hold's code
/// and time, the reason and the database role. Its body is canonical in the same way a new
/// release's is ([`Body::hold_release`]: sorted keys, no white space, every character past ASCII and
/// DEL escaped), so verification reads both alike, but its detail differs from what a release
/// writes now: it adds `released_at`, and `held_at` is the row's time written by `to_char` in UTC
/// (`YYYY-MM-DDTHH:MM:SS.ffffffZ`) rather than the text the release took. Without the hold release table (a database the install migrations never ran on) only
/// the heads are made; without the tenant table (a test database of one crate) nothing is, and the
/// install run makes each tenant's head ([`crate::control::Migrator::audit_heads`]).
pub(crate) const START: &str = r#"DO $zn$
DECLARE
  t int8;
  r record;
  n int8;
  prev bytea;
  rec_hash bytea;
  rec_at timestamptz;
  doc text;
  esc text;
  c text;
  cp int4;
  zero CONSTANT bytea := pg_catalog.decode(pg_catalog.repeat('00', 32), 'hex');
  epoch CONSTANT timestamptz := '1970-01-01 00:00:00+00';
  released boolean := pg_catalog.to_regclass('zn_tenant_hold_release') IS NOT NULL;
BEGIN
  IF pg_catalog.to_regclass('zn_tenant') IS NULL THEN
    RETURN;
  END IF;
  FOR t IN SELECT id FROM zn_tenant ORDER BY id LOOP
    PERFORM pg_catalog.set_config('zn.tenant_id', t::text, true);
    n := 0;
    prev := zero;
    rec_at := pg_catalog.clock_timestamp();
    IF released THEN
      FOR r IN EXECUTE 'SELECT code, held_at, reason, released_by, released_as, released_at '
          'FROM zn_tenant_hold_release WHERE tenant_id = $1 ORDER BY released_at, id' USING t LOOP
        n := n + 1;
        doc := '{"actor":null,"detail":{"code":' || pg_catalog.to_json(r.code)::text
          || ',"held_at":' || pg_catalog.to_json(pg_catalog.to_char(r.held_at AT TIME ZONE 'UTC',
               'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))::text
          || ',"reason":' || pg_catalog.to_json(r.reason)::text
          || ',"released_as":' || pg_catalog.to_json(r.released_as)::text
          || ',"released_at":' || pg_catalog.to_json(pg_catalog.to_char(r.released_at AT TIME ZONE
               'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))::text
          || '},"kind":"tenant.hold_release","subject":"tenant","via":'
          || pg_catalog.to_json('cli:' || r.released_by)::text || '}';
        esc := '';
        FOR i IN 1 .. pg_catalog.length(doc) LOOP
          c := pg_catalog.substr(doc, i, 1);
          cp := pg_catalog.ascii(c);
          -- DEL (127) is escaped too: the writer takes printable ASCII only.
          IF cp < 127 THEN
            esc := esc || c;
          ELSIF cp < 65536 THEN
            esc := esc || pg_catalog.chr(92) || 'u' || pg_catalog.lpad(pg_catalog.to_hex(cp), 4, '0');
          ELSE
            cp := cp - 65536;
            esc := esc || pg_catalog.chr(92) || 'u' || pg_catalog.to_hex(55296 + (cp >> 10))
              || pg_catalog.chr(92) || 'u' || pg_catalog.to_hex(56320 + (cp & 1023));
          END IF;
        END LOOP;
        rec_hash := zn_audit_hash(t, n, rec_at, pg_catalog.convert_to(esc, 'UTF8'), prev);
        INSERT INTO zn_audit (tenant_id, at, seq, kind, actor, via, subject, body, prev_hash, hash)
          VALUES (t, rec_at, n, 'tenant.hold_release', NULL, 'cli:' || r.released_by, 'tenant',
            pg_catalog.convert_to(esc, 'UTF8'), prev, rec_hash);
        prev := rec_hash;
      END LOOP;
    END IF;
    INSERT INTO zn_audit_head (tenant_id, seq, hash, last_at)
      VALUES (t, n, prev, CASE WHEN n = 0 THEN epoch ELSE rec_at END)
      ON CONFLICT (tenant_id) DO NOTHING;
  END LOOP;
  PERFORM pg_catalog.set_config('zn.tenant_id', '', true);
END
$zn$"#;

fn ident(name: &str) -> Result<Ident, AuditError> {
    Ok(Ident::new(name)?)
}

fn column(name: &str, ty: ColumnType, not_null: bool) -> Result<TableColumn, AuditError> {
    Ok(TableColumn::Plain(Column {
        name: ident(name)?,
        ty,
        not_null,
        default: None,
    }))
}

fn check(
    table: &str,
    column: &str,
    check: impl FnOnce(Ident) -> Check,
) -> Result<NamedCheck, AuditError> {
    Ok(NamedCheck {
        name: ident(&format!("{table}__{column}__ck"))?,
        check: check(ident(column)?),
    })
}

/// The log's columns and checks: both hashes 32 bytes, a body of 2 bytes (`{}`) up to
/// [`BODY_CEILING`], `seq` from 1, `kind`, `via` and `subject` bounded like the append bounds them.
fn log_shape() -> Result<(Vec<TableColumn>, Vec<NamedCheck>), AuditError> {
    let t = LOG_TABLE;
    let columns = vec![
        column("tenant_id", ColumnType::Bigint, true)?,
        column("at", ColumnType::Timestamptz, true)?,
        column("seq", ColumnType::Bigint, true)?,
        column("kind", ColumnType::Text, true)?,
        column("actor", ColumnType::Bigint, false)?,
        column("via", ColumnType::Text, true)?,
        column("subject", ColumnType::Text, false)?,
        column("body", ColumnType::Bytea, true)?,
        column("prev_hash", ColumnType::Bytea, true)?,
        column("hash", ColumnType::Bytea, true)?,
    ];
    let checks = vec![
        check(t, "seq", |c| Check::AtLeast { column: c, min: 1 })?,
        check(t, "kind", |c| Check::MaxChars {
            column: c,
            max: KIND_CHARS_MAX,
        })?,
        check(t, "via", |c| Check::MaxChars {
            column: c,
            max: VIA_CHARS_MAX,
        })?,
        check(t, "subject", |c| Check::MaxChars {
            column: c,
            max: SUBJECT_CHARS_MAX,
        })?,
        check(t, "body", |c| Check::Octets {
            column: c,
            min: 2,
            max: BODY_CEILING,
        })?,
        check(t, "prev_hash", |c| Check::Octets {
            column: c,
            min: HASH_BYTES,
            max: HASH_BYTES,
        })?,
        check(t, "hash", |c| Check::Octets {
            column: c,
            min: HASH_BYTES,
            max: HASH_BYTES,
        })?,
    ];
    Ok((columns, checks))
}

/// `zn_audit_head`, granted like every tenant table (the migration then takes all but `SELECT` back
/// from the application role).
fn head_table(app_role: &AppRole) -> Result<DdlOp, AuditError> {
    let t = HEAD_TABLE;
    Ok(DdlOp::CreateTable(CreateTable {
        table: ident(t)?,
        columns: vec![
            column("tenant_id", ColumnType::Bigint, true)?,
            column("seq", ColumnType::Bigint, true)?,
            column("hash", ColumnType::Bytea, true)?,
            TableColumn::Plain(Column {
                name: ident("last_at")?,
                ty: ColumnType::Timestamptz,
                not_null: true,
                default: Some(DefaultExpr::Now),
            }),
        ],
        primary_key: PrimaryKey {
            name: ident("zn_audit_head__pk")?,
            columns: vec![ident("tenant_id")?],
        },
        checks: vec![
            check(t, "seq", |c| Check::AtLeast { column: c, min: 0 })?,
            check(t, "hash", |c| Check::Octets {
                column: c,
                min: HASH_BYTES,
                max: HASH_BYTES,
            })?,
        ],
        app_role: app_role.clone(),
    }))
}

/// `zn_audit_hash`: an `IMMUTABLE` invoker every role may execute (it computes from its arguments
/// alone): the writer calls it as the audit role, verification as the application role and the
/// start as the owner.
fn hash_function() -> Result<Function, AuditError> {
    let arg = |name: &str, ty| -> Result<(Ident, SqlType), AuditError> { Ok((ident(name)?, ty)) };
    Ok(Function::new(FunctionSpec {
        name: ident(HASH_FUNCTION)?,
        args: vec![
            arg("p_tenant", SqlType::Int8)?,
            arg("p_seq", SqlType::Int8)?,
            arg("p_at", SqlType::Timestamptz)?,
            arg("p_body", SqlType::Bytea)?,
            arg("p_prev", SqlType::Bytea)?,
        ],
        returns: Returns::Scalar(SqlType::Bytea),
        body: FunctionBody::Fixed(HASH_BODY),
        language: Language::SqlAtomic,
        volatility: Volatility::Immutable,
        security: Security::Invoker,
        execute: vec![],
        public: true,
        parallel_safe: false,
        strict: false,
    })?)
}

/// `zn_audit_append(body bytea) RETURNS int8`, owned by the audit role, executable by the
/// application role (its [`crate::ddl::WRITERS`] entry).
fn append_function(
    app_role: &AppRole,
    audit_role: &AppRole,
    body: &'static str,
) -> Result<Function, AuditError> {
    Ok(Function::writer(FunctionSpec {
        name: ident(APPEND_FUNCTION)?,
        args: vec![(ident("body")?, SqlType::Bytea)],
        returns: Returns::Scalar(SqlType::Int8),
        body: FunctionBody::Fixed(body),
        language: Language::Plpgsql,
        volatility: Volatility::Volatile,
        security: Security::Writer {
            owner: audit_role.clone(),
        },
        execute: vec![app_role.clone()],
        public: false,
        parallel_safe: false,
        strict: false,
    })?)
}

/// `sql-0008-audit-log`, made when the lists are built for the month `now` (the server builds them
/// right before it applies them): the hash function; the log, partitioned, with the partitions of
/// the month before `now` to the month after (the start's records and the first appends go there
/// even across a month's end or a clock slightly apart; the install run makes the months ahead
/// right after); the heads; the application role's rights cut to `SELECT` on both; the audit role's
/// exact rights; the writer; and the start. One transaction: the writer and every tenant's head
/// appear together, after the copied records. Then `sql-0009-audit-drop-owner`, the writer again
/// with the body that keeps `audit.drop` to the owner ([`DROP_OWNER_MIGRATION`]).
///
/// # Errors
/// `ZN-A577` when a name or the declaration is wrong (a framework bug).
pub fn framework_migrations(
    app_role: &AppRole,
    audit_role: &AppRole,
    now: Month,
) -> Result<Vec<FrameworkMigration>, AuditError> {
    let (columns, checks) = log_shape()?;
    let log = ident(LOG_TABLE)?;
    let head = ident(HEAD_TABLE)?;
    let mut ops = vec![
        DdlOp::Function(hash_function()?),
        TABLE.create(columns, checks, app_role)?,
    ];
    for month in [now.minus(1), now, now.plus(1)] {
        ops.push(TABLE.partition(month, app_role)?);
    }
    ops.extend([
        DdlOp::ReadOnly {
            table: log.clone(),
            app_role: app_role.clone(),
        },
        head_table(app_role)?,
        DdlOp::ReadOnly {
            table: head.clone(),
            app_role: app_role.clone(),
        },
        DdlOp::Grant {
            table: log,
            role: audit_role.clone(),
            rights: vec![TableRight::Insert],
        },
        DdlOp::Grant {
            table: head,
            role: audit_role.clone(),
            rights: vec![TableRight::Select, TableRight::Update],
        },
        DdlOp::Function(append_function(app_role, audit_role, APPEND_BODY)?),
        DdlOp::Data(DataStep::AuditStart),
    ]);
    Ok(vec![
        FrameworkMigration { id: MIGRATION, ops },
        FrameworkMigration {
            id: DROP_OWNER_MIGRATION,
            ops: vec![DdlOp::Function(append_function(
                app_role,
                audit_role,
                APPEND_BODY_OWNER_DROP,
            )?)],
        },
    ])
}
