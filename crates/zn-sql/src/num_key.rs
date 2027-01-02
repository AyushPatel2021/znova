//! The key that sorts a number (docs/decisions.md 5 "Indexes for declared paths", *Number keys*, #982). No
//! comparison of `numeric` is leakproof, so under row-level security Postgres never takes one as an index
//! condition; those of `bytea` are. A decimal or money column can therefore have a key column beside it, named
//! with [`KEY_SUFFIX`], whose bytes sort as the numbers do.
//!
//! - `zn_num_key(v numeric) RETURNS bytea` ([`FUNCTION`], [`MIGRATION`]): the key of any number, never an error.
//!   Null for null, and one key for equal numbers (`1.5` and `1.500`). The first byte is the kind, in `numeric`'s
//!   own order: `00` -Infinity, `7f` below zero, `80` zero, `81` above zero, `fe` Infinity, `ff` `NaN`. After
//!   `81` come the weight of the first base 10,000 digit (plus 32,768, two bytes) and the digits as
//!   `numeric_send` writes them; after `7f` the weight turned round and the digits of `2 * 10000^(weight + 1) +
//!   v`, which grow as `v` does and always start with the digit 1. At the largest weight that sum is past
//!   `numeric`'s range, so there its leading 1 and the zeros after it are written by hand.
//! - One `BEFORE` row trigger per key column ([`crate::ddl::NumberKey`]) writes the key from the value the row
//!   ends up with, whoever writes it: a release that knows no key column too.
//!
//! The text of the trigger's function is a contract: a server refuses to start over a trigger on a tenant table
//! whose function differs from the text it renders itself (`reviewed`, `ZN-H434`), and the release before must
//! still start after an upgrade. A new text is therefore accepted one release before one is made with it.

use crate::ddl::{
    AppRole, DdlOp, FrameworkMigration, Function, FunctionBody, FunctionError, FunctionSpec,
    Language, Returns, SEARCH_PATH, Security, SqlType, Volatility,
};
use crate::ident::Ident;

/// The migration that creates the function (docs/decisions.md 5, "Reserved zn-sql migration ids").
pub const MIGRATION: &str = "sql-0031-num-key";

/// `zn_num_key`.
pub const FUNCTION: &str = "zn_num_key";

/// The end of every key column's name: `__` keeps it apart from every authored name.
pub const KEY_SUFFIX: &str = "__nk";

/// `bytea` constants are written as escape strings, so `standard_conforming_strings` changes nothing. The last
/// part is the largest weight, 32,767: `9999e131068 + v + 1e131068` is `10^131072 + v` without leaving the range
/// on the way, and the groups of zeros it starts with are the ones its weight lost.
const BODY: &str = "DECLARE
  s bytea;
  w int;
BEGIN
  IF v = 0 THEN
    RETURN E'\\\\x80'::bytea;
  END IF;
  IF v IN ('NaN', 'Infinity', '-Infinity') THEN
    RETURN CASE v WHEN '-Infinity' THEN E'\\\\x00'::bytea WHEN 'Infinity' THEN E'\\\\xfe'::bytea
      ELSE E'\\\\xff'::bytea END;
  END IF;
  s := numeric_send(v);
  w := get_byte(s, 2) * 256 + get_byte(s, 3);
  IF w > 32767 THEN
    w := w - 65536;
  END IF;
  IF v > 0 THEN
    RETURN E'\\\\x81'::bytea || substr(int4send(w + 32768), 3) || substr(s, 9);
  END IF;
  IF w < 32767 THEN
    RETURN E'\\\\x7f'::bytea || substr(int4send(32767 - w), 3)
      || substr(numeric_send(2 * ('1e' || 4 * (w + 1))::numeric + v), 9);
  END IF;
  s := numeric_send(9999e131068 + v + 1e131068);
  w := get_byte(s, 2) * 256 + get_byte(s, 3);
  IF w > 32767 THEN
    w := w - 65536;
  END IF;
  RETURN E'\\\\x7f00000001'::bytea || decode(repeat('0000', 32767 - w), 'hex') || substr(s, 9);
END;";

/// `zn_num_key(numeric)`, as [`crate::control::functions`] names it.
#[must_use]
pub fn signature() -> String {
    format!("{FUNCTION}({})", SqlType::Numeric.as_sql())
}

