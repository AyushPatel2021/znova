//! The audit role's start check (docs/decisions.md 7.7 "Writer definers", "Start checks"): the role
//! that owns the writer definers ([`crate::ddl::WRITERS`], `ZN_AUDIT_ROLE`) must be fit to own them
//! (`ZN-H665`) and its writers must be in place, with nothing else owned (`ZN-H666`).
//!
//! Fit means: `NOLOGIN`, no superuser, no `BYPASSRLS`, `CREATEROLE`, `CREATEDB` or `REPLICATION`;
//! neither the application nor the control role, and a member of no role; no member, direct or
//! through other roles, with or without `INHERIT` or `SET`, but the database owner and superusers
//! (a role that can `SET ROLE` to it gets its `INSERT (name)` and state `UPDATE` on `zn_tenant`
//! without any writer); owning no relation or schema; and holding no right outside its exact set
//! ([`AUDIT_RIGHTS`], its own or through `PUBLIC`): on tables only the listed rights, on functions
//! `EXECUTE` of its own writers alone, no right on a large object, parameter, foreign server or
//! wrapper, and `CREATE` in no schema nor the database; on the objects `initdb` made (catalog
//! tables, built-in functions, ...) no grant to it at all. `USAGE` on a schema gives nothing by
//! itself and is not judged.
//!
//! In place means: every writer whose migration the ledger holds exists by its identity signature
//! in the framework schema (the current schema), owned by the role, `SECURITY DEFINER`, `plpgsql`,
//! with the fixed search path, the entry's result, and `EXECUTE` for no role but the audit role and
//! the entry's holders ([`crate::ddl::Writer::holders`]; never `PUBLIC`); a writer that exists is
//! held to the same even before the ledger names it. The role owns nothing else. A body
//! is never judged: a later release may replace one in place.
//!
//! While a newer release migrated (`newer`, the ledger holds a migration this binary does not
//! know), a definer the role owns in the current schema with the fixed search path outside this
//! binary's list is that release's reviewed addition, and a writer missing is one it replaced: both
//! are tolerated and named ([`AuditRole::Newer`]), as 7.1 tolerates the across role's. While the
//! ledger holds no migration that creates a writer, a missing role passes, so the check ships before
//! the role is needed.
//!
//! Round trips: one statement on a reader, sent together with the across role's check, so the start
//! pays no round trip for it.

use crate::append_only::Holder;
use crate::db::{Db, Row};
use crate::ddl::{SEARCH_PATH, WRITERS, Writer};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{Statement, Value};

/// The audit role a deployment creates unless `ZN_AUDIT_ROLE` names another.
pub const DEFAULT_AUDIT_ROLE: &str = "zn_audit";

/// One right of the audit role's exact set: `right` on `table` (in the framework schema), on the
/// whole table, or only on `columns` when there are some.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditRight {
    pub table: &'static str,
    pub right: &'static str,
    pub columns: &'static [&'static str],
}

/// The state columns of `zn_tenant` the audit role's writers update (7.7 "The audit role's rights,
/// exactly"); never `name`.
pub const TENANT_STATE_COLUMNS: [&str; 6] = [
    "status",
    "status_at",
    "trial_ends_at",
    "closed_at",
    "delete_after",
    "closed_from",
];

/// The audit role's exact set on tables (docs/decisions.md 7.7 "The audit role's rights, exactly"),
/// an allowlist like 7.1's own sets: appends to both audit logs, reads and updates of their heads
/// (row-level security still scopes the tenant log's to `zn.tenant_id`), the tenant row's name on
/// insert and its state columns on update, the hosts' reads and inserts, and the change log's
/// inserts. Nothing on `zn_tenant__id__seq` (an identity column's insert needs no right on it), no
/// `DELETE` anywhere.
pub const AUDIT_RIGHTS: &[AuditRight] = &[
    AuditRight {
        table: "zn_audit",
        right: "INSERT",
        columns: &[],
    },
    AuditRight {
        table: "zn_audit_head",
        right: "SELECT",
        columns: &[],
    },
    AuditRight {
        table: "zn_audit_head",
        right: "UPDATE",
        columns: &[],
    },
    AuditRight {
        table: "zn_control_audit",
        right: "INSERT",
        columns: &[],
    },
    AuditRight {
        table: "zn_control_audit_head",
        right: "SELECT",
        columns: &[],
    },
    AuditRight {
        table: "zn_control_audit_head",
        right: "UPDATE",
        columns: &[],
    },
    AuditRight {
        table: "zn_tenant",
        right: "SELECT",
        columns: &[],
    },
    AuditRight {
        table: "zn_tenant",
        right: "INSERT",
        columns: &["name"],
    },
    AuditRight {
        table: "zn_tenant",
        right: "UPDATE",
        columns: &TENANT_STATE_COLUMNS,
    },
    AuditRight {
        table: "zn_tenant_host",
        right: "SELECT",
        columns: &[],
    },
    AuditRight {
        table: "zn_tenant_host",
        right: "INSERT",
        columns: &[],
    },
    AuditRight {
        table: "zn_tenant_change",
        right: "INSERT",
        columns: &[],
    },
];

