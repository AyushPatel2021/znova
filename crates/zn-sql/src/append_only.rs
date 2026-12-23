//! The append-only tables and the start's check that no later grant made them writable again
//! (docs/decisions.md 7.1 "Append-only tables stay append-only").
//!
//! A table is append-only for a role when a framework migration revokes `UPDATE` and `DELETE` on it
//! from that role ([`DdlOp::AppendOnly`]): the role keeps reading and adding rows and never changes or
//! removes one (a tenant's wrapped data keys, the stored key check, an audit record). A revoke holds
//! only until an operator's broad `GRANT ... ON ALL TABLES IN SCHEMA`, or a grant to `PUBLIC` or to a
//! role the login role is a member of, gives a right back, which nothing would notice. So the start
//! reads, in the role statement it already sends for each connection, the first listed table on which
//! the role, any role it is a member of (with or without `INHERIT` or `SET`) or `PUBLIC` holds
//! `UPDATE` (on the table or a column), `DELETE` or `TRUNCATE`, and on a read-only table
//! ([`DdlOp::ReadOnly`]) `INSERT` as well (on the table or a column), and refuses to serve when there
//! is one.
//!
//! [`APPEND_ONLY`] is the one list. The check's statements take its names as a parameter, so the text
//! and the list cannot drift, and [`revoked`] reads the tables a list of ops makes append-only: the
//! tests here (zn-sql's own lists) and in zn-server's `migrate.rs` (every list the runner applies)
//! fail when an op makes a table append-only the constant does not name, or the constant names one no
//! op revokes.

use crate::ddl::DdlOp;

/// The role a table is append-only for: the one the framework migration revoked `UPDATE` and
/// `DELETE` from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// The application role (`ZN_APP_ROLE`): every request, job and install data pool.
    App,
    /// The control role (`ZN_CONTROL_ROLE`): the control connection.
    Control,
    /// The operator role (`ZN_OPERATOR_ROLE`, docs/decisions.md 7.10 "Who writes the control
    /// tables"): the `zn` commands that change control tables. No table is append-only for it; it
    /// holds the control writers ([`crate::control::functions`]).
    Operator,
    /// The database owner, the role `zn migrate`, the install executor and `zn maintain` connect as
    /// (rule 19). No table is append-only for it and no own set judges it (it owns the schema); it
    /// may execute the writers that list it ([`crate::ddl::Writer::holders`]): `zn_audit_append` for
    /// the retention records `zn maintain` writes (docs/decisions.md 7.11 "Retention policies") and
    /// the operator's writers.
    Owner,
}

/// One append-only table and the role it is append-only for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendOnly {
    /// The table's name.
    pub table: &'static str,
    /// The role that may read and add rows but never change or remove one.
    pub holder: Holder,
    /// Whether the role may not add rows either ([`DdlOp::ReadOnly`]): only a writer definer adds
    /// them, so `INSERT` (on the table or a column) is refused as well.
    pub read_only: bool,
}

/// Every append-only table, sorted by name: the audit log and its heads (application role, read
/// only: `sql-0008-audit-log` revokes `INSERT` as well, [`DdlOp::ReadOnly`]), the stored key check
/// (control role, `sql-0007-secret-check-append-only`), the audit record of released holds
/// (application role, `install-0006-hold-release`) and the tenants' wrapped data keys (application
/// role, `sql-0006-secret-keys-append-only`). A new [`DdlOp::AppendOnly`] or [`DdlOp::ReadOnly`] is
/// added here in the same change.
pub const APPEND_ONLY: &[AppendOnly] = &[
    AppendOnly {
        table: "zn_audit",
        holder: Holder::App,
        read_only: true,
    },
    AppendOnly {
        table: "zn_audit_head",
        holder: Holder::App,
        read_only: true,
    },
    AppendOnly {
        table: "zn_secret_check",
        holder: Holder::Control,
        read_only: false,
    },
    AppendOnly {
        table: "zn_tenant_hold_release",
        holder: Holder::App,
        read_only: false,
    },
    AppendOnly {
        table: "zn_tenant_key",
        holder: Holder::App,
        read_only: false,
    },
];

