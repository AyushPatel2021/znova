//! A framework function ([`super::DdlOp::Function`]): its signature, body and security, checked when it
//! is built. Only zn-sql builds one (the constructor is crate-private and the body a [`FunctionBody`]: a
//! constant, or a fixed template filled with checked names), so no other crate can put function text into
//! the database (rule 7).
//!
//! A `SECURITY DEFINER` function is the one way to see across tenants (docs/decisions.md 7.1
//! "Cross-tenant functions"): it must be one of [`DEFINERS`] and return exactly the columns listed
//! there, which are tenant ids and counts only, never row data (`ZN-S389`). It is owned by the
//! dedicated `NOLOGIN` across role, which reads the tables through column grants and one `SELECT`
//! policy per table ([`ReadGrant`]): FORCE row-level security applies to a table owner too, so a
//! function owned by the table owner would see nothing.
//!
//! Every function runs with `search_path = pg_catalog, pg_temp`, so an object a caller creates can never
//! stand in for a built-in, and `EXECUTE` is revoked from `PUBLIC` and granted to the listed roles only.
//! The one exception is [`Language::SqlInline`] (the money helpers, docs/decisions.md 7.20 part 5): a
//! `SET` clause stops the planner from inlining a function, so an inline function has none; its
//! standard body (`RETURN <expression>`) binds every name it uses when it is created, which no
//! object created later, and no search path, can change.

use std::collections::HashSet;
use std::fmt;

use super::AppRole;
use crate::ident::{Ident, IdentError};

/// The dollar-quote tag around a `plpgsql` body; a body holding it cannot be rendered (`ZN-S391`).
pub const QUOTE_TAG: &str = "$zn$";

/// The search path every framework function runs with.
pub const SEARCH_PATH: &str = "pg_catalog, pg_temp";

/// One reviewed `SECURITY DEFINER` function: its name, its exact argument types (with the name, its
/// identity in the catalog) and the exact columns it returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Definer {
    pub name: &'static str,
    pub args: &'static [SqlType],
    pub returns: &'static [(&'static str, SqlType)],
}

impl Definer {
    /// `name(type, ...)`, the identity signature the start check and the catalog test look it up by
    /// (`to_regprocedure`), so an overload of the same name is never taken for it.
    #[must_use]
    pub fn signature(&self) -> String {
        let types: Vec<&str> = self.args.iter().map(|ty| ty.as_sql()).collect();
        format!("{}({})", self.name, types.join(", "))
    }
}

/// The `SECURITY DEFINER` functions that may exist, each with its exact arguments and the exact
/// columns it returns: a tenant id (`tenant_id int8`), counts (`int4` or `int8`; `zn_behind_tenants`'
/// `walked`, the tenants its marker row walked) and, for `zn_due_tenants`, which half a marker row
/// resumes (`resume`, 1 to 3), nothing else. Adding one is
/// a decision recorded in docs/decisions.md 7.1; a catalog test fails on any definer function outside
/// this list, and the start check (`ZN-H497`) on any other function or relation the across role owns.
pub const DEFINERS: [Definer; 6] = [
    Definer {
        name: "zn_due_tenants",
        args: &[
            SqlType::Int8,
            SqlType::Int8,
            SqlType::Int8,
            SqlType::Int4,
            SqlType::Int4,
        ],
        returns: &[
            ("tenant_id", SqlType::Int8),
            ("ready", SqlType::Int4),
            ("schedules", SqlType::Int4),
            ("resume", SqlType::Int4),
        ],
    },
    Definer {
        name: "zn_queue_depth",
        args: &[SqlType::Int4],
        returns: &[
            ("ready", SqlType::Int8),
            ("running", SqlType::Int8),
            ("tenants", SqlType::Int8),
        ],
    },
    Definer {
        name: "zn_held_tenants",
        args: &[SqlType::Int8, SqlType::Int4],
        returns: &[("tenant_id", SqlType::Int8)],
    },
    Definer {
        name: "zn_cascade_tenants",
        args: &[SqlType::TextArray, SqlType::Int8, SqlType::Int4],
        returns: &[("tenant_id", SqlType::Int8)],
    },
    Definer {
        name: "zn_parked_tenants",
        args: &[SqlType::Int8, SqlType::Int4],
        returns: &[("tenant_id", SqlType::Int8)],
    },
    Definer {
        name: "zn_behind_tenants",
        args: &[SqlType::Int8, SqlType::Int8, SqlType::Int4],
        returns: &[("tenant_id", SqlType::Int8), ("walked", SqlType::Int4)],
    },
];

