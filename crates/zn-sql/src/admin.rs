//! The owner-side connection: databases, setup scripts, grants and advisory locks.
//!
//! Used by test setup (`zn-testkit`) and, later, the migration runner; compiled only with the `admin`
//! feature, which nothing on a request path enables. It connects as a privileged role and never
//! serves a request. Owning a table does not bypass row-level security when the table has `FORCE ROW
//! LEVEL SECURITY`; only a superuser or a `BYPASSRLS` role does (the development `znova` role is a
//! superuser). Every statement it builds is built here; names are [`Ident`]s and values are bound
//! parameters or integers. [`Admin::script`] runs caller-supplied SQL: test fixtures and, later,
//! planner output (see `docs/decisions.md` section 5).

use std::fmt::Write as _;

use crate::db::Owned;

use crate::db::{Bounded, Limits, execute, open_owned, parse_config, run};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{Statement, Value};

/// How `CREATE DATABASE ... TEMPLATE` copies the template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyStrategy {
    /// Block by block through the write-ahead log (the server default); fast for small databases.
    WalLog,
    /// File copy after a checkpoint; uses `file_copy_method` (`clone` where the file system can).
    FileCopy,
}

/// Prefix of the comment that marks a database as complete and records when it was last used.
const STAMP: &str = "zn-stamp:";

/// An owner connection to one database.
pub struct Admin {
    client: Owned,
}

fn stmt(sql: impl Into<String>, params: Vec<Value>) -> Statement {
    Statement {
        sql: sql.into(),
        params: params.into_iter().map(Some).collect(),
    }
}

impl Admin {
    /// An owner connection without server-side bounds, for test setup: it waits on advisory locks
    /// (template databases are built one at a time) as long as they are held. Anything else uses
    /// [`Admin::connect_with`] and [`Limits::ADMIN`] (`tools/check_repo.py` refuses `connect`
    /// outside tests). It sends no startup options, so `jit` stays the server's default too, which is
    /// fine for test setup.
    ///
    /// # Errors
    /// `ZN-S320` when the string is invalid or the server cannot be reached.
    pub async fn connect(url: &str) -> Result<Self, DbError> {
        let config = parse_config(url)?;
        Ok(Self {
            client: open_owned(&config).await?,
        })
    }

    /// Runs a script of one or more statements in the simple protocol, as one implicit transaction
    /// unless the script controls its own.
    ///
    /// # Errors
    /// `ZN-S321` at the first failing statement.
    pub async fn script(&self, sql: &str) -> Result<(), DbError> {
        Ok(self.client.batch_execute(sql).await?)
    }

