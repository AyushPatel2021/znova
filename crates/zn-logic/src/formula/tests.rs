//! The Rust consumer of the shared formula vectors (`spec/vectors/formula.json`, contracts-next 1.6):
//! every `ops` case and every `formulas` case through [`eval`] / [`eval_into`], to the last digit.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;

use serde_json::{Value as Json, json};
use zn_engine::manifest::Formula;

use super::*;

const VECTORS: &str = include_str!("../../../../spec/vectors/formula.json");

fn vectors() -> Json {
    serde_json::from_str(VECTORS).unwrap()
}

fn dec(v: &Json) -> Option<Dec> {
    v.as_str()
        .map(|s| s.parse().unwrap_or_else(|e| panic!("{s}: {e}")))
}

/// A record of a vector case: own values, ref paths, relations.
#[derive(Debug, Default)]
struct Rec {
    values: HashMap<String, Option<Dec>>,
    rows: HashMap<String, Vec<Rec>>,
}

impl Rec {
    /// `{row, related?, children?}` of a formula case (or of one related record).
    fn from_case(case: &Json) -> Self {
        let mut rec = Rec::default();
        for part in ["row", "related"] {
            if let Some(map) = case.get(part).and_then(Json::as_object) {
                for (k, v) in map {
                    rec.values.insert(k.clone(), dec(v));
                }
            }
        }
        if let Some(map) = case.get("children").and_then(Json::as_object) {
            for (k, list) in map {
                let rows = list
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(Rec::from_case)
                    .collect();
                rec.rows.insert(k.clone(), rows);
            }
        }
        rec
    }
}

impl RowSource for Rec {
    fn value(&self, path: &str) -> Option<Dec> {
        self.values.get(path).cloned().flatten()
    }

    fn rows(&self, path: &str) -> &[Self] {
        self.rows.get(path).map_or(&[], Vec::as_slice)
    }
}

fn text(v: Result<Option<Dec>, Fault>) -> Json {
    match v {
        Ok(Some(d)) => json!(d.to_string()),
        Ok(None) => Json::Null,
        Err(Fault::Overflow(Overflow::Precision { .. })) => json!("overflow"),
        Err(e) => json!(format!("error: {e}")),
    }
}

/// One `ops` case as a formula over a record: arguments are the fields `a0`, `a1`; a `sum`'s are the
/// rows of the relation `rows`, each with the field `v`.
fn op_case(case: &Json) -> (Formula, Rec) {
    let op = case["op"].as_str().unwrap();
    let args = case["args"].as_array().unwrap();
    let mut rec = Rec::default();
    let formula = if op == "sum" {
        let rows = args
            .iter()
            .map(|a| Rec {
                values: HashMap::from([("v".to_owned(), dec(a))]),
                rows: HashMap::new(),
            })
            .collect();
        rec.rows.insert("rows".to_owned(), rows);
        json!({"op": "sum", "path": "rows", "of": {"field": "v"}})
    } else {
        let mut node = json!({"op": op, "args": []});
        for (i, a) in args.iter().enumerate() {
            let name = format!("a{i}");
            rec.values.insert(name.clone(), dec(a));
            node["args"]
                .as_array_mut()
                .unwrap()
                .push(json!({"field": name}));
        }
        if let Some(scale) = case.get("scale") {
            node["scale"] = scale.clone();
        }
        if let Some(mode) = case.get("mode").filter(|m| *m != "half_up") {
            node["mode"] = mode.clone();
        }
        node
    };
    (serde_json::from_value(formula).unwrap(), rec)
}

