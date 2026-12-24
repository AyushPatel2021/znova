//! The attach guard (docs/decisions.md 7.8 "Attaching a file", build step 3b): a write may set a
//! `file` field only to a file the caller uploaded for that same model and field less than
//! `ZN_FILES_UNUSED_GRACE_S` ago, or keep the file the record already holds there. Anything else,
//! another user's file, another tenant's id, an old file, a file of another field or an id that does
//! not exist, is the same `422 ZN-F246` at the field's pointer (rule 19: another's file answers like a
//! missing one).
//!
//! Round trips (rule 17): one `zn_guard` statement in the write's transaction, one check per model
//! and field over every id the write names of it, sent together with the write's first statement
//! (the insert of a create, the version read of an update), so it rides that round trip. A write
//! without a file id sends nothing more. The probe reads `zn_file` by its key `(tenant_id, id)` and a
//! kept file through the record's key, so no index is needed beyond those (rule 18); the ids are
//! bounded by the fields and the children a write may name.

use std::time::{Duration, SystemTime};

use axum::http::StatusCode;
use zn_engine::registry::{Field, Model, ModelRef};
use zn_sql::DbError;
use zn_sql::query::{
    Check, CmpOp, Col, Cond, Exists, Guard, Probe, TableRef, TenantId, Value, Verdict,
};

use super::{id_is, ident, root};
use crate::clock;
use crate::error::ApiError;

/// The alias of `zn_file` in the probe; the record's root alias differs from it.
const FILE_ALIAS: &str = "zn_f";

/// One file id a write sets on a `file` field, with where it stands in the request.
pub(crate) struct Attach<'a> {
    pub field: &'a Field,
    pub pointer: String,
    pub id: i64,
}

/// The record an update writes: a file it already holds in the field stays without the check, seen
/// within the caller's update scope (an unreadable record holds nothing, so the answer never tells
/// what it references).
pub(crate) struct Keep<'s> {
    pub model: &'s Model,
    /// The caller's rows for the update (its scope, narrowed like the write's own filter).
    pub rows: Cond,
    pub id: i64,
}

/// A write's attach checks: the guard, and for each check (its op) the values it covers in request
/// order, to point the refusal at the first one the verdict names.
pub(crate) struct Attaching {
    guard: Guard,
    groups: Vec<Vec<(String, i64)>>,
}

/// The one refusal of a file id that may not be attached, at `pointer`.
pub(crate) fn refused(pointer: &str) -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        zn_files::error::code::NO_TARGET,
        "the file cannot be attached here",
    )
    .at(pointer)
    .fix("upload the file for this field and attach it soon after")
}

/// A field's stable key as an upload records it (`<declaring module>:<stable id>`).
fn field_key(field: &Field) -> String {
    format!("{}:{}", field.key.declared_by, field.key.stable_id)
}

fn file_col(column: &str) -> Result<Col, ApiError> {
    Ok(Col {
        alias: ident(FILE_ALIAS)?,
        column: ident(column)?,
    })
}

fn is(column: &str, value: Value) -> Result<Cond, ApiError> {
    Ok(Cond::Cmp {
        col: file_col(column)?,
        op: CmpOp::Eq,
        value,
    })
}

