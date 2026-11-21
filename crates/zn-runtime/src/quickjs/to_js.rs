//! Copies a [`Batch`] into the engine as `{ length, cols, valid }` (see `crate::call`).
//!
//! Every object is created without a prototype and filled with defined (not assigned) properties, so no
//! setter a module put on `Object.prototype` or `Array.prototype` runs while the host builds the input,
//! and a field named like an `Object.prototype` member (`constructor`) is just a field. The objects are
//! read-only; string arrays stay ordinary arrays (they have `map`), filled the same way.

use rquickjs::object::Property;
use rquickjs::{Array, Ctx, IntoJs, Object, TypedArray, Value};

use crate::batch::{Batch, Column, Values};

pub(super) fn batch<'js>(ctx: &Ctx<'js>, batch: &Batch) -> rquickjs::Result<Object<'js>> {
    let obj = bare(ctx)?;
    define(&obj, "length", count(batch.len())?)?;
    let cols = bare(ctx)?;
    let valid = bare(ctx)?;
    for (name, column) in batch.columns() {
        define(&cols, name, values(ctx, column)?)?;
        if let Some(bits) = column.validity() {
            define(&valid, name, TypedArray::<u8>::new_copy(ctx.clone(), bits)?)?;
        }
    }
    define(&obj, "cols", cols)?;
    define(&obj, "valid", valid)?;
    Ok(obj)
}

fn values<'js>(ctx: &Ctx<'js>, column: &Column) -> rquickjs::Result<Value<'js>> {
    Ok(match column.values() {
        Values::F64(v) => TypedArray::<f64>::new_copy(ctx.clone(), v)?.into_value(),
        Values::I32(v) => TypedArray::<i32>::new_copy(ctx.clone(), v)?.into_value(),
        Values::I64(v) => TypedArray::<i64>::new_copy(ctx.clone(), v)?.into_value(),
        Values::Bool(v) => {
            let bytes: Vec<u8> = v.iter().map(|&b| u8::from(b)).collect();
            TypedArray::<u8>::new(ctx.clone(), bytes)?.into_value()
        }
        Values::Str(v) => {
            let array = Array::new(ctx.clone())?;
            for (i, s) in v.iter().enumerate() {
                let item = if column.is_valid(i) {
                    s.as_str().into_js(ctx)?
                } else {
                    Value::new_null(ctx.clone())
                };
                let index = u32::try_from(i)
                    .map_err(|_| rquickjs::Error::new_into_js("usize", "array index"))?;
                array.prop(
                    index,
                    Property::from(item).writable().enumerable().configurable(),
                )?;
            }
            array.into_value()
        }
        Values::Children(children) => {
            let obj = batch(ctx, children.batch())?;
            let offsets = TypedArray::<u32>::new_copy(ctx.clone(), children.offsets())?;
            define(&obj, "offsets", offsets)?;
            obj.into_value()
        }
    })
}

/// An object without a prototype.
fn bare<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set_prototype(None)?;
    Ok(obj)
}

/// A read-only, enumerable own property.
fn define<'js, V: IntoJs<'js>>(obj: &Object<'js>, key: &str, value: V) -> rquickjs::Result<()> {
    obj.prop(key, Property::from(value).enumerable())
}

/// A row count as a JS number. Batches are far below 2^53 rows (the input budget sees to that).
fn count(n: usize) -> rquickjs::Result<i64> {
    i64::try_from(n).map_err(|_| rquickjs::Error::new_into_js("usize", "number"))
}
