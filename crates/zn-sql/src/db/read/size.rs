//! The size of a read answer as the JSON the server writes from it (`docs/decisions.md` section 3
//! "Bytes and memory in flight"), so the byte budget counts what goes out, not what came in.
//!
//! A value is counted exactly as the record API writes it: an integer's digits, a float's
//! shortest text, a string with its quotes and escapes, a decimal, date or timestamp as quoted
//! text, `null`, `true`, `false`. Every value also counts its key and punctuation (`"name":` and a
//! comma), the key widths worked out once per read ([`Widths::new`]) from the longer of each
//! column's name and the name the caller writes it under ([`crate::query::Names`]: a field renamed
//! since its column was created keeps its column), and every record its braces. Around the
//! values, what the answer adds is counted from bounds: a related list's key, a `more` or `next`
//! cursor (its names at their longest, its keys counted from the row), a `refs` entry per
//! reference, a `deferred` entry per value left out, a `masked` entry per value a mask hides, and the
//! envelope with one `refs` key per join and one `masked` key per masked column. So the count is never
//! below the body written; the server checks that on every answer.
//!
//! A value not yet decoded is counted from its wire form: a decimal from its header (its text can
//! be far longer than its wire bytes, [`spread`], which is also charged before a row is decoded),
//! a `json` value by its wire text, which Postgres writes with spaces, so it is no smaller.

use std::fmt;

use tokio_postgres::types::Type;

use super::{FileMeta, Joined, NestedRow, NestedRows, ReadRow, join_width};
use crate::decode::{self, Field};
use crate::query::{
    Col, FILE_WIDTH, FileJoin, Mask, Nested, OrderBy, Read, RefJoin, TableRef, Value,
};

/// The longest identifier: a field, column or model part (Postgres's 63 bytes).
const NAME: u64 = 63;
/// The longest model id: `<module>:<model>`.
const MODEL: u64 = 2 * NAME + 1;
/// A record's braces and the comma after it.
const RECORD: u64 = 3;
/// A related list's key at its longest, with its quotes, colon, brackets and comma.
const LIST: u64 = NAME + 6;
/// An id as a side table key at its longest: `"-9223372036854775808":` and a comma.
const ID: u64 = 24;
/// A cursor's text around its names and keys: `{"m":"","f":"","o":[],"k":[]}`.
const CURSOR: u64 = 29;
/// A `deferred` side table entry beyond its field's key: braces, the record id and the size.
const DEFERRED: u64 = 2 + ID + 20;
/// The answer around its records: `{"capped":false,"count":<n>,"deferred":{},"more":{},
/// "next":null,"records":[],"refs":{}}` at its longest.
const ENVELOPE: u64 = 112;
/// The `masked` side table around its keys: `"masked":{},`.
const MASKED: u64 = 12;
/// An id in a `masked` list at its longest, and a comma.
const HIDDEN: u64 = 21;
/// A group page around its groups: `{"groups":[],"next":null}` (a cursor in place of `null` is
/// counted with the last group).
const GROUPS: u64 = 25;
/// A group's text around its values: `{"key":[],"values":[]}` and a comma.
const GROUP: u64 = 23;
/// A file's metadata around its values, as the record API writes it in place of the file
/// column's id: `{"id":,"name":,"previews":[],"size":,"state":,"type":}` (the column's own value
/// is counted beside it).
const FILE: u64 = 54;

/// The digits of `n`, with its sign.
fn digits(n: i64) -> u64 {
    let mut len = u64::from(n < 0) + 1;
    let mut rest = n.unsigned_abs() / 10;
    while rest > 0 {
        len += 1;
        rest /= 10;
    }
    len
}

/// Counts the bytes written to it.
struct Count(u64);

impl fmt::Write for Count {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0 = self
            .0
            .saturating_add(u64::try_from(s.len()).unwrap_or(u64::MAX));
        Ok(())
    }
}

impl std::io::Write for Count {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .saturating_add(u64::try_from(buf.len()).unwrap_or(u64::MAX));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A float as `serde_json` writes it (its shortest text), `null` when it is not finite.
fn float(x: f64) -> u64 {
    let Some(n) = serde_json::Number::from_f64(x) else {
        return 4;
    };
    let mut c = Count(0);
    // Counting cannot fail.
    let _ = fmt::Write::write_fmt(&mut c, format_args!("{n}"));
    c.0
}

/// `text` as a JSON string: its quotes, and `"`, `\` and the named control characters two bytes,
/// any other control character six.
pub(super) fn text(text: &[u8]) -> u64 {
    let escapes: u64 = text
        .iter()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 1,
            0x00..=0x1f => 5,
            _ => 0,
        })
        .sum();
    super::bytes(text.len())
        .saturating_add(2)
        .saturating_add(escapes)
}

/// A stored value as the record API writes it, `null` for none.
#[must_use]
pub(crate) fn value(v: Option<&Value>) -> u64 {
    match v {
        None => 4,
        Some(Value::Bool(b)) => 4 + u64::from(!*b),
        Some(Value::Int(n)) => digits(*n),
        Some(Value::Float(x)) => float(*x),
        Some(Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s)) => {
            text(s.as_bytes())
        }
        Some(Value::Json(j)) => {
            let mut c = Count(0);
            match serde_json::to_writer(&mut c, j) {
                Ok(()) => c.0,
                Err(_) => 4,
            }
        }
    }
}

