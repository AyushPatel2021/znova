//! Checks results that cross as JSON: constraint violations and action write sets, plus the memory a
//! JSON result costs the host once parsed.

use serde_json::{Map, Value};

use super::{Violation, WriteOp, WriteSet};
use crate::error::LogicError;

/// One value's slot in an array: a growing vector holds at most twice its length, and while it grows
/// the old buffer is still held next to the new one, so three slots per value.
const VALUE_COST: usize = 3 * size_of::<Value>();

/// A non-empty array allocates at least four slots for its first element (`Vec`'s minimum capacity for
/// elements of this size), whatever its length.
const ARRAY_COST: usize = 4 * size_of::<Value>();

/// One B-tree node of an object (`serde_json::Map`): 11 keys, 11 values, 12 child pointers and the
/// header. Every object holds at least one node.
const NODE_COST: usize =
    11 * (size_of::<String>() + size_of::<Value>()) + 12 * size_of::<usize>() + 16;

/// Every node but the root holds at least 5 entries, so an object of `n` keys holds at most
/// `1 + n / 5` nodes: one node's share per key, rounded up.
const KEY_COST: usize = NODE_COST.div_ceil(5);

/// An upper bound of the host memory, in bytes asked of the allocator, that parsing a JSON text into a
/// `serde_json::Value` takes: three times the text, which covers the strings copied out plus twice the
/// longest escaped string (escapes are unescaped into one scratch buffer that doubles as it grows: the
/// peak of its old and new buffer together, under three times the string, comes before that string is
/// copied out, and afterwards the buffer, at most twice it, sits beside the copies), a slot per value (`[`, `{` and `,` outside strings each start at most one more), a minimum buffer
/// per `[`, a node per `{` and a node share per key (`:` outside strings). Counted before parsing, so
/// a short text of many tiny values (a flat `[0,0,...]` grows about 32 times once parsed, one-key
/// objects far more) cannot get past the output budget.
#[must_use]
pub(crate) fn json_cost(text: &[u8]) -> usize {
    let (mut values, mut arrays, mut objects, mut keys) = (1usize, 0usize, 0usize, 0usize);
    let (mut in_string, mut escaped) = (false, false);
    for &byte in text {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'[' => (values, arrays) = (values + 1, arrays + 1),
                b'{' => (values, objects) = (values + 1, objects + 1),
                b',' => values += 1,
                b':' => keys += 1,
                _ => {}
            }
        }
    }
    [
        (text.len(), 3),
        (values, VALUE_COST),
        (arrays, ARRAY_COST),
        (objects, NODE_COST),
        (keys, KEY_COST),
    ]
    .iter()
    .fold(0usize, |sum, &(count, cost)| {
        sum.saturating_add(count.saturating_mul(cost))
    })
}

/// Checks a constraint result given as JSON. `rows` is the input batch length.
///
/// # Errors
/// `logic.contract` unless the value is an array of `{ row, message, field? }` with `row` an input row
/// and `message` a non-blank string.
pub fn violations_from_json(value: Value, rows: usize) -> Result<Vec<Violation>, LogicError> {
    let Value::Array(items) = value else {
        return Err(LogicError::contract(
            "a constraint must return an array of violations",
        ));
    };
    items
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            let mut obj = object(item, &format!("violation {i}"))?;
            let row = obj
                .remove("row")
                .and_then(|r| r.as_u64())
                .and_then(|r| usize::try_from(r).ok())
                .filter(|&r| r < rows)
                .ok_or_else(|| {
                    LogicError::contract(format!("violation {i}: `row` must be an input row index"))
                })?;
            let message = text(obj.remove("message"), &format!("violation {i}: `message`"))?;
            let field = obj
                .remove("field")
                .map(|f| text(Some(f), &format!("violation {i}: `field`")))
                .transpose()?;
            no_extra(&obj, &format!("violation {i}"))?;
            Ok(Violation {
                row,
                field,
                message,
            })
        })
        .collect()
}

