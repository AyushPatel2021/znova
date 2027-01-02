//! SQL text for [`DdlOp`]. Names are always quoted idents, values always typed literals.

use super::{
    AppRole, Check, Column, ColumnType, CommentOn, Compare, CreateControlTable, DdlOp, DefaultExpr,
    ForeignKey, Function, FunctionBody, Generated, ID_MAX, Identity, Index, IndexFilter, Language,
    Literal, NamedCheck, OnDelete, PartialIndex, PrimaryKey, QUOTE_TAG, ReadGrant, Returns,
    SEARCH_PATH, Security, SqlText, TENANT_COLUMN, TENANT_POLICY, TableColumn, Volatility,
};
use crate::TENANT_POLICY_EXPR;
use crate::ident::Ident;

pub(super) fn statements(op: &DdlOp) -> Vec<String> {
    match op {
        DdlOp::CreateTable(create) => {
            let mut out = with_rls(
                create_table(
                    &create.table,
                    &create.columns,
                    &create.primary_key,
                    &create.checks,
                ),
                &create.table,
                &create.app_role,
            );
            out.extend(sequence_grants(&create.columns, &create.app_role));
            out
        }
        DdlOp::CreateControlTable(create) => control_table(create),
        DdlOp::CreateLinkTable {
            table,
            source,
            target,
            primary_key,
            app_role,
        } => with_rls(
            format!(
                "CREATE TABLE {table} (\n  \"{TENANT_COLUMN}\" bigint NOT NULL,\n  {source} bigint NOT NULL,\n  \
                 {target} bigint NOT NULL,\n  CONSTRAINT {primary_key} PRIMARY KEY (\"{TENANT_COLUMN}\", {source}, {target})\n)"
            ),
            table,
            app_role,
        ),
        DdlOp::AddColumn { table, column } => {
            vec![format!(
                "ALTER TABLE {table} ADD COLUMN {}",
                column_def(column)
            )]
        }
        DdlOp::SetDefault {
            table,
            column,
            default,
        } => vec![match default {
            Some(expr) => format!(
                "ALTER TABLE {table} ALTER COLUMN {column} SET DEFAULT {}",
                default_expr(expr)
            ),
            None => format!("ALTER TABLE {table} ALTER COLUMN {column} DROP DEFAULT"),
        }],
        DdlOp::DropNotNull { table, column } => {
            vec![format!(
                "ALTER TABLE {table} ALTER COLUMN {column} DROP NOT NULL"
            )]
        }
        DdlOp::CreateIndex(index) => vec![create_index(index)],
        DdlOp::DropIndex { name } => vec![format!("DROP INDEX CONCURRENTLY IF EXISTS {name}")],
        DdlOp::AddForeignKey(fk) => vec![foreign_key(fk)],
        DdlOp::AddCheck {
            table,
            check,
            replace,
        } => vec![add_check(table, check, *replace)],
        DdlOp::DropConstraint { table, name } => {
            vec![format!("ALTER TABLE {table} DROP CONSTRAINT {name}")]
        }
        DdlOp::ValidateConstraint { table, name } => {
            vec![format!("ALTER TABLE {table} VALIDATE CONSTRAINT {name}")]
        }
        DdlOp::Comment { on, text } => vec![comment(on, text)],
        DdlOp::Function(f) => function(f),
        DdlOp::CreatePartialIndex(p) => vec![partial_index(p)],
        DdlOp::AppendOnly { table, app_role } => vec![append_only(table, app_role)],
        DdlOp::GrantRead { table, role } => vec![format!("GRANT SELECT ON {table} TO {role}")],
        DdlOp::Trigger(t) => vec![trigger(t)],
        DdlOp::CreatePartitioned(p) => partitioned(p),
        DdlOp::CreatePartition(p) => partition(p),
        DdlOp::IndexOnParent(index) => vec![index_on_parent(index)],
        DdlOp::AttachIndex {
            index,
            partition_index,
        } => vec![format!(
            "ALTER INDEX {index} ATTACH PARTITION {partition_index}"
        )],
        DdlOp::DetachPartition { parent, partition } => vec![detach(parent, partition)],
        DdlOp::FinalizeDetach { parent, partition } => vec![finalize_detach(parent, partition)],
        DdlOp::DropDetached { table } => drop_detached(table),
        DdlOp::ReadOnly { table, app_role } => vec![read_only(table, app_role)],
        DdlOp::Grant {
            table,
            role,
            rights,
        } => vec![grant(table, role, rights)],
        DdlOp::Data(super::DataStep::AuditStart) => vec![crate::audit::START.to_owned()],
        DdlOp::NoDelete { .. } | DdlOp::FillFactor { .. } => vec![kept_rows(op)],
        DdlOp::IdentityAlways { table, column } => vec![identity_always(table, column)],
        DdlOp::NumberKey(key) => number_key(key),
    }
}