#[test]
fn every_op_vector_gives_the_same_digits() {
    let v = vectors();
    let ops = v["ops"].as_array().unwrap();
    assert!(ops.len() > 3000, "the vector file holds the ops");
    let mut wrong = Vec::new();
    for (i, case) in ops.iter().enumerate() {
        let (formula, rec) = op_case(case);
        let got = text(eval(&formula, &rec));
        if got != case["expect"] {
            wrong.push(format!("ops[{i}] {case}: got {got}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn every_formula_vector_gives_the_same_digits() {
    let v = vectors();
    let formulas = v["formulas"].as_array().unwrap();
    assert!(formulas.len() >= 300, "the vector file holds the formulas");
    let mut wrong = Vec::new();
    for (i, case) in formulas.iter().enumerate() {
        let formula: Formula = serde_json::from_value(case["formula"].clone()).unwrap();
        let field = &case["field"];
        let target = (field["kind"] == "decimal").then(|| {
            let n = |k: &str| u8::try_from(field[k].as_u64().unwrap()).unwrap();
            (n("precision"), n("scale"))
        });
        let got = text(eval_into(&formula, &Rec::from_case(case), target));
        if got != case["expect"] {
            wrong.push(format!("formulas[{i}] {case}: got {got}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

fn parse(v: Json) -> Formula {
    serde_json::from_value(v).unwrap()
}

#[test]
fn malformed_formulas_are_refused_with_the_check_code() {
    let rec = Rec::from_case(&json!({"row": {"a": "1", "b": "2"}}));
    let cases = [
        (json!({"op": "add", "args": [{"field": "a"}]}), ""),
        (json!({"op": "round", "args": [{"field": "a"}]}), ""),
        (
            json!({"op": "div", "args": [{"field": "a"}, {"field": "b"}]}),
            "",
        ),
        (
            json!({"op": "add", "args": [{"field": "a"}, {"field": "b"}], "scale": 2}),
            "/scale",
        ),
        (
            json!({"op": "mul", "args": [{"field": "a"}, {"value": "1e3"}]}),
            "/args/1/value",
        ),
        (
            json!({"op": "round", "args": [{"field": "a"}, {"field": "b"}], "scale": 1}),
            "",
        ),
    ];
    for (f, pointer) in cases {
        let err = eval(&parse(f.clone()), &rec).unwrap_err();
        assert_eq!(err.code(), "ZN-E230", "{f}");
        assert!(
            matches!(&err, Fault::Malformed { pointer: p, .. } if p == pointer),
            "{f}: {err:?}"
        );
        assert!(err.to_string().starts_with("ZN-E230: "), "{err}");
    }
}

#[test]
fn empty_operands_divisor_zero_and_empty_sums() {
    let rec = Rec::from_case(&json!({
        "row": {"a": "2.50", "zero": "0.00", "none": null},
        "children": {"lines": [{"row": {"v": null}}, {"row": {"v": "1.5"}}, {"row": {"v": "-0.25"}}],
                     "empty": []}
    }));
    let value = |f: Json| eval(&parse(f), &rec).unwrap().map(|d| d.to_string());
    assert_eq!(
        value(json!({"op": "add", "args": [{"field": "a"}, {"field": "none"}]})),
        None
    );
    assert_eq!(
        value(json!({"op": "add", "args": [{"field": "a"}, {"field": "missing"}]})),
        None
    );
    assert_eq!(
        value(json!({"op": "div", "args": [{"field": "a"}, {"field": "zero"}], "scale": 2})),
        None
    );
    assert_eq!(
        value(json!({"op": "sum", "path": "lines", "of": {"field": "v"}})).as_deref(),
        Some("1.25")
    );
    assert_eq!(
        value(json!({"op": "sum", "path": "empty", "of": {"field": "v"}})).as_deref(),
        Some("0")
    );
    assert_eq!(
        value(json!({"op": "mul", "args": [{"field": "a"}, {"value": "0.3"}], "scale": 1, "mode": "half_even"})).as_deref(),
        Some("0.8")
    );
}

#[test]
fn overflow_is_h409_and_money_keeps_any_value() {
    let rec = Rec::from_case(&json!({"row": {"a": "123.45"}}));
    let f = parse(json!({"field": "a"}));
    assert_eq!(
        eval_into(&f, &rec, Some((4, 2))),
        Err(Fault::Overflow(Overflow::Precision {
            precision: 4,
            scale: 2
        }))
    );
    assert_eq!(
        eval_into(&f, &rec, Some((5, 2)))
            .unwrap()
            .map(|d| d.to_string())
            .as_deref(),
        Some("123.45")
    );
    assert_eq!(
        eval_into(&f, &rec, Some((5, 1))),
        Err(Fault::Overflow(Overflow::Scale { scale: 1 }))
    );
    assert!(eval_into(&f, &rec, None).is_ok());
    let err = eval_into(&f, &rec, Some((4, 2))).unwrap_err();
    assert_eq!(err.code(), "ZN-H409");
    assert!(err.to_string().starts_with("ZN-H409"));
}

/// A same-row formula reads its inputs as the statement binds them (C1a), and a `Recompute` reads
/// them as stored: the two agree only while no write stores a decimal with more fraction digits
/// than its field keeps, so every write path refuses one (lead note 2026-12-02). Here the logic
/// path (`values::read`, what a compute or default returns), at every decimal input kind of the
/// vectors, at the field's scale and one digit above; the API path is `zn-server`'s
/// `records/values` test of the same refusal.
#[test]
fn a_decimal_with_more_digits_than_its_field_is_refused_before_any_formula_reads_it() {
    use zn_runtime::Column;

    use crate::values::read;

    let v = vectors();
    let mut kinds: Vec<(u8, u8)> = Vec::new();
    for case in v["formulas"].as_array().unwrap() {
        for kind in case["inputs"].as_object().unwrap().values() {
            if kind["kind"] == "decimal" {
                let n = |k: &str| u8::try_from(kind[k].as_u64().unwrap()).unwrap();
                if !kinds.contains(&(n("precision"), n("scale"))) {
                    kinds.push((n("precision"), n("scale")));
                }
            }
        }
    }
    assert!(kinds.len() >= 8, "{kinds:?}");
    for (precision, scale) in kinds {
        let kind = zn_engine::manifest::FieldKind::Decimal { precision, scale };
        let digits = |n: usize| {
            if n == 0 {
                "1".to_owned()
            } else {
                format!("1.{}", "5".repeat(n))
            }
        };
        let (at, above) = (digits(usize::from(scale)), digits(usize::from(scale) + 1));
        let column = Column::str_opt([Some(at.clone()), Some(above.clone())]);
        assert!(
            read(&kind, &column, 0).is_ok(),
            "{at} fits ({precision},{scale})"
        );
        assert!(
            read(&kind, &column, 1).is_err(),
            "{above} must be refused for ({precision},{scale})"
        );
    }
}

fn line(owner: Option<&str>, amount: Option<&str>) -> Rec {
    Rec::from_case(&json!({"row": {"order": owner, "amount": amount}}))
}

fn deltas(f: &Formula, old: Option<&Rec>, new: Option<&Rec>) -> Option<Vec<(i64, String)>> {
    delta(f, Relation::Children { inverse: "order" }, old, new)
        .unwrap()
        .map(|d| d.into_iter().map(|(o, v)| (o, v.to_string())).collect())
}

#[test]
fn a_child_write_changes_its_owners_sum_by_its_term() {
    let sum = parse(json!({"op": "sum", "path": "lines", "of": {"field": "amount"}}));
    let (a, b) = (line(Some("7"), Some("2.50")), line(Some("7"), Some("4.00")));
    let to_eight = line(Some("8"), Some("4.00"));
    let d = |o: i64, v: &str| (o, v.to_owned());
    assert_eq!(
        deltas(&sum, None, Some(&a)),
        Some(vec![d(7, "2.50")]),
        "create"
    );
    assert_eq!(
        deltas(&sum, Some(&a), None),
        Some(vec![d(7, "-2.50")]),
        "delete"
    );
    assert_eq!(
        deltas(&sum, Some(&a), Some(&b)),
        Some(vec![d(7, "1.50")]),
        "update"
    );
    assert_eq!(
        deltas(&sum, Some(&a), Some(&to_eight)),
        Some(vec![d(7, "-2.50"), d(8, "4.00")]),
        "moved"
    );
    assert_eq!(deltas(&sum, Some(&a), Some(&a)), Some(vec![]), "no change");
    let empty = line(Some("7"), None);
    assert_eq!(
        deltas(&sum, Some(&empty), Some(&a)),
        Some(vec![d(7, "2.50")]),
        "empty term"
    );
    let orphan = line(None, Some("9"));
    assert_eq!(
        deltas(&sum, Some(&orphan), Some(&a)),
        Some(vec![d(7, "2.50")]),
        "no owner"
    );
    // A term evaluated like any formula: the cut is the Rust evaluator's.
    let term = parse(json!({"op": "sum", "path": "lines",
        "of": {"op": "mul", "args": [{"field": "amount"}, {"value": "0.5"}], "scale": 2, "mode": "half_even"}}));
    let odd = line(Some("3"), Some("0.25"));
    assert_eq!(deltas(&term, None, Some(&odd)), Some(vec![d(3, "0.12")]));
}

#[test]
fn a_rounded_sum_follows_only_while_every_term_fits_the_scale() {
    let rounded = |scale: u16| {
        parse(
            json!({"op": "round", "args": [{"op": "sum", "path": "lines", "of": {"field": "amount"}}], "scale": scale}),
        )
    };
    let a = line(Some("7"), Some("2.5"));
    assert_eq!(
        deltas(&rounded(2), None, Some(&a)),
        Some(vec![(7, "2.50".to_owned())])
    );
    let fine = line(Some("7"), Some("2.555"));
    assert_eq!(
        deltas(&rounded(2), None, Some(&fine)),
        None,
        "the cut would not add up"
    );
    for other in [
        json!({"field": "amount"}),
        json!({"op": "sum", "path": "customer.orders", "of": {"field": "amount"}}),
        json!({"op": "round", "args": [{"field": "amount"}], "scale": 2}),
        json!({"op": "add", "args": [{"op": "sum", "path": "lines", "of": {"field": "amount"}}, {"value": "1"}]}),
        // A grandchild's write changes the child's term: a full recompute.
        json!({"op": "sum", "path": "lines", "of": {"op": "sum", "path": "parts", "of": {"field": "amount"}}}),
    ] {
        assert_eq!(
            deltas(&parse(other.clone()), None, Some(&a)),
            None,
            "{other}"
        );
    }
}

#[test]
fn a_sum_over_links_is_recomputed_in_full() {
    let sum = parse(json!({"op": "sum", "path": "tags", "of": {"field": "amount"}}));
    let a = line(Some("7"), Some("2.50"));
    assert_eq!(delta(&sum, Relation::Links, None, Some(&a)).unwrap(), None);
}

#[test]
fn an_owner_that_is_not_an_id_is_malformed() {
    let sum = parse(json!({"op": "sum", "path": "lines", "of": {"field": "amount"}}));
    let odd = line(Some("7.5"), Some("1"));
    let err = delta(
        &sum,
        Relation::Children { inverse: "order" },
        None,
        Some(&odd),
    )
    .unwrap_err();
    assert_eq!(err.code(), "ZN-E230");
}
