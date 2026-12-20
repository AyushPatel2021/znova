//! The control relations and the own sets of the start's role checks, tied to the migrations
//! (docs/decisions.md 7.1 "The isolation list follows the migrations" and "Own sets, not lists of
//! what is refused").
//!
//! [`CONTROL_RELATIONS`] names every control table and its identity sequences; the check's statement
//! takes the list as its parameter, so the statement and the list cannot drift apart. Every control
//! table is created by a [`DdlOp::CreateControlTable`]; [`control_relations`] reads the relations a
//! list of ops creates, and the tests here (zn-sql's own control lists) and in zn-server's
//! `migrate.rs` (every list the runner applies) fail when an op creates a control relation the
//! constant does not name, or the constant names one no op creates. A control table added without
//! being listed would otherwise pass the start while the application role could reach it.
//!
//! Each framework role's checks are allowlists: the start refuses any right the role holds outside
//! its own set ([`outside`]). The control role's set is [`CONTROL_RELATIONS`]
//! ([`Control::role`]); the application role's is every table under the tenant policy with
//! row-level security forced, the sequences those tables own, and [`functions`]
//! ([`Control::role_outside_app_set`]). [`granted`] reads what a list of ops grants a role, and the
//! tests compare it with the sets both ways.
//!
//! [`Control::role`]: super::Control::role
//! [`Control::role_outside_app_set`]: super::Control::role_outside_app_set

use crate::append_only::Holder;
use crate::ddl::{AppRole, DdlOp, TableColumn};

/// Every control table and identity sequence, sorted: the tenants and their hosts, the migration
/// ledger, the schema releases and flags, the tenants' sync marks, the host change log and the
/// stored secrets' key check.
pub const CONTROL_RELATIONS: &[&str] = &[
    "zn_flag",
    "zn_migration",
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

// ── Own sets: what each framework role may hold rights on | R-rights3 ──

/// The table, view and foreign table rights the own set checks judge (`has_table_privilege`).
const TABLE_RIGHTS: [&str; 8] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "TRUNCATE",
    "REFERENCES",
    "TRIGGER",
    "MAINTAIN",
];
/// The column rights among them (`has_any_column_privilege`).
const COLUMN_RIGHTS: [&str; 4] = ["SELECT", "INSERT", "UPDATE", "REFERENCES"];
/// The sequence rights (`has_sequence_privilege`).
const SEQUENCE_RIGHTS: [&str; 3] = ["USAGE", "SELECT", "UPDATE"];

/// The functions `holder` may execute, as `name(type, ...)` (the identity `to_regprocedure` reads):
/// for the application role every reviewed cross-tenant function ([`DEFINERS`], each granted to it
/// alone) and the wave guard ([`crate::wave::GUARD_ARGS`]); none for the control role. Built from
/// those two definitions, never kept by hand; [`granted`] reads what a list of ops grants, and the
/// tests here and in zn-server's `migrate.rs` compare the two both ways.
///
/// [`DEFINERS`]: crate::ddl::DEFINERS
#[must_use]
pub fn functions(holder: Holder) -> Vec<String> {
    match holder {
        Holder::App => {
            let guard = crate::wave::GUARD_ARGS
                .map(|(_, ty)| ty.as_sql())
                .join(", ");
            let mut out: Vec<String> = crate::ddl::DEFINERS
                .iter()
                .map(crate::ddl::Definer::signature)
                .chain(std::iter::once(format!(
                    "{}({guard})",
                    crate::wave::GUARD_FUNCTION
                )))
                .collect();
            out.sort_unstable();
            out
        }
        Holder::Control => Vec::new(),
    }
}

/// What a list of ops grants one role ([`granted`]), each part sorted and without repeats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Granted {
    /// Tables with forced row-level security and the tenant policy granted to it
    /// ([`DdlOp::CreateTable`], [`DdlOp::CreateLinkTable`], [`DdlOp::CreatePartitioned`]): the
    /// application role's tables, found in the catalog by the policy rather than by name.
    pub tenant_tables: Vec<String>,
    /// Every other table granted to it: a control table ([`DdlOp::CreateControlTable`]) or a read
    /// grant ([`DdlOp::GrantRead`]).
    pub tables: Vec<String>,
    /// The functions it may execute, as [`functions`] names them.
    pub functions: Vec<String>,
}

