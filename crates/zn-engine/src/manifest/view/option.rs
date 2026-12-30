//! A view option as the manifest holds it (docs/decisions.md 4.2 part 12): `views[i].options`, option
//! name to value, a value either one scalar for every device or an object from device class to scalar
//! with the general one, when there is one, under [`ALL`]. One form per value, so a manifest round
//! trips byte for byte: an empty object, `{"all": x}` alone and a class twice are refused, and so are
//! nesting, `null` and a number that is not whole. What an option is and which values it takes are
//! `zn check`'s (`ZN-E571`-`ZN-E574`), read from [`crate::view_options`].

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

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

impl OptionValue {
    /// The value for every device a class value does not cover.
    #[must_use]
    pub fn general(&self) -> Option<&OptionScalar> {
        match self {
            Self::General(value) => Some(value),
            Self::Devices(by_class) => by_class.get(ALL),
        }
    }
}

/// The value as a message shows it: `2`, `true`, `"cards"`.
impl fmt::Display for OptionScalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => write!(f, "{value}"),
            Self::Int(value) => write!(f, "{value}"),
            Self::Text(value) => write!(f, "{value:?}"),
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

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OptionValue, A::Error> {
        let mut by_class = BTreeMap::new();
        while let Some((class, value)) = map.next_entry::<String, OptionScalar>()? {
            if by_class.contains_key(&class) {
                return Err(de::Error::custom(format_args!(
                    "the device class {class:?} is written twice"
                )));
            }
            by_class.insert(class, value);
        }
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
/// The map's own errors; an empty map.
pub fn options<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, OptionValue>, D::Error> {
    let map = BTreeMap::<String, OptionValue>::deserialize(deserializer)?;
    if map.is_empty() {
        return Err(de::Error::custom("empty options are left out of the view"));
    }
    Ok(map)
}

#[cfg(test)]
mod tests;
