//! Finding codes of the schema planner (`docs/error-codes.md`, `ZN-M0xx`). Never reused.

use zn_engine::check::{Finding, Severity};

/// A table, column or constraint name is not a valid identifier.
pub const INVALID_NAME: &str = "ZN-M001";
/// Two models of one module, or two fields of one (module, model), share a stable id.
pub const DUPLICATE_STABLE_ID: &str = "ZN-M002";
/// A reference or an extension names a model that is not installed.
pub const UNKNOWN_TARGET: &str = "ZN-M003";
/// A unique constraint lists a field that does not exist or has no column.
pub const UNIQUE_FIELD: &str = "ZN-M004";
/// A default or a text value does not fit the field or cannot be stored.
pub const BAD_VALUE: &str = "ZN-M005";
/// A field would take the name of a system column.
pub const SYSTEM_COLUMN: &str = "ZN-M006";
/// Two models or fields would share one physical table or column.
pub const NAME_TAKEN: &str = "ZN-M007";
/// A retired stable id is in use again.
pub const RETIRED_REUSED: &str = "ZN-M008";
/// Decimal precision or scale outside what Postgres stores.
pub const DECIMAL_RANGE: &str = "ZN-M009";
/// A model or field vanished while another appeared: rename or retire it explicitly.
pub const RENAME_OR_RETIRE: &str = "ZN-M010";
/// A required field on an existing table needs a default and a backfill.
pub const REQUIRED_NEEDS_DEFAULT: &str = "ZN-M020";
/// The kind or storage of a field changed; in-place type changes are not allowed.
pub const KIND_CHANGED: &str = "ZN-M021";
/// Enum keys were removed while rows may still hold them.
pub const ENUM_KEYS_REMOVED: &str = "ZN-M022";
/// A string maximum was added or lowered while rows may be longer.
pub const STRING_MAX_TIGHTENED: &str = "ZN-M023";
/// A required reference cannot use `on_delete: set_null`.
pub const SET_NULL_REQUIRED: &str = "ZN-M024";
/// A unique constraint kept its name but changed its fields.
pub const UNIQUE_CHANGED: &str = "ZN-M025";
/// Check constraints need the filter compiler's DDL output, which does not exist yet.
pub const CHECK_UNSUPPORTED: &str = "ZN-M060";
/// An installed field's sequence changes its `kind`, `scope`, `reset`, `date` or `assign`, or an
/// installed field gains or loses its `sequence` (docs/decisions.md 7.17).
pub const SEQUENCE_CHANGED: &str = "ZN-H818";
/// Warning: an installed model or extension field is absent because its file is disabled; kept as is.
pub const DISABLED_KEPT: &str = "ZN-M011";
/// A module relation would start with a reserved prefix: `zn_` (the framework's tables) or `pg_`
/// (Postgres' catalog); decisions 7.1 "Reserved module names".
pub const RESERVED_RELATION: &str = "ZN-M161";
/// Warning: a bridge that was active waits for a module, and what the database holds of it is kept,
/// not loaded; or a required field of one that returned may hold no value (docs/decisions.md 5 "A
/// held bridge").
pub const HELD: &str = "ZN-M280";

pub(crate) fn error(
    code: &'static str,
    module: &str,
    pointer: &str,
    message: String,
    fix: Option<String>,
) -> Finding {
    Finding {
        code,
        severity: Severity::Error,
        module: module.to_owned(),
        pointer: pointer.to_owned(),
        message,
        fix,
    }
}

pub(crate) fn warning(
    code: &'static str,
    module: &str,
    pointer: &str,
    message: String,
    fix: Option<String>,
) -> Finding {
    Finding {
        severity: Severity::Warning,
        ..error(code, module, pointer, message, fix)
    }
}
