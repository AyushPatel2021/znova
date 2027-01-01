//! The value of a manifest key this release reads and does not build yet (docs/decisions.md 4.2 part 11.3).

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// Any value, kept and written back as the same value, so a server of this release reads the state a
/// newer one recorded; or no value, for an absent key, which is never written (the field needs
/// `#[serde(default, skip_serializing_if = "Unbuilt::is_absent")]`). `null` and `false` are values too:
/// an `Option` would read `null` as an absent key, which loses it and hides it from the refusal
/// (`ZN-E625`, `check/unbuilt.rs`).
///
/// The same value, not the same text: the order of an object's keys is not kept, a whole number outside
/// `i64` and `u64` is read as a double, and a fraction of 17 digits may change its last one. None of it
/// reaches a recorded state: a server never writes one back that a newer release recorded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unbuilt(Option<Value>);

impl Unbuilt {
    /// The manifest does not hold the key.
    #[must_use]
    pub const fn is_absent(&self) -> bool {
        self.0.is_none()
    }
}

impl<'de> Deserialize<'de> for Unbuilt {
    fn deserialize<D: Deserializer<'de>>(key: D) -> Result<Self, D::Error> {
        Value::deserialize(key).map(|value| Self(Some(value)))
    }
}

impl Serialize for Unbuilt {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(to)
    }
}