/// What `ops` grant the role named `role`: the one reading of the migrations the own sets are
/// compared with (the application role holds no table but its tenant tables and only
/// [`functions`]`(Holder::App)`; the control role only control relations and no function).
pub fn granted<'a>(ops: impl IntoIterator<Item = &'a DdlOp>, role: &str) -> Granted {
    let mut out = Granted::default();
    let is = |r: &AppRole| r.ident().as_str() == role;
    for op in ops {
        match op {
            DdlOp::CreateTable(t) if is(&t.app_role) => {
                out.tenant_tables.push(t.table.as_str().to_owned());
            }
            DdlOp::CreateLinkTable {
                table, app_role, ..
            } if is(app_role) => out.tenant_tables.push(table.as_str().to_owned()),
            DdlOp::CreatePartitioned(p) if is(&p.create.app_role) => {
                out.tenant_tables.push(p.table().as_str().to_owned());
            }
            DdlOp::CreateControlTable(t) if t.control_role.as_ref().is_some_and(is) => {
                out.tables.push(t.table.as_str().to_owned());
            }
            DdlOp::GrantRead { table, role: r } if is(r) => {
                out.tables.push(table.as_str().to_owned());
            }
            DdlOp::Function(f) if f.spec().execute.iter().any(is) => {
                let types: Vec<&str> = f.spec().args.iter().map(|(_, ty)| ty.as_sql()).collect();
                out.functions
                    .push(format!("{}({})", f.name().as_str(), types.join(", ")));
            }
            _ => {}
        }
    }
    for part in [&mut out.tenant_tables, &mut out.tables, &mut out.functions] {
        part.sort_unstable();
        part.dedup();
    }
    out
}

/// The oids of the relations named in the JSON array bound at `$param`, those that resolve.
fn named_relations(param: usize) -> String {
    format!(
        "ARRAY(SELECT x FROM (SELECT to_regclass(quote_ident(n))::oid AS x \
         FROM jsonb_array_elements_text(${param}::jsonb) AS n) AS l WHERE x IS NOT NULL)"
    )
}

/// The application role's own relations, as a condition on `c` (a `pg_class` row): a table or
/// partitioned table with row-level security enabled and forced carrying the tenant policy (its
/// name bound at `$policy`), or a sequence such a table owns (an identity or `OWNED BY`), never a
/// control relation (named in the JSON array bound at `$controls`, [`CONTROL_RELATIONS`]). That is
/// what the renderer grants it: every tenant table and its identity sequences, read by the policy
/// as the truncate and tenant table checks read them, so the module tables the install creates
/// count without a list.
pub(crate) fn app_own(controls: usize, policy: usize) -> String {
    let controls = named_relations(controls);
    format!(
        "(c.oid <> ALL ({controls}) AND ((c.relkind IN ('r', 'p') \
         AND c.relrowsecurity AND c.relforcerowsecurity \
         AND EXISTS (SELECT 1 FROM pg_policy AS p WHERE p.polrelid = c.oid \
         AND p.polname = ${policy}::text)) \
         OR (c.relkind = 'S' AND EXISTS (SELECT 1 FROM pg_depend AS d \
         JOIN pg_class AS t ON t.oid = d.refobjid JOIN pg_policy AS p ON p.polrelid = t.oid \
         WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid \
         AND d.refclassid = 'pg_class'::regclass AND d.deptype IN ('a', 'i') \
         AND t.relrowsecurity AND t.relforcerowsecurity AND p.polname = ${policy}::text \
         AND t.oid <> ALL ({controls})))))"
    )
}

/// The control role's own relations, as a condition on `c`: those named in the JSON array bound
/// at `$list` ([`CONTROL_RELATIONS`]).
pub(crate) fn control_own(list: usize) -> String {
    format!("(c.oid = ANY ({}))", named_relations(list))
}

