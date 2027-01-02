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
/// alone), the wave guard ([`crate::wave::GUARD_ARGS`]) and the relaxed view's guard
/// ([`super::GUARD_ARGS`], docs/decisions.md section 3 "A field made optional during a rolling
/// deploy"), the money functions ([`crate::money::signatures`]), the number key
/// ([`crate::num_key::signature`]) and its writer, `zn_audit_append` ([`crate::ddl::WRITERS`], 7.7
/// "Writer definers");
/// none for the control role, which executes no writer (7.10 "Who writes the control tables"); for
/// the operator role the control writers; for the owner the writers that list it (no own set check
/// reads that one: the owner is not a checked holder). Built from those definitions, never kept by
/// hand; [`granted`] reads what a list of ops grants, and the tests here and in zn-server's
/// `migrate.rs` compare the two both ways.
///
/// [`DEFINERS`]: crate::ddl::DEFINERS
#[must_use]
pub fn functions(holder: Holder) -> Vec<String> {
    match holder {
        Holder::App => {
            let guard = crate::wave::GUARD_ARGS
                .map(|(_, ty)| ty.as_sql())
                .join(", ");
            let relaxed = super::GUARD_ARGS.map(|(_, ty)| ty.as_sql()).join(", ");
            let mut out: Vec<String> = crate::ddl::DEFINERS
                .iter()
                .map(crate::ddl::Definer::signature)
                .chain(std::iter::once(format!(
                    "{}({guard})",
                    crate::wave::GUARD_FUNCTION
                )))
                .chain(std::iter::once(format!(
                    "{}({relaxed})",
                    super::GUARD_FUNCTION
                )))
                .chain(writers(Holder::App))
                .chain(crate::money::signatures())
                .chain(std::iter::once(crate::num_key::signature()))
                .collect();
            out.sort_unstable();
            out
        }
        Holder::Control => Vec::new(),
        Holder::Operator | Holder::Owner => {
            let mut out: Vec<String> = writers(holder).collect();
            out.sort_unstable();
            out
        }
    }
}

