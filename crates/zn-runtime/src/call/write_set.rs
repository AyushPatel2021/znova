//! Checks an action's write set given as JSON, including the temporary labels that let one write set
//! create related records (an order with its lines, docs/decisions.md section 2.2).
//!
//! A `create` op may carry `tmp: "<label>"`. A later op of the same set writes `{ "tmp": "<label>" }`
//! wherever an id is expected: an update or delete target (checked here, with the op's model), a `ref`
//! value or a `ref_many` entry (checked by the host through [`Labels::id`], since only the host knows
//! which fields are references: in a `json` field the same object is plain JSON). Labels resolve in op
//! order inside the one transaction; an unknown, repeated or forward label is `logic.contract`. A label
//! whose record an earlier op deleted still resolves here; the write that then finds no record fails
//! when the host applies it, like any write to a deleted id.

use std::collections::HashMap;

use serde_json::{Map, Value};

use super::json::{no_extra, object, text};
use super::{IdRef, Open, WriteOp, WriteSet};
use crate::error::{LogicCode, LogicError};

/// The largest integer a JavaScript number holds exactly (2^53 - 1); larger ids cross as decimal text.
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// Most extra addresses one `send_mail` op adds, `to`, `cc` and `bcc` together (docs/decisions.md
/// section 4 "Mail definitions"; an operator setting once the server applies the op).
pub const MAX_MAIL_EXTRA: usize = 50;
/// Longest idempotency key of a `send_mail` op, in characters.
pub const MAX_MAIL_KEY: usize = 200;
/// Longest address, in bytes (the RFC 5321 path limit less its angle brackets).
pub const MAX_ADDRESS: usize = 254;

/// Checks an action result given as JSON.
///
/// # Errors
/// `logic.contract` unless the value has the [`Expect::WriteSet`](super::Expect::WriteSet) shape, every
/// `tmp` label is declared once, every update or delete target names a stored id or the label of
/// an earlier `create` of the same model, and an `open` has its shape ([`Open`]); `logic.open_unresolved`
/// for an `open` whose id is malformed or whose filter is not filter JSON.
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
    let open = root.remove("open").map(open).transpose()?;
    no_extra(&root, "an action result")?;
    let ops = ops
        .into_iter()
        .enumerate()
        .map(|(i, op)| write_op(op, i))
        .collect::<Result<Vec<_>, _>>()?;
    let set = WriteSet {
        ops,
        messages,
        open,
    };
    let labels = declared(&set.ops)?;
    for (i, op) in set.ops.iter().enumerate() {
        if let WriteOp::Update { model, id, .. } | WriteOp::Delete { model, id } = op
            && let IdRef::Tmp(label) = id
        {
            labels.resolve(i, label, model, &format!("op {i}: `id`"))?;
        }
        // The definition's model is the host's to know: here only that an earlier create made it.
        if let WriteOp::SendMail {
            record: IdRef::Tmp(label),
            ..
        } = op
        {
            let model = labels.by_label.get(label).map_or("", |(_, m)| m.as_str());
            labels.resolve(i, label, model, &format!("op {i}: `record`"))?;
        }
    }
    Ok(set)
}