/// [`value`] of a value still in its wire form of type `ty`: a text counted on its bytes, a `json`
/// value by its wire text, anything else decoded (a few bytes); its wire bytes and quotes when it
/// does not decode.
pub(super) fn raw(ty: &Type, raw: Option<&[u8]>) -> u64 {
    let Some(raw) = raw else {
        return 4;
    };
    match *ty {
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => text(raw),
        Type::JSON => super::bytes(raw.len()),
        Type::JSONB => super::bytes(raw.len()).saturating_sub(1),
        Type::NUMERIC => numeric(raw).map_or_else(
            || super::bytes(raw.len()).saturating_add(2),
            |n| n.saturating_add(2),
        ),
        _ => decode::decode(ty, raw).map_or_else(
            |_| super::bytes(raw.len()).saturating_add(2),
            |v| value(Some(&v)),
        ),
    }
}

/// The length of the text a decimal in wire form decodes to (`decode::numeric`), worked out from
/// its header without decoding it: its sign, its integer digits (the first group's, then four a
/// group) and its point and `dscale` fraction digits. `None` for one that does not decode (a
/// short header, `NaN`, an infinity).
fn numeric(raw: &[u8]) -> Option<u64> {
    let word = |i: usize| {
        raw.get(2 * i..2 * i + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
    };
    let (ndigits, weight, sign, dscale) = (word(0)?, word(1)?.cast_signed(), word(2)?, word(3)?);
    if !matches!(sign, 0x0000 | 0x4000) {
        return None;
    }
    let first = if ndigits > 0 { word(4)? } else { 0 };
    let minus = u64::from(sign == 0x4000 && ndigits > 0);
    let whole = match u64::try_from(weight) {
        Ok(w) => digits(i64::from(first)).saturating_add(4 * w),
        Err(_) => 1,
    };
    let fraction = if dscale > 0 { 1 + u64::from(dscale) } else { 0 };
    Some(minus + whole + fraction)
}

/// What a value in wire form takes beyond its wire bytes once decoded, for the one type whose
/// decoded form can be far larger: a decimal's text (`1e-16000` is 10 bytes on the wire and
/// 16,002 characters as text). 0 for every other type.
pub(super) fn spread(ty: &Type, raw: Option<&[u8]>) -> u64 {
    match (ty, raw) {
        (&Type::NUMERIC, Some(b)) => numeric(b)
            .unwrap_or(0)
            .saturating_sub(super::bytes(b.len())),
        _ => 0,
    }
}

/// A key and its punctuation: `"name":` and a comma, the name being the longer of `col`'s and
/// the one the answer is written under (`named` bytes, 0 for none).
fn key(col: &Col, named: Option<&u32>) -> u64 {
    let named = named.map_or(0, |n| u64::from(*n));
    super::bytes(col.column.as_str().len())
        .max(named)
        .saturating_add(4)
}

/// Where each sort key sits among `columns` (a key not selected is not counted: the read selects
/// every one).
fn places(columns: &[Col], order: &[OrderBy]) -> Vec<usize> {
    order
        .iter()
        .filter_map(|o| columns.iter().position(|c| *c == o.col))
        .collect()
}

/// A cursor over `order` sort keys whose values are `keys`, as a JSON string: base64 (four bytes
/// for three) of its names at their longest and its keys, in quotes.
fn cursor(order: usize, keys: u64) -> u64 {
    let names = MODEL
        .saturating_add(NAME)
        .saturating_add(super::bytes(order).saturating_mul(NAME + 4));
    let json = CURSOR.saturating_add(names).saturating_add(keys);
    json.div_ceil(3).saturating_mul(4).saturating_add(2)
}

/// The key widths of one related list.
#[derive(Debug, Clone, PartialEq, Eq)]
struct List {
    /// Its key with its punctuation (`"name":`, brackets or braces, a comma).
    key: u64,
    columns: Vec<u64>,
    /// Its sort keys' places among its columns (its `more` cursor).
    order: Vec<usize>,
    /// What a row adds to `masked` per mask that hides it.
    masks: Vec<u64>,
}

/// What one read's answer adds around its values, worked out once per read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Widths {
    /// Per root column: its key and punctuation.
    root: Vec<u64>,
    /// The page's sort keys' places among the root columns (its `next` cursor).
    order: Vec<usize>,
    lists: Vec<List>,
    /// What a record adds to `masked` per mask that hides it.
    masks: Vec<u64>,
    /// The envelope, with a `refs` key per join and a `masked` key per masked column.
    envelope: u64,
}

impl Widths {
    pub(super) fn new(q: &Read) -> Self {
        let joins = q.refs.len() + q.nested.iter().map(|n| n.refs.len()).sum::<usize>();
        let mut tables = 0u64;
        let list = |(k, n): (usize, &Nested)| {
            let given = q.names.nested.get(k);
            let list_bytes = given.map_or(0, |g| u64::from(g.list));
            let columns: Vec<u64> = n
                .columns
                .iter()
                .enumerate()
                .map(|(c, col)| key(col, given.and_then(|g| g.columns.get(c))))
                .collect();
            let key = if list_bytes == 0 {
                LIST
            } else {
                list_bytes + 6
            };
            // A child's column is named under its list: `"<list>.<column>":[],`.
            let (masks, table) = masked(&n.masks, &n.from, &n.columns, &columns, key - 5);
            tables = tables.saturating_add(table);
            List {
                key,
                columns,
                order: places(&n.columns, &n.order),
                masks,
            }
        };
        let lists = q.nested.iter().enumerate().map(list).collect();
        let root: Vec<u64> = q
            .root
            .columns
            .iter()
            .enumerate()
            .map(|(c, col)| key(col, q.names.root.get(c)))
            .collect();
        let (masks, table) = masked(&q.masks, &q.root.from, &q.root.columns, &root, 0);
        tables = tables.saturating_add(table);
        Self {
            root,
            order: places(&q.root.columns, &q.root.order),
            lists,
            masks,
            envelope: ENVELOPE
                .saturating_add(super::bytes(joins).saturating_mul(MODEL + 6))
                .saturating_add(if tables > 0 { MASKED + tables } else { 0 }),
        }
    }

