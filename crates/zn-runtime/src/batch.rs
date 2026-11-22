//! Records as columns (docs/decisions.md section 2.1), Arrow-compatible without an Arrow dependency.
//!
//! A [`Batch`] holds `len` rows as named columns. Numbers are typed arrays, booleans one byte per row
//! (0 or 1), strings an array of strings, nulls a validity bitmap (bit `i` of byte `i / 8`, least
//! significant bit first, 1 = present), and a one-to-many relation an offsets array of `len + 1` entries
//! plus a child batch: row `i` owns child rows `offsets[i]..offsets[i + 1]`.

use crate::error::LogicError;

/// The value type of a column that logic can return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColumnType {
    /// `Float64Array`: datetimes as epoch milliseconds (UTC), microseconds in the fraction. Never
    /// decimals or money: those cross as decimal strings ([`ColumnType::Str`], docs/decisions.md 2.1).
    F64,
    /// `Int32Array`: small integers and dates as days since 1970-01-01.
    I32,
    /// `BigInt64Array`: ids and 64-bit integers.
    I64,
    /// `Uint8Array` of 0 and 1.
    Bool,
    /// An array of strings.
    Str,
}

/// The values of one column.
#[derive(Debug, Clone, PartialEq)]
pub enum Values {
    F64(Vec<f64>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    Bool(Vec<bool>),
    Str(Vec<String>),
    /// A one-to-many relation.
    Children(Children),
}

/// Child rows of a one-to-many relation.
#[derive(Debug, Clone, PartialEq)]
pub struct Children {
    offsets: Vec<u32>,
    batch: Batch,
}

impl Children {
    /// `offsets` has one entry per parent row plus one, starts at 0, never decreases and ends at the
    /// child batch's length.
    ///
    /// # Errors
    /// `logic.input` when the offsets break any of these rules.
    pub fn new(offsets: Vec<u32>, batch: Batch) -> Result<Self, LogicError> {
        if offsets.first() != Some(&0) {
            return Err(LogicError::input("child offsets must start at 0"));
        }
        if offsets.windows(2).any(|w| w[1] < w[0]) {
            return Err(LogicError::input("child offsets must not decrease"));
        }
        if offsets.last().map(|&l| l as usize) != Some(batch.len()) {
            return Err(LogicError::input(
                "the last child offset must equal the child batch length",
            ));
        }
        Ok(Self { offsets, batch })
    }

    #[must_use]
    pub fn offsets(&self) -> &[u32] {
        &self.offsets
    }

    #[must_use]
    pub fn batch(&self) -> &Batch {
        &self.batch
    }

    fn parent_rows(&self) -> usize {
        self.offsets.len() - 1
    }
}

impl Values {
    /// Number of rows (parent rows for children).
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::F64(v) => v.len(),
            Self::I32(v) => v.len(),
            Self::I64(v) => v.len(),
            Self::Bool(v) => v.len(),
            Self::Str(v) => v.len(),
            Self::Children(c) => c.parent_rows(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The column type, or `None` for children.
    #[must_use]
    pub fn column_type(&self) -> Option<ColumnType> {
        match self {
            Self::F64(_) => Some(ColumnType::F64),
            Self::I32(_) => Some(ColumnType::I32),
            Self::I64(_) => Some(ColumnType::I64),
            Self::Bool(_) => Some(ColumnType::Bool),
            Self::Str(_) => Some(ColumnType::Str),
            Self::Children(_) => None,
        }
    }

    fn byte_size(&self) -> usize {
        match self {
            Self::F64(v) => v.len() * 8,
            Self::I32(v) => v.len() * 4,
            Self::I64(v) => v.len() * 8,
            Self::Bool(v) => v.len(),
            Self::Str(v) => v.iter().map(|s| s.len() + 16).sum(),
            Self::Children(c) => c.offsets.len() * 4 + c.batch.byte_size(),
        }
    }
}

/// One column: values plus an optional validity bitmap.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    values: Values,
    valid: Option<Vec<u8>>,
}

impl Column {
    /// A column without nulls.
    #[must_use]
    pub fn new(values: Values) -> Self {
        Self {
            values,
            valid: None,
        }
    }

    /// A column whose rows with a 0 bit in `valid` are null. Children cannot be null.
    ///
    /// # Errors
    /// `logic.input` when the bitmap is not `ceil(len / 8)` bytes, or the values are children.
    pub fn nullable(values: Values, valid: Vec<u8>) -> Result<Self, LogicError> {
        if matches!(values, Values::Children(_)) {
            return Err(LogicError::input("a one-to-many column cannot be null"));
        }
        if valid.len() != bitmap_len(values.len()) {
            return Err(LogicError::input(format!(
                "a validity bitmap for {} rows has {} bytes, not {}",
                values.len(),
                valid.len(),
                bitmap_len(values.len())
            )));
        }
        Ok(Self {
            values,
            valid: Some(valid),
        })
    }