/// The SQL type of an argument or a result column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlType {
    Int4,
    Int8,
    Int8Array,
    Text,
    /// `bytea`: a record's body, the exact bytes that are hashed (docs/decisions.md 7.7 "Writer
    /// definers"), so no client encoding can change them.
    Bytea,
    /// `bytea[]`: a page of bodies appended in one statement.
    ByteaArray,
    /// `timestamptz`: an audit record's time, an argument of `zn_audit_hash` (docs/decisions.md 7.7
    /// "Hash").
    Timestamptz,
    /// `text[]`: the model tables `zn_cascade_tenants` lists live delete jobs of (docs/decisions.md
    /// 7.1 "Delete jobs listed across tenants"); an argument only, never a result column.
    TextArray,
    /// `numeric`: a money value and the powers of ten of a currency cut (docs/decisions.md 7.20).
    Numeric,
    /// `bool`: whether a sum mixes currencies (`zn_money_mixed`).
    Bool,
}

impl SqlType {
    /// The type as Postgres spells it.
    #[must_use]
    pub fn as_sql(self) -> &'static str {
        match self {
            Self::Int4 => "int4",
            Self::Int8 => "int8",
            Self::Int8Array => "int8[]",
            Self::Text => "text",
            Self::Bytea => "bytea",
            Self::ByteaArray => "bytea[]",
            Self::Timestamptz => "timestamptz",
            Self::TextArray => "text[]",
            Self::Numeric => "numeric",
            Self::Bool => "bool",
        }
    }

    /// Whether a column of this type may hold a count.
    #[must_use]
    pub fn is_count(self) -> bool {
        matches!(self, Self::Int4 | Self::Int8)
    }
}

/// What the function returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Returns {
    /// One value.
    Scalar(SqlType),
    /// Rows of these columns (`RETURNS TABLE`), in order.
    Table(Vec<(Ident, SqlType)>),
    /// `RETURNS trigger`: run only by the row triggers built on it ([`super::Trigger`]), never
    /// called: no arguments, `plpgsql`, `VOLATILE`, `SECURITY INVOKER` and no role in the execute
    /// list (`EXECUTE` stays revoked from `PUBLIC`; Postgres checks no privilege when a trigger
    /// fires it).
    Trigger,
}

/// How the body is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    /// `LANGUAGE sql` with a standard body (`BEGIN ATOMIC ... END`): every object it names is bound when
    /// the function is created, so nothing created later (a temporary table, a function in another
    /// schema) can change what it reads. Each statement of the body ends with `;`.
    SqlAtomic,
    /// `LANGUAGE plpgsql`, the body dollar-quoted with [`QUOTE_TAG`]; parsed when called, with the fixed
    /// search path.
    Plpgsql,
    /// `LANGUAGE sql` with a one-expression standard body (`RETURN <expression>`, the body holding the
    /// expression only) and no `SET` clause, so the planner inlines it into the calling statement
    /// (docs/decisions.md 7.20 part 5): only an `IMMUTABLE` `SECURITY INVOKER` function that returns
    /// one value and that `PUBLIC` may not execute. Every name in it is bound when it is created.
    SqlInline,
}

/// `STABLE` reads only; `VOLATILE` may write or raise; `IMMUTABLE` computes from its arguments
/// alone (the audit hash, docs/decisions.md 7.7 "Hash").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Volatility {
    Stable,
    Volatile,
    Immutable,
}

