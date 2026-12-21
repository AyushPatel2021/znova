//! Keyset cursors (`docs/decisions.md` section 3 "No data caps"): `next` on a page and each entry of
//! `more` say where the following page starts, and come back as `after`.
//!
//! A cursor is base64url (no padding) of `{"m": model, "f": field | null, "o": ["-date", "id"],
//! "k": [keys] | null}`: the model whose rows it pages (for a related list, the list's target model)
//! with the related field of the parent (`null` for a search, read or group), its sort order (field
//! names, `-` for descending, ` nulls first` after a field sorted nulls first, ending in the unique
//! key), and the last row's sort keys in the record
//! API's JSON form (`k: null` starts at the beginning). It carries no signature: the caller's scope
//! and filter apply to every page whatever the cursor says, and the keys are values of fields the
//! caller may sort on (sorting needs read permission), so a made-up cursor only moves where a page
//! starts and reads nothing the caller could not read with a filter. A cursor of another model,
//! field or order, one longer than `ZN_CURSOR_MAX_BYTES` ([`CURSOR_MAX_BYTES`] by default), or one whose keys are no values of their
//! columns' storage type, is `400 ZN-H457`. The filter is not bound: with another filter the next
//! page still holds only rows of that filter. Keys are parsed by storage type only, never with the
//! write-time checks (an enum key retired since, a `max` lowered since): a row written under an
//! older release never stops paging.
//!
//! A field's nulls placement is named because it follows the field's `required` flag
//! (docs/decisions.md section 3 "Tie-break and nulls of a descending order"): while a field made
//! optional rolls out, an instance that still reads it as required sorts `-x` nulls first
//! (`["-x nulls first", "-id"]`) and one that reads the new release sorts it nulls last
//! (`["-x", "-id"]`), so a walk crossing the two is `ZN-H457`, never a page in the other order. A
//! system column's placement follows its name alone and is never named (`-id` alone stays
//! `["-id"]`).

use axum::http::StatusCode;
use serde_json::{Map, Value as Json, json};
use zn_engine::compile::parse_date;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Model, SortColumn, never_null};
use zn_sql::ddl::Decimal;
use zn_sql::query::{Col, Dir, OrderBy, Value};

use super::values::{is_rfc3339, to_json};
use crate::error::{ApiError, code};

/// `ZN_CURSOR_MAX_BYTES` by default: most bytes of one `after` cursor, checked before it is
/// decoded. A protection limit on one request's input (a cursor holds one row's sort keys, so only
/// a sort key of tens of kilobytes of text comes near it). Larger is `400 ZN-H457`.
pub const CURSOR_MAX_BYTES: usize = 64 * 1024;

/// What a cursor pages: the model (and related field), and the name and kind of each sort key.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    model: String,
    field: Option<String>,
    /// Sort keys in order, `-` before a descending one.
    order: Vec<String>,
    kinds: Vec<FieldKind>,
}

/// The sort keys of a page and where they sit among its columns.
#[derive(Debug, Clone, PartialEq)]
pub struct Keys {
    pub spec: Spec,
    /// The column of each key in the read's columns.
    pub at: Vec<usize>,
    /// Whether each key's column may hold nulls (`zn_sql::keyset`), failing closed: a field that is
    /// not required, `created_by` and `updated_by` may, as `zn_engine::registry::never_null` says
    /// (the list the compiler reads too); so may a required field, whose `NOT NULL` an install run
    /// of the next release may drop while this process serves ([`Keys::trusting`] reads the view
    /// that says it did not); `id`, `version`, `created_at`, `updated_at` and a link's target never
    /// do (docs/decisions.md section 3 "A field made optional during a rolling deploy").
    pub nullable: Vec<bool>,
    /// The table of the keys' columns.
    pub table: zn_sql::Ident,
    /// The column of each key on a required field, which a run may make nullable; `None` for the
    /// others.
    pub relaxable: Vec<Option<zn_sql::Ident>>,
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, code::BAD_CURSOR, message)
        .at("/after")
        .fix("start again without after, from the first page")
}

/// The name, kind and nullability of the field stored in `col` of `model`, and whether it is a
/// field (else a system column).
fn key_of(model: &Model, col: &Col) -> Result<(String, FieldKind, bool, bool), ApiError> {
    if let Some(f) = model
        .fields()
        .iter()
        .find(|f| f.column() == Some(&col.column))
    {
        let nullable = !never_null(SortColumn::Field {
            required: f.required,
        });
        return Ok((f.name.clone(), f.kind.clone(), nullable, true));
    }
    let name = col.column.as_str();
    let kind = match name {
        "id" | "version" | "created_by" | "updated_by" => FieldKind::Int,
        "created_at" | "updated_at" => FieldKind::Datetime,
        _ => {
            return Err(ApiError::internal(&format!(
                "sort column {name} is no field of {}",
                model.id
            )));
        }
    };
    Ok((
        name.to_owned(),
        kind,
        !never_null(SortColumn::System(name)),
        false,
    ))
}

