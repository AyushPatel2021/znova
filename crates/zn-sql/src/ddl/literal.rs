//! Values that may appear in DDL text, each checked on construction so rendering cannot fail.

/// Text Postgres can store: anything but the NUL character, which `text` and the wire protocol
/// refuse. Rendered as an escape string with quotes and backslashes escaped.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SqlText(String);

impl SqlText {
    /// `None` when `text` contains NUL.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        (!text.contains('\0')).then(|| Self(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A JSON value `jsonb` accepts, kept as its compact text. `jsonb` refuses `\u0000` in any string or
/// key, so such values are rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Json(SqlText);

impl Json {
    /// `None` when any string or object key in `value` contains NUL.
    #[must_use]
    pub fn new(value: &serde_json::Value) -> Option<Self> {
        if has_nul(value) {
            return None;
        }
        // Serializing a `Value` cannot fail: its map keys are always strings.
        SqlText::new(&value.to_string()).map(Self)
    }

    #[must_use]
    pub fn text(&self) -> &SqlText {
        &self.0
    }

    /// The value `text` spells, kept as `text` byte for byte: a value read back from where its
    /// [`Json::text`] was stored renders as it did, which parsing and printing it again would not
    /// promise (a number may print otherwise). `None` when `text` is not JSON or [`Json::new`]
    /// refuses its value.
    #[must_use]
    pub fn from_text(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        if has_nul(&value) {
            return None;
        }
        SqlText::new(text).map(Self)
    }
}

fn has_nul(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(s) => s.contains('\0'),
        serde_json::Value::Array(items) => items.iter().any(has_nul),
        serde_json::Value::Object(map) => map.iter().any(|(k, v)| k.contains('\0') || has_nul(v)),
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            false
        }
    }
}

/// A decimal in plain notation (`-12.50`), checked on construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decimal(String);

/// The most digits before the point Postgres's `numeric` takes from text, leading zeros not
/// counted (131,073 raise `22003`; measured on Postgres 18, #844).
pub const DECIMAL_INTEGER_DIGITS_MAX: usize = 131_072;
/// The most digits after the point Postgres's `numeric` takes from text, every zero counted
/// (16,384 raise `22003`; measured on Postgres 18, #844).
pub const DECIMAL_FRACTION_DIGITS_MAX: usize = 16_383;

impl Decimal {
    /// `None` unless `text` is `-?digits(.digits)?` within `numeric`'s limits
    /// ([`DECIMAL_INTEGER_DIGITS_MAX`], [`DECIMAL_FRACTION_DIGITS_MAX`]).
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('-').unwrap_or(text);
        let (int, frac) = digits.split_once('.').unwrap_or((digits, "0"));
        let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        (all_digits(int)
            && all_digits(frac)
            && int.trim_start_matches('0').len() <= DECIMAL_INTEGER_DIGITS_MAX
            && frac.len() <= DECIMAL_FRACTION_DIGITS_MAX)
            .then(|| Self(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Digits before the point, ignoring leading zeros (`007.5` has 1).
    #[must_use]
    pub fn integer_digits(&self) -> usize {
        let digits = self.0.strip_prefix('-').unwrap_or(&self.0);
        let int = digits.split_once('.').map_or(digits, |(int, _)| int);
        int.trim_start_matches('0').len()
    }

    /// Digits after the point, ignoring trailing zeros (`1.50` has 1).
    #[must_use]
    pub fn fraction_digits(&self) -> usize {
        self.0
            .split_once('.')
            .map_or(0, |(_, frac)| frac.trim_end_matches('0').len())
    }
}
