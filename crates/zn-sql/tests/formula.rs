//! Formula computes against Postgres 18 as `zn_app` (row-level security on): every case of the
//! shared formula vectors (`spec/vectors/formula.json`, contracts-next 1.6) to the last digit, its
//! `ops` on an operand row and its `formulas` over the records they read, rendered and run, its
//! `currency` cases cut to the record's currency and its `fit` cases through `zn_money_fit`; same-row
//! formulas inside the insert and update that write their inputs, `Recompute` of sums, and tenant
//! isolation of related values and sums.

#![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

#[path = "common/formula.rs"]
mod fixture;

use std::error::Error;

use fixture::{adjust_setup, col, currencies, id, money_functions, setup, table, vector_setup};
use serde_json::Value as Json;
use zn_sql::money::MoneyState;
use zn_sql::query::{
    Adjust, Cond, Expr, Insert, Mix, Money, Recompute, Related, Rounding, Rows, Scale, Select,
    Stored, Sum, TenantId, Update, Value,
};
use zn_sql::render::MAX_ADJUST_OWNERS;
use zn_sql::{Db, DbConfig, Tx};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const MODES: [Rounding; 6] = [
    Rounding::HalfUp,
    Rounding::HalfEven,
    Rounding::Down,
    Rounding::Up,
    Rounding::Floor,
    Rounding::Ceiling,
];

type Pair = (Option<String>, Option<String>);

fn some(s: &str) -> Option<String> {
    Some(s.to_owned())
}

fn a() -> Expr {
    Expr::col(col("t0", "a"))
}

fn b() -> Expr {
    Expr::col(col("t0", "b"))
}

fn boxed(e: Expr) -> Box<Expr> {
    Box::new(e)
}

/// Inserts one operand row per pair with `r` computed by `e`, in one statement; returns each row's
/// `r` as decoded and as Postgres's own text.
async fn computed(
    tx: &Tx,
    e: Expr,
    pairs: &[Pair],
) -> Result<Vec<(Option<String>, Option<String>)>> {
    let value = |v: &Option<String>| v.as_ref().map(|s| Value::Decimal(s.clone()));
    let rows = tx
        .insert(&Insert {
            tenant: tx.tenant(),
            table: id("formula_op"),
            alias: id("t0"),
            columns: vec![id("a"), id("b")],
            computed: vec![(id("r"), e)],
            rows: pairs
                .iter()
                .map(|(x, y)| vec![value(x), value(y)])
                .collect(),
            returning: vec![id("r"), id("r_text")],
            money: Vec::new(),
        })
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let as_text = |v: Option<&Option<Value>>| match v {
                Some(Some(Value::Decimal(s) | Value::Text(s))) => Some(s.clone()),
                _ => None,
            };
            (as_text(r.first()), as_text(r.get(1)))
        })
        .collect())
}

// ---- the shared vectors (spec/vectors/formula.json): every case to the last digit ----

const VECTORS: &str = include_str!("../../../spec/vectors/formula.json");

fn vectors() -> Json {
    serde_json::from_str(VECTORS).unwrap()
}

fn text_of(v: &Json) -> Option<String> {
    v.as_str().map(str::to_owned)
}

fn rounding(mode: Option<&Json>) -> Rounding {
    match mode.and_then(Json::as_str).unwrap_or("half_up") {
        "half_up" => Rounding::HalfUp,
        "half_even" => Rounding::HalfEven,
        "down" => Rounding::Down,
        "up" => Rounding::Up,
        "floor" => Rounding::Floor,
        "ceiling" => Rounding::Ceiling,
        other => panic!("mode {other}"),
    }
}

fn scale_of(v: &Json) -> u8 {
    u8::try_from(v.as_u64().unwrap()).unwrap()
}

/// A cut's scale: a number of digits, or `"currency"`.
fn cut_scale(v: &Json) -> Scale {
    if v == "currency" {
        Scale::Currency
    } else {
        Scale::Digits(scale_of(v))
    }
}

/// One op case on the operand row: `a`, `b` read as written (`numeric` without a type modifier).
fn op_expr(case: &Json) -> Expr {
    let op = case["op"].as_str().unwrap();
    let mode = rounding(case.get("mode"));
    match (op, case.get("scale").map(cut_scale)) {
        ("add", None) => Expr::Add(boxed(a()), boxed(b())),
        ("sub", None) => Expr::Sub(boxed(a()), boxed(b())),
        ("mul", None) => Expr::Mul(boxed(a()), boxed(b())),
        ("mul", Some(scale)) => Expr::Round {
            arg: boxed(Expr::Mul(boxed(a()), boxed(b()))),
            scale,
            mode,
        },
        ("div", Some(scale)) => Expr::Div {
            num: boxed(a()),
            den: boxed(b()),
            scale,
            mode,
        },
        ("round", Some(scale)) => Expr::Round {
            arg: boxed(a()),
            scale,
            mode,
        },
        other => panic!("op {other:?}"),
    }
}