/// Checks an action result given as JSON.
///
/// # Errors
/// `logic.contract` unless the value has the [`Expect::WriteSet`](super::Expect::WriteSet) shape.
pub fn write_set_from_json(value: Value) -> Result<WriteSet, LogicError> {
    let mut root = object(value, "an action result")?;
    let Some(Value::Array(ops)) = root.remove("ops") else {
        return Err(LogicError::contract(
            "an action must return `{ ops: [...] }`",
        ));
    };
    let messages = match root.remove("messages") {
        None => Vec::new(),
        Some(Value::Array(m)) => m
            .into_iter()
            .map(|m| text(Some(m), "`messages` entry"))
            .collect::<Result<_, _>>()?,
        Some(_) => {
            return Err(LogicError::contract(
                "`messages` must be an array of strings",
            ));
        }
    };
    no_extra(&root, "an action result")?;
    let ops = ops
        .into_iter()
        .enumerate()
        .map(|(i, op)| write_op(op, i))
        .collect::<Result<_, _>>()?;
    Ok(WriteSet { ops, messages })
}

fn write_op(value: Value, i: usize) -> Result<WriteOp, LogicError> {
    let at = format!("op {i}");
    let mut obj = object(value, &at)?;
    let kind = text(obj.remove("op"), &format!("{at}: `op`"))?;
    let model = text(obj.remove("model"), &format!("{at}: `model`"))?;
    if !model.contains(':') {
        return Err(LogicError::contract(format!(
            "{at}: `model` must be a model id `<module>:<entity>`"
        )));
    }
    let id = |obj: &mut Map<String, Value>| {
        obj.remove("id")
            .and_then(|v| v.as_i64())
            .filter(|&id| id > 0)
            .ok_or_else(|| LogicError::contract(format!("{at}: `id` must be a positive integer")))
    };
    let values = |obj: &mut Map<String, Value>| match obj.remove("values") {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(LogicError::contract(format!(
            "{at}: `values` must be an object"
        ))),
    };
    let op = match kind.as_str() {
        "create" => WriteOp::Create {
            model,
            values: values(&mut obj)?,
        },
        "update" => WriteOp::Update {
            model,
            id: id(&mut obj)?,
            values: values(&mut obj)?,
        },
        "delete" => WriteOp::Delete {
            model,
            id: id(&mut obj)?,
        },
        _ => {
            return Err(LogicError::contract(format!(
                "{at}: `op` must be create, update or delete"
            )));
        }
    };
    no_extra(&obj, &at)?;
    Ok(op)
}

fn object(value: Value, what: &str) -> Result<Map<String, Value>, LogicError> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(LogicError::contract(format!("{what} must be an object"))),
    }
}

fn text(value: Option<Value>, what: &str) -> Result<String, LogicError> {
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s),
        _ => Err(LogicError::contract(format!(
            "{what} must be a non-blank string"
        ))),
    }
}