fn create_table(
    table: &Ident,
    columns: &[TableColumn],
    pk: &PrimaryKey,
    checks: &[NamedCheck],
) -> String {
    let mut parts: Vec<String> = columns
        .iter()
        .map(|c| match c {
            TableColumn::Plain(column) => column_def(column),
            TableColumn::Identity(identity) => identity_def(identity),
        })
        .collect();
    parts.push(format!(
        "CONSTRAINT {} PRIMARY KEY ({})",
        pk.name,
        list(&pk.columns)
    ));
    parts.extend(
        checks
            .iter()
            .map(|c| format!("CONSTRAINT {} CHECK ({})", c.name, check(&c.check))),
    );
    format!("CREATE TABLE {table} (\n  {}\n)", parts.join(",\n  "))
}

fn column_def(column: &Column) -> String {
    let mut out = format!("{} {}", column.name, column_type(column.ty));
    if column.not_null {
        out.push_str(" NOT NULL");
    }
    if let Some(expr) = &column.default {
        out.push_str(" DEFAULT ");
        out.push_str(&default_expr(expr));
    }
    out
}

/// `ByDefault` byte for byte as before #754: an older release's plan hashes over this text.
fn identity_def(identity: &Identity) -> String {
    match identity.generated {
        Generated::Always => format!(
            "{} bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME {} START WITH {} \
             MAXVALUE {ID_MAX})",
            identity.column, identity.sequence, identity.start
        ),
        Generated::ByDefault => format!(
            "{} bigint NOT NULL GENERATED BY DEFAULT AS IDENTITY (SEQUENCE NAME {} START WITH {})",
            identity.column, identity.sequence, identity.start
        ),
    }
}

fn column_type(ty: ColumnType) -> String {
    match ty {
        ColumnType::Text => "text".into(),
        ColumnType::Boolean => "boolean".into(),
        ColumnType::Bigint => "bigint".into(),
        ColumnType::Numeric(None) => "numeric".into(),
        ColumnType::Numeric(Some((precision, scale))) => format!("numeric({precision}, {scale})"),
        ColumnType::Date => "date".into(),
        ColumnType::Timestamptz => "timestamptz".into(),
        ColumnType::Jsonb => "jsonb".into(),
        ColumnType::Bytea => "bytea".into(),
        ColumnType::Int4Array => "int4[]".into(),
    }
}

fn default_expr(expr: &DefaultExpr) -> String {
    match expr {
        DefaultExpr::Value(value) => literal(value),
        DefaultExpr::Now => "now()".into(),
        DefaultExpr::SessionUser => "session_user".into(),
    }
}

fn literal(value: &Literal) -> String {
    match value {
        Literal::Bool(true) => "true".into(),
        Literal::Bool(false) => "false".into(),
        Literal::Int(n) => n.to_string(),
        Literal::Decimal(d) => d.as_str().into(),
        Literal::Text(text) => quote(text),
        Literal::Json(json) => format!("{}::jsonb", quote(json.text())),
    }
}