/// The audit role as the application pool sees it ([`Db::audit_role`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditRole {
    /// No role of that name exists: fine while no writer is due, refused once one is.
    Missing,
    /// Fit, its writers in place, nothing else owned.
    Fit,
    /// Fit, and a newer release migrated: these definers it owns (`schema.name(types)`) outside this
    /// binary's list, and these writers of the list missing (`name(types) (missing)`), are that
    /// release's (at least one, by name).
    Newer(Vec<String>),
    /// The first thing that makes it unfit to own the writers (`ZN-H665`).
    Unfit(AuditUnfit),
    /// The first writer out of place or other object it owns (`ZN-H666`).
    Writers(WriterProblem),
}

/// Why a role may not own the writer definers (`ZN-H665`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditUnfit {
    Login,
    Superuser,
    BypassRls,
    CreateRole,
    CreateDb,
    Replication,
    /// It is the connected (application) role.
    IsApp,
    /// It is the control role.
    IsControl,
    /// It is a member of this role.
    MemberOf(String),
    /// This role, neither the database owner nor a superuser, is its member (in any way).
    Member(String),
    /// It owns this relation (`schema.name`) or schema (`schema name`).
    Owns(String),
    /// It holds this right outside its set (`INSERT on zn_x`, `UPDATE (name) on zn_tenant`,
    /// `function f(integer)`, `CREATE on schema s`, ...), its own or through `PUBLIC`.
    Right(String),
}

impl std::fmt::Display for AuditUnfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Login => f.write_str("it can log in (it must be NOLOGIN)"),
            Self::Superuser => f.write_str("it is a superuser"),
            Self::BypassRls => f.write_str("it has BYPASSRLS"),
            Self::CreateRole => f.write_str("it has CREATEROLE"),
            Self::CreateDb => f.write_str("it has CREATEDB"),
            Self::Replication => f.write_str("it has REPLICATION"),
            Self::IsApp => f.write_str("it is the application role"),
            Self::IsControl => f.write_str("it is the control role"),
            Self::MemberOf(role) => write!(f, "it is a member of {role:?}"),
            Self::Member(role) => write!(
                f,
                "{role:?} is its member and could act as it (only the database owner or a \
                 superuser may be)"
            ),
            Self::Owns(object) => write!(f, "it owns {object}"),
            Self::Right(right) => write!(
                f,
                "it holds {right}, outside its exact set (docs/decisions.md 7.7 \"The audit role's \
                 rights, exactly\"); revoke it, from PUBLIC too"
            ),
        }
    }
}

/// A writer out of place, or another object the audit role owns (`ZN-H666`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriterProblem {
    /// This writer (`name(types)`) the ledger says exists is missing.
    Missing(String),
    /// This writer (`name(types)`) is unlike its entry: the reason.
    Unlike { writer: String, why: String },
    /// It owns this other object (as `pg_describe_object` names it).
    Owns(String),
}

impl std::fmt::Display for WriterProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(writer) => write!(
                f,
                "the writer {writer} is missing although the ledger holds the migration that \
                 creates it"
            ),
            Self::Unlike { writer, why } => write!(
                f,
                "the writer {writer} is unlike its entry: {why} (docs/decisions.md 7.7 \"Writer \
                 definers\")"
            ),
            Self::Owns(object) => write!(
                f,
                "it owns {object}, which is not one of the reviewed writers"
            ),
        }
    }
}

/// The relation rights judged ([`AUDIT_RIGHTS`] allows some): table and sequence rights, then the
/// column rights a table-level grant does not already hold.
const TABLE_RIGHTS: &str = "ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', 'REFERENCES', \
     'TRIGGER', 'MAINTAIN']";