    /// The answer around its records, before any row.
    pub(super) fn envelope(&self) -> u64 {
        self.envelope
    }

    /// The key width of root column `c` (`NAME` and its punctuation past the selection).
    pub(super) fn root(&self, c: usize) -> u64 {
        self.root.get(c).copied().unwrap_or(NAME + 4)
    }

    /// The key width of column `c` of related list `k`.
    pub(super) fn nested(&self, k: usize, c: usize) -> u64 {
        self.lists
            .get(k)
            .and_then(|l| l.columns.get(c))
            .copied()
            .unwrap_or(NAME + 4)
    }

    /// What deferring a value of `size` with a key of `width` saves: the value, less the `null`
    /// left in its place and its `deferred` entry.
    pub(super) fn saving(width: u64, size: u64) -> u64 {
        size.saturating_sub(4 + width + DEFERRED)
    }

    /// A decoded root row: its record, its references' `refs` entries, its related lists and the
    /// `more` entry of each list that was cut.
    pub(super) fn row(&self, row: &ReadRow) -> u64 {
        let mut n = RECORD
            .saturating_add(values(&row.columns, &row.deferred, |c| self.root(c)))
            .saturating_add(refs(&row.refs))
            .saturating_add(files(&row.files))
            .saturating_add(self.hidden(&row.hidden));
        for (k, list) in row.nested.iter().enumerate() {
            n = n.saturating_add(self.list(k, list));
        }
        n
    }

    /// The `next` cursor after `row`, with its key.
    pub(super) fn next(&self, row: &ReadRow) -> u64 {
        let keys = keys(&self.order, &row.columns);
        cursor(self.order.len(), keys).saturating_add(8)
    }

    /// Related list `k` of a row: its key, its rows as records, and its `more` entry when cut.
    fn list(&self, k: usize, list: &NestedRows) -> u64 {
        let mut n = self.list_key(k);
        for row in &list.rows {
            n = n.saturating_add(self.element(k, row));
        }
        if list.more {
            n = n.saturating_add(self.more(k, list.rows.last()));
        }
        n
    }

    /// One related row as a record, with its references' `refs` entries.
    pub(super) fn element(&self, k: usize, row: &NestedRow) -> u64 {
        RECORD
            .saturating_add(values(&row.columns, &row.deferred, |c| self.nested(k, c)))
            .saturating_add(refs(&row.refs))
            .saturating_add(files(&row.files))
            .saturating_add(hidden_of(self.list_masks(k), row.hidden.iter().copied()))
    }

    /// What a record hidden by the masks `hidden` adds to the `masked` side table.
    pub(super) fn hidden(&self, hidden: &[usize]) -> u64 {
        hidden_of(&self.masks, hidden.iter().copied())
    }

    fn list_masks(&self, k: usize) -> &[u64] {
        self.lists.get(k).map_or(&[], |l| &l.masks[..])
    }

    /// The `more` entry of related list `k` cut after `last`: the field's key, the record's id and
    /// the cursor.
    pub(super) fn more(&self, k: usize, after: Option<&NestedRow>) -> u64 {
        let Some(list) = self.lists.get(k) else {
            return LIST + ID + cursor(0, 0);
        };
        let keys = after.map_or(0, |r| keys(&list.order, &r.columns));
        cursor(list.order.len(), keys).saturating_add(list.key + ID)
    }

    /// The `more` entry of related list `k`, its keys counted from their wire forms in `fields`.
    pub(super) fn more_raw(&self, k: usize, fields: &[(Type, Option<&[u8]>)]) -> u64 {
        let Some(list) = self.lists.get(k) else {
            return LIST + ID + cursor(0, 0);
        };
        let keys = list
            .order
            .iter()
            .filter_map(|&c| fields.get(c))
            .map(|(ty, b)| raw(ty, *b).saturating_add(1))
            .fold(0, u64::saturating_add);
        cursor(list.order.len(), keys).saturating_add(list.key + ID)
    }

    /// Related list `k`'s key and brackets (the longest name past the read's lists).
    pub(super) fn list_key(&self, k: usize) -> u64 {
        self.lists.get(k).map_or(LIST, |l| l.key)
    }

    /// A record's braces and comma.
    pub(super) fn record() -> u64 {
        RECORD
    }

    /// The `next` cursor, its keys counted from their sizes as JSON (`sizes`, by root column).
    pub(super) fn next_of(&self, sizes: &[u64]) -> u64 {
        let keys = self
            .order
            .iter()
            .filter_map(|&c| sizes.get(c))
            .map(|s| s.saturating_add(1))
            .fold(0, u64::saturating_add);
        cursor(self.order.len(), keys).saturating_add(8)
    }