#[tokio::test]
async fn every_op_vector_gives_the_same_digits() -> Result {
    let v = vectors();
    let ops = v["ops"].as_array().unwrap();
    assert!(ops.len() > 3000);
    let t = TestDb::new("sql", &format!("{}{}", setup(), vector_setup(&[]))).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    // Every case of one (op, scale, mode) in one statement.
    let mut groups: Vec<(String, Vec<&Json>)> = Vec::new();
    for case in ops.iter().filter(|c| c["op"] != "sum") {
        let key = format!("{} {} {}", case["op"], case["scale"], case["mode"]);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, cases)) => cases.push(case),
            None => groups.push((key, vec![case])),
        }
    }
    let mut wrong = Vec::new();
    let mut checked = 0;
    for (key, cases) in &groups {
        let pairs: Vec<Pair> = cases
            .iter()
            .map(|c| {
                let args = c["args"].as_array().unwrap();
                (text_of(&args[0]), args.get(1).and_then(text_of))
            })
            .collect();
        let got = computed(&tx, op_expr(cases[0]), &pairs).await?;
        for (case, (value, shown)) in cases.iter().zip(got) {
            let want = text_of(&case["expect"]);
            if value != want || shown != want {
                wrong.push(format!("{key} {case}: got {value:?} / {shown:?}"));
            }
            checked += 1;
        }
    }
    // `sum`: each case is one row of formula_sum over its terms, all in one recompute.
    let sums: Vec<&Json> = ops.iter().filter(|c| c["op"] == "sum").collect();
    let ids = insert_ids(&tx, "formula_sum", &["r"], vec![vec![None]; sums.len()]).await?;
    let terms: Vec<Vec<Option<Value>>> = sums
        .iter()
        .zip(&ids)
        .flat_map(|(case, id)| {
            case["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(move |arg| vec![Some(Value::Int(*id)), text_of(arg).map(Value::Decimal)])
        })
        .collect();
    if !terms.is_empty() {
        insert_ids(&tx, "formula_sum_term", &["sum", "v"], terms).await?;
    }
    let q = Recompute {
        tenant: TenantId(1),
        from: table("formula_sum", "t0"),
        set: vec![(
            id("r"),
            Expr::Sum(Box::new(Sum {
                rows: Rows::Children {
                    from: table("formula_sum_term", "f1"),
                    inverse: id("sum"),
                },
                of: Expr::col(col("f1", "v")),
                mix: None,
            })),
        )],
        rows: Cond::In {
            col: col("t0", "id"),
            values: ids.iter().map(|i| Value::Int(*i)).collect(),
            negated: false,
        },
    };
    assert_eq!(
        tx.recompute(&q).await?.len(),
        ids.len(),
        "a sum is never NULL"
    );
    let shown = values(&tx, "formula_sum", &["r_text"], &ids).await?;
    for (case, row) in sums.iter().zip(shown) {
        let got = match row.first() {
            Some(Some(Value::Text(s))) => Some(s.clone()),
            _ => None,
        };
        if got != text_of(&case["expect"]) {
            wrong.push(format!("{case}: got {got:?}"));
        }
        checked += 1;
    }
    tx.rollback().await?;
    assert_eq!(checked, ops.len());
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    Ok(())
}

/// A field of a vector model, as its table stores it.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Num(Stored),
    /// A `ref` to the model.
    Ref(&'static str),
    /// `children` of the model through its inverse column.
    Children(&'static str, &'static str),
    /// `ref_many` through the link table to the model.
    Links(&'static str, &'static str),
    /// The `ref` to the currency (`mcur`), written as its id; its decimals are the currency row's.
    Currency,
}

fn fixed(precision: u8, scale: u8) -> Kind {
    Kind::Num(Stored::Fixed { precision, scale })
}

/// The table of a vector model.
fn table_of(model: &str) -> &'static str {
    match model {
        "record" => "formula_record",
        "customer" => "formula_customer",
        "region" => "formula_region",
        "line" => "formula_rline",
        "part" => "formula_part",
        "product" => "formula_good",
        "group" => "formula_group",
        "tag" => "formula_point",
        other => panic!("model {other}"),
    }
}

/// A nullable column of each vector table, for a record with no values of its own.
fn filler(model: &str) -> &'static str {
    match model {
        "record" => "r",
        "customer" => "credit",
        "region" => "factor",
        "line" => "amount",
        "product" | "part" => "cost",
        "group" => "margin",
        "tag" => "points",
        other => panic!("model {other}"),
    }
}

/// The vector models (`tools/formula_vectors.py` `TOP`, `LINE`, `PART`, `TAG`, with the refs'
/// targets); `int` and `money` columns store a value as written.
fn kind(model: &str, field: &str) -> Kind {
    match (model, field) {
        ("record", "quantity" | "fee" | "amount")
        | ("line", "count" | "charge")
        | ("part", "units") => Kind::Num(Stored::Exact),
        ("record" | "line", "currency") => Kind::Currency,
        ("record", "measure") => fixed(40, 20),
        ("record", "per") => fixed(6, 2),
        ("record", "price") | ("line", "amount") | ("product", "cost") => fixed(12, 2),
        ("record", "rate") => fixed(7, 4),
        ("record", "discount") => fixed(5, 3),
        ("record", "customer") => Kind::Ref("customer"),
        ("record", "lines") => Kind::Children("line", "record"),
        ("record", "tags") => Kind::Links("formula_record_point", "tag"),
        ("customer", "credit") => fixed(14, 2),
        ("customer", "region") => Kind::Ref("region"),
        ("region", "factor") | ("group", "margin") => fixed(6, 4),
        ("line", "weight") => fixed(10, 3),
        ("line", "product") => Kind::Ref("product"),
        ("line", "parts") => Kind::Children("part", "line"),
        ("part", "cost") => fixed(10, 2),
        ("product", "group") => Kind::Ref("group"),
        ("tag", "points") => fixed(8, 1),
        other => panic!("field {other:?}"),
    }
}

/// The formula IR of a vector case to an `Expr` on its model at `alias`, as `zn_engine`'s
/// `Compiler::formula` builds it: columns with their declared types, a `Related` hop per `ref`
/// (aliases `f1`, `f2`, ...), a `Sum` over `children` or links; with `into` (a `currency` case:
/// whether the target is money), a sum whose term reads the lines' money checks their currency.
struct Translate {
    next: usize,
    into: Option<bool>,
}

impl Translate {
    fn alias(&mut self) -> String {
        self.next += 1;
        format!("f{}", self.next)
    }