const SEQUENCE_RIGHTS: &str = "ARRAY['USAGE', 'SELECT', 'UPDATE']";
const COLUMN_RIGHTS: &str = "ARRAY['SELECT', 'INSERT', 'UPDATE', 'REFERENCES']";

/// The rights granted to the role `r` itself on the objects `initdb` made (an oid below 16384: the
/// catalog tables and their columns, the built-in functions, types, languages and schemas), each as
/// [`outside`] names it. None is in [`AUDIT_RIGHTS`], so every such grant is outside the set, with no
/// exception; `USAGE` on a schema gives nothing by itself and is left out, as above. `PUBLIC`'s
/// rights there are every role's by design and not judged.
const SYSTEM_GRANTS: &str = "SELECT format('%s on %s', a.privilege_type, c.oid::regclass) \
     FROM pg_class AS c CROSS JOIN LATERAL aclexplode(c.relacl) AS a \
     WHERE c.oid < 16384 AND a.grantee = r.oid \
     UNION ALL SELECT format('%s (%s) on %s', a.privilege_type, quote_ident(t.attname), \
     t.attrelid::regclass) FROM pg_attribute AS t CROSS JOIN LATERAL aclexplode(t.attacl) AS a \
     WHERE t.attrelid < 16384 AND t.attacl IS NOT NULL AND a.grantee = r.oid \
     UNION ALL SELECT format('function %s', f.oid::regprocedure) \
     FROM pg_proc AS f CROSS JOIN LATERAL aclexplode(f.proacl) AS a \
     WHERE f.oid < 16384 AND a.grantee = r.oid \
     UNION ALL SELECT format('%s on type %s', a.privilege_type, y.oid::regtype) \
     FROM pg_type AS y CROSS JOIN LATERAL aclexplode(y.typacl) AS a \
     WHERE y.oid < 16384 AND a.grantee = r.oid \
     UNION ALL SELECT format('%s on language %s', a.privilege_type, quote_ident(l.lanname)) \
     FROM pg_language AS l CROSS JOIN LATERAL aclexplode(l.lanacl) AS a \
     WHERE l.oid < 16384 AND a.grantee = r.oid \
     UNION ALL SELECT format('%s on schema %s', a.privilege_type, quote_ident(n.nspname)) \
     FROM pg_namespace AS n CROSS JOIN LATERAL aclexplode(n.nspacl) AS a \
     WHERE n.oid < 16384 AND a.grantee = r.oid AND a.privilege_type <> 'USAGE' ";