/// The position of `col` in `columns`, appending it when missing (a sort key the caller did not ask
/// for is read but never returned: the answer builders read only the selected columns).
fn place(columns: &mut Vec<Col>, col: &Col) -> usize {
    if let Some(i) = columns.iter().position(|c| c == col) {
        return i;
    }
    columns.push(col.clone());
    columns.len() - 1
}

/// A sort key as the cursor names it: `-` before a descending one, ` nulls first` after a field
/// sorted nulls first (`mark`).
fn named(name: String, dir: Dir, mark: bool) -> String {
    let name = match dir {
        Dir::Asc => name,
        Dir::Desc => format!("-{name}"),
    };
    if mark {
        format!("{name} nulls first")
    } else {
        name
    }
}

impl Keys {
    /// The keys of `order` over rows of `model` (paged as `field` of its parent when set), each placed
    /// among `columns`.
    ///
    /// # Errors
    /// Internal, for a sort column that is no field of the model.
    pub fn of(
        model: &Model,
        field: Option<&str>,
        columns: &mut Vec<Col>,
        order: &[OrderBy],
    ) -> Result<Self, ApiError> {
        let mut names = Vec::with_capacity(order.len());
        let mut kinds = Vec::with_capacity(order.len());
        let mut at = Vec::with_capacity(order.len());
        let mut nullable = Vec::with_capacity(order.len());
        let mut relaxable = Vec::with_capacity(order.len());
        for o in order {
            let (name, kind, null, field) = key_of(model, &o.col)?;
            names.push(named(name, o.dir, field && o.nulls_first));
            kinds.push(kind);
            at.push(place(columns, &o.col));
            // A required field fails closed: nullable unless a fresh view says otherwise.
            let required = field && !null;
            nullable.push(null || required);
            relaxable.push(required.then(|| o.col.column.clone()));
        }
        Ok(Self {
            spec: Spec {
                model: model.id.clone(),
                field: field.map(str::to_owned),
                order: names,
                kinds,
            },
            at,
            nullable,
            table: model.table.clone(),
            relaxable,
        })
    }

    /// The keys of `field`'s `ref_many` list into `target`: its link targets, by id.
    pub fn links(target: &Model, field: &str, columns: &mut Vec<Col>, target_col: &Col) -> Self {
        Self {
            spec: Spec {
                model: target.id.clone(),
                field: Some(field.to_owned()),
                order: vec!["target".to_owned()],
                kinds: vec![FieldKind::Int],
            },
            at: vec![place(columns, target_col)],
            nullable: vec![false],
            table: target.table.clone(),
            relaxable: vec![None],
        }
    }

    /// The cursor after the row holding `columns`.
    ///
    /// # Errors
    /// Internal, for a row without a column of a key (the read selects every key, so never sent).
    pub fn after(&self, columns: &[Option<Value>]) -> Result<String, ApiError> {
        let keys: Option<Vec<Option<Value>>> =
            self.at.iter().map(|&i| columns.get(i).cloned()).collect();
        let keys = keys.ok_or_else(|| ApiError::internal("a row lacks a sort key column"))?;
        Ok(self.spec.encode(Some(&keys)))
    }

    /// The nullability of each key under `view`, when it differs from [`Keys::nullable`]: a key on
    /// a required field whose column no install run recorded as relaxed never holds a null while
    /// the view is trusted (`zn_sql::Db::read_trusting` sends the page only then); `None` when
    /// every such key's column was recorded, or there is none, so trusting changes nothing.
    #[must_use]
    pub fn trusting(&self, view: &crate::relaxed::Relaxed) -> Option<Vec<bool>> {
        let mut changed = false;
        let nullable = self
            .nullable
            .iter()
            .zip(&self.relaxable)
            .map(|(&null, relaxable)| match relaxable {
                Some(column) if !view.contains(self.table.as_str(), column.as_str()) => {
                    changed = true;
                    false
                }
                _ => null,
            })
            .collect();
        changed.then_some(nullable)
    }
}