    async fn one(&self, st: Statement) -> Result<Option<Value>, DbError> {
        let rows = run(&self.client, &st).await?;
        Ok(rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten()))
    }

    /// Names of the databases starting with `prefix`, sorted.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn databases(&self, prefix: &str) -> Result<Vec<String>, DbError> {
        let rows = run(
            &self.client,
            &stmt(
                "SELECT datname::text FROM pg_database WHERE starts_with(datname, $1::text) ORDER BY 1",
                vec![Value::Text(prefix.to_owned())],
            ),
        )
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| match r.into_iter().next() {
                Some(Some(Value::Text(s))) => Some(s),
                _ => None,
            })
            .collect())
    }

    /// # Errors
    /// `ZN-S321`.
    pub async fn database_exists(&self, name: &Ident) -> Result<bool, DbError> {
        let found = self
            .one(stmt(
                "SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1::text)",
                vec![Value::Text(name.as_str().to_owned())],
            ))
            .await?;
        Ok(found == Some(Value::Bool(true)))
    }

    /// `CREATE DATABASE name [TEMPLATE t STRATEGY s]`.
    ///
    /// # Errors
    /// `ZN-S321`, for example when the template has other sessions connected.
    pub async fn create_database(
        &self,
        name: &Ident,
        template: Option<(&Ident, CopyStrategy)>,
    ) -> Result<(), DbError> {
        let mut sql = format!("CREATE DATABASE {name}");
        if let Some((t, strategy)) = template {
            let s = match strategy {
                CopyStrategy::WalLog => "WAL_LOG",
                CopyStrategy::FileCopy => "FILE_COPY",
            };
            let _ = write!(sql, " TEMPLATE {t} STRATEGY {s}");
        }
        self.script(&sql).await
    }

    /// `DROP DATABASE IF EXISTS name WITH (FORCE)`: terminates its sessions first.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn drop_database(&self, name: &Ident) -> Result<(), DbError> {
        self.script(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
            .await
    }

    /// `DROP DATABASE IF EXISTS name` without force: returns `false`, dropping nothing, when another
    /// session is connected to it (SQLSTATE `55006`), so a database still in use is never cut off.
    ///
    /// # Errors
    /// `ZN-S321` for any other failure.
    pub async fn drop_database_if_unused(&self, name: &Ident) -> Result<bool, DbError> {
        match self
            .script(&format!("DROP DATABASE IF EXISTS {name}"))
            .await
        {
            Ok(()) => Ok(true),
            Err(e) if e.sqlstate() == Some("55006") => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Ends every other session on `name` and waits (up to five seconds each) until they are gone,
    /// so the database can be used as a template.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn end_sessions(&self, name: &Ident) -> Result<(), DbError> {
        execute(
            &self.client,
            &stmt(
                "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity \
                 WHERE datname = $1::text AND pid <> pg_backend_pid()",
                vec![Value::Text(name.as_str().to_owned())],
            ),
        )
        .await
        .map(drop)
    }

    /// `ALTER DATABASE name WITH ALLOW_CONNECTIONS false`, for templates that only get copied.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn forbid_connections(&self, name: &Ident) -> Result<(), DbError> {
        self.script(&format!(
            "ALTER DATABASE {name} WITH ALLOW_CONNECTIONS false"
        ))
        .await
    }

    /// Marks `name` complete and last used at `unix_secs` (a database comment).
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn stamp(&self, name: &Ident, unix_secs: u64) -> Result<(), DbError> {
        self.script(&format!(
            "COMMENT ON DATABASE {name} IS '{STAMP}{unix_secs}'"
        ))
        .await
    }

    /// The time of the last [`Admin::stamp`], `None` when the database was never stamped.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn stamped(&self, name: &Ident) -> Result<Option<u64>, DbError> {
        let comment = self
            .one(stmt(
                "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1::text",
                vec![Value::Text(name.as_str().to_owned())],
            ))
            .await?;
        Ok(match comment {
            Some(Value::Text(c)) => c.strip_prefix(STAMP).and_then(|n| n.parse().ok()),
            _ => None,
        })
    }

    /// Lets `role` read and write every table and use every sequence in every user schema of the
    /// connected database, now and for objects this owner creates later.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when a schema name is not a valid identifier.
    pub async fn grant_app_access(&self, role: &Ident) -> Result<(), DbError> {
        let rows = run(
            &self.client,
            &stmt(
                "SELECT nspname::text FROM pg_namespace \
                 WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema' ORDER BY 1",
                vec![],
            ),
        )
        .await?;
        let mut sql = String::new();
        for r in rows {
            let Some(Some(Value::Text(name))) = r.into_iter().next() else {
                continue;
            };
            let s =
                Ident::new(&name).map_err(|e| DbError::Decode(format!("schema {name:?}: {e}")))?;
            let _ = write!(
                sql,
                "GRANT USAGE ON SCHEMA {s} TO {role};\
                 GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA {s} TO {role};\
                 GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA {s} TO {role};\
                 ALTER DEFAULT PRIVILEGES IN SCHEMA {s} GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO {role};\
                 ALTER DEFAULT PRIVILEGES IN SCHEMA {s} GRANT USAGE, SELECT ON SEQUENCES TO {role};"
            );
        }
        self.script(&sql).await
    }

    /// Waits for the session-level advisory lock `key`; held until [`Admin::unlock`] or disconnect.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn lock(&self, key: i64) -> Result<(), DbError> {
        // `void` results are not decoded, so these run as commands.
        execute(
            &self.client,
            &stmt("SELECT pg_advisory_lock($1::int8)", vec![Value::Int(key)]),
        )
        .await
        .map(drop)
    }

    /// # Errors
    /// `ZN-S321`.
    pub async fn unlock(&self, key: i64) -> Result<(), DbError> {
        execute(
            &self.client,
            &stmt("SELECT pg_advisory_unlock($1::int8)", vec![Value::Int(key)]),
        )
        .await
        .map(drop)
    }

    /// Opens an owner connection with `limits` as its server-side bounds (startup options, read back
    /// once).
    ///
    /// # Errors
    /// `ZN-S326` when the limits are invalid or the server does not apply them, `ZN-S320` when the
    /// string is invalid or the server cannot be reached.
    pub async fn connect_with(url: &str, limits: Limits) -> Result<Self, DbError> {
        limits.check("owner")?;
        let config = Bounded::new(&parse_config(url)?, limits, "owner");
        Ok(Self {
            client: config.open().await?,
        })
    }
}