/// The first right the role `r` (a `pg_roles` row) holds outside [`AUDIT_RIGHTS`] (its JSON bound at
/// `$rights`, `[{"t", "r", "c"}]`), its own or `PUBLIC`'s, as text; `NULL` when none. Relations are
/// those users made (an oid at or above 16384, never another session's temporary schema), first
/// filtered by one cheap probe each, so only the few with any right are read right by right; on the
/// objects `initdb` made, the role's own grants are read ([`SYSTEM_GRANTS`]).
/// `PUBLIC`'s rights on the two views of `pg_stat_statements` that the extension gave it are every
/// role's by design and left out, as the own set checks leave them out.
fn outside(rights: usize) -> String {
    let others = crate::control::other_rights("a.grantee = r.oid");
    let system = SYSTEM_GRANTS;
    format!(
        "(WITH al AS MATERIALIZED (SELECT to_regclass(format('%I.%I', current_schema(), e->>'t')) AS rel, \
         e->>'r' AS name, e->'c' AS cols FROM jsonb_array_elements(${rights}::jsonb) AS e), \
         h AS MATERIALIZED (SELECT c.oid, c.relkind FROM pg_class AS c \
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') AND c.oid >= 16384 \
         AND NOT pg_is_other_temp_schema(c.relnamespace) \
         AND CASE WHEN c.relkind = 'S' THEN has_sequence_privilege(r.oid, c.oid, 'USAGE, SELECT, UPDATE') \
         ELSE has_table_privilege(r.oid, c.oid, \
         'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER, MAINTAIN') \
         OR has_any_column_privilege(r.oid, c.oid, 'SELECT, INSERT, UPDATE, REFERENCES') END) \
         SELECT o.name FROM (\
         SELECT format('%s on %s', p.name, h.oid::regclass) AS name FROM h \
         CROSS JOIN unnest(CASE WHEN h.relkind = 'S' THEN {SEQUENCE_RIGHTS} ELSE {TABLE_RIGHTS} END) \
         AS p (name) \
         WHERE CASE WHEN h.relkind = 'S' THEN has_sequence_privilege(r.oid, h.oid, p.name) \
         ELSE has_table_privilege(r.oid, h.oid, p.name) END \
         AND NOT EXISTS (SELECT 1 FROM al WHERE al.rel = h.oid AND al.name = p.name \
         AND jsonb_array_length(al.cols) = 0) \
         AND NOT {extension} \
         UNION ALL \
         SELECT format('%s (%s) on %s', p.name, quote_ident(t.attname), h.oid::regclass) FROM h \
         JOIN pg_attribute AS t ON t.attrelid = h.oid AND t.attnum > 0 AND NOT t.attisdropped \
         CROSS JOIN unnest({COLUMN_RIGHTS}) AS p (name) \
         WHERE h.relkind <> 'S' AND NOT has_table_privilege(r.oid, h.oid, p.name) \
         AND has_column_privilege(r.oid, h.oid, t.attnum, p.name) \
         AND NOT EXISTS (SELECT 1 FROM al WHERE al.rel = h.oid AND al.name = p.name \
         AND (jsonb_array_length(al.cols) = 0 OR al.cols ? t.attname::text)) \
         UNION ALL \
         SELECT format('function %s', f.oid::regprocedure) FROM pg_proc AS f \
         WHERE f.oid >= 16384 AND NOT pg_is_other_temp_schema(f.pronamespace) AND f.proowner <> r.oid \
         AND EXISTS (SELECT 1 FROM aclexplode(coalesce(f.proacl, acldefault('f', f.proowner))) AS a \
         WHERE a.grantee = r.oid OR (a.grantee = 0 AND (f.prosecdef \
         OR (f.prokind = 'a' AND EXISTS (SELECT 1 FROM pg_aggregate AS g \
         JOIN pg_proc AS s ON s.oid IN (g.aggtransfn::oid, g.aggfinalfn::oid, g.aggcombinefn::oid, \
         g.aggserialfn::oid, g.aggdeserialfn::oid, g.aggmtransfn::oid, g.aggminvtransfn::oid, \
         g.aggmfinalfn::oid) WHERE g.aggfnoid = f.oid AND s.prosecdef))))) \
         UNION ALL \
         SELECT format('CREATE on schema %s', quote_ident(n.nspname)) FROM pg_namespace AS n \
         WHERE n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' \
         AND has_schema_privilege(r.oid, n.oid, 'CREATE') \
         UNION ALL \
         SELECT 'CREATE on the database' WHERE has_database_privilege(r.oid, current_database(), 'CREATE') \
         UNION ALL {system}\
         UNION ALL SELECT x.name FROM ({others}) AS x (rank, name)\
         ) AS o ORDER BY o.name LIMIT 1)",
        extension = "(h.relkind = 'v' AND EXISTS (SELECT 1 FROM pg_class AS v \
         WHERE v.oid = h.oid AND v.relname IN ('pg_stat_statements', 'pg_stat_statements_info')) \
         AND EXISTS (SELECT 1 FROM pg_depend AS e JOIN pg_extension AS x ON x.oid = e.refobjid \
         WHERE e.classid = 'pg_class'::regclass AND e.objid = h.oid \
         AND e.refclassid = 'pg_extension'::regclass AND e.deptype = 'e' \
         AND x.extname = 'pg_stat_statements') \
         AND has_table_privilege('public', h.oid, p.name) \
         AND EXISTS (SELECT 1 FROM pg_init_privs AS i CROSS JOIN LATERAL aclexplode(i.initprivs) AS a \
         WHERE i.objoid = h.oid AND i.classoid = 'pg_class'::regclass AND i.objsubid = 0 \
         AND a.grantee = 0 AND a.privilege_type = p.name))",
    )
}