    /// Builds a nullable column from optional values; `fill` stands in for a null.
    fn from_options<T: Clone>(
        rows: impl IntoIterator<Item = Option<T>>,
        fill: T,
        wrap: impl FnOnce(Vec<T>) -> Values,
    ) -> Self {
        let mut values = Vec::new();
        let mut valid = Vec::new();
        for (i, row) in rows.into_iter().enumerate() {
            if i % 8 == 0 {
                valid.push(0);
            }
            if let Some(v) = row {
                set_bit(&mut valid, i);
                values.push(v);
            } else {
                values.push(fill.clone());
            }
        }
        Self {
            values: wrap(values),
            valid: Some(valid),
        }
    }

    #[must_use]
    pub fn f64_opt(rows: impl IntoIterator<Item = Option<f64>>) -> Self {
        Self::from_options(rows, 0.0, Values::F64)
    }

    #[must_use]
    pub fn i32_opt(rows: impl IntoIterator<Item = Option<i32>>) -> Self {
        Self::from_options(rows, 0, Values::I32)
    }

    #[must_use]
    pub fn i64_opt(rows: impl IntoIterator<Item = Option<i64>>) -> Self {
        Self::from_options(rows, 0, Values::I64)
    }

    #[must_use]
    pub fn bool_opt(rows: impl IntoIterator<Item = Option<bool>>) -> Self {
        Self::from_options(rows, false, Values::Bool)
    }

    #[must_use]
    pub fn str_opt(rows: impl IntoIterator<Item = Option<String>>) -> Self {
        Self::from_options(rows, String::new(), Values::Str)
    }

    #[must_use]
    pub fn values(&self) -> &Values {
        &self.values
    }

    /// The validity bitmap, `None` when the column has no nulls.
    #[must_use]
    pub fn validity(&self) -> Option<&[u8]> {
        self.valid.as_deref()
    }

    /// Whether row `i` holds a value (false past the end).
    #[must_use]
    pub fn is_valid(&self, i: usize) -> bool {
        i < self.values.len() && self.valid.as_deref().is_none_or(|bits| get_bit(bits, i))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Rows as named columns, in insertion order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Batch {
    len: usize,
    columns: Vec<(String, Column)>,
}

impl Batch {
    /// An empty batch of `len` rows; add columns with [`Batch::with`] or [`Batch::push`].
    #[must_use]
    pub fn new(len: usize) -> Self {
        Self {
            len,
            columns: Vec::new(),
        }
    }

    /// Adds a column.
    ///
    /// # Errors
    /// `logic.input` when the name is not a field name (`snake_case`, no `__`, at most 63 bytes), is
    /// already used, or the column does not have `len` rows.
    pub fn push(&mut self, name: &str, column: Column) -> Result<(), LogicError> {
        if !is_field_name(name) {
            return Err(LogicError::input(format!(
                "column name {name:?} is not a field name"
            )));
        }
        if self.column(name).is_some() {
            return Err(LogicError::input(format!("column {name:?} appears twice")));
        }
        if column.len() != self.len {
            return Err(LogicError::input(format!(
                "column {name:?} has {} rows in a batch of {}",
                column.len(),
                self.len
            )));
        }
        self.columns.push((name.to_owned(), column));
        Ok(())
    }

    /// [`Batch::push`], chained.
    ///
    /// # Errors
    /// As [`Batch::push`].
    pub fn with(mut self, name: &str, column: Column) -> Result<Self, LogicError> {
        self.push(name, column)?;
        Ok(self)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|(n, _)| n == name).map(|(_, c)| c)
    }

    pub fn columns(&self) -> impl Iterator<Item = (&str, &Column)> {
        self.columns.iter().map(|(n, c)| (n.as_str(), c))
    }

    /// An estimate of the bytes the batch occupies once copied into the engine, for the input budget.
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.columns
            .iter()
            .map(|(n, c)| n.len() + c.values.byte_size() + c.valid.as_ref().map_or(0, Vec::len))
            .sum()
    }
}

/// Bytes of a validity bitmap for `rows` rows.
#[must_use]
pub fn bitmap_len(rows: usize) -> usize {
    rows.div_ceil(8)
}

/// Bit `i` of a validity bitmap (false past its end).
#[must_use]
pub fn get_bit(bits: &[u8], i: usize) -> bool {
    bits.get(i / 8).is_some_and(|b| b & (1 << (i % 8)) != 0)
}

/// Sets bit `i`; a bitmap too short is left unchanged.
pub fn set_bit(bits: &mut [u8], i: usize) {
    if let Some(b) = bits.get_mut(i / 8) {
        *b |= 1 << (i % 8);
    }
}

/// `[a-z][a-z0-9_]*`, no `__`, at most 63 bytes: the field-name rule, which also keeps `__proto__` and
/// friends out of the objects handed to logic.
#[must_use]
pub fn is_field_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
        && !name.contains("__")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LogicCode;