impl Attaching {
    /// The checks for `writes` (each model with the file ids written to it) by `user` of `tenant`,
    /// `None` when nothing attaches. Files uploaded before `now - grace` are too old.
    ///
    /// # Errors
    /// `422 ZN-F246` at the first value when the caller is no user (nobody uploaded for it), with
    /// nothing sent; an internal error when a field has no column.
    pub fn new(
        tenant: TenantId,
        user: Option<i64>,
        (grace, now): (Duration, SystemTime),
        writes: &[(&Model, &[Attach<'_>])],
        keep: Option<&Keep<'_>>,
    ) -> Result<Option<Self>, ApiError> {
        let Some(first) = writes.iter().flat_map(|(_, a)| a.iter()).next() else {
            return Ok(None);
        };
        let Some(user) = user else {
            return Err(refused(&first.pointer));
        };
        let cutoff = clock::instant(now.checked_sub(grace).unwrap_or(SystemTime::UNIX_EPOCH));
        let mut keys: Vec<(ModelRef, &Field)> = Vec::new();
        let mut checks: Vec<Check> = Vec::new();
        let mut groups: Vec<Vec<(String, i64)>> = Vec::new();
        for (model, attached) in writes {
            for a in *attached {
                let at = keys
                    .iter()
                    .position(|(m, f)| *m == model.handle() && f.name == a.field.name);
                let op = if let Some(op) = at {
                    op
                } else {
                    keys.push((model.handle(), a.field));
                    checks.push(Check {
                        verdict: Verdict::Reference,
                        op: u32::try_from(checks.len())
                            .map_err(|_| ApiError::internal("too many attach checks"))?,
                        rows: Probe::Absent {
                            from: TableRef {
                                table: ident(zn_sql::files::FILE_TABLE)?,
                                alias: ident(FILE_ALIAS)?,
                            },
                            ids: Vec::new(),
                            ok: ok(model, a.field, user, &cutoff, keep)?,
                        },
                    });
                    groups.push(Vec::new());
                    checks.len() - 1
                };
                if let Some(Check {
                    rows: Probe::Absent { ids, .. },
                    ..
                }) = checks.get_mut(op)
                {
                    ids.push(a.id);
                }
                if let Some(group) = groups.get_mut(op) {
                    group.push((a.pointer.clone(), a.id));
                }
            }
        }
        Ok(Some(Self {
            guard: Guard { tenant, checks },
            groups,
        }))
    }

    /// The guard statement to send with the write's first statement.
    pub fn guard(&self) -> &Guard {
        &self.guard
    }

    /// The answer for `e` when it is this guard's verdict: `422 ZN-F246` at the first value (in
    /// request order) of the failing check that the verdict names; `None` for any other error.
    pub fn answer(&self, e: &DbError) -> Option<ApiError> {
        let DbError::Verdict {
            verdict: Verdict::Reference,
            op,
            ids,
        } = e
        else {
            return None;
        };
        let group = self.groups.get(usize::try_from(*op).ok()?)?;
        let (pointer, _) = group
            .iter()
            .find(|(_, id)| ids.contains(id))
            .or_else(|| group.first())?;
        Some(refused(pointer))
    }
}

/// Which `zn_file` rows `field` of `model` may take: uploaded by `user` for that model and field
/// after `cutoff`, or, for the record `keep` names, the file it holds there now.
fn ok(
    model: &Model,
    field: &Field,
    user: i64,
    cutoff: &str,
    keep: Option<&Keep<'_>>,
) -> Result<Cond, ApiError> {
    let fresh = Cond::And(vec![
        is("model", Value::Text(model.id.clone()))?,
        is("field", Value::Text(field_key(field)))?,
        is("created_by", Value::Int(user))?,
        Cond::Cmp {
            col: file_col("created_at")?,
            op: CmpOp::Gt,
            value: Value::Timestamp(cutoff.to_owned()),
        },
    ]);
    let Some(keep) = keep.filter(|k| k.model.handle() == model.handle()) else {
        return Ok(fresh);
    };
    let Some(column) = field.column() else {
        return Err(ApiError::internal(&format!("{} has no column", field.name)));
    };
    let from = root(model)?;
    let held = Cond::Exists(Box::new(Exists {
        join: vec![(
            Col {
                alias: from.alias.clone(),
                column: column.clone(),
            },
            file_col("id")?,
        )],
        from,
        filter: Cond::And(vec![keep.rows.clone(), id_is(keep.id)?]),
    }));
    Ok(Cond::Or(vec![fresh, held]))
}

/// The grace `ZN_FILES_UNUSED_GRACE_S` of `files`, or its default without a store (a write that
/// keeps its file still passes then; no upload can be attached since none can be made).
pub(crate) fn grace(files: Option<&zn_files::Files>) -> Duration {
    files.map_or_else(
        || zn_files::Settings::default().unused_grace,
        |f| f.settings().unused_grace,
    )
}

#[cfg(test)]
mod tests;
