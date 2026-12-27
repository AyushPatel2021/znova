//! Local times in a time zone, resolved by Postgres's own zone data (docs/decisions.md 7.1 "A date's
//! midnight in its own offset", #810): `B(s) = timezone($zone::text, $s::timestamp)`, the instant a
//! local wall-clock time `s` names in the zone, each date in the offset it has that day. No zone data
//! in Rust and no dependency for it (CLAUDE.md rule 15): the database holds the zones the principal's
//! `tz` is checked against. `timezone(text, timestamp)` is immutable, so with bound parameters it is
//! an index condition on the compared column. VK2's date buckets (key, range) are written here too.

use super::writer::Writer;
use crate::query::{LocalTime, Value};

/// Writes `timezone($zone::text, $local::timestamp)`.
pub(crate) fn local_time(w: &mut Writer, at: &LocalTime) {
    w.push("timezone(");
    w.typed(Value::Text(at.zone.to_string()), "text");
    w.push(", ");
    w.typed(Value::Text(at.local.clone()), "timestamp");
    w.push(")");
}