/// What a definer function's owner may read of one table: `SELECT` on exactly these columns, and one
/// permissive `SELECT` policy for the owner (`USING (true)`), named by the caller. The op revokes the
/// owner's `SELECT` on the table (which takes its column privileges too) and grants these columns
/// again, so a column dropped from the list is revoked; several functions reading one table
/// therefore list the same columns and share the policy name, and each op drops and creates the
/// policy again in its transaction, so the result never depends on the order the ops run in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadGrant {
    pub table: Ident,
    pub columns: Vec<Ident>,
    pub policy: Ident,
}

/// Whose rights the function runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Security {
    /// The caller's: row-level security applies as for any statement of the caller.
    Invoker,
    /// The owner's: `owner` (the across role) owns the function and gets `reads`.
    Definer {
        owner: AppRole,
        reads: Vec<ReadGrant>,
    },
    /// The owner's, for a writer of [`WRITERS`]: `owner` (the audit role, `ZN_AUDIT_ROLE`) owns
    /// it; the rights it writes with are granted by the migration that creates it.
    Writer { owner: AppRole },
}

/// What a function runs. No variant carries text from a caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FunctionBody {
    /// A constant of zn-sql.
    Fixed(&'static str),
    /// The trigger function that keeps `key` in step with the number in `column`
    /// ([`crate::num_key::trigger_body`]). Its text names the framework schema, which only the server
    /// knows, so it is put together where the function is created.
    NumberKey { column: Ident, key: Ident },
}

/// The parts of a function, checked by [`Function::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FunctionSpec {
    pub(crate) name: Ident,
    pub(crate) args: Vec<(Ident, SqlType)>,
    pub(crate) returns: Returns,
    pub(crate) body: FunctionBody,
    pub(crate) language: Language,
    pub(crate) volatility: Volatility,
    pub(crate) security: Security,
    /// The roles granted `EXECUTE` (at least one, unless `public`).
    pub(crate) execute: Vec<AppRole>,
    /// `EXECUTE` granted to `PUBLIC` as well: only for an `IMMUTABLE` `SECURITY INVOKER` function of
    /// `LANGUAGE sql` that returns one value, which computes from its arguments alone and gives a
    /// caller nothing it could not compute itself. The audit hash is one (docs/decisions.md 7.7
    /// "Hash"): the audit role's writers call it, and the audit role may hold `EXECUTE` on no
    /// function it does not own but through `PUBLIC` on an invoker, which no start check judges.
    pub(crate) public: bool,
    /// `PARALLEL SAFE`: a query calling it may run in parallel workers. Only for a function that
    /// is not `VOLATILE` (`ZN-S391` otherwise); the money helpers are (docs/decisions.md 7.20 part
    /// 5: a read inlining a non-stored money formula would otherwise never get a parallel plan).
    /// Off for the others, so their catalog entries stay as they were created.
    pub(crate) parallel_safe: bool,
    /// `STRICT`: null for a null argument, without running the body. Off for the others, so their
    /// catalog entries stay as they were created.
    pub(crate) strict: bool,
}

/// A checked function, rendered by [`super::DdlOp::Function`] as `CREATE OR REPLACE FUNCTION` with the
/// fixed search path, `REVOKE ALL ... FROM PUBLIC` and `GRANT EXECUTE` to each role. A definer also
/// gets, first, a guard that stops the op unless its owner passes the server's start check on the
/// role (`ZN-H497`, `zn_sql::across`): it exists, is `NOLOGIN`, no superuser, not `BYPASSRLS`, no
/// `CREATEROLE`, `CREATEDB` or `REPLICATION`, a member of no role, no executing role is its member
/// and no other role but the database owner or a superuser either, and it may create in no schema
/// nor the database (`ZN-S389` raised by the server); then its column grants and policies, and last
/// its owner (`CREATE` on the schema granted to the owner, `ALTER
/// FUNCTION ... OWNER TO`, `CREATE` revoked again, all in the op's one transaction, since a new owner
/// needs `CREATE` on the function's schema). Rendering it again is harmless.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function(FunctionSpec);