impl Spec {
    /// The cursor after the row whose sort keys are `keys`; `None` starts at the beginning.
    #[must_use]
    pub fn encode(&self, keys: Option<&[Option<Value>]>) -> String {
        let k = keys.map_or(Json::Null, |keys| {
            Json::Array(keys.iter().cloned().map(to_json).collect())
        });
        let body = json!({ "m": self.model, "f": self.field, "o": self.order, "k": k });
        base64url(body.to_string().as_bytes())
    }

    /// The sort keys `text` (a cursor of this spec) holds; `None` to start at the beginning.
    ///
    /// # Errors
    /// `400 ZN-H457` at `/after` for anything but a cursor of this model, field and order, at most
    /// `max_bytes` long (`ZN_CURSOR_MAX_BYTES`, checked first), whose keys are values of their
    /// columns' storage types.
    pub fn decode(
        &self,
        text: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<Option<Value>>>, ApiError> {
        if text.len() > max_bytes {
            return Err(bad(format!(
                "after holds more than {max_bytes} bytes; no cursor is that long"
            )));
        }
        let bytes = unbase64url(text).ok_or_else(|| bad("after is not a cursor"))?;
        let body: Map<String, Json> = serde_json::from_slice(&bytes)
            .ok()
            .ok_or_else(|| bad("after is not a cursor"))?;
        if body.len() != 4
            || body.get("m") != Some(&json!(self.model))
            || body.get("f") != Some(&json!(self.field))
            || body.get("o") != Some(&json!(self.order))
        {
            return Err(bad(
                "after is a cursor of another model, related list or sort order",
            ));
        }
        let keys = match body.get("k") {
            Some(Json::Null) => return Ok(None),
            Some(Json::Array(keys)) if keys.len() == self.kinds.len() => keys,
            _ => return Err(bad("after does not hold one key per sort field")),
        };
        let mut out = Vec::with_capacity(keys.len());
        for ((key, kind), name) in keys.iter().zip(&self.kinds).zip(&self.order) {
            if key.is_null() {
                out.push(None);
                continue;
            }
            let Some(value) = stored(kind, key) else {
                return Err(bad(format!(
                    "after holds a key that is no value of {name:?}"
                )));
            };
            out.push(Some(value));
        }
        Ok(Some(out))
    }
}

/// The value `json` holds for a column of `kind`, by storage type only (text, whole number,
/// decimal, date, instant, bool), as the decoder reads it back; `None` when it is no such value
/// (`null` included: [`Spec::decode`] reads a null key first).
fn stored(kind: &FieldKind, json: &Json) -> Option<Value> {
    let text = || json.as_str().filter(|s| !s.contains('\0'));
    let value = match kind {
        FieldKind::String { .. }
        | FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url
        | FieldKind::Enum { .. } => Value::Text(text()?.to_owned()),
        FieldKind::Int | FieldKind::Ref { .. } => Value::Int(json.as_i64()?),
        FieldKind::Bool => Value::Bool(json.as_bool()?),
        FieldKind::Decimal { .. } | FieldKind::Money { .. } => {
            let s = text()?;
            Decimal::new(s)?;
            Value::Decimal(s.to_owned())
        }
        FieldKind::Date => {
            let s = text()?;
            parse_date(s)?;
            Value::Date(s.to_owned())
        }
        FieldKind::Datetime => Value::Timestamp(text().filter(|s| is_rfc3339(s))?.to_owned()),
        FieldKind::RefMany { .. }
        | FieldKind::Children { .. }
        | FieldKind::Json
        | FieldKind::File { .. } => return None,
    };
    Some(value)
}

// ── base64url without padding (RFC 4648 section 5): base64 is wrapped by zn-auth only ──

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=chunk.len() {
            let six = (n >> (18 - 6 * i)) & 63;
            out.push(char::from(ALPHABET[six as usize]));
        }
    }
    out
}

fn sextet(c: u8) -> Option<u32> {
    ALPHABET
        .iter()
        .position(|&a| a == c)
        .and_then(|p| u32::try_from(p).ok())
}

/// The bytes of base64url text without padding; `None` for any other text (a lone last character,
/// a character outside the alphabet, or bits left over that are not zero).
fn unbase64url(text: &str) -> Option<Vec<u8>> {
    let raw = text.as_bytes();
    if raw.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 4 * 3 + 2);
    for chunk in raw.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= sextet(c)? << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        let keep = chunk.len() - 1;
        // Bits past the last whole byte must be zero, so every text decodes from one encoding only.
        if bytes[1 + keep..].iter().any(|&b| b != 0) {
            return None;
        }
        out.extend_from_slice(&bytes[1..=keep]);
    }
    Some(out)
}

#[cfg(test)]
mod tests;