    #[test]
    fn bitmap_helpers_follow_arrow_bit_order() {
        assert_eq!(bitmap_len(0), 0);
        assert_eq!(bitmap_len(8), 1);
        assert_eq!(bitmap_len(9), 2);
        let mut bits = vec![0u8; 2];
        set_bit(&mut bits, 0);
        set_bit(&mut bits, 9);
        set_bit(&mut bits, 99);
        assert_eq!(bits, vec![0b0000_0001, 0b0000_0010]);
        assert!(get_bit(&bits, 0) && get_bit(&bits, 9));
        assert!(!get_bit(&bits, 1) && !get_bit(&bits, 99));
    }

    #[test]
    fn optional_builders_set_validity_and_fill_nulls() {
        let col = Column::f64_opt([Some(1.5), None, Some(3.0)]);
        assert_eq!(col.values(), &Values::F64(vec![1.5, 0.0, 3.0]));
        assert_eq!(col.validity(), Some(&[0b101u8][..]));
        assert!(col.is_valid(0) && !col.is_valid(1) && col.is_valid(2) && !col.is_valid(3));
        assert_eq!(Column::i32_opt([None]).values(), &Values::I32(vec![0]));
        assert_eq!(Column::i64_opt([Some(7)]).values(), &Values::I64(vec![7]));
        assert_eq!(
            Column::bool_opt([None, Some(true)]).values(),
            &Values::Bool(vec![false, true])
        );
        let s = Column::str_opt([Some("a".to_owned()), None]);
        assert_eq!(s.values(), &Values::Str(vec!["a".into(), String::new()]));
        assert!(Column::new(Values::Bool(vec![true])).is_valid(0));
    }

    #[test]
    fn nullable_checks_the_bitmap_size_and_refuses_children() {
        assert!(Column::nullable(Values::I32(vec![1; 9]), vec![0xff, 1]).is_ok());
        let short = Column::nullable(Values::I32(vec![1; 9]), vec![0xff]);
        assert_eq!(
            short.map_err(|e| (e.code, e.message)),
            Err((
                LogicCode::Input,
                "a validity bitmap for 9 rows has 1 bytes, not 2".to_owned()
            ))
        );
        let kids = Children::new(vec![0], Batch::new(0)).map(Values::Children);
        let refused = kids.and_then(|k| Column::nullable(k, vec![]));
        assert_eq!(refused.map_err(|e| e.code), Err(LogicCode::Input));
    }

    #[test]
    fn children_offsets_are_validated() {
        let child = || Batch::new(3);
        assert!(Children::new(vec![0, 2, 3], child()).is_ok());
        for bad in [vec![], vec![1, 3], vec![0, 2, 1, 3], vec![0, 2]] {
            assert_eq!(
                Children::new(bad, child()).map_err(|e| e.code),
                Err(LogicCode::Input)
            );
        }
        let kids = Children::new(vec![0, 2, 3], child()).map(Values::Children);
        assert_eq!(kids.as_ref().map(Values::len), Ok(2));
        assert_eq!(kids.map(|k| k.column_type()), Ok(None));
    }

    #[test]
    fn push_checks_names_duplicates_and_lengths() {
        let mut b = Batch::new(2);
        assert!(
            b.push("qty", Column::new(Values::F64(vec![1.0, 2.0])))
                .is_ok()
        );
        let cases = [
            ("qty", 2, "twice"),
            ("price", 3, "rows"),
            ("__proto__", 2, "field name"),
            ("Qty", 2, "field name"),
            ("a__b", 2, "field name"),
            ("", 2, "field name"),
        ];
        for (name, rows, expected) in cases {
            let err = b.push(name, Column::new(Values::I32(vec![0; rows])));
            let err = err.err().map(|e| (e.code, e.message.contains(expected)));
            assert_eq!(err, Some((LogicCode::Input, true)), "{name}");
        }
        assert!(!is_field_name(&"a".repeat(64)) && is_field_name(&"a".repeat(63)));
        assert_eq!(b.columns().count(), 1);
        assert!(b.column("price").is_none());
    }

    #[test]
    fn byte_size_counts_values_bitmaps_and_children() {
        let lines = Batch::new(2)
            .with("qty", Column::new(Values::F64(vec![1.0, 2.0])))
            .and_then(|l| Children::new(vec![0, 2], l));
        let b = lines.and_then(|kids| {
            Batch::new(1)
                .with("lines", Column::new(Values::Children(kids)))?
                .with("name", Column::str_opt([Some("ab".into())]))?
                .with("flag", Column::new(Values::Bool(vec![true])))?
                .with("n", Column::new(Values::I64(vec![1])))
        });
        // lines: 5 + 8 (offsets) + 3 + 16; name: 4 + 18 + 1; flag: 4 + 1; n: 1 + 8
        assert_eq!(
            b.map(|b| b.byte_size()),
            Ok(5 + 8 + 3 + 16 + 4 + 18 + 1 + 4 + 1 + 1 + 8)
        );
        assert!(Batch::default().is_empty() && Batch::new(0).is_empty());
        assert!(Values::Str(vec![]).is_empty() && Column::new(Values::Str(vec![])).is_empty());
    }
}
