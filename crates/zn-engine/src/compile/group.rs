//! Which fields a grouping may use: the group route's own rule (`POST /models/{model}/group`), shared
//! with `zn check`'s view defaults (docs/decisions.md 4.2 part 11.5), so a default the check accepts
//! is one the route accepts, now and after either changes.
//!
//! A field may be grouped when it is a field of the model with a column (not `children`, not
//! `ref_many`, not a computed field without storage), readable, not sensitive and neither `json`
//! nor `file`. Each caller adds its own checks: the route reads every target of a `ref` as the caller
//! (`ZN-H421`), `zn check` asks that the field be visible to the view's module.

use crate::manifest::FieldKind;
use crate::registry::{Field, Model};

/// Why a field cannot be grouped, in the order the rule checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ungroupable<'a> {
    /// No field of that name, one that is not readable, or one without a column.
    Unreadable,
    /// A sealed value has no groups (decisions 7.11 part 2).
    Sensitive(&'a Field),
    /// A `json` or `file` field.
    Kind(&'a Field),
}

/// The field `name` of `model` when a grouping may use it and it is `readable`: to the caller, for
/// the route ([`crate::rights`]); to anybody, for `zn check`, which knows no caller.
///
/// # Errors
/// [`Ungroupable`]: the first rule the field breaks.
pub fn term<'a>(
    model: &'a Model,
    name: &str,
    readable: impl FnOnce(&Field) -> bool,
) -> Result<&'a Field, Ungroupable<'a>> {
    let Some(f) = model
        .field(name)
        .filter(|f| f.column().is_some() && readable(f))
    else {
        return Err(Ungroupable::Unreadable);
    };
    if f.sensitive {
        return Err(Ungroupable::Sensitive(f));
    }
    if matches!(f.kind, FieldKind::Json | FieldKind::File { .. }) {
        return Err(Ungroupable::Kind(f));
    }
    Ok(f)
}
