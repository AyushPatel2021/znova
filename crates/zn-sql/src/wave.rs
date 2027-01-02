//! The `zn_guard` function a wave's verdicts and locks call ([`crate::render::guard`],
//! [`crate::render::lock`]) and the framework migration that creates it (`sql-0002-guard`,
//! docs/decisions.md 5 and 8 "Waves"). The waves themselves are [`crate::db::Wave`].
//!
//! `zn_guard(bad int8[], verdict text, op int4, rule int4) RETURNS int4` raises `verdict` as the
//! SQLSTATE when `bad` holds an id, with `{"op": op, "rule": rule, "ids": bad}` in `DETAIL`, and
//! returns 0 otherwise. `verdict` must be one of ours (`ZNV01`-`ZNV07`, a class Postgres never
//! uses), so the function cannot be made to fake a server error such as a serialization failure
//! or a terminated session. `SECURITY INVOKER` with the fixed search path, `EXECUTE` revoked from
//! `PUBLIC` and granted to the application role only.

use crate::ddl::{
    AppRole, DdlOp, FrameworkMigration, Function, FunctionBody, FunctionError, FunctionSpec,
    Language, Returns, Security, SqlType, Volatility,
};
use crate::ident::Ident;

/// The function's name.
pub const GUARD_FUNCTION: &str = "zn_guard";

/// The migration that creates it.
pub const GUARD_MIGRATION: &str = "sql-0002-guard";

/// Its arguments, in order: the one list its op and the application role's function set
/// ([`crate::control::functions`]) are both built from.
pub const GUARD_ARGS: [(&str, SqlType); 4] = [
    ("bad", SqlType::Int8Array),
    ("verdict", SqlType::Text),
    ("op", SqlType::Int4),
    ("rule", SqlType::Int4),
];

/// The body: refuses a verdict that is not ours, then raises when `bad` is not empty.
const GUARD_BODY: &str = "BEGIN
  IF verdict IS NULL OR verdict !~ '^ZNV0[1-7]$' THEN
    RAISE EXCEPTION 'zn_guard: % is not a verdict of ours', verdict;
  END IF;
  IF cardinality(bad) > 0 THEN
    RAISE EXCEPTION USING ERRCODE = verdict, MESSAGE = 'zn guard',
      DETAIL = json_build_object('op', op, 'rule', rule, 'ids', bad)::text;
  END IF;
  RETURN 0;
END;";

fn id(name: &str) -> Result<Ident, FunctionError> {
    Ident::new(name).map_err(|e| FunctionError::name(GUARD_FUNCTION, &e))
}

/// The function as an op, executable by `app_role` only.
///
/// # Errors
/// Never in practice: the names and the body are constants the tests prove valid.
pub fn function(app_role: &AppRole) -> Result<DdlOp, FunctionError> {
    Function::new(FunctionSpec {
        name: id(GUARD_FUNCTION)?,
        args: GUARD_ARGS
            .iter()
            .map(|(name, ty)| Ok((id(name)?, *ty)))
            .collect::<Result<_, FunctionError>>()?,
        returns: Returns::Scalar(SqlType::Int4),
        body: FunctionBody::Fixed(GUARD_BODY),
        language: Language::Plpgsql,
        volatility: Volatility::Volatile,
        security: Security::Invoker,
        execute: vec![app_role.clone()],
        public: false,
        parallel_safe: false,
        strict: false,
    })
    .map(DdlOp::Function)
}

/// zn-sql's wave migrations: `sql-0002-guard`, the `zn_guard` function (after `sql-0001-across`,
/// [`crate::across::framework_migrations`]).
///
/// # Errors
/// Never in practice (see [`function`]).
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, FunctionError> {
    Ok(vec![FrameworkMigration {
        id: GUARD_MIGRATION,
        ops: vec![function(app_role)?],
    }])
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_guard_function_is_an_invoker_with_the_fixed_path_executable_by_the_app_role_only() {
        let app = AppRole::new(Ident::new("zn_app").unwrap()).unwrap();
        let lists = framework_migrations(&app).unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].id, "sql-0002-guard");
        let [DdlOp::Function(f)] = lists[0].ops.as_slice() else {
            panic!("one function op");
        };
        assert!(!f.is_definer());
        assert_eq!(f.signature(), "\"zn_guard\"(int8[], text, int4, int4)");
        let sql = lists[0].ops[0].unit();
        assert!(sql.contains("RETURNS int4"), "{sql}");
        assert!(
            sql.contains("LANGUAGE plpgsql VOLATILE SECURITY INVOKER"),
            "{sql}"
        );
        assert!(
            sql.contains("SET search_path = pg_catalog, pg_temp"),
            "{sql}"
        );
        assert!(
            sql.contains(
                "REVOKE ALL ON FUNCTION \"zn_guard\"(int8[], text, int4, int4) FROM PUBLIC"
            ),
            "{sql}"
        );
        assert!(
            sql.contains(
                "GRANT EXECUTE ON FUNCTION \"zn_guard\"(int8[], text, int4, int4) TO \"zn_app\""
            ),
            "{sql}"
        );
        assert!(!sql.contains("OWNER TO"), "{sql}");
    }
}