    /// One related row of list `k` as a record, from its values in wire form (`fields`: its
    /// columns, then its references' and files', [`Widths::joins_raw`], then one flag per mask).
    pub(super) fn element_raw(&self, k: usize, n: &Nested, fields: &[Field<'_>]) -> u64 {
        let width = self.lists.get(k).map_or(0, |l| l.columns.len());
        let values = fields
            .iter()
            .take(width)
            .enumerate()
            .map(|(c, (ty, b))| self.nested(k, c).saturating_add(raw(ty, *b)))
            .fold(0, u64::saturating_add);
        let joins = fields.get(width..).unwrap_or(&[]);
        RECORD
            .saturating_add(values)
            .saturating_add(Self::joins_raw(&n.refs, &n.files, joins))
            .saturating_add(hidden_raw(self.list_masks(k), &n.refs, &n.files, joins))
    }

    /// The `refs` entries of `refs` from their values in wire form: each one's id, then its
    /// display when it has one; then each of `files` as its metadata ([`FILE_WIDTH`] values).
    pub(super) fn joins_raw(refs: &[RefJoin], files: &[FileJoin], fields: &[Field<'_>]) -> u64 {
        let mut values = fields.iter();
        let shown = refs
            .iter()
            .map(|r| {
                let id = values.next().and_then(|f| f.1);
                let display = if r.display.is_some() {
                    values.next().map(|(ty, b)| (ty, *b))
                } else {
                    None
                };
                Self::join_raw(id, display)
            })
            .fold(0, u64::saturating_add);
        files
            .iter()
            .map(|_| {
                let file: Vec<&Field<'_>> = values.by_ref().take(FILE_WIDTH).collect();
                match file.first() {
                    // A record without a file writes its column's `null`, counted with the column.
                    None | Some((_, None)) => 0,
                    Some(_) => file
                        .iter()
                        .map(|(ty, b)| raw(ty, *b))
                        .fold(FILE, u64::saturating_add),
                }
            })
            .fold(shown, u64::saturating_add)
    }

    /// A reference's `refs` entry from its id and display in wire form.
    fn join_raw(id: Option<&[u8]>, display: Option<(&Type, Option<&[u8]>)>) -> u64 {
        match id.and_then(|b| <[u8; 8]>::try_from(b).ok()) {
            Some(b) => {
                let shown = display.map_or(4, |(ty, b)| raw(ty, b));
                digits(i64::from_be_bytes(b)).saturating_add(4 + shown)
            }
            // A hidden or empty reference writes `null` in place of its id.
            None => 4,
        }
    }
}

/// Values with their keys (`width` by column); a deferred one as `null` and its entry.
fn values(
    columns: &[Option<Value>],
    deferred: &[super::Deferred],
    width: impl Fn(usize) -> u64,
) -> u64 {
    columns
        .iter()
        .enumerate()
        .map(|(c, v)| {
            let w = width(c);
            if deferred.iter().any(|d| d.column == c) {
                w.saturating_add(4 + w + DEFERRED)
            } else {
                w.saturating_add(value(v.as_ref()))
            }
        })
        .fold(0, u64::saturating_add)
}

/// The JSON sizes of the sort keys at `order` among `columns`, each with its comma.
fn keys(order: &[usize], columns: &[Option<Value>]) -> u64 {
    order
        .iter()
        .filter_map(|&c| columns.get(c))
        .map(|v| value(v.as_ref()).saturating_add(1))
        .fold(0, u64::saturating_add)
}

/// The `refs` entries of a row's references: `"<id>":<display>` and a comma each; a hidden or
/// empty one writes `null` in place of its id.
fn refs(refs: &[Joined]) -> u64 {
    refs.iter()
        .map(|j| match j.id {
            Some(id) => digits(id).saturating_add(4 + value(j.display.as_ref())),
            None => 4,
        })
        .fold(0, u64::saturating_add)
}

/// A group page around its groups.
pub(super) fn groups() -> u64 {
    GROUPS
}

/// One group (its keys and values, all in `values`) and the `next` cursor after it, which
/// counts every value as a key.
pub(super) fn group(values: &[Option<Value>]) -> (u64, u64) {
    let sizes = values
        .iter()
        .map(|v| value(v.as_ref()).saturating_add(1))
        .fold(0, u64::saturating_add);
    (
        GROUP.saturating_add(sizes),
        cursor(values.len(), sizes).saturating_add(2),
    )
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

/// A row's files as the record API writes them, beyond their columns' own values.
fn files(files: &[Option<FileMeta>]) -> u64 {
    files
        .iter()
        .flatten()
        .map(|f| {
            FILE.saturating_add(digits(f.id))
                .saturating_add(text(f.name.as_bytes()))
                .saturating_add(text(f.media_type.as_bytes()))
                .saturating_add(digits(f.size))
                .saturating_add(text(f.state.as_bytes()))
        })
        .fold(0, u64::saturating_add)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Ident;
    use crate::query::{Cond, Dir, Select, TableRef, TenantId};

    fn id(s: &str) -> Ident {
        Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
    }

    fn col(alias: &str, name: &str) -> Col {
        Col {
            alias: id(alias),
            column: id(name),
        }
    }

    fn out(v: &Value) -> String {
        match v {
            Value::Json(j) => j.to_string(),
            Value::Float(x) => {
                serde_json::Number::from_f64(*x).map_or_else(|| "null".into(), |n| n.to_string())
            }
            Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s) => {
                serde_json::Value::String(s.clone()).to_string()
            }
            Value::Int(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
        }
    }

    #[test]
    fn values_are_counted_as_the_json_they_become() {
        let values = [
            Value::Bool(true),
            Value::Bool(false),
            Value::Int(0),
            Value::Int(-7),
            Value::Int(i64::MAX),
            Value::Int(i64::MIN),
            Value::Float(0.1),
            Value::Float(-1.5e300),
            Value::Float(f64::MIN_POSITIVE),
            Value::Float(100.0),
            Value::Text("plain é".into()),
            Value::Text("a\"b\\c\n\r\t\u{8}\u{c}\u{0}\u{1}\u{1f}".into()),
            Value::Decimal("-123456789012345678901234567890.123456789".into()),
            Value::Date("2026-12-13".into()),
            Value::Timestamp("2026-12-13T09:30:00.123456Z".into()),
            Value::Json(serde_json::json!({"a": ["\u{1}", 1.5, null], "b": {"c": true}})),
        ];
        for v in &values {
            assert_eq!(value(Some(v)), super::super::bytes(out(v).len()), "{v:?}");
        }
        assert_eq!(value(None), 4);
        assert_eq!(value(Some(&Value::Float(f64::NAN))), 4, "written as null");
        assert_eq!(value(Some(&Value::Int(i64::MIN))), 20);
        for n in [9, 10, 99, 100, -9, -10, 1_000_000] {
            assert_eq!(digits(n), super::super::bytes(n.to_string().len()), "{n}");
        }
    }

    #[test]
    fn wire_values_are_counted_like_decoded_ones() {
        assert_eq!(raw(&Type::INT8, None), 4);
        assert_eq!(raw(&Type::INT8, Some(&i64::MAX.to_be_bytes())), 19);
        assert_eq!(raw(&Type::INT4, Some(&(-5i32).to_be_bytes())), 2);
        assert_eq!(raw(&Type::TEXT, Some(&[1, b'"', b'a'])), 2 + 6 + 2 + 1);
        assert_eq!(raw(&Type::DATE, Some(&0i32.to_be_bytes())), 12);
        assert_eq!(raw(&Type::JSON, Some(b"{\"a\": 1}")), 8);
        assert_eq!(raw(&Type::JSONB, Some(b"\x01{\"a\": 1}")), 8);
        // A value that does not decode: its bytes in quotes.
        assert_eq!(raw(&Type::DATE, Some(&[1])), 3);
        assert_eq!(raw(&Type::UUID, Some(&[0; 16])), 18);
    }

    fn read() -> Read {
        let join = RefJoin {
            column: col("t0", "owner"),
            from: TableRef {
                table: id("demo_owner"),
                alias: id("r1"),
            },
            filter: Cond::True,
            display: Some(id("name")),
            inner: false,
        };
        Read {
            root: Select {
                tenant: TenantId(1),
                from: TableRef {
                    table: id("demo_item"),
                    alias: id("t0"),
                },
                columns: vec![col("t0", "id"), col("t0", "owner"), col("t0", "title")],
                filter: Cond::True,
                order: vec![OrderBy {
                    col: col("t0", "id"),
                    dir: Dir::Asc,
                    nulls_first: false,
                }],
                limit: Some(10),
                offset: None,
            },
            refs: vec![join],
            files: Vec::new(),
            nested: vec![Nested {
                from: TableRef {
                    table: id("demo_line"),
                    alias: id("n1"),
                },
                columns: vec![col("n1", "id"), col("n1", "qty")],
                join: (col("n1", "item"), col("t0", "id")),
                filter: Cond::True,
                refs: vec![],
                files: Vec::new(),
                order: vec![OrderBy {
                    col: col("n1", "id"),
                    dir: Dir::Asc,
                    nulls_first: false,
                }],
                cap: 2,
                masks: Vec::new(),
            }],
            count: None,
            names: crate::query::Names::default(),
            keyset: None,
            arms: Vec::new(),
            masks: Vec::new(),
        }
    }

    #[test]
    fn a_row_counts_its_keys_records_references_and_cursors() {
        let w = Widths::new(&read());
        assert_eq!(w.envelope(), ENVELOPE + MODEL + 6, "one join");
        assert_eq!((w.root(0), w.root(1), w.root(2)), (6, 9, 9));
        assert_eq!(w.root(9), NAME + 4, "past the selection: the longest name");
        assert_eq!((w.nested(0, 1), w.nested(5, 0)), (7, NAME + 4));
        let line = |id: i64| NestedRow {
            columns: vec![Some(Value::Int(id)), Some(Value::Int(12))],
            refs: vec![],
            files: Vec::new(),
            deferred: vec![],
            hidden: vec![],
        };
        let row = ReadRow {
            columns: vec![
                Some(Value::Int(1)),
                Some(Value::Int(42)),
                Some(Value::Text("ab".into())),
            ],
            refs: vec![Joined {
                id: Some(42),
                display: Some(Value::Text("x".into())),
            }],
            files: Vec::new(),
            nested: vec![NestedRows {
                rows: vec![line(7), line(8)],
                more: true,
            }],
            deferred: vec![],
            hidden: vec![],
        };
        // `{"id":1,"owner":42,"title":"ab"},` and `"42":"x",` in refs.
        let record = RECORD + (6 + 1) + (9 + 2) + (9 + 4);
        let joined = 2 + 4 + 3;
        // `{"id":7,"qty":12},` twice, and the list cut after id 8.
        let element = RECORD + (6 + 1) + (7 + 2);
        let more = LIST + ID + cursor(1, 2);
        assert_eq!(w.element(0, &line(7)), element);
        assert_eq!(w.more(0, Some(&line(8))), more);
        assert_eq!(
            w.row(&row),
            record + joined + LIST + 2 * element + more,
            "{row:?}"
        );
        assert_eq!(w.next(&row), cursor(1, 2) + 8);
        assert_eq!(w.next_of(&[1, 2, 4]), cursor(1, 2) + 8, "by sizes");
        // A deferred value: `null` and its entry; a hidden reference: `null`.
        let mut cut = row.clone();
        cut.deferred = vec![super::super::Deferred {
            column: 2,
            bytes: 2,
        }];
        cut.refs[0].id = None;
        cut.nested[0].more = false;
        let left = RECORD + (6 + 1) + (9 + 2) + (9 + 4 + 9 + DEFERRED) + 4;
        assert_eq!(w.row(&cut), left + LIST + 2 * element);
        // Saving: the value less its `null` and entry, never below nothing.
        assert_eq!(Widths::saving(9, 1000), 1000 - 4 - 9 - DEFERRED);
        assert_eq!(Widths::saving(9, 10), 0);
        // A list past the read's: the longest names, no keys.
        assert_eq!(w.more(3, None), LIST + ID + cursor(0, 0));
        assert_eq!(w.more_raw(3, &[]), LIST + ID + cursor(0, 0));
        let fields = [(Type::INT8, Some(&8i64.to_be_bytes()[..]))];
        assert_eq!(w.more_raw(0, &fields), more);
    }

    #[test]
    fn a_cursor_counts_its_names_at_their_longest() {
        // `{"m":"","f":"","o":[],"k":[]}` with the longest model and field: base64 and quotes.
        let bare = CURSOR + MODEL + NAME;
        assert_eq!(cursor(0, 0), bare.div_ceil(3) * 4 + 2);
        assert_eq!(
            cursor(2, 10),
            (bare + 2 * (NAME + 4) + 10).div_ceil(3) * 4 + 2
        );
        // A real cursor of the longest names is no longer.
        let m = "m".repeat(63) + ":" + &"n".repeat(63);
        let f = "f".repeat(63);
        let o = "-".to_owned() + &"o".repeat(63);
        let text = serde_json::json!({"m": m, "f": f, "o": [o], "k": [12345]}).to_string();
        let len = super::super::bytes(text.len()).div_ceil(3) * 4 + 2;
        assert!(cursor(1, 6) >= len, "{} < {len}", cursor(1, 6));
    }

    #[test]
    fn references_and_groups_are_counted_from_their_parts() {
        let id = 1234i64.to_be_bytes();
        let name = (Type::TEXT, Some(&b"ann"[..]));
        assert_eq!(
            Widths::join_raw(Some(&id), Some((&name.0, name.1))),
            4 + 4 + 5
        );
        assert_eq!(Widths::join_raw(Some(&id), None), 4 + 4 + 4);
        assert_eq!(Widths::join_raw(None, None), 4);
        assert_eq!(Widths::join_raw(Some(&[1, 2]), None), 4, "not an id");
        let one = [Some(Value::Text("k".into())), Some(Value::Int(10))];
        assert_eq!(
            groups(),
            super::super::bytes("{\"groups\":[],\"next\":null}".len())
        );
        // `{"key":["k"],"values":[10]},`, its two values counted with a comma each.
        let (size, next) = group(&one);
        assert_eq!(size, GROUP + 4 + 3);
        assert_eq!(next, cursor(2, 7) + 2);
        assert_eq!(Widths::record(), RECORD);
        assert_eq!(text(b""), 2);
    }

    fn num(ndigits: u16, weight: i16, sign: u16, dscale: u16, digits: &[u16]) -> Vec<u8> {
        let mut v = Vec::new();
        for w in [ndigits, weight.cast_unsigned(), sign, dscale]
            .iter()
            .chain(digits)
        {
            v.extend_from_slice(&w.to_be_bytes());
        }
        v
    }

    #[test]
    fn a_decimal_is_counted_from_its_header_without_decoding() {
        let cases = [
            num(0, 0, 0, 0, &[]),
            num(0, 0, 0, 2, &[]),
            num(1, 0, 0, 0, &[42]),
            num(1, 0, 0, 0, &[9999]),
            num(2, 1, 0x4000, 4, &[12, 3400]),
            num(1, -1, 0x4000, 6, &[5]),
            num(1, 3, 0, 0, &[7]),
            // 1e-16000: ten bytes on the wire, 16,002 characters as text.
            num(1, -4000, 0, 16_000, &[1]),
        ];
        for raw in &cases {
            let text = match decode::decode(&Type::NUMERIC, raw) {
                Ok(Value::Decimal(s)) => s,
                other => panic!("{other:?}"),
            };
            let len = super::super::bytes(text.len());
            assert_eq!(numeric(raw), Some(len), "{text:.40}");
            assert_eq!(raw_json(raw), len + 2);
            assert_eq!(
                spread(&Type::NUMERIC, Some(raw)),
                len.saturating_sub(super::super::bytes(raw.len()))
            );
        }
        assert_eq!(
            spread(&Type::NUMERIC, Some(&num(1, -4000, 0, 16_000, &[1]))),
            16_002 - 10
        );
        // NaN, an infinity and a short header do not decode: counted by their bytes.
        for raw in [
            num(0, 0, 0xC000, 0, &[]),
            num(0, 0, 0xD000, 0, &[]),
            vec![0, 1],
        ] {
            assert_eq!(numeric(&raw), None);
            assert_eq!(spread(&Type::NUMERIC, Some(&raw)), 0);
        }
        assert_eq!(spread(&Type::NUMERIC, None), 0);
        assert_eq!(spread(&Type::TEXT, Some(b"abc")), 0, "only decimals spread");
    }

    fn raw_json(raw: &[u8]) -> u64 {
        super::raw(&Type::NUMERIC, Some(raw))
    }

    #[test]
    fn the_names_a_read_is_written_under_widen_its_keys() {
        let mut q = read();
        // `title` renamed to a 40-byte name; `id` written as is; `qty` of the list under 30 bytes
        // and the list itself under a 5-byte name.
        q.names = crate::query::Names {
            root: vec![0, 3, 40],
            nested: vec![crate::query::NestedNames {
                list: 5,
                columns: vec![0, 30],
            }],
        };
        let w = Widths::new(&q);
        assert_eq!((w.root(0), w.root(1), w.root(2)), (6, 9, 44));
        assert_eq!((w.nested(0, 0), w.nested(0, 1)), (6, 34));
        assert_eq!(w.list_key(0), 11);
        assert_eq!(w.list_key(1), LIST, "a list past the names: the longest");
        assert_eq!(w.more(0, None), 11 + ID + cursor(1, 0));
    }

    // ── Masked columns ──

    fn mask(alias: &str, columns: &[&str]) -> Mask {
        Mask {
            columns: columns.iter().map(|c| id(c)).collect(),
            shown: Cond::IsNull {
                col: col(alias, "id"),
                negated: true,
            },
        }
    }

    #[test]
    fn a_hidden_value_counts_its_place_in_the_side_table() {
        let plain = Widths::new(&read());
        let mut q = read();
        q.names.nested = vec![crate::query::NestedNames {
            list: 5,
            columns: vec![],
        }];
        q.masks = vec![mask("t0", &["owner", "title"]), mask("t0", &["absent"])];
        q.nested[0].masks = vec![mask("n1", &["qty"])];
        let w = Widths::new(&q);
        // `"owner":[],"title":[],"lines.qty":[],` and the table around them.
        let keys = (9 + 2) + (9 + 2) + (7 + 2 + 6);
        assert_eq!(w.envelope(), plain.envelope() + MASKED + keys);
        assert_eq!(w.hidden(&[0]), 2 * HIDDEN, "its id under both fields");
        assert_eq!(w.hidden(&[1]), 0, "a mask on nothing the read returns");
        assert_eq!(w.hidden(&[]), 0);
        assert_eq!(w.hidden(&[9]), 0, "past the masks");
        let line = |hidden: Vec<usize>| NestedRow {
            columns: vec![Some(Value::Int(i64::MIN)), None],
            refs: vec![],
            files: vec![],
            deferred: vec![],
            hidden,
        };
        let shown = w.element(0, &line(vec![]));
        assert_eq!(w.element(0, &line(vec![0])), shown + HIDDEN);
        // The same from the wire: a flag that is not `true` hides, a null one too.
        let at = i64::MIN.to_be_bytes();
        let wire = |flag: Option<&'static [u8]>| -> Vec<Field<'_>> {
            vec![
                (Type::INT8, Some(&at[..])),
                (Type::INT8, None),
                (Type::BOOL, flag),
            ]
        };
        let n = &q.nested[0];
        assert_eq!(w.element_raw(0, n, &wire(Some(&[1]))), shown);
        assert_eq!(w.element_raw(0, n, &wire(Some(&[0]))), shown + HIDDEN);
        assert_eq!(w.element_raw(0, n, &wire(None)), shown + HIDDEN);
        // Never below what is written, the longest ids included.
        let written = format!(
            r#""masked":{{"lines.qty":[{0}],"owner":[{0}],"title":[{0}]}},"#,
            i64::MIN
        );
        let counted = MASKED + keys + 3 * HIDDEN;
        let written = super::super::bytes(written.len());
        assert!(counted >= written, "{counted} < {written}");
    }

    // ── File fields ──

    #[test]
    fn a_file_counts_exactly_its_metadata_object_decoded_and_on_the_wire() {
        let f = FileMeta {
            id: 9,
            name: "pl\"an.pdf".into(),
            media_type: "application/pdf".into(),
            size: 1234,
            state: "pending".into(),
        };
        let written = serde_json::json!({
            "id": f.id, "name": f.name, "previews": [], "size": f.size, "state": f.state,
            "type": f.media_type,
        })
        .to_string();
        assert_eq!(files(&[Some(f.clone()), None]), written.len() as u64);
        let photo = FileJoin {
            column: col("t0", "photo__file"),
            file: id("r2"),
            blob: id("r3"),
        };
        let (fid, size) = (9i64.to_be_bytes(), 1234i64.to_be_bytes());
        let wire: Vec<Field<'_>> = vec![
            (Type::INT8, Some(&fid[..])),
            (Type::TEXT, Some(f.name.as_bytes())),
            (Type::TEXT, Some(f.media_type.as_bytes())),
            (Type::INT8, Some(&size[..])),
            (Type::TEXT, Some(f.state.as_bytes())),
        ];
        assert_eq!(
            Widths::joins_raw(&[], std::slice::from_ref(&photo), &wire),
            written.len() as u64
        );
        // No file: its column's `null` is all it writes, counted with the column.
        let none: Vec<Field<'_>> = vec![(Type::INT8, None); FILE_WIDTH];
        assert_eq!(Widths::joins_raw(&[], &[photo], &none), 0);
    }
}

// ── The grouped records read (docs/decisions.md 4.2 part 3, #602) ──

/// A grouped records page around its groups: `{"groups":[],"next":null,"refs":{}}` (a cursor in
/// place of `null` is counted with the last group).
const GROUPED: u64 = 35;
/// A group of a grouped records page around its values: `{"count":,"key":[],"next":,
/// "records":[],"values":[]}` and a comma (its `next`, `null` or a cursor, counted beside it).
const GROUP_RECORDS: u64 = 53;

/// What one grouped read's answer adds around its values, worked out once per read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GroupWidths {
    /// Per record column: its key and punctuation.
    columns: Vec<u64>,
    /// The records' sort keys' places among their columns (a group's `next` cursor).
    order: Vec<usize>,
    /// What a record adds to `masked` per mask that hides it.
    masks: Vec<u64>,
    /// The page around its groups, with a `refs` key per join and a `masked` key per masked column.
    envelope: u64,
}

impl GroupWidths {
    pub(super) fn new(q: &crate::query::GroupedRead) -> Self {
        let r = &q.records;
        let joins = q.key_refs.len() + r.refs.len();
        let columns: Vec<u64> = r
            .columns
            .iter()
            .enumerate()
            .map(|(c, col)| key(col, r.names.get(c)))
            .collect();
        let (masks, table) = masked(&r.masks, &r.from, &r.columns, &columns, 0);
        Self {
            columns,
            order: places(&r.columns, &r.order),
            masks,
            envelope: GROUPED
                .saturating_add(super::bytes(joins).saturating_mul(MODEL + 6))
                .saturating_add(if table > 0 { MASKED + table } else { 0 }),
        }
    }