/// The writers of `$writers` (`[{"sig", "result", "migration", "holders"}]`) resolved in the
/// framework schema (`w`: the entry, `oid` null when missing), with `due`: the ledger (`$applied`,
/// the writer migrations it holds) names the migration that creates it, and `allowed`: the roles its
/// holders name, which may execute it besides its owner. `app` is the connected (application) role,
/// `owner` the database owner, `control` the control role (`$2`), `operator` the operator role
/// (`$operator`, null until a binary names it: then no role is that holder, and a grant to any is
/// refused).
fn writers_cte(writers: usize, applied: usize, operator: usize) -> String {
    format!(
        "w AS MATERIALIZED (SELECT e->>'sig' AS sig, e->>'result' AS result, \
         to_regprocedure(format('%I.%s', current_schema(), e->>'sig'))::oid AS oid, \
         (e->>'migration') IN (SELECT jsonb_array_elements_text(${applied}::jsonb)) AS due, \
         ARRAY(SELECT g.oid FROM jsonb_array_elements_text(e->'holders') AS h (name) \
         JOIN pg_roles AS g ON g.rolname = CASE h.name WHEN 'app' THEN current_user::text \
         WHEN 'control' THEN $2::text WHEN 'operator' THEN ${operator}::text \
         WHEN 'owner' THEN (SELECT pg_get_userbyid(d.datdba)::text FROM pg_database AS d \
         WHERE d.datname = current_database()) END) AS allowed \
         FROM jsonb_array_elements(${writers}::jsonb) AS e)"
    )
}

/// The roles that are members of the role whose oid is `role`, directly or through other roles,
/// with or without `INHERIT` or `SET`, the database owner and superusers aside: one column,
/// `rolname`. Read from `pg_auth_members` alone, never `pg_has_role`: that makes every superuser a
/// member of every role, read from the catalog as it is now, while `pg_roles` is read at the
/// statement's snapshot, so a role made superuser and back during the statement could be counted a
/// member without being one (parallel tests failed that way).
pub(crate) fn members(role: &str) -> String {
    format!(
        "WITH RECURSIVE up (oid) AS (SELECT a.member FROM pg_auth_members AS a \
         WHERE a.roleid = {role} UNION SELECT a.member FROM pg_auth_members AS a \
         JOIN up ON a.roleid = up.oid) \
         SELECT m.rolname FROM up JOIN pg_roles AS m ON m.oid = up.oid \
         WHERE m.oid <> {role} AND NOT m.rolsuper \
         AND m.oid <> (SELECT d.datdba FROM pg_database AS d WHERE d.datname = current_database())"
    )
}