/// Why a function cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FunctionError {
    /// `ZN-S389`: a definer function outside [`DEFINERS`], taking other arguments or returning
    /// other columns than its entry,
    /// not `LANGUAGE sql` with a standard body, reading no table or a table without columns, or with
    /// its owner in the execute list.
    Definer { function: String, why: String },
    /// `ZN-S391`: the function cannot be rendered: an empty body, a body holding NUL or
    /// [`QUOTE_TAG`], a standard body not ending with `;`, a name used twice among the arguments and
    /// result columns, an empty result table, no role to execute it, or an invalid name.
    Unrenderable { function: String, why: String },
    /// `ZN-S389`: a writer outside [`WRITERS`] or unlike its entry: other arguments or return, not
    /// `plpgsql` with a block body, not `VOLATILE`, or its owner in the execute list.
    Writer { function: String, why: String },
}

impl FunctionError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Definer { .. } | Self::Writer { .. } => "ZN-S389",
            Self::Unrenderable { .. } => "ZN-S391",
        }
    }

    /// A name of a fixed function is not a valid identifier (`ZN-S391`).
    pub(crate) fn name(function: &str, e: &IdentError) -> Self {
        Self::Unrenderable {
            function: function.to_owned(),
            why: format!("a name is invalid: {e}"),
        }
    }
}

impl fmt::Display for FunctionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Definer { function, why } => write!(
                f,
                "ZN-S389: {function:?} cannot be a SECURITY DEFINER function: {why}; a definer \
                 function returns only tenant ids and counts and must be in the reviewed list \
                 (docs/decisions.md 7.1)"
            ),
            Self::Unrenderable { function, why } => {
                write!(
                    f,
                    "ZN-S391: function {function:?} cannot be rendered: {why}"
                )
            }
            Self::Writer { function, why } => write!(
                f,
                "ZN-S389: {function:?} cannot be a writer definer: {why}; a writer is one of the \
                 reviewed writers, with its exact arguments and return (docs/decisions.md 7.7 \
                 \"Writer definers\")"
            ),
        }
    }
}

impl std::error::Error for FunctionError {}

impl Function {
    /// Checks `spec` (see [`FunctionError`]).
    ///
    /// # Errors
    /// `ZN-S389` for a definer function that breaks the cross-tenant rules, `ZN-S391` for one that
    /// cannot be rendered.
    pub(crate) fn new(spec: FunctionSpec) -> Result<Self, FunctionError> {
        let function = spec.name.as_str().to_owned();
        let unrenderable = |why: &str| FunctionError::Unrenderable {
            function: function.clone(),
            why: why.to_owned(),
        };
        let body = match &spec.body {
            FunctionBody::Fixed(body) => check_body(&spec, body.trim()),
            FunctionBody::NumberKey { .. } if spec.returns != Returns::Trigger => {
                Err("a number key's body is a trigger function's")
            }
            FunctionBody::NumberKey { .. } => Ok(()),
        };
        body.map_err(&unrenderable)?;
        if spec.parallel_safe && spec.volatility == Volatility::Volatile {
            return Err(unrenderable("a VOLATILE function is never PARALLEL SAFE"));
        }
        let mut names = HashSet::new();
        let columns: &[(Ident, SqlType)] = match &spec.returns {
            Returns::Table(columns) if columns.is_empty() => {
                return Err(unrenderable("the result table has no column"));
            }
            Returns::Table(columns) => columns,
            Returns::Scalar(_) | Returns::Trigger => &[],
        };
        if let Some((name, _)) = spec
            .args
            .iter()
            .chain(columns)
            .find(|(name, _)| !names.insert(name.as_str()))
        {
            return Err(unrenderable(&format!(
                "{:?} is used twice among the arguments and result columns",
                name.as_str()
            )));
        }
        if spec.public {
            check_public(&spec).map_err(&unrenderable)?;
        } else if spec.returns == Returns::Trigger {
            check_trigger(&spec).map_err(&unrenderable)?;
        } else if spec.execute.is_empty() {
            return Err(unrenderable("no role may execute it"));
        }
        match &spec.security {
            Security::Definer { owner, reads } => check_definer(&spec, owner, reads)?,
            Security::Writer { owner } => check_writer(&spec, owner)?,
            Security::Invoker => {}
        }
        Ok(Self(spec))
    }

