//! Nested rows: an `array_agg(ROW(...))` column (`record[]`) in the binary format, decoded into rows
//! of the same [`Value`]s flat columns give, so exact values stay exact without passing through JSON.
//!
//! The array (`array_send`): `ndim`, a has-nulls flag, the element type, then per dimension its
//! length and lower bound, then per element its byte length (`-1` for NULL) and bytes. Each element
//! is a record (`record_send`): its column count, then per column the type, the byte length (`-1` for
//! NULL) and the bytes, which are decoded by [`super::decode`].

use tokio_postgres::types::{FromSql, Type};

use super::{BoxError, decode};
use crate::query::Value;

/// One `record[]` cell: its rows, `None` for SQL NULL (an `array_agg` over no rows).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Records(pub(crate) Option<Vec<Vec<Option<Value>>>>);

impl<'a> FromSql<'a> for Records {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, BoxError> {
        array(raw).map(|rows| Self(Some(rows)))
    }

    fn from_sql_null(_: &Type) -> Result<Self, BoxError> {
        Ok(Self(None))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::RECORD_ARRAY
    }
}

/// Reads big-endian 32-bit words off the front of a byte slice.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn i32(&mut self) -> Result<i32, BoxError> {
        let (head, rest) = self
            .0
            .split_at_checked(4)
            .ok_or("record array is truncated")?;
        self.0 = rest;
        Ok(i32::from_be_bytes([head[0], head[1], head[2], head[3]]))
    }

    fn u32(&mut self) -> Result<u32, BoxError> {
        self.i32().map(i32::cast_unsigned)
    }

    /// The bytes of one value after its length word; `None` for NULL (`-1`).
    fn value(&mut self) -> Result<Option<&'a [u8]>, BoxError> {
        let len = self.i32()?;
        if len == -1 {
            return Ok(None);
        }
        let len = usize::try_from(len).map_err(|_| "negative length in a record array")?;
        let (bytes, rest) = self
            .0
            .split_at_checked(len)
            .ok_or("record array is truncated")?;
        self.0 = rest;
        Ok(Some(bytes))
    }
}

fn array(raw: &[u8]) -> Result<Vec<Vec<Option<Value>>>, BoxError> {
    elements(raw)?.into_iter().map(record).collect()
}

/// The bytes of each element of a `record[]` cell, in order, none decoded yet (a read cut to its
/// answer budget decodes only the ones it keeps).
pub(crate) fn elements(raw: &[u8]) -> Result<Vec<&[u8]>, BoxError> {
    let mut r = Reader(raw);
    let ndim = r.i32()?;
    let _has_nulls = r.i32()?;
    let element = r.u32()?;
    if ndim == 0 {
        return Ok(Vec::new());
    }
    if ndim != 1 || element != Type::RECORD.oid() {
        return Err("a nested column must be a one-dimensional record array".into());
    }
    let len = usize::try_from(r.i32()?).map_err(|_| "negative record array length")?;
    let _lower = r.i32()?;
    let mut out = Vec::with_capacity(len.min(4096));
    for _ in 0..len {
        out.push(r.value()?.ok_or("a nested row is NULL")?);
    }
    if !r.0.is_empty() {
        return Err("record array has trailing bytes".into());
    }
    Ok(out)
}

/// One value of a record: its type and its bytes, `None` for NULL.
pub(crate) type Field<'a> = (Type, Option<&'a [u8]>);

/// One record's values, decoded.
pub(crate) fn record(raw: &[u8]) -> Result<Vec<Option<Value>>, BoxError> {
    fields(raw)?
        .into_iter()
        .map(|(ty, bytes)| bytes.map(|b| decode(&ty, b)).transpose())
        .collect()
}