/// `E'...'` with `\` and `'` escaped: the meaning never depends on `standard_conforming_strings`.
pub(super) fn quote(text: &SqlText) -> String {
    let mut out = String::with_capacity(text.as_str().len() + 3);
    out.push_str("E'");
    for c in text.as_str().chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("''"),
            _ => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn check(check: &Check) -> String {
    match check {
        Check::MaxChars { column, max } => format!("char_length({column}) <= {max}"),
        Check::OneOf { column, values } if values.is_empty() => format!("{column} IS NULL"),
        Check::OneOf { column, values } => {
            let values: Vec<String> = values.iter().map(quote).collect();
            format!("{column} IN ({})", values.join(", "))
        }
        Check::Octets { column, min, max } if min == max => {
            format!("octet_length({column}) = {min}")
        }
        Check::Octets { column, min, max } => {
            format!("octet_length({column}) BETWEEN {min} AND {max}")
        }
        Check::AtLeast { column, min } => format!("{column} >= {min}"),
        Check::Between { column, min, max } => format!("{column} BETWEEN {min} AND {max}"),
        Check::JsonOctets { column, max } => format!("octet_length({column}::text) <= {max}"),
    }
}

fn create_index(index: &Index) -> String {
    format!(
        "CREATE {}INDEX CONCURRENTLY IF NOT EXISTS {} ON {} ({})",
        if index.unique { "UNIQUE " } else { "" },
        index.name,
        index.table,
        index
            .columns
            .iter()
            .map(|c| if index.desc_nulls_last.contains(c) {
                format!("{c} DESC NULLS LAST")
            } else {
                c.to_string()
            })
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn foreign_key(fk: &ForeignKey) -> String {
    let on_delete = match &fk.on_delete {
        OnDelete::Restrict => "RESTRICT".to_owned(),
        OnDelete::Cascade => "CASCADE".to_owned(),
        OnDelete::SetNull(columns) => format!("SET NULL ({})", list(columns)),
    };
    format!(
        "ALTER TABLE {} {}ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON DELETE {on_delete} NOT VALID",
        fk.table,
        drop_first(&fk.name, fk.replace),
        fk.name,
        list(&fk.columns),
        fk.ref_table,
        list(&fk.ref_columns),
    )
}

fn add_check(table: &Ident, named: &NamedCheck, replace: bool) -> String {
    format!(
        "ALTER TABLE {table} {}ADD CONSTRAINT {} CHECK ({}) NOT VALID",
        drop_first(&named.name, replace),
        named.name,
        check(&named.check)
    )
}

fn drop_first(name: &Ident, replace: bool) -> String {
    if replace {
        format!("DROP CONSTRAINT IF EXISTS {name}, ")
    } else {
        String::new()
    }
}

/// The create statement, forced row-level security with the shared policy expression (an unset
/// tenant matches no row), then the application role's table grants.
fn with_rls(create: String, table: &Ident, app_role: &AppRole) -> Vec<String> {
    vec![
        create,
        format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"),
        format!(
            "CREATE POLICY \"{TENANT_POLICY}\" ON {table} USING ({TENANT_POLICY_EXPR}) WITH CHECK ({TENANT_POLICY_EXPR})"
        ),
        format!("GRANT SELECT, INSERT, UPDATE, DELETE ON {table} TO {app_role}"),
    ]
}

fn comment(on: &CommentOn, text: &SqlText) -> String {
    match on {
        CommentOn::Table(table) => format!("COMMENT ON TABLE {table} IS {}", quote(text)),
        CommentOn::Column { table, column } => {
            format!("COMMENT ON COLUMN {table}.{column} IS {}", quote(text))
        }
    }
}

fn list(names: &[Ident]) -> String {
    names
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// `USAGE, SELECT` on the identity sequence of every identity column, for `role`.
fn sequence_grants<'a>(
    columns: &'a [TableColumn],
    role: &'a AppRole,
) -> impl Iterator<Item = String> + 'a {
    columns.iter().filter_map(move |c| match c {
        TableColumn::Identity(identity) => Some(format!(
            "GRANT USAGE, SELECT ON SEQUENCE {} TO {role}",
            identity.sequence
        )),
        TableColumn::Plain(_) => None,
    })
}

/// The table, no row-level security, nothing for PUBLIC, its mark ([`crate::control::CONTROL_MARK`])
/// and the control role's grants when set.
fn control_table(create: &CreateControlTable) -> Vec<String> {
    let table = &create.table;
    let mut out = vec![
        create_table(table, &create.columns, &create.primary_key, &create.checks),
        format!("REVOKE ALL ON {table} FROM PUBLIC"),
        // R-rights3: the catalog's record of the control tables, read by the own set checks.
        format!(
            "COMMENT ON TABLE {table} IS '{}'",
            crate::control::CONTROL_MARK
        ),
    ];
    if let Some(role) = &create.control_role {
        out.push(format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON {table} TO {role}"
        ));
        out.extend(sequence_grants(&create.columns, role));
    }
    out
}

/// A definer's reads first (so it never runs without them), the function and its mark
/// ([`crate::control::FUNCTION_MARK`]), every other function of its name in the schema dropped (an old signature `CREATE OR REPLACE` left behind), `EXECUTE` for
/// its roles only, then a definer's owner.
fn function(f: &Function) -> Vec<String> {
    let spec = f.spec();
    let signature = f.signature();
    let mut out = Vec::new();
    match &spec.security {
        Security::Definer { owner, reads } => {
            out.push(owner_guard(f, owner));
            out.extend(reads.iter().flat_map(|r| read_grant(r, owner)));
        }
        Security::Writer { owner } => out.push(writer_guard(f, owner)),
        Security::Invoker => {}
    }
    out.push(create_function(f));
    // R-rights3: the catalog's record of the framework functions, read by the own set checks;
    // before the owner changes, while this session still owns the function.
    out.push(format!(
        "COMMENT ON FUNCTION {signature} IS '{}'",
        crate::control::FUNCTION_MARK
    ));
    out.push(drop_overloads(f));
    out.push(format!("REVOKE ALL ON FUNCTION {signature} FROM PUBLIC"));
    if spec.public {
        out.push(format!("GRANT EXECUTE ON FUNCTION {signature} TO PUBLIC"));
    }
    out.extend(
        spec.execute
            .iter()
            .map(|role| format!("GRANT EXECUTE ON FUNCTION {signature} TO {role}")),
    );
    if let Security::Definer { owner, .. } | Security::Writer { owner } = &spec.security {
        // A new owner needs CREATE on the function's schema (the creating session's current
        // schema); it holds it only inside this transaction, so nobody ever sees it committed.
        out.push(schema_create(&format!(
            "GRANT CREATE ON SCHEMA %I TO {owner}"
        )));
        out.push(format!("ALTER FUNCTION {signature} OWNER TO {owner}"));
        out.push(schema_create(&format!(
            "REVOKE CREATE ON SCHEMA %I FROM {owner}"
        )));
    }
    out
}

fn create_function(f: &Function) -> String {
    let spec = f.spec();
    let args: Vec<String> = spec
        .args
        .iter()
        .map(|(name, ty)| format!("{name} {}", ty.as_sql()))
        .collect();
    let returns = match &spec.returns {
        Returns::Scalar(ty) => ty.as_sql().to_owned(),
        Returns::Trigger => "trigger".to_owned(),
        Returns::Table(columns) => {
            let columns: Vec<String> = columns
                .iter()
                .map(|(name, ty)| format!("{name} {}", ty.as_sql()))
                .collect();
            format!("TABLE ({})", columns.join(", "))
        }
    };
    let language = match spec.language {
        Language::SqlAtomic | Language::SqlInline => "sql",
        Language::Plpgsql => "plpgsql",
    };
    let volatility = match spec.volatility {
        Volatility::Stable => "STABLE",
        Volatility::Volatile => "VOLATILE",
        Volatility::Immutable => "IMMUTABLE",
    };
    let security = match spec.security {
        Security::Invoker => "INVOKER",
        Security::Definer { .. } | Security::Writer { .. } => "DEFINER",
    };
    let parallel = if spec.parallel_safe {
        " PARALLEL SAFE"
    } else {
        ""
    };
    // An inline function has no `SET` clause: it would stop the planner from inlining it
    // (`Language::SqlInline`); its standard body binds its names when it is created.
    let (path, body) = match (&spec.body, spec.language) {
        // The text follows in `created_with`.
        (FunctionBody::NumberKey { .. }, _) => (true, "AS ".to_owned()),
        (FunctionBody::Fixed(body), Language::SqlAtomic) => {
            (true, format!("BEGIN ATOMIC\n{}\nEND", body.trim()))
        }
        (FunctionBody::Fixed(body), Language::Plpgsql) => {
            let body = body.trim();
            (true, format!("AS {QUOTE_TAG}\n{body}\n{QUOTE_TAG}"))
        }
        (FunctionBody::Fixed(body), Language::SqlInline) => {
            (false, format!("RETURN {}", body.trim()))
        }
    };
    let path = if path {
        format!(" SET search_path = {SEARCH_PATH}")
    } else {
        String::new()
    };
    let strict = if spec.strict { " STRICT" } else { "" };
    let create = format!(
        "CREATE OR REPLACE FUNCTION {}({})\n RETURNS {returns}\n LANGUAGE {language} \
         {volatility}{strict}{parallel} SECURITY {security}{path}\n{body}",
        spec.name,
        args.join(", ")
    );
    match &spec.body {
        FunctionBody::Fixed(_) => create,
        FunctionBody::NumberKey { column, key } => {
            let name = |name: &Ident| format!("'{}'", name.as_str());
            created_with(
                &create,
                &crate::num_key::trigger_body(&name(key), &name(column)),
            )
        }
    }
}

/// Column `SELECT` for `owner`, exactly the listed columns (the table's `SELECT` revoked first,
/// which takes every column privilege with it), and its one permissive `SELECT` policy on the table
/// (dropped first, so a second function reading the table renders the same policy again).
fn read_grant(read: &ReadGrant, owner: &AppRole) -> [String; 4] {
    let table = &read.table;
    let policy = &read.policy;
    [
        format!("REVOKE SELECT ON {table} FROM {owner}"),
        format!(
            "GRANT SELECT ({}) ON {table} TO {owner}",
            list(&read.columns)
        ),
        format!("DROP POLICY IF EXISTS {policy} ON {table}"),
        format!(
            "CREATE POLICY {policy} ON {table} AS PERMISSIVE FOR SELECT TO {owner} USING (true)"
        ),
    ]
}

/// A statement on the current schema, whose name only the server knows: `template` holds `%I`
/// where the name goes and only quoted identifiers besides, so it needs no further quoting.
fn schema_create(template: &str) -> String {
    format!("DO {QUOTE_TAG}BEGIN EXECUTE format('{template}', current_schema()); END{QUOTE_TAG}")
}

fn partial_index(p: &PartialIndex) -> String {
    let filter = match &p.filter {
        IndexFilter::Equals { column, value } => format!("{column} = {}", literal(value)),
        IndexFilter::OneOf { values, .. } if values.is_empty() => "false".to_owned(),
        IndexFilter::OneOf { column, values } => {
            let values: Vec<String> = values.iter().map(literal).collect();
            format!("{column} IN ({})", values.join(", "))
        }
        IndexFilter::EqualsAndCompare {
            column,
            value,
            left,
            compare,
            right,
        } => {
            let op = match compare {
                Compare::Less => "<",
                Compare::AtLeast => ">=",
            };
            format!("{column} = {} AND {left} {op} {right}", literal(value))
        }
        IndexFilter::Numbered { column } => {
            return format!(
                "{} NULLS NOT DISTINCT WHERE {column} IS NOT NULL",
                create_index(&p.index)
            );
        }
    };
    format!("{} WHERE {filter}", create_index(&p.index))
}

/// Stops the op, and so its transaction, unless `owner` passes what the server checks at start
/// (`ZN-H497`): it exists, cannot log in, is no superuser, has no `BYPASSRLS`, `CREATEROLE`, `CREATEDB`
/// or `REPLICATION`, is a member of no role, no role executing the function is its member (by any
/// path) and no other role but the database owner or a superuser is its direct member, and it may
/// create in no schema nor the database: whoever could act as that role would read every tenant's
/// rows. Names go into literals as they are: an [`crate::Ident`] holds only `[a-z0-9_]`.
fn owner_guard(f: &Function, owner: &AppRole) -> String {
    let owner = owner.ident().as_str();
    let mut members = String::new();
    for role in &f.spec().execute {
        members.push_str(" AND NOT pg_has_role('");
        members.push_str(role.ident().as_str());
        members.push_str("', r.oid, 'MEMBER')");
    }
    format!(
        "DO {QUOTE_TAG}BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles AS r WHERE r.rolname = '{owner}' \
         AND NOT r.rolcanlogin AND NOT r.rolsuper AND NOT r.rolbypassrls AND NOT r.rolcreaterole \
         AND NOT r.rolcreatedb AND NOT r.rolreplication{members} \
         AND NOT EXISTS (SELECT 1 FROM pg_roles AS m WHERE m.oid <> r.oid \
         AND pg_has_role(r.oid, m.oid, 'MEMBER')) \
         AND NOT EXISTS (SELECT 1 FROM pg_auth_members AS a JOIN pg_roles AS m ON m.oid = a.member \
         WHERE a.roleid = r.oid AND NOT m.rolsuper AND m.oid <> (SELECT d.datdba FROM pg_database \
         AS d WHERE d.datname = current_database())) \
         AND NOT has_database_privilege(r.oid, current_database(), 'CREATE') \
         AND NOT EXISTS (SELECT 1 FROM pg_namespace AS n WHERE n.nspname NOT LIKE 'pg\\_%' \
         AND n.nspname <> 'information_schema' AND has_schema_privilege(r.oid, n.oid, 'CREATE'))) \
         THEN RAISE EXCEPTION 'ZN-S389: role % cannot own %: it must pass the start check on the \
         across role (ZN-H497)', '{owner}', '{}'; END IF; END{QUOTE_TAG}",
        f.name().as_str()
    )
}

/// Drops every function of `f`'s name in the current schema but `f` itself (just created, so
/// `to_regprocedure` finds it): `CREATE OR REPLACE` with other argument types makes an overload
/// beside the old signature instead of replacing it, and a definer left behind would keep running
/// with its owner's rights. The name goes into a literal as it is (an [`crate::Ident`] holds only
/// `[a-z0-9_]`); the signature holds only that name, quotes, parentheses, commas and type names.
fn drop_overloads(f: &Function) -> String {
    let name = f.name().as_str();
    let signature = f.signature();
    format!(
        "DO {QUOTE_TAG}DECLARE p regprocedure; BEGIN FOR p IN SELECT o.oid::regprocedure \
         FROM pg_catalog.pg_proc AS o WHERE o.proname = '{name}' \
         AND o.pronamespace = pg_catalog.to_regnamespace(pg_catalog.current_schema()) \
         AND o.oid IS DISTINCT FROM pg_catalog.to_regprocedure(pg_catalog.format('%I.%s', \
         pg_catalog.current_schema(), '{signature}')) \
         LOOP EXECUTE pg_catalog.format('DROP FUNCTION %s', p); END LOOP; END{QUOTE_TAG}"
    )
}

/// `CREATE OR REPLACE TRIGGER`, so the op can run again; its function was built with
/// [`Returns::Trigger`] ([`super::Trigger::after_row`]).
fn trigger(t: &super::Trigger) -> String {
    let events: Vec<&str> = t
        .events()
        .iter()
        .map(|e| match e {
            super::TriggerEvent::Insert => "INSERT",
            super::TriggerEvent::Update => "UPDATE",
            super::TriggerEvent::Delete => "DELETE",
        })
        .collect();
    format!(
        "CREATE OR REPLACE TRIGGER {} AFTER {} ON {} FOR EACH ROW EXECUTE FUNCTION {}()",
        t.name(),
        events.join(" OR "),
        t.table(),
        t.function()
    )
}

// ── Time partitions (docs/decisions.md 7.7) ──

/// The parent, `PARTITION BY RANGE (key)`, with the row-level security and grants of a table.
fn partitioned(p: &crate::partition::Partitioned) -> Vec<String> {
    let c = &p.create;
    let mut out = with_rls(
        format!(
            "{} PARTITION BY RANGE ({})",
            create_table(&c.table, &c.columns, &c.primary_key, &c.checks),
            p.key
        ),
        &c.table,
        &c.app_role,
    );
    out.extend(sequence_grants(&c.columns, &c.app_role));
    out
}

/// A plain table like the parent with a `CHECK` on its bounds, no rights for anyone but its owner
/// (refused with `ZN153` when default privileges granted some to another role), the partition mark,
/// forced row-level security, its primary key and indexes, attached, then the `CHECK` dropped.
fn partition(p: &crate::partition::Partition) -> Vec<String> {
    let (name, parent, key, bounds) = (&p.name, &p.parent, &p.key, &p.bounds);
    let state = crate::partition::SHAPE_STATE;
    // Named in a literal as `drop_detached` does (an [`Ident`] holds only `[a-z0-9_]`).
    let bare = name.as_str();
    let (from, to) = (quote(&p.from), quote(&p.to));
    let mut out = vec![
        format!(
            "CREATE TABLE {name} (LIKE {parent} INCLUDING DEFAULTS INCLUDING CONSTRAINTS, \
             CONSTRAINT {bounds} CHECK ({key} >= {from}::timestamptz AND {key} < {to}::timestamptz))"
        ),
        format!("REVOKE ALL ON {name} FROM PUBLIC"),
        format!("REVOKE ALL ON {name} FROM {}", p.app_role),
        format!(
            "DO {QUOTE_TAG}BEGIN IF EXISTS (SELECT 1 FROM pg_catalog.pg_class AS c, \
             pg_catalog.aclexplode(c.relacl) AS a WHERE c.oid = pg_catalog.to_regclass('\"{bare}\"') \
             AND a.grantee <> c.relowner) THEN RAISE EXCEPTION '% grants rights to a role besides \
             its owner (default privileges?); rows are reached only through the parent: remove \
             the default privileges on tables of the owner, then run again', '{bare}' \
             USING ERRCODE = '{state}'; END IF; END{QUOTE_TAG}"
        ),
        format!("COMMENT ON TABLE {name} IS '{}'", crate::partition::MARKER),
        format!("ALTER TABLE {name} ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"),
        format!(
            "CREATE POLICY \"{TENANT_POLICY}\" ON {name} USING ({TENANT_POLICY_EXPR}) WITH CHECK ({TENANT_POLICY_EXPR})"
        ),
        format!(
            "ALTER TABLE {name} ADD CONSTRAINT {} PRIMARY KEY ({})",
            p.primary_key.name,
            list(&p.primary_key.columns)
        ),
    ];
    out.extend(p.indexes.iter().map(|i| {
        format!(
            "CREATE {}INDEX {} ON {name} ({})",
            if i.unique { "UNIQUE " } else { "" },
            i.name,
            list(&i.columns)
        )
    }));
    out.push(format!(
        "ALTER TABLE {parent} ATTACH PARTITION {name} FOR VALUES FROM ({from}) TO ({to})"
    ));
    out.push(format!("ALTER TABLE {name} DROP CONSTRAINT {bounds}"));
    out
}

fn index_on_parent(index: &Index) -> String {
    format!(
        "CREATE {}INDEX IF NOT EXISTS {} ON ONLY {} ({})",
        if index.unique { "UNIQUE " } else { "" },
        index.name,
        index.table,
        list(&index.columns)
    )
}

/// Refuses (`ZN153`) while `table` is still a partition (detach pending too) or when it lacks the
/// partition mark ([`crate::partition::MARKER`]: a plain table that only holds such a name), then
/// drops it. The name goes into a literal as it is (an [`Ident`] holds only `[a-z0-9_]`).
fn drop_detached(table: &Ident) -> Vec<String> {
    let name = table.as_str();
    let (marker, state) = (crate::partition::MARKER, crate::partition::SHAPE_STATE);
    vec![
        format!(
            "DO {QUOTE_TAG}DECLARE c pg_catalog.pg_class; BEGIN SELECT * INTO c FROM \
             pg_catalog.pg_class AS r WHERE r.oid = pg_catalog.to_regclass('\"{name}\"'); \
             IF c.relispartition THEN RAISE EXCEPTION '% is still a partition; it is detached \
             before it is dropped', '{name}' USING ERRCODE = '{state}'; END IF; \
             IF c.oid IS NOT NULL AND pg_catalog.obj_description(c.oid, 'pg_class') \
             IS DISTINCT FROM '{marker}' THEN RAISE EXCEPTION '% is not a partition znova made \
             (it lacks the partition mark); it is never dropped', '{name}' \
             USING ERRCODE = '{state}'; END IF; END{QUOTE_TAG}"
        ),
        format!("DROP TABLE IF EXISTS {table}"),
    ]
}

// ── Writer definers (docs/decisions.md 7.7 "Writer definers") ──

/// Stops the op, and so its transaction, unless `owner` passes the audit role's start check on its
/// properties (`ZN-H665`): it exists, cannot log in, is no superuser, has no `BYPASSRLS`,
/// `CREATEROLE`, `CREATEDB` or `REPLICATION`, is a member of no role, has no member, direct or
/// through other roles, with or without `INHERIT` or `SET`, but the database owner and superusers
/// (so no role executing the writer either), and may create in no schema nor the database. Its
/// rights on tables are the start check's alone: the migration that creates a writer grants them
/// after this guard. Names go into literals as they are: an [`crate::Ident`] holds only `[a-z0-9_]`.
fn writer_guard(f: &Function, owner: &AppRole) -> String {
    let owner = owner.ident().as_str();
    let members = crate::audit_role::members("r.oid");
    format!(
        "DO {QUOTE_TAG}BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles AS r WHERE r.rolname = '{owner}' \
         AND NOT r.rolcanlogin AND NOT r.rolsuper AND NOT r.rolbypassrls AND NOT r.rolcreaterole \
         AND NOT r.rolcreatedb AND NOT r.rolreplication \
         AND NOT EXISTS (SELECT 1 FROM pg_roles AS m WHERE m.oid <> r.oid \
         AND pg_has_role(r.oid, m.oid, 'MEMBER')) \
         AND NOT EXISTS ({members}) \
         AND NOT has_database_privilege(r.oid, current_database(), 'CREATE') \
         AND NOT EXISTS (SELECT 1 FROM pg_namespace AS n WHERE n.nspname NOT LIKE 'pg\\_%' \
         AND n.nspname <> 'information_schema' AND has_schema_privilege(r.oid, n.oid, 'CREATE'))) \
         THEN RAISE EXCEPTION 'ZN-S389: role % cannot own the writer %: it must pass the start \
         check on the audit role (ZN-H665)', '{owner}', '{}'; END IF; END{QUOTE_TAG}",
        f.name().as_str()
    )
}

fn read_only(table: &Ident, app_role: &AppRole) -> String {
    format!("REVOKE INSERT, UPDATE, DELETE ON {table} FROM {app_role}")
}

fn grant(table: &Ident, role: &AppRole, rights: &[super::TableRight]) -> String {
    let rights: Vec<&str> = rights.iter().map(|r| r.as_sql()).collect();
    format!("GRANT {} ON {table} TO {role}", rights.join(", "))
}

/// The text of [`DdlOp::NoDelete`] and [`DdlOp::FillFactor`] (a sequence counter's table, whose rows
/// stay and are updated in place); empty for any other op.
fn kept_rows(op: &DdlOp) -> String {
    match op {
        DdlOp::NoDelete { table, app_role } => format!("REVOKE DELETE ON {table} FROM {app_role}"),
        DdlOp::FillFactor { table, percent } => format!(
            "ALTER TABLE {table} SET (fillfactor = {})",
            (*percent).clamp(10, 100)
        ),
        _ => String::new(),
    }
}

/// The text of [`DdlOp::IdentityAlways`] (docs/decisions.md 7.1 "Record ids are the framework's").
fn identity_always(table: &Ident, column: &Ident) -> String {
    format!("ALTER TABLE {table} ALTER COLUMN {column} SET GENERATED ALWAYS SET MAXVALUE {ID_MAX}")
}

fn append_only(table: &Ident, app_role: &AppRole) -> String {
    format!("REVOKE UPDATE, DELETE ON {table} FROM {app_role}")
}

fn detach(parent: &Ident, partition: &Ident) -> String {
    format!("ALTER TABLE {parent} DETACH PARTITION {partition} CONCURRENTLY")
}

fn finalize_detach(parent: &Ident, partition: &Ident) -> String {
    format!("ALTER TABLE {parent} DETACH PARTITION {partition} FINALIZE")
}

// ── Number keys (docs/decisions.md 5 "Indexes for declared paths", *Number keys*) ──

/// `create`, a `CREATE FUNCTION` that stops after `AS `, run with the text the SQL expression `body` gives. The
/// text goes in as a quoted literal, so whatever the schema is called can neither end it nor change it; `create`
/// stands in a literal as it is (keywords, types and quoted [`Ident`]s, which hold only `[a-z0-9_]`).
fn created_with(create: &str, body: &str) -> String {
    format!(
        "DO {QUOTE_TAG}BEGIN EXECUTE '{create}' || pg_catalog.quote_literal({body}); END{QUOTE_TAG}"
    )
}

/// The trigger function, then its trigger of the same name: both `CREATE OR REPLACE`, so the op can run again.
fn number_key(key: &super::NumberKey) -> Vec<String> {
    let name = key.function().name();
    let mut out = function(key.function());
    out.push(format!(
        "CREATE OR REPLACE TRIGGER {name} BEFORE INSERT OR UPDATE OF {} ON {} FOR EACH ROW \
         EXECUTE FUNCTION {name}()",
        key.column(),
        key.table()
    ));
    out
}
