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

// ── Money (docs/decisions.md 7.20 part 5) ──

/// A currency case's money context, owned: `money` of the case, and its money fields from `inputs`.
struct MoneyCase {
    decimals: String,
    currency: String,
    terms: Vec<(String, String)>,
    money: Vec<String>,
    into: MoneyTarget,
}

impl MoneyCase {
    fn of(case: &Json) -> Self {
        let m = &case["money"];
        let s = |v: &Json| v.as_str().unwrap().to_owned();
        Self {
            decimals: s(&m["decimals"]),
            currency: s(&m["currency"]),
            terms: m["terms"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), s(v)))
                .collect(),
            money: case["inputs"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(_, kind)| kind["kind"] == "money")
                .map(|(k, _)| k.clone())
                .collect(),
            into: if case["field"]["kind"] == "money" {
                MoneyTarget::Money
            } else {
                MoneyTarget::Decimal
            },
        }
    }

    /// The evaluation of `case`'s formula over its record, as the vectors write it.
    fn run(&self, case: &Json) -> Json {
        let terms: Vec<(&str, &str)> = self
            .terms
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let money: Vec<&str> = self.money.iter().map(String::as_str).collect();
        let context = Money {
            decimals: &self.decimals,
            currency: Some(&self.currency),
            terms: &terms,
            money: &money,
            into: self.into,
        };
        let formula: Formula = serde_json::from_value(case["formula"].clone()).unwrap();
        let field = &case["field"];
        let got = eval_money(&formula, &Rec::from_case(case), &context).and_then(|v| {
            if let (Some(v), Some(p), Some(s)) =
                (&v, field["precision"].as_u64(), field["scale"].as_u64())
            {
                v.fits(u8::try_from(p).unwrap(), u8::try_from(s).unwrap())?;
            }
            Ok(v)
        });
        match got {
            Err(Fault::Mixed { .. }) => json!("mixed"),
            Err(Fault::Decimals { .. }) => json!("decimals"),
            Err(Fault::NoCurrency) => json!("no_currency"),
            other => text(other),
        }
    }
}

#[test]
fn every_currency_vector_gives_the_same_digits() {
    let v = vectors();
    let cases = v["currency"].as_array().unwrap();
    assert!(
        cases.len() >= 450,
        "the vector file holds the currency cases"
    );
    let mut wrong = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (i, case) in cases.iter().enumerate() {
        let got = MoneyCase::of(case).run(case);
        if got != case["expect"] {
            wrong.push(format!("currency[{i}] {case}: got {got}"));
        }
        seen.insert(match case["expect"].as_str() {
            Some(e @ ("mixed" | "decimals" | "no_currency")) => e.to_owned(),
            Some(_) => "value".to_owned(),
            None => "null".to_owned(),
        });
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        ["decimals", "mixed", "no_currency", "null", "value"],
        "every outcome is pinned"
    );
}

/// A value stored at exactly `d` decimals ([`crate::money::fit`], whose own tests run the `fit`
/// vectors).
fn fit(value: &Dec, d: u16) -> Option<Dec> {
    crate::money::fit(value, i64::from(d)).ok()
}