    /// The page around its groups, before any group.
    pub(super) fn envelope(&self) -> u64 {
        self.envelope
    }

    fn column(&self, c: usize) -> u64 {
        self.columns.get(c).copied().unwrap_or(NAME + 4)
    }

    /// A group without its records' rows and its `next`: its count, keys, measures and its `ref`
    /// keys' `refs` entries.
    pub(super) fn fixed(
        keys: &[Option<Value>],
        values: &[Option<Value>],
        key_refs: &[Joined],
    ) -> u64 {
        let listed = |vs: &[Option<Value>]| {
            vs.iter()
                .map(|v| value(v.as_ref()).saturating_add(1))
                .fold(0, u64::saturating_add)
        };
        GROUP_RECORDS
            .saturating_add(listed(keys))
            .saturating_add(listed(values))
            .saturating_add(refs(key_refs))
    }

    /// One record of a group, with its references' `refs` entries and its files.
    pub(super) fn element(&self, row: &NestedRow) -> u64 {
        RECORD
            .saturating_add(values(&row.columns, &row.deferred, |c| self.column(c)))
            .saturating_add(refs(&row.refs))
            .saturating_add(files(&row.files))
            .saturating_add(hidden_of(&self.masks, row.hidden.iter().copied()))
    }

    /// One record of a group from its values in wire form (`fields`: its columns, then its
    /// references' and files', then one flag per mask).
    pub(super) fn element_raw(&self, r: &crate::query::GroupRecords, fields: &[Field<'_>]) -> u64 {
        let width = self.columns.len();
        let values = fields
            .iter()
            .take(width)
            .enumerate()
            .map(|(c, (ty, b))| self.column(c).saturating_add(raw(ty, *b)))
            .fold(0, u64::saturating_add);
        let joins = fields.get(width..).unwrap_or(&[]);
        RECORD
            .saturating_add(values)
            .saturating_add(Widths::joins_raw(&r.refs, &r.files, joins))
            .saturating_add(hidden_raw(&self.masks, &r.refs, &r.files, joins))
    }

    /// A group's `next`: `null` when its records were not cut, else the cursor after `last` (from
    /// the start when none was kept).
    pub(super) fn next(&self, more: bool, last: Option<&NestedRow>) -> u64 {
        if !more {
            return 4;
        }
        let keys = last.map_or(0, |r| keys(&self.order, &r.columns));
        cursor(self.order.len(), keys)
    }

    /// [`GroupWidths::next`], the last record kept in wire form.
    pub(super) fn next_raw(&self, more: bool, last: Option<&[Field<'_>]>) -> u64 {
        if !more {
            return 4;
        }
        let keys = last.map_or(0, |fields| {
            self.order
                .iter()
                .filter_map(|&c| fields.get(c))
                .map(|(ty, b)| raw(ty, *b).saturating_add(1))
                .fold(0, u64::saturating_add)
        });
        cursor(self.order.len(), keys)
    }

    /// The page's `next` cursor after the group whose keys are `keys`, with its key.
    pub(super) fn page_next(keys: &[Option<Value>]) -> u64 {
        let sizes = keys
            .iter()
            .map(|v| value(v.as_ref()).saturating_add(1))
            .fold(0, u64::saturating_add);
        cursor(keys.len(), sizes).saturating_add(2)
    }
}

// ── Masked columns (docs/decisions.md section 7 "Masked columns") ──

/// What the columns `masks` name on `from` among `columns` (their keys' `widths`) add to the `masked`
/// side table: per mask, what each row it hides adds (its id once per column), and the table's keys
/// (`"<name>":[],` each, `under` bytes more for the list a child's stands under).
fn masked(
    masks: &[Mask],
    from: &TableRef,
    columns: &[Col],
    widths: &[u64],
    under: u64,
) -> (Vec<u64>, u64) {
    let mut table = 0u64;
    let rows = masks
        .iter()
        .map(|m| {
            columns
                .iter()
                .zip(widths)
                .filter(|(c, _)| m.names(&from.alias, c))
                .map(|(_, w)| {
                    table = table.saturating_add(w.saturating_add(2 + under));
                    HIDDEN
                })
                .fold(0, u64::saturating_add)
        })
        .collect();
    (rows, table)
}

/// What a row hidden by the masks `hidden` adds to the side table, `masks` giving it per mask.
fn hidden_of(masks: &[u64], hidden: impl Iterator<Item = usize>) -> u64 {
    hidden
        .filter_map(|i| masks.get(i).copied())
        .fold(0, u64::saturating_add)
}

/// [`hidden_of`] of a row in wire form: `joins` are its values after its columns, its references' and
/// files' first, then one flag per mask (a `bool`, one byte; anything but `true` hides).
fn hidden_raw(masks: &[u64], refs: &[RefJoin], files: &[FileJoin], joins: &[Field<'_>]) -> u64 {
    let flags = joins
        .iter()
        .skip(join_width(refs) + FILE_WIDTH * files.len());
    hidden_of(
        masks,
        flags
            .enumerate()
            .filter(|(_, (_, b))| *b != Some(&[1][..]))
            .map(|(i, _)| i),
    )
}