    fn expr(&mut self, f: &Json, model: &str, alias: &str) -> Expr {
        if let Some(path) = f.get("field").and_then(Json::as_str) {
            let segments: Vec<&str> = path.split('.').collect();
            return self.path(model, alias, &segments, None);
        }
        if let Some(value) = f.get("value").and_then(Json::as_str) {
            return Expr::Lit(value.to_owned());
        }
        let op = f["op"].as_str().unwrap();
        if op == "sum" {
            let segments: Vec<&str> = f["path"].as_str().unwrap().split('.').collect();
            return self.path(model, alias, &segments, Some(&f["of"]));
        }
        let args: Vec<Expr> = f["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| self.expr(a, model, alias))
            .collect();
        let mut it = args.into_iter();
        let first = boxed(it.next().unwrap());
        let mode = rounding(f.get("mode"));
        match (op, f.get("scale").map(cut_scale)) {
            ("add", None) => Expr::Add(first, boxed(it.next().unwrap())),
            ("sub", None) => Expr::Sub(first, boxed(it.next().unwrap())),
            ("mul", None) => Expr::Mul(first, boxed(it.next().unwrap())),
            ("mul", Some(scale)) => Expr::Round {
                arg: boxed(Expr::Mul(first, boxed(it.next().unwrap()))),
                scale,
                mode,
            },
            ("div", Some(scale)) => Expr::Div {
                num: first,
                den: boxed(it.next().unwrap()),
                scale,
                mode,
            },
            ("round", Some(scale)) => Expr::Round {
                arg: first,
                scale,
                mode,
            },
            other => panic!("op {other:?}"),
        }
    }

    fn path(&mut self, model: &str, alias: &str, segments: &[&str], sum: Option<&Json>) -> Expr {
        let (name, rest) = segments.split_first().unwrap();
        match (kind(model, name), rest, sum) {
            (Kind::Num(stored), [], None) => Expr::Col {
                col: col(alias, name),
                stored,
            },
            (Kind::Ref(target), [_, ..], _) => {
                let a = self.alias();
                Expr::Related(Box::new(Related {
                    column: col(alias, name),
                    from: table(table_of(target), &a),
                    value: self.path(target, &a, rest, sum),
                }))
            }
            (Kind::Children(target, inverse), [], Some(of)) => {
                let a = self.alias();
                let mix = self.into.filter(|_| reads_money(of)).map(|into_money| Mix {
                    term: id("currency"),
                    owner: into_money.then(|| col(alias, "currency")),
                });
                Expr::Sum(Box::new(Sum {
                    rows: Rows::Children {
                        from: table(table_of(target), &a),
                        inverse: id(inverse),
                    },
                    of: self.expr(of, target, &a),
                    mix,
                }))
            }
            (Kind::Links(link, target), [], Some(of)) => {
                let l = self.alias();
                let a = self.alias();
                Expr::Sum(Box::new(Sum {
                    rows: Rows::Links {
                        link: table(link, &l),
                        source: id("source"),
                        target: id("target"),
                        from: table(table_of(target), &a),
                    },
                    of: self.expr(of, target, &a),
                    mix: None,
                }))
            }
            other => panic!("path {segments:?} on {model}: {other:?}"),
        }
    }
}

fn decimal(v: &Json) -> Option<Value> {
    text_of(v).map(Value::Decimal)
}

/// Inserts one vector record of `model` (`{row, related?, children?}`) and what it reaches; `parent`
/// is the inverse column and id of a child. A ref whose every value is null stays empty (a missing
/// link); otherwise its record is written with the values it has.
async fn insert_record(
    tx: &Tx,
    model: &'static str,
    rec: &Json,
    parent: Option<(&'static str, i64)>,
) -> Result<i64> {
    let mut columns: Vec<String> = Vec::new();
    let mut row: Vec<Option<Value>> = Vec::new();
    if let Some(map) = rec.get("row").and_then(Json::as_object) {
        for (field, v) in map {
            columns.push(field.clone());
            row.push(match kind(model, field) {
                Kind::Currency => text_of(v).map(|id| Value::Int(id.parse().unwrap())),
                _ => decimal(v),
            });
        }
    }
    // Ref paths, grouped by their first hop.
    let mut hops: Vec<(String, serde_json::Map<String, Json>)> = Vec::new();
    if let Some(map) = rec.get("related").and_then(Json::as_object) {
        // A currency's decimals are its `mcur` row's, written by the case first.
        for (path, v) in map.iter().filter(|(p, _)| !p.starts_with("currency.")) {
            let (head, tail) = path.split_once('.').unwrap();
            match hops.iter_mut().find(|(h, _)| h == head) {
                Some((_, m)) => {
                    m.insert(tail.to_owned(), v.clone());
                }
                None => hops.push((
                    head.to_owned(),
                    serde_json::Map::from_iter([(tail.to_owned(), v.clone())]),
                )),
            }
        }
    }
    for (head, paths) in hops {
        let Kind::Ref(target) = kind(model, &head) else {
            panic!("{head} is not a ref");
        };
        if paths.values().all(Json::is_null) {
            continue;
        }
        let mut own = serde_json::Map::new();
        let mut further = serde_json::Map::new();
        for (p, v) in paths {
            if p.contains('.') {
                further.insert(p, v);
            } else {
                own.insert(p, v);
            }
        }
        let target_rec = serde_json::json!({"row": own, "related": further});
        let target_id = Box::pin(insert_record(tx, target, &target_rec, None)).await?;
        columns.push(head);
        row.push(Some(Value::Int(target_id)));
    }
    if let Some((inverse, parent_id)) = parent {
        columns.push(inverse.to_owned());
        row.push(Some(Value::Int(parent_id)));
    }
    if columns.is_empty() {
        // A record with no values of its own (a sum term reading only through a ref).
        columns.push(filler(model).to_owned());
        row.push(None);
    }
    let names: Vec<&str> = columns.iter().map(String::as_str).collect();
    let own_id = insert_ids(tx, table_of(model), &names, vec![row]).await?[0];
    if let Some(map) = rec.get("children").and_then(Json::as_object) {
        for (relation, list) in map {
            for child in list.as_array().unwrap() {
                match kind(model, relation) {
                    Kind::Children(target, inverse) => {
                        Box::pin(insert_record(tx, target, child, Some((inverse, own_id)))).await?;
                    }
                    Kind::Links(link, target) => {
                        let target_id = Box::pin(insert_record(tx, target, child, None)).await?;
                        tx.insert(&Insert {
                            tenant: tx.tenant(),
                            table: id(link),
                            alias: id("t0"),
                            columns: vec![id("source"), id("target")],
                            computed: Vec::new(),
                            rows: vec![vec![Some(Value::Int(own_id)), Some(Value::Int(target_id))]],
                            returning: vec![],
                            money: Vec::new(),
                        })
                        .await?;
                    }
                    other => panic!("{relation}: {other:?}"),
                }
            }
        }
    }
    Ok(own_id)
}

/// The `(precision, scale)` of every decimal target of the formula vectors, once each.
fn targets(cases: &[Json]) -> Vec<(u8, u8)> {
    let mut out: Vec<(u8, u8)> = Vec::new();
    for case in cases {
        let field = &case["field"];
        if field["kind"] == "decimal" {
            let t = (scale_of(&field["precision"]), scale_of(&field["scale"]));
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

#[tokio::test]
async fn every_formula_vector_gives_the_same_digits() -> Result {
    let all = vectors();
    let cases = all["formulas"].as_array().unwrap();
    assert!(cases.len() >= 300);
    let db = TestDb::new("sql", &vector_setup(&targets(cases))).await?;
    let mut wrong = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        // Each case in its own transaction, as `zn_app` under row-level security, rolled back.
        let tx = db.db().begin(TenantId(1)).await?;
        let record = insert_record(&tx, "record", case, None).await?;
        let expr = Translate {
            next: 0,
            into: None,
        }
        .expr(&case["formula"], "record", "t0");
        let mut set = vec![(id("r"), expr.clone())];
        let field = &case["field"];
        if field["kind"] == "decimal" {
            let (p, s) = (scale_of(&field["precision"]), scale_of(&field["scale"]));
            set.push((id(&format!("d_{p}_{s}")), expr));
        }
        let q = Recompute {
            tenant: TenantId(1),
            from: table("formula_record", "t0"),
            set,
            rows: Cond::In {
                col: col("t0", "id"),
                values: vec![Value::Int(record)],
                negated: false,
            },
        };
        let got = match tx.recompute(&q).await {
            Err(e) if e.sqlstate() == Some("22003") => Some("overflow".to_owned()),
            Err(e) => return Err(format!("formulas[{i}]: {e}").into()),
            Ok(_) => {
                let row = values(&tx, "formula_record", &["r_text"], &[record]).await?;
                match row.first().and_then(|r| r.first()) {
                    Some(Some(Value::Text(s))) => Some(s.clone()),
                    _ => None,
                }
            }
        };
        if got != text_of(&case["expect"]) {
            wrong.push(format!("formulas[{i}] {case}: got {got:?}"));
        }
        tx.rollback().await?;
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    Ok(())
}

// ---- same-row formulas, recompute, isolation ----

/// A column of the row at `t0` with its declared type (fixture: `qty numeric(10,3)`, `price
/// numeric(12,2)`), so a new value is read as it is stored.
fn line(c: &str) -> Expr {
    let stored = match c {
        "qty" => Stored::Fixed {
            precision: 10,
            scale: 3,
        },
        "price" => Stored::Fixed {
            precision: 12,
            scale: 2,
        },
        _ => Stored::Exact,
    };
    Expr::Col {
        col: col("t0", c),
        stored,
    }
}

/// `amount = round(qty x price, 2, half_even)`, `weight = round(product.weight x qty, 3)`.
fn line_formulas() -> Vec<(zn_sql::Ident, Expr)> {
    let weight = Expr::Related(Box::new(Related {
        column: col("t0", "product"),
        from: table("formula_product", "f1"),
        value: Expr::col(col("f1", "weight")),
    }));
    vec![
        (
            id("amount"),
            Expr::Round {
                arg: boxed(Expr::Mul(boxed(line("qty")), boxed(line("price")))),
                scale: Scale::Digits(2),
                mode: Rounding::HalfEven,
            },
        ),
        (
            id("weight"),
            Expr::Round {
                arg: boxed(Expr::Mul(boxed(weight), boxed(line("qty")))),
                scale: Scale::Digits(3),
                mode: Rounding::HalfUp,
            },
        ),
    ]
}

fn d(s: &str) -> Option<Value> {
    Some(Value::Decimal(s.to_owned()))
}

fn int(v: Option<&Option<Value>>) -> i64 {
    match v {
        Some(Some(Value::Int(i))) => *i,
        other => panic!("not an id: {other:?}"),
    }
}

async fn insert_ids(
    tx: &Tx,
    table_name: &str,
    columns: &[&str],
    rows: Vec<Vec<Option<Value>>>,
) -> Result<Vec<i64>> {
    let rows = tx
        .insert(&Insert {
            tenant: tx.tenant(),
            table: id(table_name),
            alias: id("t0"),
            columns: columns.iter().map(|c| id(c)).collect(),
            computed: Vec::new(),
            rows,
            returning: vec![id("id")],
            money: Vec::new(),
        })
        .await?;
    Ok(rows.iter().map(|r| int(r.first())).collect())
}

/// `columns` of `table` for `ids`, in id order.
async fn values(
    tx: &Tx,
    table_name: &str,
    columns: &[&str],
    ids: &[i64],
) -> Result<Vec<Vec<Option<Value>>>> {
    Ok(tx
        .select(&Select {
            tenant: tx.tenant(),
            from: table(table_name, "s"),
            columns: columns.iter().map(|c| col("s", c)).collect(),
            filter: Cond::In {
                col: col("s", "id"),
                values: ids.iter().map(|i| Value::Int(*i)).collect(),
                negated: false,
            },
            order: vec![zn_sql::query::OrderBy {
                col: col("s", "id"),
                dir: zn_sql::query::Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?)
}

fn order_recompute(tenant: TenantId, orders: &[i64]) -> Recompute {
    let total = Expr::Sum(Box::new(Sum {
        rows: Rows::Children {
            from: table("formula_line", "f1"),
            inverse: id("order"),
        },
        of: Expr::col(col("f1", "amount")),
        mix: None,
    }));
    let tags = Expr::Sum(Box::new(Sum {
        rows: Rows::Links {
            link: table("formula_order_tag", "f2"),
            source: id("source"),
            target: id("target"),
            from: table("formula_tag", "f3"),
        },
        of: Expr::col(col("f3", "weight")),
        mix: None,
    }));
    Recompute {
        tenant,
        from: table("formula_order", "t0"),
        set: vec![
            (id("total"), total),
            (
                id("net"),
                Expr::Sub(boxed(line("total")), boxed(line("discount"))),
            ),
            (id("tags"), tags),
        ],
        rows: Cond::In {
            col: col("t0", "id"),
            values: orders.iter().map(|i| Value::Int(*i)).collect(),
            negated: false,
        },
    }
}

#[tokio::test]
async fn same_row_formulas_are_computed_in_the_writing_statement() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let products = insert_ids(
        &tx,
        "formula_product",
        &["weight"],
        vec![vec![d("1.250")], vec![d("0.500")]],
    )
    .await?;
    let order = insert_ids(&tx, "formula_order", &["discount"], vec![vec![d("5.00")]]).await?[0];
    let p = |i: usize| Some(Value::Int(products[i]));
    let o = Some(Value::Int(order));
    // Several rows with `returning`: the numbered MERGE form.
    let rows = tx
        .insert(&Insert {
            tenant: tx.tenant(),
            table: id("formula_line"),
            alias: id("t0"),
            columns: vec![id("order"), id("product"), id("qty"), id("price")],
            computed: line_formulas(),
            rows: vec![
                vec![o.clone(), p(0), d("3"), d("2.50")],
                vec![o.clone(), p(1), d("0.333"), d("1.25")],
                // 0.075 is a tie at 2 decimals: half_even keeps the even 0.08.
                vec![o.clone(), None, d("1.5"), d("0.05")],
            ],
            returning: vec![id("id"), id("amount"), id("weight")],
            money: Vec::new(),
        })
        .await?;
    let lines: Vec<i64> = rows.iter().map(|r| int(r.first())).collect();
    let shown: Vec<_> = rows.iter().map(|r| r[1..].to_vec()).collect();
    assert_eq!(
        shown,
        [
            vec![d("7.50"), d("3.750")],
            vec![d("0.42"), d("0.167")],
            vec![d("0.08"), None],
        ]
    );
    // One row: the plain insert form; a NULL input gives a NULL formula.
    let single = tx
        .insert(&Insert {
            tenant: tx.tenant(),
            table: id("formula_line"),
            alias: id("t0"),
            columns: vec![id("order"), id("product"), id("qty"), id("price")],
            computed: line_formulas(),
            rows: vec![vec![None, p(0), None, d("9.99")]],
            returning: vec![id("amount"), id("weight")],
            money: Vec::new(),
        })
        .await?;
    assert_eq!(single, [vec![None, None]]);
    // An update reads the new qty, the stored price and product, in the same statement.
    let changed = tx
        .update(&Update {
            tenant: tx.tenant(),
            from: table("formula_line", "t0"),
            columns: vec![id("qty")],
            computed: line_formulas(),
            rows: vec![(lines[0], vec![d("4")])],
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(changed, 1);
    assert_eq!(
        values(
            &tx,
            "formula_line",
            &["qty", "amount", "weight"],
            &lines[..1]
        )
        .await?,
        [vec![d("4.000"), d("10.00"), d("5.000")]]
    );
    recompute_sums(&tx, order).await?;
    tx.rollback().await?;
    Ok(())
}

/// The order's sums, after the child writes, in one statement; unchanged rows are not written.
async fn recompute_sums(tx: &Tx, order: i64) -> Result {
    let o = Some(Value::Int(order));
    let tag_ids = insert_ids(
        tx,
        "formula_tag",
        &["weight"],
        vec![vec![d("1.5")], vec![d("2.25")]],
    )
    .await?;
    tx.insert(&Insert {
        tenant: tx.tenant(),
        table: id("formula_order_tag"),
        alias: id("t0"),
        columns: vec![id("source"), id("target")],
        computed: Vec::new(),
        rows: tag_ids
            .iter()
            .map(|t| vec![o.clone(), Some(Value::Int(*t))])
            .collect(),
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    let empty = insert_ids(tx, "formula_order", &["discount"], vec![vec![None]]).await?[0];
    let q = order_recompute(tx.tenant(), &[order, empty]);
    let mut first = tx.recompute(&q).await?;
    first.sort_unstable();
    assert_eq!(first, [order, empty]);
    assert_eq!(
        values(
            tx,
            "formula_order",
            &["version", "total", "net", "tags"],
            &[order, empty]
        )
        .await?,
        [
            vec![Some(Value::Int(1)), d("10.50"), d("5.50"), d("3.750")],
            // A sum over no rows is 0; a NULL discount makes the difference NULL.
            vec![Some(Value::Int(1)), d("0.00"), None, d("0.000")],
        ]
    );
    assert_eq!(tx.recompute(&q).await?, Vec::<i64>::new());
    Ok(())
}

#[tokio::test]
async fn formulas_never_read_another_tenants_rows() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let one = t.db().begin(TenantId(1)).await?;
    let order = insert_ids(&one, "formula_order", &["discount"], vec![vec![d("0")]]).await?[0];
    insert_ids(
        &one,
        "formula_line",
        &["order", "amount"],
        vec![vec![Some(Value::Int(order)), d("1.00")]],
    )
    .await?;
    one.commit().await?;
    // Tenant 2 points its own rows at tenant 1's order id: a child line, a product and a link.
    let two = t.db().begin(TenantId(2)).await?;
    let foreign =
        insert_ids(&two, "formula_product", &["weight"], vec![vec![d("9.000")]]).await?[0];
    insert_ids(
        &two,
        "formula_line",
        &["order", "amount"],
        vec![vec![Some(Value::Int(order)), d("100.00")]],
    )
    .await?;
    let tag = insert_ids(&two, "formula_tag", &["weight"], vec![vec![d("50")]]).await?[0];
    two.insert(&Insert {
        tenant: TenantId(2),
        table: id("formula_order_tag"),
        alias: id("t0"),
        columns: vec![id("source"), id("target")],
        computed: Vec::new(),
        rows: vec![vec![Some(Value::Int(order)), Some(Value::Int(tag))]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    two.commit().await?;
    // As `zn_app`, row-level security and the statements' own tenant filters both apply.
    isolated(t.db(), order, foreign).await?;
    // As the owner, a superuser that row-level security does not apply to: the tenant filters of the
    // related value, the children sum and the links sum alone keep tenant 2's rows out.
    let owner = Db::connect(&DbConfig::new(t.owner_url())).await?;
    let role = owner.role().await?;
    assert!(role.superuser || role.bypass_rls, "{role:?}");
    isolated(&owner, order, foreign).await?;
    Ok(())
}

/// Tenant 1 recomputes its order and writes a line naming tenant 2's product; tenant 2 recomputes
/// the same order id. Nothing reads the other tenant's rows. Every transaction rolls back.
async fn isolated(db: &Db, order: i64, foreign: i64) -> Result {
    let one = db.begin(TenantId(1)).await?;
    assert_eq!(
        one.recompute(&order_recompute(TenantId(1), &[order]))
            .await?,
        [order]
    );
    assert_eq!(
        values(&one, "formula_order", &["total", "tags"], &[order]).await?,
        [vec![d("1.00"), d("0.000")]]
    );
    // A tenant 1 line naming tenant 2's product reads no weight.
    let rows = one
        .insert(&Insert {
            tenant: TenantId(1),
            table: id("formula_line"),
            alias: id("t0"),
            columns: vec![id("order"), id("product"), id("qty"), id("price")],
            computed: line_formulas(),
            rows: vec![vec![None, Some(Value::Int(foreign)), d("1"), d("1")]],
            returning: vec![id("weight")],
            money: Vec::new(),
        })
        .await?;
    assert_eq!(rows, [vec![None]]);
    one.rollback().await?;
    // Tenant 2's own recompute of the same id sees only its own rows.
    let two = db.begin(TenantId(2)).await?;
    assert_eq!(
        two.recompute(&order_recompute(TenantId(2), &[order]))
            .await?,
        Vec::<i64>::new()
    );
    two.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_formula_too_large_for_its_column_is_refused_not_rounded() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let small = |qty: &str| Insert {
        tenant: TenantId(1),
        table: id("formula_line"),
        alias: id("t0"),
        columns: vec![id("qty"), id("price")],
        computed: vec![(
            id("small"),
            Expr::Round {
                arg: boxed(Expr::Mul(boxed(line("qty")), boxed(line("price")))),
                scale: Scale::Digits(2),
                mode: Rounding::HalfUp,
            },
        )],
        rows: vec![vec![d(qty), d("123.45")]],
        returning: vec![],
        money: Vec::new(),
    };
    // `numeric(4,2)` holds at most 99.99: the database refuses, numeric field overflow.
    let e = tx.insert(&small("1")).await.unwrap_err();
    assert_eq!(e.sqlstate(), Some("22003"), "{e}");
    assert!(!e.to_string().contains("123.45"), "{e}");
    tx.rollback().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    assert!(tx.insert(&small("0.5")).await.is_ok());
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_same_row_formula_gives_the_digits_a_recompute_gives() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    // `qty numeric(10,3)` bound as "3" is stored as 3.000: the formula reads it so.
    let twice = |qty: Expr| {
        vec![(
            id("twice"),
            Expr::Mul(boxed(qty), boxed(Expr::Lit("2".into()))),
        )]
    };
    let insert = |computed| Insert {
        tenant: TenantId(1),
        table: id("formula_line"),
        alias: id("t0"),
        columns: vec![id("qty")],
        computed,
        rows: vec![vec![d("3")]],
        returning: vec![id("id"), id("twice")],
        money: Vec::new(),
    };
    let inserted = tx.insert(&insert(twice(line("qty")))).await?;
    assert_eq!(inserted[0][1], d("6.000"));
    let plain = int(tx.insert(&insert(Vec::new())).await?[0].first());
    let written = int(inserted[0].first());
    // A recompute over the stored rows gives the same text, and leaves the inserted row alone.
    let q = Recompute {
        tenant: TenantId(1),
        from: table("formula_line", "t0"),
        set: twice(line("qty")),
        rows: Cond::In {
            col: col("t0", "id"),
            values: vec![Value::Int(written), Value::Int(plain)],
            negated: false,
        },
    };
    assert_eq!(tx.recompute(&q).await?, [plain]);
    assert_eq!(
        values(&tx, "formula_line", &["twice"], &[written, plain]).await?,
        [vec![d("6.000")], vec![d("6.000")]]
    );
    // Read as written instead, the insert would store "6": why a column carries its declared type.
    let exact = tx
        .insert(&insert(twice(Expr::col(col("t0", "qty")))))
        .await?;
    assert_eq!(exact[0][1], d("6"));
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn division_and_rounding_ties_by_hand() -> Result {
    // Written out, not computed: in the order half_up, half_even, down, up, floor, ceiling.
    let divisions: [(&str, &str, [&str; 6]); 4] = [
        ("5", "-2", ["-3", "-2", "-2", "-3", "-3", "-2"]),
        ("-7", "2", ["-4", "-4", "-3", "-4", "-4", "-3"]),
        ("7", "2", ["4", "4", "3", "4", "3", "4"]),
        ("-5", "-2", ["3", "2", "2", "3", "2", "3"]),
    ];
    let rounds: [(&str, [&str; 6]); 3] = [
        ("-2.5", ["-3", "-2", "-2", "-3", "-3", "-2"]),
        ("3.5", ["4", "4", "3", "4", "3", "4"]),
        ("-0.4", ["0", "0", "0", "-1", "-1", "0"]),
    ];
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let pairs: Vec<Pair> = divisions
        .iter()
        .map(|(x, y, _)| (some(x), some(y)))
        .collect();
    let values: Vec<Pair> = rounds.iter().map(|(x, _)| (some(x), None)).collect();
    for (m, mode) in MODES.into_iter().enumerate() {
        let e = Expr::Div {
            num: boxed(a()),
            den: boxed(b()),
            scale: Scale::Digits(0),
            mode,
        };
        let want: Vec<_> = divisions
            .iter()
            .map(|(_, _, w)| (some(w[m]), some(w[m])))
            .collect();
        assert_eq!(computed(&tx, e, &pairs).await?, want, "div {mode:?}");
        let e = Expr::Round {
            arg: boxed(a()),
            scale: Scale::Digits(0),
            mode,
        };
        let want: Vec<_> = rounds
            .iter()
            .map(|(_, w)| (some(w[m]), some(w[m])))
            .collect();
        assert_eq!(computed(&tx, e, &values).await?, want, "round {mode:?}");
    }
    tx.rollback().await?;
    Ok(())
}

// ---- delta recompute: Adjust ----

fn adjust_of(tenant: TenantId, owners: std::ops::RangeInclusive<i64>, delta: &str) -> Adjust {
    let owners: Vec<i64> = owners.collect();
    Adjust {
        tenant,
        table: id("formula_total"),
        column: id("total"),
        stored: Stored::Fixed {
            precision: 6,
            scale: 2,
        },
        deltas: vec![delta.to_owned(); owners.len()],
        owners,
        currencies: None,
    }
}

#[tokio::test]
async fn adjust_sends_one_statement_per_bound_and_never_cuts_owners() -> Result {
    let max = i64::try_from(MAX_ADJUST_OWNERS)?;
    let t = TestDb::new("sql", &adjust_setup(MAX_ADJUST_OWNERS + 1)).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    for (last, statements) in [(1, 1), (1000, 1), (max, 1), (max + 1, 2)] {
        let q = adjust_of(TenantId(1), 1..=last, "0.01");
        let (changed, counts) = zn_sql::meter::measure(tx.adjust(&q)).await;
        assert_eq!(
            changed?.len(),
            usize::try_from(last)?,
            "every owner, {last}"
        );
        assert_eq!(counts.statements, statements, "{last} owners: {counts}");
    }
    // Owner 1 got four deltas, the last owner one; `version` untouched; a zero delta writes nothing.
    let rows = values(&tx, "formula_total", &["total", "version"], &[1, max + 1]).await?;
    assert_eq!(
        rows,
        [
            vec![d("0.04"), Some(Value::Int(1))],
            vec![d("0.01"), Some(Value::Int(1))]
        ]
    );
    assert_eq!(
        tx.adjust(&adjust_of(TenantId(1), 1..=5, "0")).await?,
        Vec::<i64>::new()
    );
    tx.commit().await?;
    // Tenant 2 holds the same ids: none of its rows moved.
    let two = t.db().begin(TenantId(2)).await?;
    let rows = values(&two, "formula_total", &["total"], &[1, 2, 20]).await?;
    assert_eq!(rows, [vec![d("0.00")], vec![d("0.00")], vec![d("0.00")]]);
    two.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn an_adjust_past_the_columns_precision_is_refused_not_rounded() -> Result {
    let t = TestDb::new("sql", &adjust_setup(2)).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    assert_eq!(
        tx.adjust(&adjust_of(TenantId(1), 1..=1, "9999.99")).await?,
        [1]
    );
    // One cent more than `numeric(6,2)` holds: numeric field overflow, mapped to ZN-H409 by the
    // write path like every other overflow.
    let e = tx
        .adjust(&adjust_of(TenantId(1), 1..=1, "0.01"))
        .await
        .unwrap_err();
    assert_eq!(e.sqlstate(), Some("22003"), "{e}");
    tx.rollback().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    // A negative total fits too (the transaction with the overflow rolled back).
    assert_eq!(
        tx.adjust(&adjust_of(TenantId(1), 1..=2, "-9999.99"))
            .await?,
        [1, 2]
    );
    tx.rollback().await?;
    Ok(())
}

// ---- money: the currency cases cut to the record's currency, the fit cases ----

/// Whether a sum's term reads the lines' money (`lines.charge`), so the sum checks its currencies.
fn reads_money(of: &Json) -> bool {
    match of {
        Json::Object(m) => {
            m.get("field").and_then(Json::as_str) == Some("charge") || m.values().any(reads_money)
        }
        Json::Array(a) => a.iter().any(reads_money),
        _ => false,
    }
}

/// Whether a formula cuts to the currency anywhere.
fn cuts_to_currency(f: &Json) -> bool {
    match f {
        Json::Object(m) => {
            m.get("scale").and_then(Json::as_str) == Some("currency")
                || m.values().any(cuts_to_currency)
        }
        Json::Array(a) => a.iter().any(cuts_to_currency),
        _ => false,
    }
}

/// The `mcur` rows a currency case reads, written by the owner (their ids are the vectors'): the
/// record's currency with the case's decimals, and the lines' other currency with theirs when a
/// line lists them (else 2, read by no cut).
async fn put_currencies(owner: &tokio_postgres::Client, case: &Json) -> Result {
    let mut rows: Vec<(i64, Option<i64>)> = Vec::new();
    let mut put = |id: i64, decimals: Option<&Json>| -> Result {
        if !rows.iter().any(|(i, _)| *i == id) {
            let value = match decimals.and_then(text_of) {
                Some(d) => Some(d.parse()?),
                None => None,
            };
            rows.push((id, value));
        }
        Ok(())
    };
    let own: i64 = text_of(&case["row"]["currency"]).unwrap().parse()?;
    put(own, Some(&case["related"]["currency.decimals"]))?;
    for line in case["children"]["lines"].as_array().into_iter().flatten() {
        if let Some(c) = text_of(&line["row"]["currency"]) {
            let two = Json::String("2".into());
            put(
                c.parse()?,
                Some(line["related"].get("currency.decimals").unwrap_or(&two)),
            )?;
        }
    }
    for (id, decimals) in rows {
        owner
            .execute(
                "INSERT INTO mcur (tenant_id, id, decimals) VALUES (1, $1, $2) \
                 ON CONFLICT (tenant_id, id) DO UPDATE SET decimals = EXCLUDED.decimals",
                &[&id, &decimals],
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn every_currency_vector_gives_the_same_digits() -> Result {
    let all = vectors();
    let cases = all["currency"].as_array().unwrap();
    assert!(cases.len() >= 450, "{}", cases.len());
    let db = TestDb::new("sql", &vector_setup(&targets(cases))).await?;
    money_functions(&db).await?;
    let (owner, conn) = tokio_postgres::connect(db.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut wrong = Vec::new();
    let mut refused = [0_usize; 3];
    for (i, case) in cases.iter().enumerate() {
        put_currencies(&owner, case).await?;
        let tx = db.db().begin(TenantId(1)).await?;
        let record = insert_record(&tx, "record", case, None).await?;
        let field = &case["field"];
        let mut expr = Translate {
            next: 0,
            into: Some(field["kind"] == "money"),
        }
        .expr(&case["formula"], "record", "t0");
        if cuts_to_currency(&case["formula"]) {
            expr = Expr::Money(Box::new(Money {
                currency: col("t0", "currency"),
                table: currencies(),
                value: expr,
            }));
        }
        let mut set = vec![(id("r"), expr.clone())];
        if field["kind"] == "decimal" {
            let (p, s) = (scale_of(&field["precision"]), scale_of(&field["scale"]));
            set.push((id(&format!("d_{p}_{s}")), expr));
        }
        let q = Recompute {
            tenant: TenantId(1),
            from: table("formula_record", "t0"),
            set,
            rows: Cond::In {
                col: col("t0", "id"),
                values: vec![Value::Int(record)],
                negated: false,
            },
        };
        let got = match tx.recompute(&q).await {
            Err(zn_sql::DbError::Money { state, .. }) => {
                let (n, word) = match state {
                    MoneyState::Mixed => (0, "mixed"),
                    MoneyState::Decimals => (1, "decimals"),
                    MoneyState::NoCurrency => (2, "no_currency"),
                    MoneyState::Fit => return Err(format!("currency[{i}]: a fit raised").into()),
                };
                refused[n] += 1;
                Some(word.to_owned())
            }
            Err(e) => return Err(format!("currency[{i}]: {e}").into()),
            Ok(_) => {
                let row = values(&tx, "formula_record", &["r_text"], &[record]).await?;
                match row.first().and_then(|r| r.first()) {
                    Some(Some(Value::Text(s))) => Some(s.clone()),
                    _ => None,
                }
            }
        };
        if got != text_of(&case["expect"]) {
            wrong.push(format!("currency[{i}] {case}: got {got:?}"));
        }
        tx.rollback().await?;
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    // Each refusal of the vectors was met, so none passed by an accident of the fixture.
    assert!(refused.iter().all(|n| *n > 0), "{refused:?}");
    Ok(())
}

#[tokio::test]
async fn every_fit_vector_is_stored_or_refused_as_written() -> Result {
    let all = vectors();
    let cases = all["fit"].as_array().unwrap();
    assert!(cases.len() >= 80, "{}", cases.len());
    let t = TestDb::new("sql", &vector_setup(&[])).await?;
    money_functions(&t).await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut wrong = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let value = case["value"].as_str().unwrap();
        let decimals = case["decimals"].as_i64().unwrap();
        let got = match c
            .query_one(
                "SELECT zn_money_fit($1::text::numeric, $2::int8, 0)::text",
                &[&value, &decimals],
            )
            .await
        {
            Ok(row) => row.get::<_, Option<String>>(0),
            Err(e) => match zn_sql::DbError::from(e) {
                zn_sql::DbError::Money {
                    state: MoneyState::Fit,
                    at: Some(0),
                    ..
                } => Some("refused".to_owned()),
                other => return Err(format!("fit[{i}]: {other}").into()),
            },
        };
        if got.as_deref() != case["expect"].as_str() {
            wrong.push(format!("fit[{i}] {case}: got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}