/// A Unicode format character (category Cf): invisible, and able to reorder or hide the text around
/// it (U+202E, U+200B, a byte-order mark), so addresses and keys refuse it, and so does the CLI in
/// the texts it writes into an audit record. The ranges are those of Unicode 16; the TypeScript side
/// checks `\p{Cf}`.
#[must_use]
pub fn is_format(c: char) -> bool {
    matches!(u32::from(c),
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
        | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

/// An idempotency key is visible characters only: no control character, line break, white space or
/// format character (it lands in logs and headers).
fn is_key(k: &str) -> bool {
    !k.is_empty()
        && k.chars().count() <= MAX_MAIL_KEY
        && k.chars()
            .all(|c| !c.is_control() && !c.is_whitespace() && !is_format(c))
}

/// A plausible mail address: one `@` with a local part and a dotted domain, no space, control
/// character, angle bracket or quote, at most [`MAX_ADDRESS`] bytes. Delivery is the real test; this
/// keeps header injection and obvious mistakes out of the op.
#[must_use]
pub fn is_address(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    let plain = |part: &str| {
        !part.is_empty()
            && part.chars().all(|c| {
                !c.is_control()
                    && !c.is_whitespace()
                    && !is_format(c)
                    && !"<>\"@,;:()[]\\".contains(c)
            })
    };
    s.len() <= MAX_ADDRESS
        && plain(local)
        && plain(domain)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains("..")
}

/// A `send_mail` op, its `op` key already taken.
fn send_mail(mut obj: Map<String, Value>, at: &str) -> Result<WriteOp, LogicError> {
    let mail = text(obj.remove("mail"), &format!("{at}: `mail`"))?;
    if !mail.contains(':') {
        return Err(LogicError::contract(format!(
            "{at}: `mail` must be a mail id `<module>:<name>`"
        )));
    }
    let record = match obj.remove("record") {
        Some(v) => id_ref(&v, &format!("{at}: `record`"))?,
        None => return Err(LogicError::contract(format!("{at}: `record` is missing"))),
    };
    let mut list = |key: &str| -> Result<Vec<String>, LogicError> {
        match obj.remove(key) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .into_iter()
                .map(|v| match v {
                    Value::String(s) if is_address(&s) => Ok(s),
                    _ => Err(LogicError::contract(format!(
                        "{at}: `{key}` holds an entry that is not a mail address"
                    ))),
                })
                .collect(),
            Some(_) => Err(LogicError::contract(format!(
                "{at}: `{key}` must be a list of addresses"
            ))),
        }
    };
    let (to, cc, bcc) = (list("to")?, list("cc")?, list("bcc")?);
    let extra = to.len() + cc.len() + bcc.len();
    if extra > MAX_MAIL_EXTRA {
        return Err(LogicError::contract(format!(
            "{at}: {extra} extra addresses, over the {MAX_MAIL_EXTRA} one send may add"
        )));
    }
    let key = obj
        .remove("key")
        .map(|k| text(Some(k), &format!("{at}: `key`")))
        .transpose()?;
    if let Some(k) = &key
        && !is_key(k)
    {
        return Err(LogicError::contract(format!(
            "{at}: `key` must be 1 to {MAX_MAIL_KEY} visible characters, with no space or control character"
        )));
    }
    let at_ms = match obj.remove("at") {
        None => None,
        Some(Value::Number(n)) => Some(
            n.as_i64()
                .filter(|ms| (0..=MAX_SAFE_INTEGER).contains(ms))
                .ok_or_else(|| {
                    LogicError::contract(format!(
                        "{at}: `at` must be epoch milliseconds, a non-negative safe integer"
                    ))
                })?,
        ),
        Some(_) => {
            return Err(LogicError::contract(format!(
                "{at}: `at` must be epoch milliseconds, a non-negative safe integer"
            )));
        }
    };
    no_extra(&obj, at)?;
    Ok(WriteOp::SendMail {
        mail,
        record,
        to,
        cc,
        bcc,
        key,
        at: at_ms,
    })
}

/// The `tmp` labels a write set declares, for resolving ids in op order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Labels {
    /// Label to the index and model of the `create` op declaring it.
    by_label: HashMap<String, (usize, String)>,
}

impl WriteSet {
    /// The labels the set's `create` ops declare. A set from [`write_set_from_json`] declares each
    /// label once; in a set built by hand the first declaration counts.
    #[must_use]
    pub fn labels(&self) -> Labels {
        index(&self.ops).0
    }
}

impl Labels {
    /// The id `value` stands for in op `op`, where the host expects a record of `target`: a `ref`
    /// value or one `ref_many` entry. A stored id is a positive safe integer or its decimal text (any
    /// positive `int8`); `{ "tmp": "<label>" }` names the record an earlier `create` of `target` in the
    /// same set made.
    ///
    /// # Errors
    /// `logic.contract` for any other value, a label no op declares, a label declared by this op or a
    /// later one, and a label whose `create` is of another model.
    pub fn id(&self, op: usize, value: &Value, target: &str) -> Result<IdRef, LogicError> {
        let at = format!("op {op}");
        match id_ref(value, &at)? {
            IdRef::Tmp(label) => {
                self.resolve(op, &label, target, &at)?;
                Ok(IdRef::Tmp(label))
            }
            id @ IdRef::Id(_) => Ok(id),
        }
    }