/// The audit role's check: one row, or none when no role is named `$1`. `$1` the role, `$2` the
/// control role, `$3` the writers ([`WRITERS`] as JSON), `$4` the writer migrations the ledger
/// holds, `$5` the fixed `search_path` setting, `$6` whether a newer release migrated, `$7` the
/// rights ([`AUDIT_RIGHTS`] as JSON), `$8` the operator role (null when unnamed). Columns: 0 can log in, 1 superuser, 2 `BYPASSRLS`, 3
/// `CREATEROLE`, 4 `CREATEDB`, 5 `REPLICATION`, 6 it is the connected (application) role, 7 it is
/// the control role, 8 the first role it is a member of, 9 its first member (in any way) but the
/// database owner and superusers, 10 the first relation or schema it owns, 11 the first right
/// outside its set, 12 the first writer that exists but is unlike its entry, one that a role outside
/// its holders may execute included (`sig`, why), 13 the
/// first writer the ledger names that is missing (null with `$6`), 14 the first other object it
/// owns (in this database or shared), the writers and, with `$6`, the tolerated definers aside, 15
/// with `$6` the tolerated names as a JSON array (null without, and when there is none).
fn statement() -> String {
    let writers = writers_cte(3, 4, 8);
    let outside = outside(7);
    let members = members("r.oid");
    format!(
        "WITH {writers}, \
         tol AS MATERIALIZED (SELECT p.oid, n.nspname || '.' || p.proname || '(' \
         || oidvectortypes(p.proargtypes) || ')' AS name FROM pg_proc AS p \
         JOIN pg_namespace AS n ON n.oid = p.pronamespace JOIN pg_roles AS o ON o.oid = p.proowner \
         WHERE $6::bool AND o.rolname = $1::text AND p.prosecdef AND n.nspname = current_schema() \
         AND p.proconfig = ARRAY[$5::text] AND NOT p.oid IN (SELECT w.oid FROM w WHERE w.oid IS NOT NULL)) \
         SELECT r.rolcanlogin, r.rolsuper, r.rolbypassrls, r.rolcreaterole, r.rolcreatedb, \
         r.rolreplication, r.rolname = current_user, r.rolname = $2::text, \
         (SELECT min(m.rolname)::text FROM pg_roles AS m \
          WHERE m.oid <> r.oid AND pg_has_role(r.oid, m.oid, 'MEMBER')), \
         (SELECT min(x.rolname)::text FROM ({members}) AS x), \
         (SELECT min(x.name) FROM (SELECT format('relation %s', c.oid::regclass) AS name FROM pg_class AS c \
          WHERE c.relowner = r.oid UNION ALL SELECT format('schema %s', quote_ident(n.nspname)) \
          FROM pg_namespace AS n WHERE n.nspowner = r.oid) AS x), \
         {outside}, \
         (SELECT jsonb_build_array(w.sig, CASE WHEN p.proowner <> r.oid THEN 'another role owns it' \
          WHEN NOT p.prosecdef THEN 'it is not SECURITY DEFINER' \
          WHEN p.proconfig IS DISTINCT FROM ARRAY[$5::text] THEN 'it runs with another search path' \
          WHEN p.prolang <> (SELECT l.oid FROM pg_language AS l WHERE l.lanname = 'plpgsql') \
          THEN 'it is not plpgsql' \
          WHEN pg_get_function_result(p.oid) <> w.result \
          THEN format('it returns %s, not %s', pg_get_function_result(p.oid), w.result) \
          WHEN x.who = 0 THEN 'PUBLIC may execute it' \
          ELSE format('%I may execute it, and is none of its holders', pg_get_userbyid(x.who)) END) \
          FROM w JOIN pg_proc AS p ON p.oid = w.oid \
          LEFT JOIN LATERAL (SELECT a.grantee AS who \
          FROM aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) AS a \
          WHERE a.grantee <> r.oid AND NOT a.grantee = ANY (w.allowed) \
          ORDER BY a.grantee <> 0, pg_get_userbyid(a.grantee) LIMIT 1) AS x ON true \
          WHERE NOT (p.proowner = r.oid AND p.prosecdef AND p.proconfig = ARRAY[$5::text] \
          AND p.prolang = (SELECT l.oid FROM pg_language AS l WHERE l.lanname = 'plpgsql') \
          AND pg_get_function_result(p.oid) = w.result AND x.who IS NULL) \
          ORDER BY w.sig LIMIT 1), \
         (SELECT min(w.sig) FROM w WHERE w.due AND w.oid IS NULL AND NOT $6::bool), \
         (SELECT min(pg_describe_object(d.classid, d.objid, d.objsubid)) FROM pg_shdepend AS d \
          WHERE d.refclassid = 'pg_authid'::regclass AND d.refobjid = r.oid AND d.deptype = 'o' \
          AND d.dbid IN (0, (SELECT b.oid FROM pg_database AS b WHERE b.datname = current_database())) \
          AND d.classid NOT IN ('pg_class'::regclass, 'pg_namespace'::regclass) \
          AND NOT (d.classid = 'pg_proc'::regclass AND (d.objid IN (SELECT w.oid FROM w \
          WHERE w.oid IS NOT NULL) OR d.objid IN (SELECT tol.oid FROM tol)))), \
         (SELECT jsonb_agg(x.name ORDER BY x.name) FROM (SELECT tol.name FROM tol UNION ALL \
          SELECT w.sig || ' (missing)' FROM w WHERE $6::bool AND w.due AND w.oid IS NULL) AS x) \
         FROM pg_roles AS r WHERE r.rolname = $1::text"
    )
}

