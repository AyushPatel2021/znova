//! The only crate that produces SQL text or talks to Postgres.
//!
//! Input is the typed query model in [`query`]; [`render`] turns it into a [`query::Statement`] with
//! bound parameters, and [`Db`] runs it with the tenant set for row-level security. `admin` (feature `admin`) is the
//! owner-side connection for creating databases and running setup scripts (tests). [`control`] is the
//! connection to the framework control tables (tenants, hosts, the migration ledger). [`across`] holds
//! the cross-tenant listings that return only tenant ids and counts. No other crate may format SQL or
//! hold a Postgres client.

#[cfg(feature = "admin")]
pub mod admin;
pub mod control;
pub mod db;
pub mod ddl;
mod decode;
mod error;
pub mod ident;
pub mod meter;
pub mod param;
pub mod query;
pub mod queue;
pub mod render;
mod tls;

// Appended at the end of the list; the blank line keeps rustfmt from sorting it in.
mod budget;
pub mod keyset;

pub mod across;
pub mod wave;

pub mod collisions;
pub mod request_key;

pub mod principal;

// Appended: stored secrets' tables and statements (docs/decisions.md 7.6).
pub mod secret;

pub use db::{
    CommitWatch, Db, DbConfig, Lane, LaneStat, LaneStats, Limits, Opening, PoolRole, Row, Tx, TxId,
    Waits, block_on,
};
pub use error::{
    DEADLOCK_DETECTED, DbError, LOCK_NOT_AVAILABLE, QUERY_CANCELED, RenderError,
    SERIALIZATION_FAILURE, TlsError,
};
pub use ident::{Ident, IdentError};
pub use keyset::keyset;
pub use render::{TENANT_POLICY_EXPR, TENANT_SETTING};

// Appended: waves (C4a).
pub use db::{
    Answer, Answers, End, Fixed, Item, MAX_WAVE_ITEMS, Outcome, Wave, WaveError, WaveStats,
};

// Appended: reads under one byte budget (RT-5).
pub use db::ReadBudget;

// Appended: the audit records committed, by kind (docs/decisions.md 7.7 "Metrics").
pub use db::AuditWriteStats;

// Appended: time partitions (docs/decisions.md 7.7).
pub mod partition;

// Appended: the append-only tables and the start's check of their rights (docs/decisions.md 7.1).
pub mod append_only;

// Appended: the filestore's tables (docs/decisions.md 7.8).
pub mod files;
// Appended: the audit role's start check (docs/decisions.md 7.7 "Writer definers").
pub mod audit_role;
// Appended: the audit log (docs/decisions.md 7.7 slice 2).
pub mod audit;
// Appended: gapless numbering (docs/decisions.md 7.17).
pub mod sequence;
// Appended: fixed text for a task that did not finish (CLAUDE.md rule 11).
pub mod task;
// Appended: deletes too big for one request, their tables and checks (docs/decisions.md 2.2).
pub mod cascade;
// Appended: money checked and cut to its currency's decimals in SQL (docs/decisions.md 7.20).
pub mod money;
// Appended: bulk inserts of one page, one statement at any size (docs/decisions.md 7.26 part 6).
pub mod bulk;
// Appended: framework ids generated always (docs/decisions.md 7.1 "Record ids are the framework's").
pub mod ids;
// Appended: the keys that sort numbers, so an index serves them under row-level security (docs/decisions.md 5).
pub mod num_key;