/// The scalar subquery of an own set check: the first object (by its kind and name, `view v`,
/// `function f(integer)`) outside the system schemas (`pg_%`, `information_schema`) and outside
/// the role's own set on which the role named by the SQL expression `who`, a role it is a member
/// of in any way (`pg_has_role(.., 'MEMBER')`, with or without `INHERIT` or `SET`, an `ADMIN`-only
/// membership included), or `PUBLIC` holds any right; `NULL` when there is none.
///
/// - Tables, partitioned tables, views, materialized views and foreign tables: any table right
///   ([`TABLE_RIGHTS`]) or column right ([`COLUMN_RIGHTS`]); sequences: [`SEQUENCE_RIGHTS`].
///   `has_table_privilege` and its kin count `PUBLIC`'s grants and the predefined roles
///   (`pg_read_all_data`, `pg_write_all_data`, `pg_maintain`). A right `PUBLIC` was given when the
///   object was made by an extension's script (`pg_init_privs`, such as `SELECT` on the
///   `pg_stat_statements` view) is every role's by design and is left out; one granted to
///   `PUBLIC` later counts. The cheap test runs first: the per-right reading only for an object
///   with initial rights.
/// - Functions and procedures: `EXECUTE` granted to the role or a role it is a member of (or its
///   ownership), whatever the function; through `PUBLIC` only for a `SECURITY DEFINER` one. A
///   function runs with its caller's rights unless it is a definer, and `PUBLIC` may execute every
///   function by default (pgvector's and the other extensions' included), so `PUBLIC`'s
///   `EXECUTE` on an invoker gives nothing (the default privilege check of the role statements
///   treats it the same way); the framework's own functions revoke it.
/// - `own` is the role's own relations as a condition on `c` ([`app_own`], [`control_own`]); the
///   JSON array bound at `$functions` names its functions ([`functions`]). A name that does not
///   resolve is left out, never matched.
///
/// The memberships are read once (a materialized list of one or two rows); each relation is
/// first tested against the own set, so a tenant table costs one index probe.
pub(crate) fn outside(who: &str, own: &str, functions: usize) -> String {
    let list = |rights: &[&str]| rights.join(", ");
    let array = |rights: &[&str]| {
        let quoted: Vec<String> = rights.iter().map(|r| format!("'{r}'")).collect();
        format!("ARRAY[{}]", quoted.join(", "))
    };
    let (table, column, sequence) = (
        list(&TABLE_RIGHTS),
        list(&COLUMN_RIGHTS),
        list(&SEQUENCE_RIGHTS),
    );
    let (table_each, column_each, sequence_each) = (
        array(&TABLE_RIGHTS),
        array(&COLUMN_RIGHTS),
        array(&SEQUENCE_RIGHTS),
    );
    format!(
        "(WITH m AS MATERIALIZED (SELECT r.oid FROM pg_roles AS r \
         WHERE pg_has_role({who}, r.oid, 'MEMBER')) \
         SELECT min(o.name) FROM (\
         SELECT format('%s %s', CASE c.relkind WHEN 'v' THEN 'view' \
         WHEN 'm' THEN 'materialized view' WHEN 'S' THEN 'sequence' \
         WHEN 'f' THEN 'foreign table' ELSE 'table' END, c.oid::regclass) AS name \
         FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') \
         AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' \
         AND CASE WHEN {own} THEN false \
         WHEN NOT EXISTS (SELECT 1 FROM m WHERE CASE WHEN c.relkind = 'S' \
         THEN has_sequence_privilege(m.oid, c.oid, '{sequence}') \
         ELSE has_table_privilege(m.oid, c.oid, '{table}') \
         OR has_any_column_privilege(m.oid, c.oid, '{column}') END) THEN false \
         WHEN NOT EXISTS (SELECT 1 FROM pg_init_privs AS i WHERE i.objoid = c.oid \
         AND i.classoid = 'pg_class'::regclass AND i.objsubid = 0) THEN true \
         ELSE EXISTS (SELECT 1 FROM m CROSS JOIN unnest(CASE WHEN c.relkind = 'S' \
         THEN {sequence_each} ELSE {table_each} END) AS p (name) \
         WHERE CASE WHEN c.relkind = 'S' THEN has_sequence_privilege(m.oid, c.oid, p.name) \
         ELSE has_table_privilege(m.oid, c.oid, p.name) OR (p.name = ANY ({column_each}) \
         AND has_any_column_privilege(m.oid, c.oid, p.name)) END \
         AND NOT (CASE WHEN c.relkind = 'S' THEN has_sequence_privilege('public', c.oid, p.name) \
         ELSE has_table_privilege('public', c.oid, p.name) END \
         AND EXISTS (SELECT 1 FROM pg_init_privs AS i CROSS JOIN LATERAL aclexplode(i.initprivs) AS a \
         WHERE i.objoid = c.oid AND i.classoid = 'pg_class'::regclass AND i.objsubid = 0 \
         AND a.grantee = 0 AND a.privilege_type = p.name))) END \
         UNION ALL \
         SELECT format('function %s', f.oid::regprocedure) FROM pg_proc AS f \
         JOIN pg_namespace AS n ON n.oid = f.pronamespace \
         WHERE n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' \
         AND CASE WHEN f.oid = ANY (ARRAY(SELECT x FROM (SELECT to_regprocedure(s)::oid AS x \
         FROM jsonb_array_elements_text(${functions}::jsonb) AS s) AS l WHERE x IS NOT NULL)) \
         THEN false \
         ELSE EXISTS (SELECT 1 FROM aclexplode(coalesce(f.proacl, acldefault('f', f.proowner))) AS a \
         WHERE a.grantee IN (SELECT oid FROM m) OR (a.grantee = 0 AND f.prosecdef)) END) AS o)"
    )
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

    // ── own sets | R-rights3 ──

    /// Every function op zn-sql builds: the cross-tenant listings, the held tenants' listing, the
    /// wave guard and the host change log's trigger function.
    fn zn_sql_function_ops() -> Result<Vec<DdlOp>> {
        let (app, across) = (role("zn_app")?, role("zn_across")?);
        let mut ops: Vec<DdlOp> = crate::across::framework_migrations(&app, &across)?
            .into_iter()
            .chain(crate::across::held_migrations(&app, &across)?)
            .chain(crate::wave::framework_migrations(&app)?)
            .flat_map(|m| m.ops)
            .collect();
        ops.extend(super::super::changes::tenant_changes(&role("zn_control")?)?);
        Ok(ops)
    }

    #[test]
    fn the_function_sets_are_what_the_ops_grant_each_role() -> Result {
        let ops = zn_sql_function_ops()?;
        let app = granted(&ops, "zn_app");
        assert_eq!(app.functions, functions(Holder::App));
        assert_eq!(
            app.functions,
            [
                "zn_due_tenants(int8, int8, int8, int4, int4)",
                "zn_guard(int8[], text, int4, int4)",
                "zn_held_tenants(int8, int4)",
                "zn_queue_depth(int4)",
            ]
        );
        assert_eq!(
            granted(&ops, "zn_control").functions,
            functions(Holder::Control)
        );
        assert_eq!(functions(Holder::Control), Vec::<String>::new());
        assert_eq!(
            granted(&ops, "zn_across"),
            Granted::default(),
            "an owner is no grantee"
        );
        // A function granted to the application role outside the set shows up.
        let mut extra = zn_sql_function_ops()?;
        extra.push(crate::across::held_function(
            &role("zn_t_other")?,
            &role("zn_across")?,
        )?);
        assert_eq!(
            granted(&extra, "zn_t_other").functions,
            ["zn_held_tenants(int8, int4)"]
        );
        Ok(())
    }

    #[test]
    fn the_control_ops_grant_the_application_role_nothing_and_the_control_role_its_relations()
    -> Result {
        let ops = zn_sql_control_ops()?;
        let app = granted(&ops, "zn_app");
        assert!(app.tables.is_empty(), "{app:?}");
        assert_ne!(app.tenant_tables.len(), 0, "the secrets' tenant tables");
        let control = granted(&ops, "zn_control");
        assert!(control.tenant_tables.is_empty(), "{control:?}");
        assert_ne!(control.tables.len(), 0);
        assert!(
            control
                .tables
                .iter()
                .all(|t| CONTROL_RELATIONS.contains(&t.as_str())),
            "{control:?}"
        );
        let read = DdlOp::GrantRead {
            table: Ident::new("zn_migration")?,
            role: role("zn_app")?,
        };
        assert_eq!(granted([&read], "zn_app").tables, ["zn_migration"]);
        Ok(())
    }

    #[test]
    fn the_own_set_conditions_bind_their_parameters_and_skip_unresolved_names() {
        let app = app_own(2, 3);
        assert!(
            app.starts_with("(c.oid <> ALL (ARRAY(SELECT x FROM"),
            "{app}"
        );
        assert!(
            app.contains("$2::jsonb") && app.contains("$3::text") && !app.contains("$4"),
            "{app}"
        );
        assert!(app.contains("WHERE x IS NOT NULL"), "{app}");
        assert!(app.contains("c.relforcerowsecurity"), "{app}");
        assert!(app.contains("d.deptype IN ('a', 'i')"), "{app}");
        let control = control_own(4);
        assert!(control.starts_with("(c.oid = ANY (ARRAY("), "{control}");
        assert!(control.contains("$4::jsonb"), "{control}");
        let sql = outside("$1::text", &app, 4);
        assert!(sql.starts_with("(WITH m AS MATERIALIZED"), "{sql}");
        assert!(
            sql.contains("pg_has_role($1::text, r.oid, 'MEMBER')"),
            "{sql}"
        );
        assert!(
            sql.contains(&format!("CASE WHEN {app} THEN false")),
            "{sql}"
        );
        assert!(sql.contains("$4::jsonb"), "{sql}");
        assert!(
            sql.contains(
                "has_table_privilege(m.oid, c.oid, \
                 'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER, MAINTAIN')"
            ),
            "{sql}"
        );
        assert!(
            sql.contains("has_sequence_privilege(m.oid, c.oid, 'USAGE, SELECT, UPDATE')"),
            "{sql}"
        );
        assert!(sql.contains("(a.grantee = 0 AND f.prosecdef)"), "{sql}");
        assert!(sql.ends_with(") AS o)"), "{sql}");
    }
}