/// The writers of `holder` ([`crate::ddl::WRITERS`]), as [`functions`] names them.
fn writers(holder: Holder) -> impl Iterator<Item = String> {
    crate::ddl::WRITERS
        .iter()
        .filter(move |w| w.holders.contains(&holder))
        .map(crate::ddl::Writer::signature)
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

/// The comment every control table carries ([`DdlOp::CreateControlTable`] renders it): the catalog's
/// own record of the control relations, so a binary reads the set of the schema it serves, a newer
/// one's included (docs/decisions.md 7.1 "Own sets read from the catalog").
pub const CONTROL_MARK: &str = "znova control table";
/// The comment every framework function carries ([`DdlOp::Function`] renders it).
pub const FUNCTION_MARK: &str = "znova framework function";

/// The oids of the relations named in the JSON array bound at `$param`, those that resolve in the
/// framework schema (the session's current schema, where the migrations made them, as the across
/// role's check reads its functions) to a table, partitioned table or sequence; never through the
/// rest of the search path, and never a view or another kind under a control relation's name.
fn named_relations(param: usize) -> String {
    format!(
        "ARRAY(SELECT nc.oid FROM jsonb_array_elements_text(${param}::jsonb) AS n \
         JOIN pg_class AS nc ON nc.oid = to_regclass(format('%I.%I', current_schema(), n)) \
         WHERE nc.relkind IN ('r', 'p', 'S'))"
    )
}

/// Whether the relation whose oid is the SQL expression `oid` carries [`CONTROL_MARK`]: a probe of
/// `k`, the marked objects [`outside`] reads once (never `NULL`; a per-row `obj_description`, a SQL
/// function, cost five times the whole statement at 10,000 tables).
fn marked(oid: &str) -> String {
    format!("{oid} IN (SELECT k.objoid FROM k WHERE k.classoid = 'pg_class'::regclass)")
}

/// The control relations, as a condition on the `pg_class` row `rel`: one named in the JSON array
/// bound at `$controls` ([`CONTROL_RELATIONS`], what this binary knows), a table carrying
/// [`CONTROL_MARK`] (what the schema it serves knows, a newer release's tables included), or a
/// sequence a table of either kind owns (an identity or `OWNED BY`). The union keeps both rollout
/// directions open: a new binary on an older schema (tables made before the mark) reads the names,
/// an older binary on a newer schema reads the marks.
fn control_relation(rel: &str, controls: usize) -> String {
    format!(
        "({rel}.oid = ANY ({named}) OR ({rel}.relkind IN ('r', 'p') AND {mark_rel}) \
         OR ({rel}.relkind = 'S' AND EXISTS (SELECT 1 FROM pg_depend AS cd \
         WHERE cd.classid = 'pg_class'::regclass AND cd.objid = {rel}.oid \
         AND cd.refclassid = 'pg_class'::regclass AND cd.deptype IN ('a', 'i') \
         AND (cd.refobjid = ANY ({named}) OR {mark_t}))))",
        named = named_relations(controls),
        mark_rel = marked(&format!("{rel}.oid")),
        mark_t = marked("cd.refobjid"),
    )
}

/// The conditions under which the `pg_class` row `t` is a tenant table the application role may
/// hold rights on: row-level security enabled and forced, the tenant policy (its name bound at
/// `$policy`), no other permissive policy that applies to a role in `m` or to `PUBLIC` (the
/// definers' read policies name the cross-tenant role alone), and no rule or trigger of its own
/// on it or on any of its partitions, foreign keys' internal triggers and the reviewed trigger of a
/// number's key aside ([`crate::num_key::reviewed`], judged by its whole definition and its
/// function's text, in the framework schema `fs` reads): a rule or a definer trigger runs with its
/// owner's rights, a second permissive policy widens the tenant one. A plain table whose flags say it
/// never had a rule (`relhasrules`) or a trigger (`relhastriggers`) skips that probe; a partitioned
/// table's flags do not speak for its partitions.
fn tenant_table(t: &str, policy: usize) -> String {
    format!(
        "({t}.relkind IN ('r', 'p') AND {t}.relrowsecurity AND {t}.relforcerowsecurity \
         AND EXISTS (SELECT 1 FROM pg_policy AS p WHERE p.polrelid = {t}.oid \
         AND p.polname = ${policy}::text) \
         AND NOT EXISTS (SELECT 1 FROM pg_policy AS q WHERE q.polrelid = {t}.oid \
         AND q.polpermissive AND q.polname <> ${policy}::text \
         AND (0::oid = ANY (q.polroles) OR q.polroles && ARRAY(SELECT oid FROM m))) \
         AND ({t}.relkind = 'r' AND NOT {t}.relhastriggers \
         OR NOT EXISTS (SELECT 1 FROM pg_trigger AS g WHERE g.tgrelid = ANY ({tree}) \
         AND NOT g.tgisinternal AND {reviewed} IS NOT TRUE)) \
         AND ({t}.relkind = 'r' AND NOT {t}.relhasrules \
         OR NOT EXISTS (SELECT 1 FROM pg_rewrite AS w WHERE w.ev_class = ANY ({tree}))))",
        reviewed = crate::num_key::reviewed("g"),
        tree = format!(
            "CASE WHEN {t}.relkind = 'p' THEN ARRAY(SELECT relid FROM pg_partition_tree({t}.oid)) \
             ELSE ARRAY[{t}.oid] END"
        ),
    )
}

/// The application role's tenant tables, read once as the materialized list `s` that [`app_own`]
/// probes (a further `WITH` item of [`outside`]): every [`tenant_table`] (the policy's name bound at
/// `$policy`) that is no control relation ([`control_relation`], the names bound at `$controls`).
/// Read once rather than per relation and again per sequence, it keeps the statement near its
/// cost before these conditions (docs/decisions.md 7.1, rule 17 numbers).
pub(crate) fn app_tables(controls: usize, policy: usize) -> String {
    format!(
        ", s AS MATERIALIZED (SELECT t.oid FROM pg_class AS t WHERE {tenant} AND NOT {control})",
        tenant = tenant_table("t", policy),
        control = control_relation("t", controls),
    )
}

/// The application role's own relations, as a condition on `c` (a `pg_class` row): a tenant table
/// (in `s`, [`app_tables`], never a control relation) or a sequence such a table owns (an identity
/// or `OWNED BY`; a sequence has one owner, read by its index and probed in `s`, so a sequence a
/// control table owns never counts). That is what the renderer grants it: every tenant table and
/// its identity sequences, read by the policy as the truncate and tenant table checks read them,
/// so the module tables the install creates count without a list.
pub(crate) fn app_own() -> String {
    "(c.oid IN (SELECT s.oid FROM s) OR (c.relkind = 'S' \
     AND (SELECT d.refobjid FROM pg_depend AS d \
     WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid \
     AND d.refclassid = 'pg_class'::regclass AND d.deptype IN ('a', 'i') \
     ORDER BY d.refobjid LIMIT 1) IN (SELECT s.oid FROM s)))"
        .to_owned()
}

/// The control role's own relations, as a condition on `c`: the control relations
/// ([`control_relation`], the names bound at `$list`).
pub(crate) fn control_own(list: usize) -> String {
    control_relation("c", list)
}

/// A role's own functions, as a condition on `f` (a `pg_proc` row): those named in the JSON array
/// bound at `$list` ([`functions`]), resolved in the framework schema as [`named_relations`] reads
/// relations, or carrying [`FUNCTION_MARK`] while marks count (`k`, [`outside`]).
fn own_functions(list: usize) -> String {
    format!(
        "(f.oid = ANY (ARRAY(SELECT x FROM (SELECT \
         to_regprocedure(format('%I.%s', current_schema(), s))::oid AS x \
         FROM jsonb_array_elements_text(${list}::jsonb) AS s) AS l WHERE x IS NOT NULL)) \
         OR f.oid IN (SELECT k.objoid FROM k WHERE k.classoid = 'pg_proc'::regclass))"
    )
}

/// The scalar subquery of an own set check: the first thing outside the role's own set that the
/// role named by the SQL expression `who`, a role it is a member of in any way
/// (`pg_has_role(.., 'MEMBER')`, with or without `INHERIT` or `SET`, an `ADMIN`-only membership
/// included), or `PUBLIC` holds a right on (`view v`, `function f(integer)`, `large object 7`,
/// `parameter p`, `foreign server s`, `foreign-data wrapper w`), and failing that the first role it
/// is a member of (`membership of r`); `NULL` when there is none.
/// Only objects users made count (an oid at or above 16384, `FirstNormalObjectId`, never another
/// session's temporary schema), whatever their schema: a view or definer put in
/// `information_schema` or `pg_catalog` counts.
///
/// - Tables, partitioned tables, views, materialized views and foreign tables: any table right
///   ([`TABLE_RIGHTS`]) or column right ([`COLUMN_RIGHTS`]); sequences: [`SEQUENCE_RIGHTS`].
///   `has_table_privilege` and its kin count `PUBLIC`'s grants and the predefined roles
///   (`pg_read_all_data`, `pg_write_all_data`, `pg_maintain`). The rights `PUBLIC` was given when
///   the `pg_stat_statements` extension made its two views (`pg_init_privs`) are every role's by
///   design and are left out, for those two views of that extension only (`pg_depend`); one
///   granted to `PUBLIC` later counts. The cheap test runs first: the per-right reading only for
///   those two views.
/// - Functions and procedures: `EXECUTE` granted to the role or a role it is a member of (or its
///   ownership), whatever the function; through `PUBLIC` only for a definer: a `SECURITY DEFINER`
///   function, or an aggregate one of whose support functions is one (the aggregate runs them as
///   their owner). A function runs with its caller's rights otherwise, and `PUBLIC` may execute
///   every function by default (pgvector's and the other extensions' included), so `PUBLIC`'s
///   `EXECUTE` on an invoker gives nothing (the default privilege check of the role statements
///   treats it the same way); the framework's own functions revoke it.
/// - Large objects: any right, the role's, a membership's or `PUBLIC`'s, or their ownership.
/// - Configuration parameters (`pg_parameter_acl`: `SET` or `ALTER SYSTEM` granted on one), foreign
///   servers and foreign-data wrappers (`USAGE`, or their ownership): any right, the role's, a
///   membership's or `PUBLIC`'s. `SET` on `session_replication_role` turns off every foreign key's
///   triggers, `ALTER SYSTEM` on `archive_command` runs a shell command; neither role needs any.
/// - Memberships: the framework roles are members of no role, so any membership counts, after
///   every object (an object reached through it is named first).
/// - `own` is the role's own relations as a condition on `c` ([`app_own`], [`control_own`]), and
///   `with` the further `WITH` items it reads (`, s AS ..`, [`app_tables`]; empty for none); the
///   JSON array bound at `$functions` names its functions ([`functions`]), and a function carrying
///   [`FUNCTION_MARK`] is in every role's set while marks count. A name that does not resolve is
///   left out, never matched.
/// - An object the role or a role it is a member of owns is never in its own set: an owner holds
///   every right and may write a mark itself (`COMMENT ON` needs ownership), so an owned definer is
///   found whatever its name or mark.
/// - Marks (`k`) count only when the boolean bound at `$newer` is true (the ledger holds a
///   migration this binary does not know: a newer release migrated, as the across role's check
///   reads it), and only on objects in the framework schema (the current schema, `fs`); otherwise
///   the sets are this binary's names alone, so a mark written on a steady schema widens nothing.
///
/// The memberships and the marked objects (`k`, [`CONTROL_MARK`] and [`FUNCTION_MARK`]) are read
/// once, each a materialized list of a few rows; each relation is first tested against the own
/// set, so a tenant table costs a few index probes.
pub(crate) fn outside(who: &str, with: &str, own: &str, functions: usize, newer: usize) -> String {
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
    let own_functions = own_functions(functions);
    let others = other_rights("a.grantee IN (SELECT oid FROM m)");
    format!(
        "(WITH m AS MATERIALIZED (SELECT r.oid FROM pg_roles AS r \
         WHERE pg_has_role({who}, r.oid, 'MEMBER')), \
         fs AS MATERIALIZED (SELECT n.oid FROM pg_namespace AS n WHERE n.nspname = current_schema()), \
         k AS MATERIALIZED (SELECT d.objoid, d.classoid FROM pg_description AS d \
         WHERE ${newer}::bool AND d.objsubid = 0 \
         AND d.description IN ('{CONTROL_MARK}', '{FUNCTION_MARK}') \
         AND (d.classoid = 'pg_class'::regclass AND EXISTS (SELECT 1 FROM pg_class AS kc \
         WHERE kc.oid = d.objoid AND kc.relnamespace IN (SELECT oid FROM fs)) \
         OR d.classoid = 'pg_proc'::regclass AND EXISTS (SELECT 1 FROM pg_proc AS kp \
         WHERE kp.oid = d.objoid AND kp.pronamespace IN (SELECT oid FROM fs)))){with} \
         SELECT o.name FROM (\
         SELECT 0 AS rank, format('%s %s', CASE c.relkind WHEN 'v' THEN 'view' \
         WHEN 'm' THEN 'materialized view' WHEN 'S' THEN 'sequence' \
         WHEN 'f' THEN 'foreign table' ELSE 'table' END, c.oid::regclass) AS name \
         FROM pg_class AS c \
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') AND c.oid >= 16384 \
         AND NOT pg_is_other_temp_schema(c.relnamespace) \
         AND CASE WHEN {own} AND c.relowner NOT IN (SELECT oid FROM m) THEN false \
         WHEN NOT EXISTS (SELECT 1 FROM m WHERE CASE WHEN c.relkind = 'S' \
         THEN has_sequence_privilege(m.oid, c.oid, '{sequence}') \
         ELSE has_table_privilege(m.oid, c.oid, '{table}') \
         OR has_any_column_privilege(m.oid, c.oid, '{column}') END) THEN false \
         WHEN NOT (c.relkind = 'v' AND c.relname IN ('pg_stat_statements', 'pg_stat_statements_info') \
         AND EXISTS (SELECT 1 FROM pg_depend AS e JOIN pg_extension AS x ON x.oid = e.refobjid \
         WHERE e.classid = 'pg_class'::regclass AND e.objid = c.oid \
         AND e.refclassid = 'pg_extension'::regclass AND e.deptype = 'e' \
         AND x.extname = 'pg_stat_statements' AND x.extnamespace = c.relnamespace)) THEN true \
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
         SELECT 0, format('function %s', f.oid::regprocedure) FROM pg_proc AS f \
         WHERE f.oid >= 16384 AND NOT pg_is_other_temp_schema(f.pronamespace) \
         AND CASE WHEN {own_functions} AND f.proowner NOT IN (SELECT oid FROM m) THEN false \
         ELSE EXISTS (SELECT 1 FROM aclexplode(coalesce(f.proacl, acldefault('f', f.proowner))) AS a \
         WHERE a.grantee IN (SELECT oid FROM m) OR (a.grantee = 0 AND (f.prosecdef \
         OR (f.prokind = 'a' AND EXISTS (SELECT 1 FROM pg_aggregate AS g \
         JOIN pg_proc AS s ON s.oid IN (g.aggtransfn::oid, g.aggfinalfn::oid, g.aggcombinefn::oid, \
         g.aggserialfn::oid, g.aggdeserialfn::oid, g.aggmtransfn::oid, g.aggminvtransfn::oid, \
         g.aggmfinalfn::oid) WHERE g.aggfnoid = f.oid AND s.prosecdef))))) END \
         UNION ALL {others} UNION ALL \
         SELECT 1, format('membership of %s', quote_ident(r.rolname)) FROM m \
         JOIN pg_roles AS r ON r.oid = m.oid WHERE r.rolname::text <> ({who})::text\
         ) AS o ORDER BY o.rank, o.name LIMIT 1)"
    )
}

