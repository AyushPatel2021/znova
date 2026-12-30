//! A view option as the manifest holds it (docs/decisions.md 4.2 part 12): `views[i].options`, option
//! name to value, a value either one scalar for every device or an object from device class to scalar
//! with the general one, when there is one, under [`ALL`]. One form per value, so a manifest round
//! trips byte for byte: an empty object, `{"all": x}` alone, an option or a class twice are refused,
//! and so are nesting, `null` and a number that is not whole. What an option is and which values it takes are
//! `zn check`'s (`ZN-E571`-`ZN-E574`), read from [`crate::view_options`].

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::MAX_VIEW_OPTION_TEXT;

/// The key of the general value beside values per device class; never the name of a class.
pub const ALL: &str = "all";

/// One value of an option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum OptionScalar {
    Bool(bool),
    Int(i64),
    Text(String),
}

/// An option's value as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum OptionValue {
    /// `2`: the same on every device.
    General(OptionScalar),
    /// `{"all": 1, "phone": 2}`: a value per device class, never empty and never [`ALL`] alone.
    Devices(BTreeMap<String, OptionScalar>),
}

/// The value as a message shows it: `2`, `true`, `"cards"`, a text past [`MAX_VIEW_OPTION_TEXT`]
/// characters cut there and marked `...`.
impl fmt::Display for OptionScalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => write!(f, "{value}"),
            Self::Int(value) => write!(f, "{value}"),
            Self::Text(value) => match value.char_indices().nth(MAX_VIEW_OPTION_TEXT) {
                None => write!(f, "{value:?}"),
                Some((end, _)) => write!(f, "{:?}...", &value[..end]),
            },
        }
    }
}

impl<'de> Deserialize<'de> for OptionScalar {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ScalarVisitor)
    }
}

impl<'de> Deserialize<'de> for OptionValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ValueVisitor)
    }
}

struct ScalarVisitor;

impl Visitor<'_> for ScalarVisitor {
    type Value = OptionScalar;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a whole number, true, false or a text")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<OptionScalar, E> {
        Ok(OptionScalar::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<OptionScalar, E> {
        Ok(OptionScalar::Int(value))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<OptionScalar, E> {
        i64::try_from(value)
            .map(OptionScalar::Int)
            .map_err(|_| E::invalid_value(de::Unexpected::Unsigned(value), &self))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<OptionScalar, E> {
        Ok(OptionScalar::Text(value.to_owned()))
    }
}

struct ValueVisitor;

impl<'de> Visitor<'de> for ValueVisitor {
    type Value = OptionValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a whole number, true, false, a text or an object of those by device class")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<OptionValue, E> {
        ScalarVisitor.visit_bool(value).map(OptionValue::General)
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<OptionValue, E> {
        ScalarVisitor.visit_i64(value).map(OptionValue::General)
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<OptionValue, E> {
        ScalarVisitor.visit_u64(value).map(OptionValue::General)
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<OptionValue, E> {
        ScalarVisitor.visit_str(value).map(OptionValue::General)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptionValue, A::Error> {
        let by_class: BTreeMap<String, OptionScalar> =
            distinct(de::value::MapAccessDeserializer::new(map), "device class")?;
        if by_class.is_empty() {
            return Err(de::Error::custom("an option without a value is left out"));
        }
        if by_class.len() == 1 && by_class.contains_key(ALL) {
            return Err(de::Error::custom(
                "a value for every device is written alone, not under \"all\"",
            ));
        }
        Ok(OptionValue::Devices(by_class))
    }
}

/// A view's `options`, refused when written empty (they are left out instead).
///
/// # Errors
/// The map's own errors; an option written twice; an empty map.
pub fn options<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, OptionValue>, D::Error> {
    let map: BTreeMap<String, OptionValue> = distinct(deserializer, "option")?;
    if map.is_empty() {
        return Err(de::Error::custom("empty options are left out of the view"));
    }
    Ok(map)
}

/// An object as a map, a key written twice refused as the `what` it names: serde's own map keeps the
/// last value and drops the first without a word.
pub(crate) fn distinct<'de, D: Deserializer<'de>, V: Deserialize<'de>>(
    deserializer: D,
    what: &'static str,
) -> Result<BTreeMap<String, V>, D::Error> {
    deserializer.deserialize_map(DistinctVisitor {
        what,
        value: PhantomData,
    })
}

struct DistinctVisitor<V> {
    what: &'static str,
    value: PhantomData<V>,
}

impl<'de, V: Deserialize<'de>> Visitor<'de> for DistinctVisitor<V> {
    type Value = BTreeMap<String, V>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "an object by {}", self.what)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = BTreeMap::new();
        while let Some((key, value)) = map.next_entry::<String, V>()? {
            if entries.contains_key(&key) {
                return Err(de::Error::custom(format_args!(
                    "the {} {key:?} is written twice",
                    self.what
                )));
            }
            entries.insert(key, value);
        }
        Ok(entries)
    }
}

#[cfg(test)]
mod tests;