/// The names of the tables append-only for `holder`, in [`APPEND_ONLY`]'s order.
#[must_use]
pub fn tables(holder: Holder) -> Vec<&'static str> {
    APPEND_ONLY
        .iter()
        .filter(|t| t.holder == holder)
        .map(|t| t.table)
        .collect()
}

/// The tables `ops` make append-only, the role each is for and whether it is read only
/// (`(table, role, read_only)`), sorted and without repeats: the table and role of every
/// [`DdlOp::AppendOnly`] (`false`) and [`DdlOp::ReadOnly`] (`true`).
pub fn revoked<'a>(ops: impl IntoIterator<Item = &'a DdlOp>) -> Vec<(String, String, bool)> {
    let mut out: Vec<(String, String, bool)> = ops
        .into_iter()
        .filter_map(|op| match op {
            DdlOp::AppendOnly { table, app_role } => Some((
                table.as_str().to_owned(),
                app_role.ident().as_str().to_owned(),
                false,
            )),
            DdlOp::ReadOnly { table, app_role } => Some((
                table.as_str().to_owned(),
                app_role.ident().as_str().to_owned(),
                true,
            )),
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The scalar subquery the role statements add as a column: the first table (by name) among those
/// named in the JSON array bound at `$param` ([`listed`]) and their partitions on which the connected
/// role, or any role it is a member of in any way, holds `UPDATE`, `DELETE`, `TRUNCATE` or
/// `MAINTAIN` on the table, or `UPDATE` on one of its columns; on a read-only table and on a
/// partition `INSERT` as well, on the table or a column (only a writer definer adds a read-only
/// table's rows, docs/decisions.md 7.7 "One way in"; rows reach a partition only through its parent,
/// and a partition's rights are its own, so a grant on it would bypass the parent's revoke;
/// docs/decisions.md 7.1 "No trigger right on any table"). `MAINTAIN` (also through `pg_maintain`) may `LOCK` the table in `ACCESS EXCLUSIVE` mode,
/// which an `INSERT` grant never may: every tenant's reads of it would wait. `has_table_privilege`
/// and `has_any_column_privilege` count `PUBLIC`'s grants for every role. A name that does not
/// resolve (a table not created yet) is left out. `NULL` when none.
pub(crate) fn writable(param: usize) -> String {
    format!(
        "(WITH l AS (SELECT to_regclass(quote_ident(e->>'table')) AS oid, \
         (e->>'read_only')::boolean AS ro FROM jsonb_array_elements(${param}::jsonb) AS e), \
         c AS (SELECT l.oid, l.ro FROM l WHERE l.oid IS NOT NULL \
         UNION ALL SELECT i.inhrelid, true FROM pg_inherits AS i JOIN l ON i.inhparent = l.oid) \
         SELECT min(c.oid::regclass::text) FROM c \
         WHERE EXISTS (SELECT 1 FROM pg_roles AS m WHERE pg_has_role(current_user, m.oid, 'MEMBER') \
         AND (has_table_privilege(m.oid, c.oid, CASE WHEN c.ro \
         THEN 'INSERT, UPDATE, DELETE, TRUNCATE, MAINTAIN' ELSE 'UPDATE, DELETE, TRUNCATE, MAINTAIN' END) \
         OR has_any_column_privilege(m.oid, c.oid, CASE WHEN c.ro THEN 'INSERT, UPDATE' ELSE 'UPDATE' END))))"
    )
}

// ── read-only tables refuse INSERT | hardening ──

/// The JSON array the check's statement takes for `holder` ([`writable`]): each of its tables in
/// [`APPEND_ONLY`]'s order as `{"table": name, "read_only": bool}`.
#[must_use]
pub fn listed(holder: Holder) -> serde_json::Value {
    APPEND_ONLY
        .iter()
        .filter(|t| t.holder == holder)
        .map(|t| serde_json::json!({ "table": t.table, "read_only": t.read_only }))
        .collect()
}

#[cfg(test)]
mod tests;