/// The rows (`rank` 0, a name) of the rights no framework role needs on objects that are not
/// relations or functions: any right on a large object, a configuration parameter (`SET` or
/// `ALTER SYSTEM`), a foreign server or a foreign-data wrapper, held by `PUBLIC` or by a grantee
/// `grantee` (an SQL condition on the `aclexplode` row `a`) accepts, or their ownership. Shared by
/// [`outside`] and the audit role's check (`crate::audit_role`), so both judge them alike.
pub(crate) fn other_rights(grantee: &str) -> String {
    format!(
        "SELECT 0, format('large object %s', l.oid) FROM pg_largeobject_metadata AS l \
         WHERE EXISTS (SELECT 1 FROM aclexplode(coalesce(l.lomacl, acldefault('L', l.lomowner))) AS a \
         WHERE a.grantee = 0 OR {grantee}) \
         UNION ALL \
         SELECT 0, format('parameter %s', pa.parname) FROM pg_parameter_acl AS pa \
         WHERE EXISTS (SELECT 1 FROM aclexplode(pa.paracl) AS a \
         WHERE a.grantee = 0 OR {grantee}) \
         UNION ALL \
         SELECT 0, format('foreign server %s', quote_ident(fv.srvname)) FROM pg_foreign_server AS fv \
         WHERE EXISTS (SELECT 1 FROM aclexplode(coalesce(fv.srvacl, acldefault('S', fv.srvowner))) AS a \
         WHERE a.grantee = 0 OR {grantee}) \
         UNION ALL \
         SELECT 0, format('foreign-data wrapper %s', quote_ident(fw.fdwname)) \
         FROM pg_foreign_data_wrapper AS fw \
         WHERE EXISTS (SELECT 1 FROM aclexplode(coalesce(fw.fdwacl, acldefault('F', fw.fdwowner))) AS a \
         WHERE a.grantee = 0 OR {grantee})"
    )
}

