//! Reads what a logic function returned and checks it against the call's [`Expect`]. Any mismatch is
//! `logic.contract`; nothing the logic returns is trusted before it passes here.
//!
//! The result is logic-made, so reading it can run logic code (getters, Proxy traps, `toJSON`). The
//! caller keeps the CPU deadline armed throughout; only own enumerable properties count as present; and
//! [`Limits::output_bytes`](crate::Limits) caps what is copied out, so a result cannot exhaust host
//! memory (one string repeated in every row, a huge JSON text, a JSON text of many tiny values, many or
//! long keys). Each charge is made from the length the engine reports, before the bytes are copied;
//! typed-array columns must have exactly one element per row, checked before they are copied. Text
//! must be valid UTF-8: an unpaired surrogate is `logic.contract`.

use std::cell::Cell;
use std::collections::BTreeSet;

use rquickjs::{CString, CatchResultExt, CaughtError, Ctx, FromJs, Object, Value};

use super::errors;
use super::raw::Element;
use crate::batch::{Batch, Column, ColumnType, Values, bitmap_len, set_bit};
use crate::call::{
    ColumnSpec, Expect, Output, json_cost, violations_from_json, write_set_from_json,
};
use crate::error::{LogicCode, LogicError, MAX_NAME, capped};

/// The checked result of one call.
pub(super) struct Reader<'a, 'js> {
    pub(super) ctx: &'a Ctx<'js>,
    pub(super) rows: usize,
    /// Bytes still allowed out.
    pub(super) budget: usize,
    /// Set when reading met an uncatchable error ([`errors::classify`]); the caller retires the runtime.
    pub(super) uncatchable: &'a Cell<bool>,
}