/// The writers as the statement takes them.
fn writers_json() -> serde_json::Value {
    WRITERS
        .iter()
        .map(|w: &Writer| {
            serde_json::json!({
                "sig": w.signature(),
                "result": w.result(),
                "migration": w.migration,
                "holders": w.holders.iter().map(|&h| holder_name(h)).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// A holder as the statement names it ([`writers_cte`]).
fn holder_name(holder: Holder) -> &'static str {
    match holder {
        Holder::App => "app",
        Holder::Control => "control",
        Holder::Operator => "operator",
        Holder::Owner => "owner",
    }
}

/// The rights as the statement takes them.
fn rights_json() -> serde_json::Value {
    AUDIT_RIGHTS
        .iter()
        .map(|r| serde_json::json!({"t": r.table, "r": r.right, "c": r.columns}))
        .collect()
}

/// The migrations of [`WRITERS`], the ones the ledger is asked about.
#[must_use]
pub fn writer_migrations() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = WRITERS.iter().map(|w| w.migration).collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn text(cell: Option<&Option<Value>>) -> Result<Option<String>, DbError> {
    match cell {
        Some(None) => Ok(None),
        Some(Some(Value::Text(t))) => Ok(Some(t.clone())),
        _ => Err(shape()),
    }
}

fn flag(cell: Option<&Option<Value>>) -> Result<bool, DbError> {
    match cell {
        Some(Some(Value::Bool(b))) => Ok(*b),
        _ => Err(shape()),
    }
}

fn shape() -> DbError {
    DbError::Decode("the audit role check has another shape".to_owned())
}

/// The check's answer: the first problem in the order the columns give, or fit.
fn audit_row(rows: &[Row]) -> Result<AuditRole, DbError> {
    let Some(row) = rows.first() else {
        return Ok(AuditRole::Missing);
    };
    let flags = [
        AuditUnfit::Login,
        AuditUnfit::Superuser,
        AuditUnfit::BypassRls,
        AuditUnfit::CreateRole,
        AuditUnfit::CreateDb,
        AuditUnfit::Replication,
        AuditUnfit::IsApp,
        AuditUnfit::IsControl,
    ];
    for (i, unfit) in flags.into_iter().enumerate() {
        if flag(row.get(i))? {
            return Ok(AuditRole::Unfit(unfit));
        }
    }
    let by_name: [fn(String) -> AuditUnfit; 4] = [
        AuditUnfit::MemberOf,
        AuditUnfit::Member,
        AuditUnfit::Owns,
        AuditUnfit::Right,
    ];
    for (i, unfit) in by_name.into_iter().enumerate() {
        if let Some(name) = text(row.get(8 + i))? {
            return Ok(AuditRole::Unfit(unfit(name)));
        }
    }
    match row.get(12) {
        Some(None) => {}
        Some(Some(Value::Json(serde_json::Value::Array(pair)))) => {
            let [
                serde_json::Value::String(writer),
                serde_json::Value::String(why),
            ] = pair.as_slice()
            else {
                return Err(shape());
            };
            return Ok(AuditRole::Writers(WriterProblem::Unlike {
                writer: writer.clone(),
                why: why.clone(),
            }));
        }
        _ => return Err(shape()),
    }
    if let Some(writer) = text(row.get(13))? {
        return Ok(AuditRole::Writers(WriterProblem::Missing(writer)));
    }
    if let Some(object) = text(row.get(14))? {
        return Ok(AuditRole::Writers(WriterProblem::Owns(object)));
    }
    match row.get(15) {
        Some(None) => Ok(AuditRole::Fit),
        Some(Some(Value::Json(serde_json::Value::Array(names)))) => names
            .iter()
            .map(|n| n.as_str().map(str::to_owned).ok_or_else(shape))
            .collect::<Result<Vec<_>, _>>()
            .map(AuditRole::Newer),
        _ => Err(shape()),
    }
}

impl Db {
    /// The audit role `role` as this pool's role sees it, for the start check (`ZN-H665`,
    /// `ZN-H666`; module docs): `control` the control role's name, `operator` the operator role's
    /// (`None` until a binary names one, docs/decisions.md 7.10 L1: no role may then execute the
    /// operator's writers but the owner), `applied` the writer migrations the ledger holds
    /// ([`crate::control::Ledger::writers`]), `newer` whether a newer release migrated. One
    /// statement on a reader.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`, `ZN-S322`.
    pub async fn audit_role(
        &self,
        role: &Ident,
        control: &Ident,
        operator: Option<&Ident>,
        applied: &[String],
        newer: bool,
    ) -> Result<AuditRole, DbError> {
        let st = Statement {
            sql: statement(),
            params: vec![
                Some(Value::Text(role.as_str().to_owned())),
                Some(Value::Text(control.as_str().to_owned())),
                Some(Value::Json(writers_json())),
                Some(Value::Json(serde_json::json!(applied))),
                Some(Value::Text(format!("search_path={SEARCH_PATH}"))),
                Some(Value::Bool(newer)),
                Some(Value::Json(rights_json())),
                operator.map(|o| Value::Text(o.as_str().to_owned())),
            ],
        };
        audit_row(&self.run_read(&st).await?)
    }
}

#[cfg(test)]
mod tests;