    #[must_use]
    pub fn name(&self) -> &Ident {
        &self.0.name
    }

    pub(crate) fn spec(&self) -> &FunctionSpec {
        &self.0
    }

    /// `"name"(type, ...)`: the signature `GRANT`, `REVOKE` and `ALTER FUNCTION` name it by.
    #[must_use]
    pub fn signature(&self) -> String {
        let types: Vec<&str> = self.0.args.iter().map(|(_, ty)| ty.as_sql()).collect();
        format!("{}({})", self.0.name, types.join(", "))
    }

    /// Whether it runs with its owner's rights.
    #[must_use]
    pub fn is_definer(&self) -> bool {
        matches!(self.0.security, Security::Definer { .. })
    }

    /// What a definer's owner is granted to read; none for an invoker.
    #[must_use]
    pub fn reads(&self) -> &[ReadGrant] {
        match &self.0.security {
            Security::Definer { reads, .. } => reads,
            Security::Invoker | Security::Writer { .. } => &[],
        }
    }
}

/// What a fixed body must be, trimmed: why it cannot be rendered, when it is not.
fn check_body(spec: &FunctionSpec, body: &str) -> Result<(), &'static str> {
    if body.is_empty() {
        return Err("the body is empty");
    }
    if body.contains('\0') {
        return Err("the body holds NUL");
    }
    match spec.language {
        Language::Plpgsql if body.contains(QUOTE_TAG) => Err("the body holds the quote tag $zn$"),
        Language::SqlAtomic if !body.ends_with(';') => {
            Err("a standard body must end its last statement with ;")
        }
        Language::SqlInline => check_inline(spec, body),
        Language::Plpgsql | Language::SqlAtomic => Ok(()),
    }
}

fn check_definer(
    spec: &FunctionSpec,
    owner: &AppRole,
    reads: &[ReadGrant],
) -> Result<(), FunctionError> {
    let function = spec.name.as_str();
    let refuse = |why: String| FunctionError::Definer {
        function: function.to_owned(),
        why,
    };
    let Some(listed) = DEFINERS.iter().find(|d| d.name == function) else {
        return Err(refuse("it is not in the fixed list".to_owned()));
    };
    let expected = listed.returns;
    let args: Vec<SqlType> = spec.args.iter().map(|(_, ty)| *ty).collect();
    if args.as_slice() != listed.args {
        return Err(refuse(format!(
            "it must take exactly the arguments of {}",
            listed.signature()
        )));
    }
    let returned: Vec<(&str, SqlType)> = match &spec.returns {
        Returns::Table(columns) => columns.iter().map(|(n, t)| (n.as_str(), *t)).collect(),
        Returns::Scalar(_) | Returns::Trigger => vec![],
    };
    if returned.as_slice() != expected {
        let wanted: Vec<String> = expected
            .iter()
            .map(|(n, t)| format!("{n} {}", t.as_sql()))
            .collect();
        return Err(refuse(format!(
            "it must return exactly ({})",
            wanted.join(", ")
        )));
    }
    if spec.language != Language::SqlAtomic {
        return Err(refuse(
            "it must be LANGUAGE sql with a standard body (BEGIN ATOMIC), which binds what it reads \
             when it is created"
                .to_owned(),
        ));
    }
    if reads.is_empty() {
        return Err(refuse("it reads no table".to_owned()));
    }
    if let Some(read) = reads.iter().find(|r| r.columns.is_empty()) {
        return Err(refuse(format!(
            "its read of {:?} names no column",
            read.table.as_str()
        )));
    }
    if spec.execute.contains(owner) {
        return Err(refuse(format!(
            "its owner {:?} is in the execute list",
            owner.ident().as_str()
        )));
    }
    Ok(())
}

