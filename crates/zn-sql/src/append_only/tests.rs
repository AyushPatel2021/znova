use super::*;
use crate::ddl::AppRole;
use crate::ident::Ident;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn role(name: &str) -> Result<AppRole> {
    Ok(AppRole::new(Ident::new(name)?)?)
}

fn role_of(holder: Holder) -> &'static str {
    match holder {
        Holder::App => "zn_app",
        Holder::Control => "zn_control",
        Holder::Operator => "zn_operator",
        Holder::Owner => "zn_owner",
    }
}

/// Every op of zn-sql's own migration lists that revokes: the secrets' (the data keys and the
/// check) and the audit log's (the log and its heads).
fn zn_sql_ops() -> Result<Vec<DdlOp>> {
    Ok(
        crate::secret::framework_migrations(&role("zn_app")?, &role("zn_control")?)?
            .into_iter()
            .chain(crate::audit::framework_migrations(
                &role("zn_app")?,
                &role("zn_audit")?,
                crate::partition::Month::now(),
            )?)
            .flat_map(|m| m.ops)
            .collect(),
    )
}

#[test]
fn the_list_is_sorted_and_names_every_table_zn_sql_makes_append_only() -> Result {
    let names: Vec<&str> = APPEND_ONLY.iter().map(|t| t.table).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted, names, "sorted, without repeats");
    let listed: Vec<(String, String)> = APPEND_ONLY
        .iter()
        .map(|t| (t.table.to_owned(), role_of(t.holder).to_owned()))
        .collect();
    let found = revoked(&zn_sql_ops()?);
    assert_eq!(
        found,
        [
            ("zn_audit".to_owned(), "zn_app".to_owned()),
            ("zn_audit_head".to_owned(), "zn_app".to_owned()),
            ("zn_secret_check".to_owned(), "zn_control".to_owned()),
            ("zn_tenant_key".to_owned(), "zn_app".to_owned()),
        ]
    );
    // zn-install's audit record is listed too; zn-server's migrate.rs holds every list to it.
    assert!(found.iter().all(|f| listed.contains(f)), "{found:?}");
    Ok(())
}

#[test]
fn a_table_made_append_only_without_being_listed_is_caught() -> Result {
    let mut ops = zn_sql_ops()?;
    ops.push(DdlOp::AppendOnly {
        table: Ident::new("zn_forgotten")?,
        app_role: role("zn_app")?,
    });
    // Repeats count once; other ops are not read.
    ops.extend(crate::secret::keys_append_only(&role("zn_app")?)?);
    let found = revoked(&ops);
    assert!(
        found.contains(&("zn_forgotten".to_owned(), "zn_app".to_owned())),
        "{found:?}"
    );
    // The forgotten table, the two of the audit log and the two of the tenant keys.
    assert_eq!(found.len(), 5, "{found:?}");
    assert!(
        !APPEND_ONLY.iter().any(|t| t.table == "zn_forgotten"),
        "the comparison with the list fails"
    );
    let creates = crate::secret::tables(&role("zn_app")?, &role("zn_control")?)?;
    assert_eq!(revoked(&creates), Vec::<(String, String)>::new());
    Ok(())
}

#[test]
fn the_tables_of_each_holder_keep_the_list_order() {
    assert_eq!(
        tables(Holder::App),
        [
            "zn_audit",
            "zn_audit_head",
            "zn_tenant_hold_release",
            "zn_tenant_key"
        ]
    );
    assert_eq!(tables(Holder::Control), ["zn_secret_check"]);
}

#[test]
fn the_check_binds_the_list_at_the_given_parameter_and_counts_every_change_right() {
    let sql = writable(3);
    assert!(
        sql.contains("jsonb_array_elements_text($3::jsonb)"),
        "{sql}"
    );
    assert!(!sql.contains("$1"), "{sql}");
    assert!(
        sql.contains("ELSE 'UPDATE, DELETE, TRUNCATE, MAINTAIN' END"),
        "{sql}"
    );
    // A listed table's partitions are read too, with INSERT among the rights refused on them.
    assert!(
        sql.contains("SELECT i.inhrelid FROM pg_inherits AS i"),
        "{sql}"
    );
    assert!(
        sql.contains("WHEN c.relispartition THEN 'INSERT, UPDATE, DELETE, TRUNCATE, MAINTAIN'"),
        "{sql}"
    );
    assert!(
        sql.contains("has_any_column_privilege(m.oid, c.oid, 'UPDATE')"),
        "{sql}"
    );
    assert!(
        sql.contains("pg_has_role(current_user, m.oid, 'MEMBER')"),
        "{sql}"
    );
}
