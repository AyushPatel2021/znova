//! The control relations the start's isolation check covers ([`Control::role_reaches_control_tables`]),
//! tied to the migrations that create them (docs/decisions.md 7.1 "The isolation list follows the
//! migrations").
//!
//! [`CONTROL_RELATIONS`] names every control table and its identity sequences; the check's statement
//! takes the list as its parameter, so the statement and the list cannot drift apart. Every control
//! table is created by a [`DdlOp::CreateControlTable`]; [`control_relations`] reads the relations a
//! list of ops creates, and the tests here (zn-sql's own control lists) and in zn-server's
//! `migrate.rs` (every list the runner applies) fail when an op creates a control relation the
//! constant does not name, or the constant names one no op creates. A control table added without
//! being listed would otherwise pass the start while the application role could reach it.
//!
//! [`Control::role_reaches_control_tables`]: super::Control::role_reaches_control_tables

use crate::ddl::{DdlOp, TableColumn};

/// Every control table and identity sequence, sorted: the tenants and their hosts, the migration
/// ledger, the schema releases and flags, the tenants' sync marks, the host change log, the
/// stored secrets' key check, and the relaxed columns and their mark.
pub const CONTROL_RELATIONS: &[&str] = &[
    "zn_flag",
    "zn_migration",
    "zn_relaxed_column",
    "zn_relaxed_mark",
    "zn_schema_release",
    "zn_schema_release__id__seq",
    "zn_secret_check",
    "zn_tenant",
    "zn_tenant__id__seq",
    "zn_tenant_change",
    "zn_tenant_host",
    "zn_tenant_sync",
];

/// The control relations `ops` create, sorted and without repeats: the table of every
/// [`DdlOp::CreateControlTable`] and the sequences of its identity columns.
pub fn control_relations<'a>(ops: impl IntoIterator<Item = &'a DdlOp>) -> Vec<String> {
    let mut out: Vec<String> = ops
        .into_iter()
        .filter_map(|op| match op {
            DdlOp::CreateControlTable(t) => Some(t),
            _ => None,
        })
        .flat_map(|t| {
            std::iter::once(t.table.as_str().to_owned()).chain(t.columns.iter().filter_map(|c| {
                match c {
                    TableColumn::Identity(identity) => Some(identity.sequence.as_str().to_owned()),
                    TableColumn::Plain(_) => None,
                }
            }))
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddl::AppRole;
    use crate::ident::Ident;

    type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

    fn role(name: &str) -> Result<AppRole> {
        Ok(AppRole::new(Ident::new(name)?)?)
    }

    /// Every control op zn-sql builds: the tenant tables, the ledger, the releases and flags, the
    /// sync marks, the host change log and the secrets' tables.
    fn zn_sql_control_ops() -> Result<Vec<DdlOp>> {
        let control = role("zn_control")?;
        let mut ops = super::super::tenant_tables(Some(&control))?;
        ops.push(super::super::ledger()?);
        ops.extend(super::super::release_tables()?);
        ops.push(super::super::sync_table()?);
        ops.extend(super::super::changes::tenant_changes(&control)?);
        ops.extend(crate::secret::tables(&role("zn_app")?, &control)?);
        ops.extend(super::super::relaxed_tables()?);
        Ok(ops)
    }

    #[test]
    fn the_list_is_sorted_and_names_exactly_the_control_relations_the_ops_create() -> Result {
        let mut sorted = CONTROL_RELATIONS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, CONTROL_RELATIONS, "sorted, without repeats");
        assert_eq!(control_relations(&zn_sql_control_ops()?), CONTROL_RELATIONS);
        Ok(())
    }

    #[test]
    fn a_control_table_left_out_of_the_list_is_caught() -> Result {
        let mut ops = zn_sql_control_ops()?;
        let DdlOp::CreateControlTable(mut extra) = super::super::ledger()? else {
            return Err("the ledger is a control table".into());
        };
        extra.table = Ident::new("zn_forgotten")?;
        extra
            .columns
            .push(TableColumn::Identity(crate::ddl::Identity {
                column: Ident::new("n")?,
                sequence: Ident::new("zn_forgotten__n__seq")?,
                start: 1,
            }));
        ops.push(DdlOp::CreateControlTable(extra));
        let found = control_relations(&ops);
        assert!(found.iter().any(|r| r == "zn_forgotten"), "{found:?}");
        assert!(
            found.iter().any(|r| r == "zn_forgotten__n__seq"),
            "{found:?}"
        );
        assert_ne!(found, CONTROL_RELATIONS);
        // Tenant tables (row-level security, granted to the application role) are not control ones.
        let tenant_only = crate::secret::tables(&role("zn_app")?, &role("zn_control")?)?;
        assert_eq!(control_relations(&tenant_only), ["zn_secret_check"]);
        Ok(())
    }
}