/// What a function `PUBLIC` may execute must be ([`FunctionSpec::public`]): why it cannot, when it
/// is not.
fn check_public(spec: &FunctionSpec) -> Result<(), &'static str> {
    if spec.security != Security::Invoker {
        return Err("a function PUBLIC may execute runs as its caller (SECURITY INVOKER)");
    }
    if spec.volatility != Volatility::Immutable {
        return Err("a function PUBLIC may execute is IMMUTABLE");
    }
    if spec.language != Language::SqlAtomic {
        return Err("a function PUBLIC may execute is LANGUAGE sql with a standard body");
    }
    if !matches!(spec.returns, Returns::Scalar(_)) {
        return Err("a function PUBLIC may execute returns one value");
    }
    Ok(())
}

/// What an inline function ([`Language::SqlInline`]) must be: why it cannot, when it is not.
fn check_inline(spec: &FunctionSpec, body: &str) -> Result<(), &'static str> {
    if body.contains(';') {
        return Err("an inline body is one expression, without ;");
    }
    if spec.security != Security::Invoker {
        return Err("an inline function runs as its caller (SECURITY INVOKER)");
    }
    if spec.volatility != Volatility::Immutable {
        return Err("an inline function is IMMUTABLE");
    }
    if !matches!(spec.returns, Returns::Scalar(_)) {
        return Err("an inline function returns one value");
    }
    if spec.public {
        return Err("PUBLIC may not execute an inline function");
    }
    if spec.strict {
        return Err(
            "an inline function is not STRICT, which can stop the planner from inlining it",
        );
    }
    Ok(())
}

/// What a trigger function ([`Returns::Trigger`]) must be: why it cannot, when it is not.
fn check_trigger(spec: &FunctionSpec) -> Result<(), &'static str> {
    if !spec.args.is_empty() {
        return Err("a trigger function takes no arguments");
    }
    if spec.language != Language::Plpgsql {
        return Err("a trigger function is plpgsql");
    }
    if spec.volatility != Volatility::Volatile {
        return Err("a trigger function is VOLATILE");
    }
    if spec.security != Security::Invoker {
        return Err("a trigger function runs as the writer (SECURITY INVOKER)");
    }
    if !spec.execute.is_empty() {
        return Err("a trigger function is run by its triggers only: no role may execute it");
    }
    Ok(())
}

// ── Writer definers (docs/decisions.md 7.7 "Writer definers") ──

/// The migration that creates `zn_audit_append` (7.7 slice 2, AUDIT-1): reserved here, so a pull
/// request that needs a zn-sql migration before it takes the next free id after it.
pub const AUDIT_LOG_MIGRATION: &str = "sql-0008-audit-log";
/// The migration that creates `zn_control_audit_append` (7.10, L1): reserved as above.
pub const CONTROL_AUDIT_MIGRATION: &str = "server-0006-control-audit";
/// The migration that creates `zn_tenant_create` (7.10, L1): reserved as above.
pub const OPERATOR_WRITES_MIGRATION: &str = "server-0007-operator-writes";
/// The migration that creates `zn_tenant_move` (7.10, L2): reserved as above.
pub const TENANT_LIFECYCLE_MIGRATION: &str = "server-0008-tenant-lifecycle";

/// What a writer returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriterReturns {
    /// One value.
    Scalar(SqlType),
    /// Rows of these columns (`RETURNS TABLE`), in order.
    Table(&'static [(&'static str, SqlType)]),
}