    /// The index of the `create` op declaring `label`, checked against op `op` and its model.
    ///
    /// # Errors
    /// `logic.contract` as for [`Labels::id`].
    pub fn resolve(
        &self,
        op: usize,
        label: &str,
        target: &str,
        at: &str,
    ) -> Result<usize, LogicError> {
        let Some((declared, model)) = self.by_label.get(label) else {
            return Err(LogicError::contract(format!(
                "{at}: tmp label {label:?} is declared by no create op of this write set"
            )));
        };
        if *declared >= op {
            return Err(LogicError::contract(format!(
                "{at}: tmp label {label:?} is declared by op {declared}; labels resolve in op order, so \
                 only a later op may use it"
            )));
        }
        if model != target {
            return Err(LogicError::contract(format!(
                "{at}: tmp label {label:?} is a {model} record, a {target} is expected"
            )));
        }
        Ok(*declared)
    }
}

/// Every label once, or `logic.contract` naming the op that repeats one.
fn declared(ops: &[WriteOp]) -> Result<Labels, LogicError> {
    match index(ops) {
        (labels, None) => Ok(labels),
        (_, Some((first, again, label))) => Err(LogicError::contract(format!(
            "op {again}: tmp label {label:?} is already declared by op {first}"
        ))),
    }
}

/// The labels by their first declaration, and the first repeat: `(first op, repeating op, label)`.
fn index(ops: &[WriteOp]) -> (Labels, Option<(usize, usize, String)>) {
    let mut by_label: HashMap<String, (usize, String)> = HashMap::new();
    let mut repeat = None;
    for (i, op) in ops.iter().enumerate() {
        if let WriteOp::Create {
            model,
            tmp: Some(label),
            ..
        } = op
        {
            match by_label.get(label) {
                Some(&(first, _)) => {
                    repeat.get_or_insert((first, i, label.clone()));
                }
                None => {
                    by_label.insert(label.clone(), (i, model.clone()));
                }
            }
        }
    }
    (Labels { by_label }, repeat)
}

/// A stored id or a `{ "tmp": "<label>" }` reference, unchecked against the labels.
fn id_ref(value: &Value, at: &str) -> Result<IdRef, LogicError> {
    let wrong = || {
        LogicError::contract(format!(
            "{at}: an id must be a positive safe integer, its decimal text, or {{ \"tmp\": \"<label>\" }}"
        ))
    };
    match value {
        Value::Number(n) => n
            .as_i64()
            .filter(|&id| (1..=MAX_SAFE_INTEGER).contains(&id))
            .map(IdRef::Id)
            .ok_or_else(wrong),
        Value::String(s) => {
            let digits = s.bytes().all(|b| b.is_ascii_digit());
            (digits && !s.starts_with('0'))
                .then(|| s.parse::<i64>().ok())
                .flatten()
                .map(IdRef::Id)
                .ok_or_else(wrong)
        }
        Value::Object(map) => match (map.len(), map.get("tmp")) {
            (1, Some(Value::String(label))) if !label.trim().is_empty() => {
                Ok(IdRef::Tmp(label.clone()))
            }
            _ => Err(wrong()),
        },
        _ => Err(wrong()),
    }
}

fn write_op(value: Value, i: usize) -> Result<WriteOp, LogicError> {
    let at = format!("op {i}");
    let mut obj = object(value, &at)?;
    let kind = text(obj.remove("op"), &format!("{at}: `op`"))?;
    if kind == "send_mail" {
        return send_mail(obj, &at);
    }
    let model = text(obj.remove("model"), &format!("{at}: `model`"))?;
    if !model.contains(':') {
        return Err(LogicError::contract(format!(
            "{at}: `model` must be a model id `<module>:<entity>`"
        )));
    }
    let id = |obj: &mut Map<String, Value>| match obj.remove("id") {
        Some(v) => id_ref(&v, &format!("{at}: `id`")),
        None => Err(LogicError::contract(format!("{at}: `id` is missing"))),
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
            tmp: obj
                .remove("tmp")
                .map(|t| text(Some(t), &format!("{at}: `tmp`")))
                .transpose()?,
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
                "{at}: `op` must be create, update, delete or send_mail"
            )));
        }
    };
    no_extra(&obj, &at)?;
    Ok(op)
}

// ── the screen an action's answer opens (docs/decisions.md 2.2, 4.5) | #919 ──