#[test]
fn every_recut_vector_gives_the_same_digits() {
    let v = vectors();
    let cases = v["recut"].as_array().unwrap();
    assert!(cases.len() >= 240, "the vector file holds the recut cases");
    let mut wrong = Vec::new();
    for case in cases {
        let text_in = case["value"].as_str().unwrap();
        let value = dec(&case["value"]).unwrap();
        let to = u16::try_from(case["decimals"].as_u64().unwrap()).unwrap();
        let mode: Option<Rounding> = serde_json::from_value(case["mode"].clone()).unwrap();
        // A value at its new decimals or fewer is left as stored (the backfill skips it).
        let got = if value.scale() <= to {
            json!(text_in)
        } else {
            match mode {
                Some(m) => json!(value.round(to, m).unwrap().to_string()),
                None => fit(&value, to).map_or_else(|| json!("refused"), |v| json!(v.to_string())),
            }
        };
        if got != case["expect"] {
            wrong.push(format!("{case}: got {got}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_currency_cut_without_its_decimals_is_s360() {
    let f = parse(json!({"op": "round", "args": [{"field": "a"}], "scale": "currency"}));
    let rec = Rec::from_case(&json!({"row": {"a": "1.25"}}));
    let err = eval(&f, &rec).unwrap_err();
    assert_eq!(err, Fault::NoDecimals);
    assert_eq!(err.code(), "ZN-S360");
    assert!(err.to_string().starts_with("ZN-S360: "), "{err}");
}

#[test]
fn the_money_faults_carry_their_codes() {
    for (fault, code) in [
        (Fault::NoCurrency, "ZN-H411"),
        (
            Fault::Decimals {
                found: "19".to_owned(),
            },
            "ZN-S363",
        ),
        (
            Fault::Mixed {
                path: "lines".to_owned(),
            },
            "ZN-H871",
        ),
    ] {
        assert_eq!(fault.code(), code);
        assert!(
            fault.to_string().starts_with(&format!("{code}: ")),
            "{fault}"
        );
    }
}

/// The record's decimals are read once, before any operand: an empty operand still refuses bad
/// decimals, a formula without a cut never reads them, and the owner's decimals cut inside a sum.
#[test]
fn the_decimals_are_read_eagerly_and_only_for_a_cut() {
    let context = Money {
        decimals: "currency.decimals",
        currency: Some("currency"),
        terms: &[("lines", "currency")],
        money: &["lines.charge"],
        into: MoneyTarget::Money,
    };
    let cut = parse(json!({"op": "round", "args": [{"field": "a"}], "scale": "currency"}));
    let plain = parse(json!({"op": "add", "args": [{"field": "a"}, {"value": "1"}]}));
    let rec = |a: Option<&str>, d: Option<&str>| {
        Rec::from_case(
            &json!({"row": {"a": a, "currency": "7"}, "related": {"currency.decimals": d}}),
        )
    };
    assert_eq!(
        eval_money(&cut, &rec(None, Some("19")), &context),
        Err(Fault::Decimals {
            found: "19".to_owned()
        })
    );
    assert_eq!(
        eval_money(&cut, &rec(None, None), &context),
        Err(Fault::NoCurrency)
    );
    assert_eq!(
        eval_money(&cut, &rec(Some("1"), Some("-1")), &context),
        Err(Fault::Decimals {
            found: "-1".to_owned()
        })
    );
    assert_eq!(eval_money(&cut, &rec(None, Some("2")), &context), Ok(None));
    assert_eq!(
        eval_money(&plain, &rec(Some("1.5"), None), &context).map(|v| v.map(|d| d.to_string())),
        Ok(Some("2.5".to_owned()))
    );
    // Inside a sum's term the owner's decimals cut, never a child's.
    let term = parse(json!({"op": "sum", "path": "lines",
        "of": {"op": "round", "args": [{"field": "charge"}], "scale": "currency"}}));
    let owner = Rec::from_case(&json!({
        "row": {"currency": "7"}, "related": {"currency.decimals": "1"},
        "children": {"lines": [{"row": {"charge": "1.25", "currency": "7"}}]}
    }));
    assert_eq!(
        eval_money(&term, &owner, &context).map(|v| v.map(|d| d.to_string())),
        Ok(Some("1.3".to_owned()))
    );
}

/// The mix check: every child counts, an empty currency never mixes, a sum of a decimal term is
/// never checked, a relation without a currency reference is not either, and into money nothing is
/// without the record's currency reference.
#[test]
fn a_sum_of_childrens_money_is_checked_for_mixed_currencies() {
    let sum = |term: &str| parse(json!({"op": "sum", "path": "lines", "of": {"field": term}}));
    let owner = |children: Json| {
        Rec::from_case(
            &json!({"row": {"currency": "7"}, "related": {"currency.decimals": "2"},
            "children": {"lines": children}}),
        )
    };
    let money = |into, terms: &'static [(&'static str, &'static str)], currency| Money {
        decimals: "currency.decimals",
        currency,
        terms,
        money: &["lines.charge"],
        into,
    };
    let lines = &[("lines", "currency")][..];
    let mixed = Err(Fault::Mixed {
        path: "lines".to_owned(),
    });
    let other = owner(json!([
        {"row": {"charge": "1", "currency": "7"}},
        {"row": {"charge": null, "currency": "9"}}
    ]));
    let into_money = money(MoneyTarget::Money, lines, Some("currency"));
    assert_eq!(eval_money(&sum("charge"), &other, &into_money), mixed);
    // A sum of a term that reads no money is never checked.
    assert!(eval_money(&sum("weight"), &other, &into_money).is_ok());
    // A relation without a currency reference, or no record currency: not checked.
    assert!(
        eval_money(
            &sum("charge"),
            &other,
            &money(MoneyTarget::Money, &[], Some("currency"))
        )
        .is_ok()
    );
    assert!(
        eval_money(
            &sum("charge"),
            &other,
            &money(MoneyTarget::Money, lines, None)
        )
        .is_ok()
    );
    // An empty currency never mixes.
    let blank = owner(json!([
        {"row": {"charge": "1", "currency": "7"}},
        {"row": {"charge": "2", "currency": null}}
    ]));
    assert!(eval_money(&sum("charge"), &blank, &into_money).is_ok());
    // Into a decimal: one currency other than the record's passes, two mix.
    let into_decimal = money(MoneyTarget::Decimal, lines, Some("currency"));
    let nine = owner(json!([
        {"row": {"charge": "1", "currency": "9"}},
        {"row": {"charge": "2", "currency": "9"}}
    ]));
    assert!(eval_money(&sum("charge"), &nine, &into_decimal).is_ok());
    assert_eq!(eval_money(&sum("charge"), &other, &into_decimal), mixed);
    // The context of a decimal names no currency of the record (the glue gives none): checked the
    // same.
    let no_owner = money(MoneyTarget::Decimal, lines, None);
    assert!(eval_money(&sum("charge"), &nine, &no_owner).is_ok());
    assert_eq!(eval_money(&sum("charge"), &other, &no_owner), mixed);
    // A record without a currency mixes nothing into money.
    let without = Rec::from_case(&json!({"row": {"currency": null},
        "children": {"lines": [{"row": {"charge": "1", "currency": "9"}}]}}));
    assert!(eval_money(&sum("charge"), &without, &into_money).is_ok());
    // An empty operand before the sum does not skip the check.
    let add = parse(json!({"op": "add", "args": [{"field": "gone"},
        {"op": "sum", "path": "lines", "of": {"field": "charge"}}]}));
    assert_eq!(eval_money(&add, &other, &into_money), mixed);
}

#[test]
fn a_childs_currency_cut_term_is_recomputed_in_full() {
    // The term's decimals are the owner's currency's, which a child row does not hold (rv853 S1).
    let sum = parse(json!({"op": "sum", "path": "lines", "of":
        {"op": "round", "args": [{"field": "amount"}], "scale": "currency"}}));
    let a = line(Some("7"), Some("2.50"));
    assert_eq!(deltas(&sum, None, Some(&a)), None);
    assert_eq!(deltas(&sum, Some(&a), None), None);
}

#[test]
fn a_currency_cut_refuses_before_any_operand_even_an_empty_one() {
    let rec = Rec::from_case(&json!({
        "row": {"none": null},
        "children": {"empty": []}
    }));
    for f in [
        json!({"op": "round", "args": [{"field": "none"}], "scale": "currency"}),
        json!({"op": "sum", "path": "empty", "of":
            {"op": "round", "args": [{"field": "v"}], "scale": "currency"}}),
    ] {
        assert_eq!(eval(&parse(f.clone()), &rec), Err(Fault::NoDecimals), "{f}");
    }
}

#[test]
fn the_currency_decimals_range_is_the_sql_functions_range() {
    // The Rust evaluator and `zn_money_d`, `zn_pow10`, `zn_unit10` and `zn_money_fit` (decisions
    // 7.20) refuse the same decimals.
    assert_eq!(
        MAX_CURRENCY_DECIMALS,
        u16::from(zn_sql::money::MAX_DECIMALS)
    );
}

// ── A delta of children's money (O8) ──

fn charge(owner: Option<&str>, amount: Option<&str>, currency: Option<&str>) -> Rec {
    Rec::from_case(&json!({"row": {"order": owner, "charge": amount, "currency": currency}}))
}

type Shape = Option<Vec<(i64, String, Option<i64>)>>;

fn money_deltas(f: &Formula, old: Option<&Rec>, new: Option<&Rec>) -> Result<Shape, Fault> {
    Ok(delta_money(
        f,
        Relation::Children { inverse: "order" },
        "currency",
        old,
        new,
    )?
    .map(|d| {
        d.owners
            .iter()
            .zip(&d.deltas)
            .zip(&d.currencies)
            .map(|((o, v), c)| (*o, v.to_string(), *c))
            .collect()
    }))
}

#[test]
fn a_money_delta_names_every_touched_owner_with_its_currency() {
    let cut = parse(
        json!({"op": "round", "args": [{"op": "sum", "path": "lines",
        "of": {"field": "charge"}}], "scale": "currency"}),
    );
    let a = charge(Some("7"), Some("1.500"), Some("3"));
    let d = |o: i64, v: &str, c: Option<i64>| (o, v.to_owned(), c);
    assert_eq!(
        money_deltas(&cut, None, Some(&a)),
        Ok(Some(vec![d(7, "1.500", Some(3))])),
        "create"
    );
    // No change still names the owner and its currency (the `Adjust` checks a zero delta too).
    assert_eq!(
        money_deltas(&cut, Some(&a), Some(&a)),
        Ok(Some(vec![d(7, "0.000", Some(3))])),
        "a zero delta is kept"
    );
    // An empty amount counts as nothing, its currency still counts.
    let empty = charge(Some("8"), None, Some("9"));
    assert_eq!(
        money_deltas(&cut, None, Some(&empty)),
        Ok(Some(vec![d(8, "0", Some(9))]))
    );
    // Moved to another owner: one change on each, in owner order.
    let moved = charge(Some("2"), Some("1.500"), Some("3"));
    assert_eq!(
        money_deltas(&cut, Some(&a), Some(&moved)),
        Ok(Some(vec![d(2, "1.500", Some(3)), d(7, "-1.500", Some(3))]))
    );
    // A null currency never mixes; two currencies for one owner do.
    let none = charge(Some("7"), Some("2"), None);
    assert_eq!(
        money_deltas(&cut, Some(&a), Some(&none)),
        Ok(Some(vec![d(7, "0.500", Some(3))]))
    );
    let other = charge(Some("7"), Some("1.500"), Some("4"));
    assert_eq!(
        money_deltas(&cut, Some(&a), Some(&other)),
        Err(Fault::Mixed {
            path: "lines".to_owned()
        })
    );
}

#[test]
fn a_money_delta_follows_only_a_cut_sum_over_children() {
    let a = charge(Some("7"), Some("1.5"), Some("3"));
    let digits = parse(
        json!({"op": "round", "args": [{"op": "sum", "path": "lines",
        "of": {"field": "charge"}}], "scale": 2}),
    );
    assert_eq!(
        money_deltas(&digits, None, Some(&a)),
        Ok(Some(vec![(7, "1.50".to_owned(), Some(3))]))
    );
    let past = charge(Some("7"), Some("1.555"), Some("3"));
    assert_eq!(money_deltas(&digits, None, Some(&past)), Ok(None));
    for other in [
        json!({"op": "sum", "path": "lines", "of": {"field": "charge"}}),
        json!({"op": "round", "args": [{"op": "sum", "path": "customer.orders", "of": {"field": "charge"}}], "scale": "currency"}),
        json!({"op": "round", "args": [{"op": "sum", "path": "lines",
            "of": {"op": "round", "args": [{"field": "charge"}], "scale": "currency"}}], "scale": "currency"}),
        json!({"op": "round", "args": [{"op": "sum", "path": "lines",
            "of": {"op": "sum", "path": "parts", "of": {"field": "charge"}}}], "scale": "currency"}),
    ] {
        assert_eq!(
            money_deltas(&parse(other.clone()), None, Some(&a)),
            Ok(None),
            "{other}"
        );
    }
    let cut = parse(
        json!({"op": "round", "args": [{"op": "sum", "path": "lines",
        "of": {"field": "charge"}}], "scale": "currency"}),
    );
    assert_eq!(
        delta_money(&cut, Relation::Links, "currency", None, Some(&a)).unwrap(),
        None
    );
    let odd = charge(Some("7"), Some("1"), Some("3.5"));
    assert_eq!(
        money_deltas(&cut, None, Some(&odd)).unwrap_err().code(),
        "ZN-E230"
    );
}