/// One record's values as their type and bytes (`None` for NULL), none decoded yet.
pub(crate) fn fields(raw: &[u8]) -> Result<Vec<Field<'_>>, BoxError> {
    let mut r = Reader(raw);
    let n = usize::try_from(r.i32()?).map_err(|_| "negative record column count")?;
    let mut row = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        let oid = r.u32()?;
        let ty = Type::from_oid(oid).ok_or_else(|| format!("unsupported type oid {oid}"))?;
        row.push((ty, r.value()?));
    }
    if !r.0.is_empty() {
        return Err("record has trailing bytes".into());
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(v: &mut Vec<u8>, w: i32) {
        v.extend_from_slice(&w.to_be_bytes());
    }

    /// A record of `(oid, bytes)` columns.
    fn rec(cols: &[(Type, Option<&[u8]>)]) -> Vec<u8> {
        let mut v = Vec::new();
        word(&mut v, i32::try_from(cols.len()).unwrap_or(0));
        for (ty, bytes) in cols {
            word(&mut v, ty.oid().cast_signed());
            match bytes {
                Some(b) => {
                    word(&mut v, i32::try_from(b.len()).unwrap_or(0));
                    v.extend_from_slice(b);
                }
                None => word(&mut v, -1),
            }
        }
        v
    }

    fn arr(elements: &[Option<Vec<u8>>]) -> Vec<u8> {
        let mut v = Vec::new();
        word(&mut v, 1);
        word(&mut v, i32::from(elements.iter().any(Option::is_none)));
        word(&mut v, Type::RECORD.oid().cast_signed());
        word(&mut v, i32::try_from(elements.len()).unwrap_or(0));
        word(&mut v, 1);
        for e in elements {
            match e {
                Some(b) => {
                    word(&mut v, i32::try_from(b.len()).unwrap_or(0));
                    v.extend_from_slice(b);
                }
                None => word(&mut v, -1),
            }
        }
        v
    }

    fn rows(raw: &[u8]) -> Result<Vec<Vec<Option<Value>>>, String> {
        Records::from_sql(&Type::RECORD_ARRAY, raw)
            .map_err(|e| e.to_string())
            .and_then(|r| r.0.ok_or_else(|| "null".to_owned()))
    }

    #[test]
    fn rows_decode_like_flat_columns() {
        let seven = 7i64.to_be_bytes();
        let a = rec(&[(Type::INT8, Some(&seven)), (Type::TEXT, Some(b"Pen"))]);
        let b = rec(&[(Type::INT8, Some(&8i64.to_be_bytes())), (Type::TEXT, None)]);
        assert_eq!(
            rows(&arr(&[Some(a), Some(b)])),
            Ok(vec![
                vec![Some(Value::Int(7)), Some(Value::Text("Pen".into()))],
                vec![Some(Value::Int(8)), None],
            ])
        );
        // A numeric keeps its scale, exactly as a flat column does.
        let n = [0u8, 1, 0, 0, 0, 0, 0, 2, 0, 5];
        assert_eq!(
            rows(&arr(&[Some(rec(&[(Type::NUMERIC, Some(&n))]))])),
            Ok(vec![vec![Some(Value::Decimal("5.00".into()))]])
        );
    }

    #[test]
    fn empty_and_null_arrays() {
        let mut empty = Vec::new();
        word(&mut empty, 0);
        word(&mut empty, 0);
        word(&mut empty, Type::RECORD.oid().cast_signed());
        assert_eq!(rows(&empty), Ok(vec![]));
        assert_eq!(
            Records::from_sql_null(&Type::RECORD_ARRAY).ok(),
            Some(Records(None))
        );
        assert!(Records::accepts(&Type::RECORD_ARRAY));
        assert!(!Records::accepts(&Type::INT8_ARRAY));
    }

    #[test]
    fn malformed_arrays_are_errors() {
        let good = arr(&[Some(rec(&[(Type::BOOL, Some(&[1]))]))]);
        assert!(rows(&good).is_ok());
        assert!(
            rows(&good[..good.len() - 1])
                .unwrap_err()
                .contains("truncated")
        );
        let mut long = good.clone();
        long.push(0);
        assert!(rows(&long).unwrap_err().contains("trailing"));
        assert!(rows(&arr(&[None])).unwrap_err().contains("NULL"));
        let mut two = arr(&[]);
        two[3] = 2;
        assert!(rows(&two).unwrap_err().contains("one-dimensional"));
        let mut ints = arr(&[]);
        ints[8..12].copy_from_slice(&Type::INT8.oid().to_be_bytes());
        assert!(rows(&ints).unwrap_err().contains("one-dimensional"));
        let mut negative = arr(&[]);
        negative[12..16].copy_from_slice(&(-1i32).to_be_bytes());
        assert!(rows(&negative).unwrap_err().contains("negative"));
        let mut bad_len = arr(&[Some(rec(&[]))]);
        bad_len[20..24].copy_from_slice(&(-2i32).to_be_bytes());
        assert!(rows(&bad_len).unwrap_err().contains("negative"));
        // Record level: unknown type, an unsupported one, trailing bytes, a bad count.
        let unknown = {
            let mut v = Vec::new();
            word(&mut v, 1);
            word(&mut v, 999_999);
            word(&mut v, -1);
            v
        };
        assert!(
            rows(&arr(&[Some(unknown)]))
                .unwrap_err()
                .contains("oid 999999")
        );
        let uuid = rec(&[(Type::UUID, Some(&[0; 16]))]);
        assert!(
            rows(&arr(&[Some(uuid)]))
                .unwrap_err()
                .contains("unsupported")
        );
        let mut tail = rec(&[]);
        tail.push(1);
        assert!(rows(&arr(&[Some(tail)])).unwrap_err().contains("trailing"));
        let mut count = Vec::new();
        word(&mut count, -1);
        assert!(rows(&arr(&[Some(count)])).unwrap_err().contains("negative"));
    }
}