impl<'js> Reader<'_, 'js> {
    pub(super) fn output(
        &mut self,
        value: Value<'js>,
        expect: &Expect,
    ) -> Result<Output, LogicError> {
        if value.is_promise() {
            return Err(LogicError::contract(
                "the logic returned a Promise: logic functions are synchronous (no async)",
            ));
        }
        match expect {
            Expect::Columns(spec) => self.columns(value, spec).map(Output::Columns),
            Expect::Violations => {
                violations_from_json(self.json(value)?, self.rows).map(Output::Violations)
            }
            Expect::WriteSet => write_set_from_json(self.json(value)?).map(Output::WriteSet),
            Expect::Json => self.json(value).map(Output::Json),
        }
    }

    fn json(&mut self, value: Value<'js>) -> Result<serde_json::Value, LogicError> {
        let text = self
            .ctx
            .json_stringify(value)
            .catch(self.ctx)
            .map_err(|e| self.failed("the result is not JSON", e))?
            .ok_or_else(|| LogicError::contract("the logic returned no JSON value"))?;
        let text = self.engine_text(text, "the result is not JSON")?;
        let bytes = text.as_bytes();
        self.spend(json_cost(bytes))?;
        serde_json::from_slice(bytes)
            .map_err(|e| LogicError::contract(format!("the result is not JSON: {e}")))
    }

    fn columns(&mut self, value: Value<'js>, spec: &[ColumnSpec]) -> Result<Batch, LogicError> {
        let shape = "a compute must return `{ cols, valid? }`";
        let root = value
            .into_object()
            .filter(|o| !o.is_array())
            .ok_or_else(|| LogicError::contract(shape))?;
        let root_keys = self.keys(
            &root,
            |k| k == "cols" || k == "valid",
            |k| format!("{shape}; found key {k:?}"),
        )?;
        if !root_keys.contains("cols") {
            return Err(LogicError::contract(shape));
        }
        let cols = self
            .get::<Value>(&root, "cols")?
            .into_object()
            .ok_or_else(|| LogicError::contract(shape))?;
        let valid = if root_keys.contains("valid") {
            let valid = self.get::<Value>(&root, "valid")?.into_object();
            Some(valid.ok_or_else(|| LogicError::contract("`valid` must be an object"))?)
        } else {
            None
        };

        let declared: BTreeSet<&str> = spec.iter().map(|s| s.name.as_str()).collect();
        let col_keys = self.keys(
            &cols,
            |k| declared.contains(k),
            |k| format!("unexpected column {k:?}"),
        )?;
        let valid = match valid {
            Some(obj) => {
                let keys = self.keys(
                    &obj,
                    |k| declared.contains(k),
                    |k| format!("`valid` names unexpected column {k:?}"),
                )?;
                Some((obj, keys))
            }
            None => None,
        };

        let mut batch = Batch::new(self.rows);
        for s in spec {
            if !col_keys.contains(&s.name) {
                return Err(LogicError::contract(format!("missing column {:?}", s.name)));
            }
            let bits = match &valid {
                Some((obj, keys)) if keys.contains(&s.name) => {
                    Some(self.get::<Value>(obj, &s.name)?)
                }
                _ => None,
            };
            let value = self.get::<Value>(&cols, &s.name)?;
            let column = self.column(value, bits, s)?;
            batch
                .push(&s.name, column)
                .map_err(|e| LogicError::contract(e.message))?;
        }
        Ok(batch)
    }

    fn column(
        &mut self,
        value: Value<'js>,
        bits: Option<Value<'js>>,
        spec: &ColumnSpec,
    ) -> Result<Column, LogicError> {
        let name = spec.name.as_str();
        if bits.is_some() && (!spec.nullable || spec.ty == ColumnType::Str) {
            return Err(LogicError::contract(format!(
                "column {name:?} takes no validity bitmap (it is not nullable, or a string column using null)"
            )));
        }
        let rows = self.rows;
        let values = match spec.ty {
            ColumnType::F64 => Values::F64(self.typed::<f64>(value, name, "Float64Array", rows)?),
            ColumnType::I32 => Values::I32(self.typed::<i32>(value, name, "Int32Array", rows)?),
            ColumnType::I64 => {
                Values::I64(self.typed::<i64>(value, name, "BigInt64Array", rows)?)
            }
            ColumnType::Bool => {
                let bytes = self.typed::<u8>(value, name, "Uint8Array", rows)?;
                if bytes.iter().any(|&b| b > 1) {
                    return Err(LogicError::contract(format!(
                        "boolean column {name:?} holds a value other than 0 or 1"
                    )));
                }
                Values::Bool(bytes.into_iter().map(|b| b == 1).collect())
            }
            ColumnType::Str => return self.strings(value, spec),
        };
        match bits {
            None => Ok(Column::new(values)),
            Some(bits) => {
                let bits =
                    self.typed::<u8>(bits, name, "Uint8Array validity bitmap", bitmap_len(rows))?;
                Column::nullable(values, bits).map_err(|e| LogicError::contract(e.message))
            }
        }
    }

    fn strings(&mut self, value: Value<'js>, spec: &ColumnSpec) -> Result<Column, LogicError> {
        let (name, rows) = (spec.name.as_str(), self.rows);
        let array = value.into_array().ok_or_else(|| {
            LogicError::contract(format!("column {name:?} must be an array of strings"))
        })?;
        let len = array.len();
        if len != rows {
            return Err(LogicError::contract(format!(
                "column {name:?} has {len} rows, not {rows}"
            )));
        }
        let mut out = Vec::with_capacity(rows);
        let mut bits = vec![0u8; bitmap_len(rows)];
        for i in 0..rows {
            let item: Value = array
                .get(i)
                .catch(self.ctx)
                .map_err(|e| self.failed(&format!("reading column {name:?}"), e))?;
            if let Some(s) = item.as_string() {
                out.push(self.copy_text(s.clone(), &format!("column {name:?} row {i}"))?);
                set_bit(&mut bits, i);
            } else if item.is_null() && spec.nullable {
                out.push(String::new());
            } else {
                return Err(LogicError::contract(format!(
                    "column {name:?} row {i} is a {}, not a string{}",
                    item.type_name(),
                    if spec.nullable { " or null" } else { "" }
                )));
            }
        }
        if spec.nullable {
            Column::nullable(Values::Str(out), bits).map_err(|e| LogicError::contract(e.message))
        } else {
            Ok(Column::new(Values::Str(out)))
        }
    }

    /// Counts copied bytes against the output budget.
    fn spend(&mut self, bytes: usize) -> Result<(), LogicError> {
        match self.budget.checked_sub(bytes) {
            Some(left) => {
                self.budget = left;
                Ok(())
            }
            None => Err(LogicError::contract(
                "the result is over the output budget (Limits::output_bytes)",
            )),
        }
    }

    /// Own enumerable string keys, every one of which `allowed` accepts. Stops at the first key it
    /// refuses, which becomes the `logic.contract` message `extra` writes, so a result with a million
    /// unexpected keys costs the host no more than one. Key bytes count against the output budget.
    fn keys(
        &mut self,
        obj: &Object<'js>,
        allowed: impl Fn(&str) -> bool,
        extra: impl FnOnce(&str) -> String,
    ) -> Result<BTreeSet<String>, LogicError> {
        let mut keys = BTreeSet::new();
        for key in obj.keys::<rquickjs::String>() {
            let key = key
                .catch(self.ctx)
                .map_err(|e| self.failed("reading the result", e))?;
            let key = self.copy_text(key, "a result key")?;
            if !allowed(&key) {
                return Err(LogicError::contract(extra(&capped(&key, MAX_NAME))));
            }
            keys.insert(key);
        }
        Ok(keys)
    }

    /// The engine's UTF-8 conversion of a string, still in engine memory: callers charge
    /// [`CString::len`] against the budget before copying any of it.
    fn engine_text(
        &self,
        s: rquickjs::String<'js>,
        what: &str,
    ) -> Result<CString<'js>, LogicError> {
        s.to_cstring()
            .catch(self.ctx)
            .map_err(|e| self.failed(what, e))
    }

    /// Copies an engine string out: its length is charged first, and text that is not valid UTF-8 (an
    /// unpaired surrogate) is `logic.contract`.
    fn copy_text(&mut self, s: rquickjs::String<'js>, what: &str) -> Result<String, LogicError> {
        let text = self.engine_text(s, what)?;
        self.spend(text.len())?;
        std::str::from_utf8(text.as_bytes())
            .map(str::to_owned)
            .map_err(|_| LogicError::contract(format!("{what} holds an unpaired surrogate")))
    }

    /// The elements of a typed array output column (or bitmap) of exactly `len` elements.
    fn typed<T: Element>(
        &self,
        value: Value<'js>,
        name: &str,
        class: &str,
        len: usize,
    ) -> Result<Vec<T>, LogicError> {
        let data = T::copy_from(value, len);
        // Reading a typed array whose buffer was detached (`buffer.transfer()`) throws inside the engine;
        // that exception must not stay pending into the next operation.
        if data.is_none() && self.ctx.has_exception() {
            errors::discard_pending(self.ctx, self.uncatchable);
        }
        match data {
            Some(data) if data.len() == len => Ok(data),
            _ => Err(LogicError::contract(format!(
                "column {name:?} must be a {class} of {len} elements"
            ))),
        }
    }

    fn get<V: FromJs<'js>>(&self, obj: &Object<'js>, key: &str) -> Result<V, LogicError> {
        obj.get(key)
            .catch(self.ctx)
            .map_err(|e| self.failed(&format!("reading {key:?}"), e))
    }

    /// A failure while reading: out of memory stays `logic.memory`; anything else is a contract breach.
    fn failed(&self, what: &str, e: CaughtError<'js>) -> LogicError {
        let error = errors::classify(self.ctx, e, LogicCode::Contract, self.uncatchable);
        if error.code == LogicCode::Contract {
            LogicError::new(
                LogicCode::Contract,
                format!("{what} failed: {}", error.message),
            )
        } else {
            error
        }
    }
}