fn no_extra(obj: &Map<String, Value>, what: &str) -> Result<(), LogicError> {
    match obj.keys().next() {
        None => Ok(()),
        Some(key) => Err(LogicError::contract(format!(
            "{what} has an unknown key {key:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::LogicCode;

    fn contract_message<T: std::fmt::Debug>(r: Result<T, LogicError>) -> String {
        match r {
            Err(e) if e.code == LogicCode::Contract => e.message,
            other => panic!("expected logic.contract, got {other:?}"),
        }
    }

    #[test]
    fn json_cost_counts_values_and_keys_outside_strings() {
        let cost = |text: &str| json_cost(text.as_bytes());
        assert_eq!(cost("0"), 3 + VALUE_COST);
        assert_eq!(cost("[0,0]"), 15 + 3 * VALUE_COST + ARRAY_COST);
        assert_eq!(
            cost(r#"{"a":1}"#),
            21 + 2 * VALUE_COST + NODE_COST + KEY_COST
        );
        // Brackets, commas, colons and escaped quotes inside strings are text only.
        let quoted = r#""[,{:\"]""#;
        assert_eq!(cost(quoted), 3 * quoted.len() + VALUE_COST);
        let escaped_backslash = r#"["\\",0]"#;
        assert_eq!(
            cost(escaped_backslash),
            3 * escaped_backslash.len() + 3 * VALUE_COST + ARRAY_COST
        );
    }

    /// The memory a parsed value holds: vector slots and string bytes by capacity, and an object's
    /// B-tree nodes at the most its key count allows (the node layout itself is not observable).
    fn held(value: &Value) -> usize {
        match value {
            Value::Array(items) => {
                items.capacity() * size_of::<Value>() + items.iter().map(held).sum::<usize>()
            }
            Value::String(s) => s.capacity(),
            Value::Object(map) => {
                let nodes = 1 + map.len() / 5;
                nodes * NODE_COST
                    + map
                        .iter()
                        .map(|(k, v)| k.capacity() + held(v))
                        .sum::<usize>()
            }
            _ => 0,
        }
    }

    #[test]
    fn json_cost_bounds_what_parsing_allocates() {
        let n = 10_000;
        let nested = format!("{}0{}", "[".repeat(100), "]".repeat(100));
        let keys = (0..n).fold(String::new(), |mut keys, i| {
            keys.push_str(r#""k"#);
            keys.push_str(&i.to_string());
            keys.push_str(r#"":[],"#);
            keys
        });
        let texts = [
            format!("[{}0]", "0,".repeat(n)),
            format!(r#"[{}"a"]"#, r#""a","#.repeat(n)),
            format!("[{}[0]]", "[0],".repeat(n)),
            format!("[{}{nested}]", format!("{nested},").repeat(n / 100)),
            format!(r#"[{}{{"a":0}}]"#, r#"{"a":0},"#.repeat(n)),
            format!(r#"[{}{{"":0}}]"#, r#"{"":0},"#.repeat(n)),
            format!(r#"{{{keys}"k":0}}"#),
            format!(r#"[{}"\n"]"#, r#""A\n","#.repeat(n)),
        ];
        for text in &texts {
            let parsed: Value = serde_json::from_str(text).expect("parses");
            let (cost, held) = (json_cost(text.as_bytes()), held(&parsed));
            assert!(cost >= held, "{cost} < {held} for {}", &text[..40]);
        }
        // Many tiny values: the parsed value is far larger than the text.
        assert!(json_cost(texts[0].as_bytes()) > 16 * texts[0].len());
    }

    #[test]
    fn json_cost_covers_the_parser_scratch_buffer() {
        // An escaped string is unescaped into a scratch buffer that doubles as it grows. While it
        // reallocates, the old and the new buffer coexist (under 3x the string); once done, the buffer
        // (up to 2x) sits beside the `String` copied out of it (1x). `held` sees only that `String`,
        // not the transient buffer, so the scratch is replayed here with a real `Vec<u8>` (the std
        // growth policy serde_json gets): escapes are pushed, plain runs appended, and every
        // reallocation counts its old and new buffer. The worst case is a string just past a power of
        // two with rare escapes: about 98.5 % of the charge (measured with a counting allocator: 3.15
        // MB against 3.20 MB). Do not trim the factor. Twice the text, the charge before, fell short:
        // about 2.66 MB peak against 2.04 MB for a 1 MB string of short runs between escapes.
        let unit = format!("\\n{}", "a".repeat(63));
        let units = (1 << 20) / 64 + 1;
        let text = format!("\"{}\"", unit.repeat(units));
        let parsed: Value = serde_json::from_str(&text).expect("parses");
        let longest = parsed.as_str().map_or(0, str::len);
        assert_eq!((longest, held(&parsed)), (units * 64, units * 64));

        let (mut scratch, mut peak) = (Vec::<u8>::new(), 0);
        let plain = [b'a'; 63];
        for _ in 0..units {
            for run in [&b"\n"[..], &plain[..]] {
                let before = scratch.capacity();
                scratch.extend_from_slice(run);
                if scratch.capacity() != before {
                    peak = peak.max(before + scratch.capacity());
                }
            }
        }
        let peak = peak.max(scratch.capacity() + longest);

        let cost = json_cost(text.as_bytes());
        assert_eq!(cost, 3 * text.len() + VALUE_COST);
        assert!(peak <= cost, "{peak} > {cost}");
        assert!(
            peak * 100 > cost * 95,
            "{peak} is not the worst case of {cost}"
        );
    }

    #[test]
    fn violations_parse_and_check_every_field() {
        let ok = violations_from_json(
            json!([{ "row": 1, "message": "too low", "field": "qty" }, { "row": 0, "message": "x" }]),
            2,
        );
        assert_eq!(
            ok,
            Ok(vec![
                Violation {
                    row: 1,
                    field: Some("qty".into()),
                    message: "too low".into()
                },
                Violation {
                    row: 0,
                    field: None,
                    message: "x".into()
                },
            ])
        );
        let cases = [
            (json!({}), "array"),
            (json!([1]), "object"),
            (json!([{ "row": 2, "message": "m" }]), "row"),
            (json!([{ "row": -1, "message": "m" }]), "row"),
            (json!([{ "row": 0, "message": " " }]), "message"),
            (json!([{ "row": 0, "message": "m", "field": 3 }]), "field"),
            (
                json!([{ "row": 0, "message": "m", "extra": 1 }]),
                "unknown key",
            ),
        ];
        for (value, expected) in cases {
            let msg = contract_message(violations_from_json(value, 2));
            assert!(msg.contains(expected), "{msg}");
        }
    }

    #[test]
    fn write_sets_parse_every_op() {
        let ws = write_set_from_json(json!({
            "ops": [
                { "op": "create", "model": "sales:order", "values": { "note": "a" } },
                { "op": "update", "model": "sales:order", "id": 4, "values": {} },
                { "op": "delete", "model": "sales:order", "id": 5 },
            ],
            "messages": ["done"],
        }));
        let mut note = Map::new();
        note.insert("note".into(), json!("a"));
        assert_eq!(
            ws,
            Ok(WriteSet {
                ops: vec![
                    WriteOp::Create {
                        model: "sales:order".into(),
                        values: note
                    },
                    WriteOp::Update {
                        model: "sales:order".into(),
                        id: 4,
                        values: Map::new()
                    },
                    WriteOp::Delete {
                        model: "sales:order".into(),
                        id: 5
                    },
                ],
                messages: vec!["done".into()],
            })
        );
        assert_eq!(
            write_set_from_json(json!({ "ops": [] })),
            Ok(WriteSet::default())
        );
    }

    #[test]
    fn write_sets_refuse_malformed_shapes() {
        let op = |o: Value| json!({ "ops": [o] });
        let cases = [
            (json!([]), "must be an object"),
            (json!({}), "ops"),
            (json!({ "ops": [], "messages": "x" }), "messages"),
            (json!({ "ops": [], "messages": [1] }), "messages"),
            (json!({ "ops": [], "other": 1 }), "unknown key"),
            (
                op(json!({ "op": "create", "model": "order", "values": {} })),
                "model id",
            ),
            (
                op(json!({ "op": "upsert", "model": "a:b" })),
                "create, update or delete",
            ),
            (
                op(json!({ "op": "create", "model": "a:b", "values": [] })),
                "values",
            ),
            (
                op(json!({ "op": "update", "model": "a:b", "id": 0, "values": {} })),
                "positive",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": "1" })),
                "positive",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": 1, "x": 1 })),
                "unknown key",
            ),
            (op(json!({ "model": "a:b" })), "`op`"),
        ];
        for (value, expected) in cases {
            let msg = contract_message(write_set_from_json(value));
            assert!(msg.contains(expected), "{msg}");
        }
    }
}