/// A write set's `open`: an object of `model`, `view` and `target` strings, `id` an id or `{ "tmp":
/// "<label>" }`, `filter` filter JSON (a group object or a `[path, op, value]` condition), each left
/// out at will and nothing else (`logic.contract` otherwise). A malformed id or a filter that is not
/// filter JSON names no screen: `logic.open_unresolved` (docs/decisions.md 2.2). The host judges what
/// the rest names (`ZN-L630`-`ZN-L632`).
fn open(value: Value) -> Result<Open, LogicError> {
    let at = "`open`";
    let mut obj = object(value, at)?;
    let mut name = |key: &str| {
        obj.remove(key)
            .map(|v| text(Some(v), &format!("{at}: `{key}`")))
            .transpose()
    };
    let (model, view, target) = (name("model")?, name("view")?, name("target")?);
    let id = obj
        .remove("id")
        .map(|v| id_ref(&v, &format!("{at}: `id`")))
        .transpose()
        .map_err(|e| LogicError::new(LogicCode::OpenUnresolved, e.message))?;
    let filter = match obj.remove("filter") {
        None => None,
        Some(f @ (Value::Object(_) | Value::Array(_))) => Some(f),
        Some(_) => {
            return Err(LogicError::new(
                LogicCode::OpenUnresolved,
                format!(
                    "{at}: `filter` must be filter JSON, a group object or a [path, op, value] \
                     condition"
                ),
            ));
        }
    };
    no_extra(&obj, at)?;
    Ok(Open {
        model,
        id,
        filter,
        view,
        target,
    })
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
    fn write_sets_parse_every_op() {
        let ws = write_set_from_json(json!({
            "ops": [
                { "op": "create", "model": "sales:order", "values": { "note": "a" } },
                { "op": "update", "model": "sales:order", "id": 4, "values": {} },
                { "op": "delete", "model": "sales:order", "id": "9007199254740993" },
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
                        tmp: None,
                        values: note
                    },
                    WriteOp::Update {
                        model: "sales:order".into(),
                        id: IdRef::Id(4),
                        values: Map::new()
                    },
                    WriteOp::Delete {
                        model: "sales:order".into(),
                        id: IdRef::Id(9_007_199_254_740_993)
                    },
                ],
                messages: vec!["done".into()],
                open: None,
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
                "create, update, delete or send_mail",
            ),
            (
                op(json!({ "op": "create", "model": "a:b", "values": [] })),
                "values",
            ),
            (
                op(json!({ "op": "update", "model": "a:b", "id": 0, "values": {} })),
                "positive",
            ),
            (op(json!({ "op": "delete", "model": "a:b" })), "missing"),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": 9_007_199_254_740_992_i64 })),
                "safe integer",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": 1.5 })),
                "safe integer",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": "01" })),
                "decimal text",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": "-1" })),
                "decimal text",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": "" })),
                "decimal text",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": "9223372036854775808" })),
                "decimal text",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": true })),
                "positive",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": 1, "x": 1 })),
                "unknown key",
            ),
            (
                op(json!({ "op": "update", "model": "a:b", "id": 1, "tmp": "x", "values": {} })),
                "unknown key",
            ),
            (op(json!({ "model": "a:b" })), "`op`"),
        ];
        for (value, expected) in cases {
            let msg = contract_message(write_set_from_json(value));
            assert!(msg.contains(expected), "{msg}");
        }
    }

    fn create(model: &str, tmp: &str) -> Value {
        json!({ "op": "create", "model": model, "tmp": tmp, "values": {} })
    }

    #[test]
    fn tmp_labels_name_records_earlier_ops_create() {
        let ws = write_set_from_json(json!({ "ops": [
            create("sales:order", "o"),
            { "op": "create", "model": "sales:order_line", "tmp": "l",
              "values": { "order": { "tmp": "o" } } },
            { "op": "update", "model": "sales:order_line", "id": { "tmp": "l" }, "values": {} },
            { "op": "delete", "model": "sales:order", "id": { "tmp": "o" } },
        ]}))
        .expect("valid write set");
        assert!(
            matches!(&ws.ops[0], WriteOp::Create { tmp: Some(t), .. } if t == "o"),
            "{:?}",
            ws.ops[0]
        );
        assert!(
            matches!(&ws.ops[2], WriteOp::Update { id: IdRef::Tmp(t), .. } if t == "l"),
            "{:?}",
            ws.ops[2]
        );
        let labels = ws.labels();
        assert_eq!(labels.resolve(3, "o", "sales:order", "x"), Ok(0));
        // A `ref` value: the host knows the field refers to sales:order.
        let order = json!({ "tmp": "o" });
        assert_eq!(
            labels.id(1, &order, "sales:order"),
            Ok(IdRef::Tmp("o".into()))
        );
        assert_eq!(labels.id(1, &json!(7), "sales:order"), Ok(IdRef::Id(7)));
        assert_eq!(labels.id(0, &json!("7"), "sales:order"), Ok(IdRef::Id(7)));
        let refused = [
            (labels.id(0, &order, "sales:order"), "declared by op 0"),
            (
                labels.id(2, &json!({ "tmp": "z" }), "sales:order"),
                "no create",
            ),
            (
                labels.id(2, &json!({ "tmp": "l" }), "sales:order"),
                "sales:order_line record",
            ),
            (
                labels.id(2, &json!({ "tmp": "o", "x": 1 }), "sales:order"),
                "tmp",
            ),
            (labels.id(2, &json!({ "tmp": " " }), "sales:order"), "tmp"),
            (labels.id(2, &json!([1]), "sales:order"), "positive"),
        ];
        for (result, expected) in refused {
            let msg = contract_message(result);
            assert!(msg.contains(expected), "{msg}");
        }
    }

    #[test]
    fn tmp_labels_refuse_unknown_repeated_forward_and_foreign_labels() {
        let target = |id: Value| json!({ "op": "delete", "model": "sales:order", "id": id });
        let cases = [
            (
                vec![create("sales:order", "o"), create("sales:order", "o")],
                "already declared by op 0",
            ),
            (
                vec![target(json!({ "tmp": "o" })), create("sales:order", "o")],
                "declared by op 1",
            ),
            (vec![target(json!({ "tmp": "o" }))], "no create"),
            (
                vec![
                    create("sales:order_line", "o"),
                    target(json!({ "tmp": "o" })),
                ],
                "sales:order_line record",
            ),
            (
                vec![json!({ "op": "create", "model": "a:b", "tmp": "", "values": {} })],
                "`tmp`",
            ),
            (
                vec![json!({ "op": "create", "model": "a:b", "tmp": 1, "values": {} })],
                "`tmp`",
            ),
        ];
        for (ops, expected) in cases {
            let msg = contract_message(write_set_from_json(json!({ "ops": ops })));
            assert!(msg.contains(expected), "{msg}");
        }
    }

    #[test]
    fn labels_of_a_hand_built_set_keep_the_first_declaration() {
        let create = |tmp: Option<&str>| WriteOp::Create {
            model: "a:b".into(),
            tmp: tmp.map(Into::into),
            values: Map::new(),
        };
        let ws = WriteSet {
            ops: vec![create(None), create(Some("x")), create(Some("x"))],
            messages: Vec::new(),
            open: None,
        };
        assert_eq!(ws.labels().resolve(3, "x", "a:b", "op 3"), Ok(1));
        assert_eq!(Labels::default(), WriteSet::default().labels());
    }

    // ── send_mail (docs/decisions.md section 4 "Mail definitions") ──

    fn send(extra: &[(&str, Value)]) -> Value {
        let mut op = json!({ "op": "send_mail", "mail": "sales:quote_sent", "record": 4 });
        for (key, value) in extra {
            op[*key] = value.clone();
        }
        json!({ "ops": [op] })
    }

    fn addresses(n: usize) -> Value {
        json!(
            (0..n)
                .map(|i| format!("a{i}@example.com"))
                .collect::<Vec<_>>()
        )
    }

    #[test]
    fn send_mail_parses_with_and_without_options() {
        let ws = write_set_from_json(send(&[])).expect("valid op");
        assert_eq!(
            ws.ops,
            [WriteOp::SendMail {
                mail: "sales:quote_sent".into(),
                record: IdRef::Id(4),
                to: Vec::new(),
                cc: Vec::new(),
                bcc: Vec::new(),
                key: None,
                at: None,
            }]
        );
        let ws = write_set_from_json(send(&[
            ("record", json!("9007199254740993")),
            ("to", json!(["buyer@example.com"])),
            ("cc", json!(["desk@example.org"])),
            ("bcc", json!(["archive@mail.example.net"])),
            ("key", json!("quote:4:v1")),
            ("at", json!(1_795_399_200_000_i64)),
        ]))
        .expect("valid op");
        assert_eq!(
            ws.ops,
            [WriteOp::SendMail {
                mail: "sales:quote_sent".into(),
                record: IdRef::Id(9_007_199_254_740_993),
                to: vec!["buyer@example.com".into()],
                cc: vec!["desk@example.org".into()],
                bcc: vec!["archive@mail.example.net".into()],
                key: Some("quote:4:v1".into()),
                at: Some(1_795_399_200_000),
            }]
        );
    }

    #[test]
    fn send_mail_names_a_record_an_earlier_create_made() {
        let ws = write_set_from_json(json!({ "ops": [
            create("sales:order", "o"),
            { "op": "send_mail", "mail": "sales:quote_sent", "record": { "tmp": "o" } },
        ]}))
        .expect("valid write set");
        assert!(
            matches!(&ws.ops[1], WriteOp::SendMail { record: IdRef::Tmp(t), .. } if t == "o"),
            "{:?}",
            ws.ops[1]
        );
        let mail =
            json!({ "op": "send_mail", "mail": "sales:quote_sent", "record": { "tmp": "o" } });
        let cases = [
            (vec![mail.clone()], "no create"),
            (vec![mail, create("sales:order", "o")], "declared by op 1"),
        ];
        for (ops, expected) in cases {
            let msg = contract_message(write_set_from_json(json!({ "ops": ops })));
            assert!(msg.contains(expected), "{msg}");
        }
    }

    #[test]
    fn send_mail_takes_extra_addresses_up_to_the_limit_and_not_one_more() {
        let half = MAX_MAIL_EXTRA / 2;
        let at_limit = send(&[
            ("to", addresses(half)),
            ("bcc", addresses(MAX_MAIL_EXTRA - half)),
        ]);
        assert!(write_set_from_json(at_limit).is_ok());
        let over = send(&[
            ("to", addresses(half)),
            ("cc", addresses(MAX_MAIL_EXTRA - half)),
            ("bcc", addresses(1)),
        ]);
        let msg = contract_message(write_set_from_json(over));
        assert!(msg.contains("51 extra addresses, over the 50"), "{msg}");
    }

    #[test]
    fn send_mail_takes_a_key_up_to_the_limit_and_not_one_more() {
        let key = "\u{e9}".repeat(MAX_MAIL_KEY);
        assert!(
            write_set_from_json(send(&[("key", json!(key))])).is_ok(),
            "counted in characters"
        );
        for bad in [
            json!("k".repeat(MAX_MAIL_KEY + 1)),
            json!(" "),
            json!(""),
            json!(7),
            json!("a b"),
            json!("a\nb"),
            json!("a\r"),
            json!("a\u{0}b"),
            json!("a\u{200b}b"),
            json!("a\u{202e}b"),
        ] {
            let msg = contract_message(write_set_from_json(send(&[("key", bad)])));
            assert!(msg.contains("`key`"), "{msg}");
        }
    }

    #[test]
    fn send_mail_refuses_malformed_ops() {
        let cases = [
            (send(&[("mail", json!("quote_sent"))]), "mail id"),
            (send(&[("mail", json!(3))]), "`mail`"),
            (
                json!({ "ops": [{ "op": "send_mail", "mail": "a:b" }] }),
                "`record` is missing",
            ),
            (send(&[("record", json!(0))]), "positive"),
            (send(&[("to", json!("a@example.com"))]), "list of addresses"),
            (
                send(&[("cc", json!(["not an address"]))]),
                "not a mail address",
            ),
            (send(&[("bcc", json!([1]))]), "not a mail address"),
            (send(&[("at", json!(-1))]), "epoch milliseconds"),
            (send(&[("at", json!(1.5))]), "epoch milliseconds"),
            (
                send(&[("at", json!(9_007_199_254_740_992_i64))]),
                "epoch milliseconds",
            ),
            (send(&[("at", json!("2026-12-13"))]), "epoch milliseconds"),
            (send(&[("model", json!("sales:order"))]), "unknown key"),
            (send(&[("subject", json!("Hi"))]), "unknown key"),
        ];
        for (value, expected) in cases {
            let msg = contract_message(write_set_from_json(value));
            assert!(msg.contains(expected), "{msg}");
        }
    }

    #[test]
    fn addresses_are_plausible_and_cannot_inject_headers() {
        let longest = format!(
            "{}@example.com",
            "a".repeat(MAX_ADDRESS - "@example.com".len())
        );
        for good in [
            "a@example.com",
            "first.last+tag@mail.example.org",
            longest.as_str(),
        ] {
            assert!(is_address(good), "{good}");
        }
        let too_long = format!("a{longest}");
        for bad in [
            "",
            "a",
            "@example.com",
            "a@",
            "a@localhost",
            "a@.example.com",
            "a@example.com.",
            "a@example..com",
            "a@b@example.com",
            "a b@example.com",
            "a@example.com\r\nBcc: x@example.com",
            "a@example.com\n",
            "<a@example.com>",
            "\"a\"@example.com",
            "a,b@example.com",
            "a;b@example.com",
            "a\\b@example.com",
            "a\u{feff}@example.com",
            "a\u{0}@example.com",
            "a\u{a0}b@example.com",
            "a\u{200b}b@example.com",
            "a\u{202e}b@example.com",
            "a@exam\u{ad}ple.com",
            "a\u{2028}b@example.com",
            too_long.as_str(),
        ] {
            assert!(!is_address(bad), "{bad:?}");
        }
    }

    // ── open (#919) ──

    #[test]
    fn an_open_is_read_with_its_shape_only() {
        let ws = write_set_from_json(json!({
            "ops": [{ "op": "create", "model": "a:b", "tmp": "x", "values": {} }],
            "open": { "model": "a:b", "id": { "tmp": "x" }, "view": "a:b_form", "target": "pane" },
        }));
        assert_eq!(
            ws.map(|w| w.open),
            Ok(Some(Open {
                model: Some("a:b".into()),
                id: Some(IdRef::Tmp("x".into())),
                filter: None,
                view: Some("a:b_form".into()),
                target: Some("pane".into()),
            }))
        );
        // The host's to judge: an id with a filter, an undeclared label, a model or view unknown.
        let both = write_set_from_json(json!({
            "ops": [],
            "open": { "id": "9007199254740993", "filter": ["state", "=", "draft"], "model": "nope" },
        }));
        assert_eq!(
            both.map(|w| w.open),
            Ok(Some(Open {
                model: Some("nope".into()),
                id: Some(IdRef::Id(9_007_199_254_740_993)),
                filter: Some(json!(["state", "=", "draft"])),
                view: None,
                target: None,
            }))
        );
        let grouped =
            write_set_from_json(json!({ "ops": [], "open": { "filter": { "and": [] } } }));
        assert_eq!(
            grouped.map(|w| w.open.and_then(|o| o.filter)),
            Ok(Some(json!({ "and": [] })))
        );
        let nothing = write_set_from_json(json!({ "ops": [], "open": {} }));
        assert_eq!(
            nothing.map(|w| w.open.map(|o| (o.model, o.id, o.filter, o.view, o.target))),
            Ok(Some((None, None, None, None, None)))
        );
        assert_eq!(
            write_set_from_json(json!({ "ops": [] })).map(|w| w.open),
            Ok(None)
        );
    }

    /// A shape breach is `logic.contract`; a malformed id or a filter that is not filter JSON names no
    /// screen, `logic.open_unresolved`.
    #[test]
    fn an_open_of_another_shape_is_refused_with_its_code() {
        for (open, expected) in [
            (json!("a:b"), "`open` must be an object"),
            (
                json!({ "screen": "x" }),
                "`open` has an unknown key \"screen\"",
            ),
            (
                json!({ "model": 4 }),
                "`open`: `model` must be a non-blank string",
            ),
            (
                json!({ "view": "" }),
                "`open`: `view` must be a non-blank string",
            ),
            (
                json!({ "target": null }),
                "`open`: `target` must be a non-blank string",
            ),
            (
                json!({ "id": 0 }),
                "`open`: `id`: an id must be a positive safe integer",
            ),
            (
                json!({ "id": 9_007_199_254_740_992_i64 }),
                "`open`: `id`: an id must be",
            ),
            (json!({ "id": { "tmp": 3 } }), "`open`: `id`: an id must be"),
            (
                json!({ "filter": "state = draft" }),
                "`open`: `filter` must be filter JSON",
            ),
            (
                json!({ "filter": null }),
                "`open`: `filter` must be filter JSON",
            ),
        ] {
            let read = write_set_from_json(json!({ "ops": [], "open": open.clone() }));
            let unresolved = open.get("id").is_some() || open.get("filter").is_some();
            let msg = if unresolved {
                match read {
                    Err(e) if e.code == LogicCode::OpenUnresolved => e.message,
                    other => panic!("expected logic.open_unresolved, got {other:?}"),
                }
            } else {
                contract_message(read)
            };
            assert!(msg.contains(expected), "{msg}");
        }
    }
}