/// One reviewed writer definer: a `SECURITY DEFINER` function owned by the audit role
/// (`ZN_AUDIT_ROLE`), `LANGUAGE plpgsql`, with the fixed search path, executable by the roles of
/// `holders` only. Its name and exact argument types are its identity in the catalog, and
/// `migration` the framework migration that creates it, which the audit role's start check reads in
/// the ledger to know the writer must exist (`ZN-H666`). An entry is a frozen contract every later
/// binary is held to: a body may change (`CREATE OR REPLACE` with the same signature), a new
/// signature is a new entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writer {
    pub name: &'static str,
    pub args: &'static [SqlType],
    pub returns: WriterReturns,
    pub migration: &'static str,
    /// The roles that may execute it, besides the audit role that owns it: the start check refuses a
    /// writer any other role, `PUBLIC` included, may execute (`ZN-H666`). `zn_audit_append`: the
    /// application role and the owner (retention runs, docs/decisions.md 7.11); the control writers:
    /// the operator role and the owner (7.10).
    pub holders: &'static [crate::append_only::Holder],
}

impl Writer {
    /// `name(type, ...)`, the identity signature `to_regprocedure` finds it by.
    #[must_use]
    pub fn signature(&self) -> String {
        let types: Vec<&str> = self.args.iter().map(|ty| ty.as_sql()).collect();
        format!("{}({})", self.name, types.join(", "))
    }

    /// Its result as `pg_get_function_result` spells it (`bigint`, `TABLE(tenant_id bigint)`), the
    /// text the start check compares with the catalog's.
    #[must_use]
    pub fn result(&self) -> String {
        match self.returns {
            WriterReturns::Scalar(ty) => ty.catalog_name().to_owned(),
            WriterReturns::Table(columns) => {
                let columns: Vec<String> = columns
                    .iter()
                    .map(|(name, ty)| format!("{name} {}", ty.catalog_name()))
                    .collect();
                format!("TABLE({})", columns.join(", "))
            }
        }
    }
}

/// The writer definers that may exist, each with its exact arguments, return and the migration
/// that creates it (docs/decisions.md 7.7 "Writer definers", 7.10): the audit log's append for the
/// application role, and the control audit's append, tenant creation and tenant moves for the
/// operator role. Adding one is a decision recorded in 7.7 or 7.10; none of them reads or returns
/// across tenants (rule 8).
pub const WRITERS: [Writer; 4] = [
    Writer {
        name: "zn_audit_append",
        args: &[SqlType::Bytea],
        returns: WriterReturns::Scalar(SqlType::Int8),
        migration: AUDIT_LOG_MIGRATION,
        holders: &[
            crate::append_only::Holder::App,
            crate::append_only::Holder::Owner,
        ],
    },
    Writer {
        name: "zn_control_audit_append",
        args: &[SqlType::ByteaArray],
        returns: WriterReturns::Scalar(SqlType::Int8),
        migration: CONTROL_AUDIT_MIGRATION,
        holders: &[
            crate::append_only::Holder::Operator,
            crate::append_only::Holder::Owner,
        ],
    },
    Writer {
        name: "zn_tenant_create",
        args: &[SqlType::Text, SqlType::Text, SqlType::Int4, SqlType::Bytea],
        returns: WriterReturns::Scalar(SqlType::Int8),
        migration: OPERATOR_WRITES_MIGRATION,
        holders: &[
            crate::append_only::Holder::Operator,
            crate::append_only::Holder::Owner,
        ],
    },
    Writer {
        name: "zn_tenant_move",
        args: &[
            SqlType::Text,
            SqlType::Int8Array,
            SqlType::Int4,
            SqlType::ByteaArray,
        ],
        returns: WriterReturns::Table(&[("tenant_id", SqlType::Int8)]),
        migration: TENANT_LIFECYCLE_MIGRATION,
        holders: &[
            crate::append_only::Holder::Operator,
            crate::append_only::Holder::Owner,
        ],
    },
];