/// zn-sql's number key migration: [`MIGRATION`], the function alone, executable by `app_role`: the triggers run
/// as the writer. Expand only, `CREATE OR REPLACE`.
///
/// # Errors
/// Never in practice: the names and the body are constants the tests prove valid.
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, FunctionError> {
    let id = |name| Ident::new(name).map_err(|e| FunctionError::name(FUNCTION, &e));
    let function = Function::new(FunctionSpec {
        name: id(FUNCTION)?,
        args: vec![(id("v")?, SqlType::Numeric)],
        returns: Returns::Scalar(SqlType::Bytea),
        body: FunctionBody::Fixed(BODY),
        language: Language::Plpgsql,
        volatility: Volatility::Immutable,
        security: Security::Invoker,
        execute: vec![app_role.clone()],
        public: false,
        parallel_safe: true,
        strict: true,
    })?;
    Ok(vec![FrameworkMigration {
        id: MIGRATION,
        ops: vec![DdlOp::Function(function)],
    }])
}

/// The text of a key's trigger function, as an SQL expression over `key` and `column`, SQL expressions of the two
/// names: `BEGIN NEW."<key>" := "<framework schema>".zn_num_key(NEW."<column>"); RETURN NEW; END`. The one place
/// it is written: the function is created from it and the start compares with it. Every name is quoted here
/// rather than by `quote_ident`, which quotes only the names the server's own keywords and settings ask for, so
/// another major version or a role's `quote_all_identifiers` would change the text.
pub(crate) fn trigger_body(key: &str, column: &str) -> String {
    let quoted = |name: &str| format!("'\"' || pg_catalog.replace({name}, '\"', '\"\"') || '\"'");
    format!(
        "'BEGIN NEW.' || {} || ' := ' || {} || '.{FUNCTION}(NEW.' || {} || '); RETURN NEW; END'",
        quoted(key),
        quoted("pg_catalog.current_schema()::text"),
        quoted(column)
    )
}

/// Whether the `pg_trigger` row `g` is a key's trigger as [`crate::ddl::DdlOp::NumberKey`] makes it, as an SQL
/// condition that reads the framework schema from the list `fs` of the start's check. The caller asks it with
/// `IS TRUE`, so an answer of null could only refuse.
///
/// Every part is needed: before each inserted or updated row, enabled as made, without arguments or a `WHEN`,
/// for one column; its function in the framework schema, run as the writer, `plpgsql` under the fixed search
/// path, its text [`trigger_body`] for that column and a `bytea` column of the same table named as a key.
pub(crate) fn reviewed(g: &str) -> String {
    let body = trigger_body("nk.attname::text", "nv.attname::text");
    let suffix = KEY_SUFFIX.len();
    let mutant = std::env::var("MUTANT").unwrap_or_default();
    if mutant == "oldcheck" {
        return "FALSE".to_owned();
    }
    let out = format!(
        "({g}.tgtype = 23 AND {g}.tgenabled = 'O' AND {g}.tgnargs = 0 AND {g}.tgqual IS NULL \
         AND array_length({g}.tgattr, 1) = 1 \
         AND EXISTS (SELECT 1 FROM pg_proc AS nf JOIN pg_language AS nl ON nl.oid = nf.prolang \
         JOIN pg_attribute AS nv ON nv.attrelid = {g}.tgrelid AND nv.attnum = {g}.tgattr[0] \
         JOIN pg_attribute AS nk ON nk.attrelid = {g}.tgrelid AND NOT nk.attisdropped \
         AND nk.atttypid = 'bytea'::regtype AND right(nk.attname::text, {suffix}) = '{KEY_SUFFIX}' \
         WHERE nf.oid = {g}.tgfoid AND nf.pronamespace IN (SELECT oid FROM fs) \
         AND NOT nf.prosecdef AND nl.lanname = 'plpgsql' \
         AND nf.proconfig = ARRAY['search_path={SEARCH_PATH}'] AND nf.prosrc = {body}))"
    );
    if mutant == "language" {
        assert!(out.contains("AND nl.lanname = 'plpgsql' "));
        return out.replace("AND nl.lanname = 'plpgsql' ", "");
    }
    out
}

#[cfg(test)]
mod tests;
