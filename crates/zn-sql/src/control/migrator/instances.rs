//! Whether another server instance is connected, for a start that migrates (`ZN_MIGRATE_ON_START=on`,
//! docs/decisions.md section 5 "Migrations run outside server startup"): such a start is for a single
//! machine and refuses to run DDL beside another serving instance.

use super::{Migrator, stmt};
use crate::db::run;
use crate::error::DbError;
use crate::query::Value;

/// The `application_name` every connection of a server's pools and control connection carries,
/// whatever its URL says, so an instance is seen whatever its role or mode. It names a framework
/// that reads the relaxed-column view (docs/decisions.md section 3 "A field made optional during a
/// rolling deploy"), so a run can tell such servers from older ones ([`OLDER_SERVER_APPLICATION`]).
pub const SERVER_APPLICATION: &str = "znova-server:relaxed";

/// The `application_name` of a server of a framework before the relaxed-column view.
pub const OLDER_SERVER_APPLICATION: &str = "znova-server";

/// The backends of this database named `$1` or `$2`, this one excluded.
const NAMED_BACKENDS: &str = "SELECT count(*) FROM pg_stat_activity \
     WHERE datname = current_database() AND application_name IN ($1::text, $2::text) \
     AND pid <> pg_backend_pid()";

impl Migrator {
    /// How many other connections to this database carry [`SERVER_APPLICATION`] or
    /// [`OLDER_SERVER_APPLICATION`]: the connections of other server instances. Call under
    /// [`Migrator::lock`], so two instances starting together cannot both see none.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when no count comes back.
    pub async fn servers_connected(&self) -> Result<i64, DbError> {
        self.named_backends(SERVER_APPLICATION, OLDER_SERVER_APPLICATION)
            .await
    }

    /// How many connections to this database carry [`OLDER_SERVER_APPLICATION`] (servers of a
    /// framework without the relaxed-column view, which a run that relaxes a column refuses,
    /// `ZN-M162`), and whether the backend that answered holds [`super::MIGRATION_LOCK`] ([`Seen`]).
    /// One statement. Call under [`Migrator::lock`].
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` for an answer of another shape.
    pub async fn older_servers_seen(&self) -> Result<Seen, DbError> {
        let sql = format!("SELECT {}", seen_columns(1, 2));
        let params = vec![
            Value::Text(OLDER_SERVER_APPLICATION.to_owned()),
            Value::Int(super::MIGRATION_LOCK),
        ];
        let rows = run(&self.client, &stmt(&sql, params)).await?;
        seen(rows.first().map_or(&[][..], Vec::as_slice))
    }

    /// The other backends of this database named `a` or `b`.
    async fn named_backends(&self, a: &str, b: &str) -> Result<i64, DbError> {
        let rows = run(
            &self.client,
            &stmt(
                NAMED_BACKENDS,
                vec![Value::Text(a.to_owned()), Value::Text(b.to_owned())],
            ),
        )
        .await?;
        match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Int(n))]) => Ok(*n),
            _ => Err(DbError::Decode(
                "the count of server connections has another shape".to_owned(),
            )),
        }
    }
}

// ── what a run that relaxes a column sees (docs/decisions.md section 3 "A field made optional
// during a rolling deploy") ──

/// What a run that relaxes a column sees on its connection: the older servers connected, and
/// whether the answer came from the session that holds the run's lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// Other connections to this database named [`OLDER_SERVER_APPLICATION`].
    pub older: i64,
    /// Whether the backend that answered holds [`super::MIGRATION_LOCK`]. A run holds it for its
    /// whole length on its one connection, so `false` means the statement landed on another
    /// backend (a pooler in transaction or statement mode), where the lock keeps no second run
    /// out. `true` proves only that this backend holds it, not that no pooler is in between.
    pub own_session: bool,
}

/// The two columns of a [`Seen`], the older servers' name bound at `$name` and the lock key at
/// `$lock` ([`holds_lock`]).
pub(super) fn seen_columns(name: u8, lock: u8) -> String {
    format!(
        "(SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
         AND application_name = ${name}::text AND pid <> pg_backend_pid()), {}",
        holds_lock(lock)
    )
}

/// The [`Seen`] of the two cells [`seen_columns`] reads.
pub(super) fn seen(cells: &[Option<Value>]) -> Result<Seen, DbError> {
    match cells {
        [Some(Value::Int(older)), Some(Value::Bool(own_session))] => Ok(Seen {
            older: *older,
            own_session: *own_session,
        }),
        _ => Err(DbError::Decode(
            "the servers seen have another shape".to_owned(),
        )),
    }
}

/// Whether the backend that runs the statement holds the session advisory lock bound at `$lock`, as
/// one boolean column. An `int8` advisory key sits in `pg_locks` as `classid` (its high half) and
/// `objid` (its low half) with `objsubid` 1; [`super::MIGRATION_LOCK`] is positive, so both read
/// back as they were. A tripwire for the run's lock, never a proof that no pooler is in between: a
/// pooler that hands the run the backend it had before, which still holds the lock, passes it.
pub(super) fn holds_lock(lock: u8) -> String {
    format!(
        "EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND granted \
         AND pid = pg_backend_pid() AND objsubid = 1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
         AND ((classid::int8 << 32) | objid::int8) = ${lock}::int8)"
    )
}