impl SqlType {
    /// The type as the catalog's own functions print it (`format_type`, `pg_get_function_result`).
    #[must_use]
    pub fn catalog_name(self) -> &'static str {
        match self {
            Self::Int4 => "integer",
            Self::Int8 => "bigint",
            Self::Int8Array => "bigint[]",
            Self::Text => "text",
            Self::Bytea => "bytea",
            Self::ByteaArray => "bytea[]",
            Self::Timestamptz => "timestamp with time zone",
            Self::TextArray => "text[]",
            Self::Numeric => "numeric",
            Self::Bool => "boolean",
        }
    }
}

impl Function {
    /// A writer definer built from its [`WRITERS`] entry: `spec` must carry
    /// [`Security::Writer`] and match the entry (see [`FunctionError::Writer`]).
    ///
    /// # Errors
    /// `ZN-S389` for a spec that is not a writer or is unlike its entry, `ZN-S391` for one that
    /// cannot be rendered.
    pub(crate) fn writer(spec: FunctionSpec) -> Result<Self, FunctionError> {
        if !matches!(spec.security, Security::Writer { .. }) {
            return Err(FunctionError::Writer {
                function: spec.name.as_str().to_owned(),
                why: "it does not run as the audit role (Security::Writer)".to_owned(),
            });
        }
        Self::new(spec)
    }

    /// Whether it is a writer definer ([`Security::Writer`]).
    #[must_use]
    pub fn is_writer(&self) -> bool {
        matches!(self.0.security, Security::Writer { .. })
    }
}

/// What a writer must be: its [`WRITERS`] entry's arguments and return, `plpgsql` with a block body
/// (`BEGIN` or `DECLARE` first, `END` last), `VOLATILE`, and its owner never in the execute list.
fn check_writer(spec: &FunctionSpec, owner: &AppRole) -> Result<(), FunctionError> {
    let function = spec.name.as_str();
    let refuse = |why: String| FunctionError::Writer {
        function: function.to_owned(),
        why,
    };
    let Some(entry) = WRITERS.iter().find(|w| w.name == function) else {
        return Err(refuse(
            "it is not in the reviewed list of writers".to_owned(),
        ));
    };
    let args: Vec<SqlType> = spec.args.iter().map(|(_, ty)| *ty).collect();
    if args.as_slice() != entry.args {
        return Err(refuse(format!(
            "it must take exactly the arguments of {}",
            entry.signature()
        )));
    }
    let same_return = match (&spec.returns, entry.returns) {
        (Returns::Scalar(ty), WriterReturns::Scalar(want)) => *ty == want,
        (Returns::Table(columns), WriterReturns::Table(want)) => columns
            .iter()
            .map(|(n, t)| (n.as_str(), *t))
            .eq(want.iter().copied()),
        _ => false,
    };
    if !same_return {
        return Err(refuse(format!("it must return {}", entry.result())));
    }
    if spec.language != Language::Plpgsql {
        return Err(refuse(
            "it must be LANGUAGE plpgsql (a writer locks a head row, raises and computes a hash)"
                .to_owned(),
        ));
    }
    let body = match spec.body {
        FunctionBody::Fixed(body) => body.trim().to_ascii_uppercase(),
        FunctionBody::NumberKey { .. } => String::new(),
    };
    let tail = body.trim_end_matches(';').trim_end();
    let block = (body.starts_with("BEGIN") || body.starts_with("DECLARE"))
        && tail
            .strip_suffix("END")
            .is_some_and(|rest| rest.ends_with(|c: char| c.is_whitespace() || c == ';'));
    if !block {
        return Err(refuse(
            "its body must be one plpgsql block (BEGIN or DECLARE ... END)".to_owned(),
        ));
    }
    if spec.volatility != Volatility::Volatile {
        return Err(refuse("it writes, so it must be VOLATILE".to_owned()));
    }
    if spec.execute.contains(owner) {
        return Err(refuse(format!(
            "its owner {:?} is in the execute list",
            owner.ident().as_str()
        )));
    }
    Ok(())
}
