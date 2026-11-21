//! Reads what a logic function returned and checks it against the call's [`Expect`]. Any mismatch is
//! `logic.contract`; nothing the logic returns is trusted before it passes here.
//!
//! The result is logic-made, so reading it can run logic code (getters, Proxy traps, `toJSON`). The
//! caller keeps the CPU deadline armed throughout; only own enumerable properties count as present; and
//! [`Limits::output_bytes`](crate::Limits) caps what is copied out, so a result cannot exhaust host
//! memory (one string repeated in every row, a huge JSON text).

use std::collections::BTreeSet;

use rquickjs::{CatchResultExt, CaughtError, Ctx, FromJs, Object, Value};

use super::errors;
use super::raw::Element;
use crate::batch::{Batch, Column, ColumnType, Values, bitmap_len, set_bit};
use crate::call::{ColumnSpec, Expect, Output, violations_from_json, write_set_from_json};
use crate::error::{LogicCode, LogicError};

/// The checked result of one call.
pub(super) struct Reader<'a, 'js> {
    pub(super) ctx: &'a Ctx<'js>,
    pub(super) rows: usize,
    /// Bytes still allowed out.
    pub(super) budget: usize,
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
        let text = text
            .to_string()
            .catch(self.ctx)
            .map_err(|e| self.failed("the result is not JSON", e))?;
        self.spend(text.len())?;
        serde_json::from_str(&text)
            .map_err(|e| LogicError::contract(format!("the result is not JSON: {e}")))
    }

    fn columns(&mut self, value: Value<'js>, spec: &[ColumnSpec]) -> Result<Batch, LogicError> {
        let shape = "a compute must return `{ cols, valid? }`";
        let root = value
            .into_object()
            .filter(|o| !o.is_array())
            .ok_or_else(|| LogicError::contract(shape))?;
        let root_keys = self.keys(&root)?;
        if let Some(key) = root_keys.iter().find(|k| *k != "cols" && *k != "valid") {
            return Err(LogicError::contract(format!("{shape}; found key {key:?}")));
        }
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
        let col_keys = self.keys(&cols)?;
        if let Some(extra) = col_keys.iter().find(|k| !declared.contains(k.as_str())) {
            return Err(LogicError::contract(format!("unexpected column {extra:?}")));
        }
        let valid = match valid {
            Some(obj) => {
                let keys = self.keys(&obj)?;
                if let Some(extra) = keys.iter().find(|k| !declared.contains(k.as_str())) {
                    return Err(LogicError::contract(format!(
                        "`valid` names unexpected column {extra:?}"
                    )));
                }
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
            ColumnType::F64 => Values::F64(typed::<f64>(value, name, "Float64Array", rows)?),
            ColumnType::I32 => Values::I32(typed::<i32>(value, name, "Int32Array", rows)?),
            ColumnType::I64 => Values::I64(typed::<i64>(value, name, "BigInt64Array", rows)?),
            ColumnType::Bool => {
                let bytes = typed::<u8>(value, name, "Uint8Array", rows)?;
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
                let bits = typed::<u8>(bits, name, "Uint8Array validity bitmap", bitmap_len(rows))?;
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
                let text = s
                    .to_string()
                    .catch(self.ctx)
                    .map_err(|e| self.failed(&format!("reading column {name:?}"), e))?;
                self.spend(text.len())?;
                out.push(text);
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

    /// Own enumerable string keys.
    fn keys(&self, obj: &Object<'js>) -> Result<BTreeSet<String>, LogicError> {
        obj.keys::<String>()
            .collect::<rquickjs::Result<BTreeSet<_>>>()
            .catch(self.ctx)
            .map_err(|e| self.failed("reading the result", e))
    }

    fn get<V: FromJs<'js>>(&self, obj: &Object<'js>, key: &str) -> Result<V, LogicError> {
        obj.get(key)
            .catch(self.ctx)
            .map_err(|e| self.failed(&format!("reading {key:?}"), e))
    }

    /// A failure while reading: out of memory stays `logic.memory`; anything else is a contract breach.
    fn failed(&self, what: &str, e: CaughtError<'js>) -> LogicError {
        let error = errors::classify(self.ctx, e, LogicCode::Contract);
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

fn typed<T: Element>(
    value: Value<'_>,
    name: &str,
    class: &str,
    len: usize,
) -> Result<Vec<T>, LogicError> {
    let wrong = || {
        LogicError::contract(format!(
            "column {name:?} must be a {class} of {len} elements"
        ))
    };
    let data = T::copy_from(value).ok_or_else(wrong)?;
    if data.len() == len {
        Ok(data)
    } else {
        Err(wrong())
    }
}