/// [`functions`]`(holder)` less the writers whose migration `ids` (the migrations of the lists
/// compared) do not hold: what those lists grant the role when they are complete, the set the
/// tests compare [`granted`] with both ways while a writer's migration is still to come
/// (docs/decisions.md 7.7 "Readers one release ahead").
#[must_use]
pub fn due_functions(holder: Holder, ids: &[&str]) -> Vec<String> {
    let pending: Vec<String> = crate::ddl::WRITERS
        .iter()
        .filter(|w| w.holders.contains(&holder) && !ids.contains(&w.migration))
        .map(crate::ddl::Writer::signature)
        .collect();
    functions(holder)
        .into_iter()
        .filter(|f| !pending.contains(f))
        .collect()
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
                generated: crate::ddl::Generated::Always,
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
    /// wave guard, the delete jobs' listing, the parked jobs' listing, the money functions, the
    /// listing of the tenants behind a release, the number key, the host change log's trigger function
    /// and the relaxed view's guard.
    fn zn_sql_function_ops() -> Result<Vec<DdlOp>> {
        let (app, across) = (role("zn_app")?, role("zn_across")?);
        let mut ops: Vec<DdlOp> = crate::across::framework_migrations(&app, &across)?
            .into_iter()
            .chain(crate::across::held_migrations(&app, &across)?)
            .chain(crate::wave::framework_migrations(&app)?)
            .chain(crate::cascade::tenant_migrations(&app, &across)?)
            .chain(crate::across::parked_migrations(&app, &across)?)
            .chain(crate::money::framework_migrations(&app)?)
            .chain(crate::across::behind_migrations(&app, &across)?)
            .chain(crate::num_key::framework_migrations(&app)?)
            .flat_map(|m| m.ops)
            .collect();
        ops.extend(super::super::changes::tenant_changes(&role("zn_control")?)?);
        ops.push(super::super::relaxed_guard(&app)?);
        Ok(ops)
    }

    #[test]
    fn the_function_sets_are_what_the_ops_grant_each_role() -> Result {
        let ops = zn_sql_function_ops()?;
        let app = granted(&ops, "zn_app");
        // No list of W0 creates a writer: the set holds zn_audit_append before any op grants it.
        assert_eq!(app.functions, due_functions(Holder::App, &[]));
        assert!(functions(Holder::App).contains(&"zn_audit_append(bytea)".to_owned()));
        assert_eq!(
            due_functions(Holder::App, &[crate::ddl::AUDIT_LOG_MIGRATION]),
            functions(Holder::App)
        );
        assert_eq!(
            functions(Holder::Operator),
            [
                "zn_control_audit_append(bytea[])",
                "zn_tenant_create(text, text, int4, bytea)",
                "zn_tenant_move(text, int8[], int4, bytea[])",
            ]
        );
        assert_eq!(due_functions(Holder::Operator, &[]), Vec::<String>::new());
        assert_eq!(granted(&ops, "zn_operator"), Granted::default());
        assert_eq!(
            app.functions,
            [
                "zn_behind_tenants(int8, int8, int4)",
                "zn_cascade_tenants(text[], int8, int4)",
                "zn_due_tenants(int8, int8, int8, int4, int4)",
                "zn_guard(int8[], text, int4, int4)",
                "zn_held_tenants(int8, int4)",
                "zn_money_d(int8)",
                "zn_money_fit(numeric, int8, int4)",
                "zn_money_mixed(bool, int8, int4)",
                "zn_num_key(numeric)",
                "zn_parked_tenants(int8, int4)",
                "zn_pow10(int4)",
                "zn_queue_depth(int4)",
                "zn_raise_numeric(text, int8)",
                "zn_relaxed_guard(text)",
                "zn_unit10(int4)",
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
        let tables = app_tables(2, 3);
        assert!(
            tables.starts_with(", s AS MATERIALIZED (SELECT t.oid FROM pg_class AS t WHERE"),
            "{tables}"
        );
        assert!(
            tables.contains("$2::jsonb") && tables.contains("$3::text") && !tables.contains("$4"),
            "{tables}"
        );
        assert!(
            tables.contains(
                "to_regclass(format('%I.%I', current_schema(), n)) WHERE nc.relkind IN ('r', 'p', 'S')"
            ),
            "{tables}"
        );
        assert!(tables.contains("t.relforcerowsecurity"), "{tables}");
        assert!(
            tables.contains("q.polpermissive AND q.polname <> $3::text"),
            "{tables}"
        );
        // The reviewed trigger of a number's key is left out by its whole definition; any other, and one the
        // condition cannot judge (null), keeps the table out of the set.
        assert!(
            tables.contains(&format!(
                "NOT g.tgisinternal AND {} IS NOT TRUE",
                crate::num_key::reviewed("g")
            )),
            "{tables}"
        );
        assert!(tables.contains("FROM pg_rewrite AS w"), "{tables}");
        assert!(
            tables.contains(
                "t.oid IN (SELECT k.objoid FROM k WHERE k.classoid = 'pg_class'::regclass)"
            ),
            "{tables}"
        );
        let app = app_own();
        assert!(
            app.starts_with("(c.oid IN (SELECT s.oid FROM s) OR"),
            "{app}"
        );
        assert!(!app.contains('$'), "{app}");
        assert!(app.contains("d.deptype IN ('a', 'i')"), "{app}");
        let control = control_own(4);
        assert!(control.starts_with("(c.oid = ANY (ARRAY("), "{control}");
        assert!(control.contains("$4::jsonb"), "{control}");
        assert!(
            control.contains("cd.refobjid IN (SELECT k.objoid FROM k"),
            "{control}"
        );
        let sql = outside("$1::text", &tables, &app, 4, 5);
        assert!(
            sql.contains(&format!("(SELECT oid FROM fs)))){tables} SELECT o.name")),
            "{sql}"
        );
        assert!(sql.starts_with("(WITH m AS MATERIALIZED"), "{sql}");
        assert!(
            sql.contains("pg_has_role($1::text, r.oid, 'MEMBER')"),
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
        assert!(sql.contains("(a.grantee = 0 AND (f.prosecdef"), "{sql}");
        assert!(sql.contains("g.aggfnoid = f.oid AND s.prosecdef"), "{sql}");
        assert!(
            sql.contains(&format!(
                "d.description IN ('{CONTROL_MARK}', '{FUNCTION_MARK}')"
            )),
            "{sql}"
        );
        assert!(
            sql.contains(
                "f.oid IN (SELECT k.objoid FROM k WHERE k.classoid = 'pg_proc'::regclass)"
            ),
            "{sql}"
        );
        assert!(
            sql.contains("c.oid >= 16384") && sql.contains("f.oid >= 16384"),
            "{sql}"
        );
        assert!(sql.contains("FROM pg_largeobject_metadata AS l"), "{sql}");
        assert!(sql.contains("'membership of %s'"), "{sql}");
        assert!(
            sql.ends_with(") AS o ORDER BY o.rank, o.name LIMIT 1)"),
            "{sql}"
        );
        // The marks are quoted as they stand.
        for mark in [CONTROL_MARK, FUNCTION_MARK] {
            assert!(
                mark.bytes().all(|b| b.is_ascii_lowercase() || b == b' '),
                "{mark}"
            );
        }
    }

    #[test]
    fn marks_count_only_when_newer_and_owners_parameters_and_foreign_access_are_judged() {
        let (tables, app) = (app_tables(2, 3), app_own());
        let sql = outside("$1::text", &tables, &app, 4, 5);
        assert!(sql.contains("WHERE $5::bool AND d.objsubid = 0"), "{sql}");
        assert!(sql.contains("n.nspname = current_schema()"), "{sql}");
        assert!(
            sql.contains("to_regprocedure(format('%I.%s', current_schema(), s))")
                && sql.contains("WHERE x IS NOT NULL"),
            "{sql}"
        );
        assert!(
            sql.contains(&format!(
                "CASE WHEN {app} AND c.relowner NOT IN (SELECT oid FROM m) THEN false"
            )),
            "{sql}"
        );
        assert!(
            sql.contains("AND f.proowner NOT IN (SELECT oid FROM m) THEN false"),
            "{sql}"
        );
        assert!(
            sql.contains("f.oid >= 16384 AND NOT pg_is_other_temp_schema(f.pronamespace)"),
            "{sql}"
        );
        assert!(sql.contains("FROM pg_parameter_acl AS pa"), "{sql}");
        assert!(sql.contains("acldefault('S', fv.srvowner)"), "{sql}");
        assert!(sql.contains("acldefault('F', fw.fdwowner)"), "{sql}");
    }
}
