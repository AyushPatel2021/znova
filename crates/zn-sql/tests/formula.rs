//! Formula computes against Postgres 18 as `zn_app` (row-level security on): the digits of every
//! node and rounding mode checked against exact integer arithmetic done here, same-row formulas
//! inside the insert and update that write their inputs, `Recompute` of sums, and tenant isolation
//! of related values and sums.
//!
//! The operand cases are a hand-built table for now; the shared vector file of the formula
//! specification replaces it (contracts-next 1.6) and this test then reads that file.

#![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

#[path = "common/formula.rs"]
mod fixture;

use std::error::Error;

use fixture::{col, id, setup, table};
use zn_sql::query::{
    Cond, Expr, Insert, Recompute, Related, Rounding, Rows, Select, Stored, Sum, TenantId, Update,
    Value,
};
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

// ---- exact reference arithmetic: a decimal is an integer count of 10^-scale units ----

#[derive(Debug, Clone, Copy, PartialEq)]
struct Dec {
    units: i128,
    scale: u32,
}

fn pow10(n: u32) -> i128 {
    10_i128.pow(n)
}

fn dec(s: &str) -> Dec {
    let (neg, digits) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s),
    };
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    let units: i128 = format!("{int}{frac}").parse().unwrap();
    Dec {
        units: if neg { -units } else { units },
        scale: u32::try_from(frac.len()).unwrap(),
    }
}

/// Postgres's `numeric::text`: exactly `scale` decimals, `-` only for a non-zero value.
fn text(d: Dec) -> String {
    let digits = d.units.unsigned_abs().to_string();
    let scale = usize::try_from(d.scale).unwrap();
    let padded = format!("{digits:0>width$}", width = scale + 1);
    let (int, frac) = padded.split_at(padded.len() - scale);
    let sign = if d.units < 0 { "-" } else { "" };
    if scale == 0 {
        format!("{sign}{int}")
    } else {
        format!("{sign}{int}.{frac}")
    }
}

fn aligned(a: Dec, b: Dec) -> (i128, i128, u32) {
    let scale = a.scale.max(b.scale);
    (
        a.units * pow10(scale - a.scale),
        b.units * pow10(scale - b.scale),
        scale,
    )
}

fn r_add(a: Dec, b: Dec) -> Dec {
    let (x, y, scale) = aligned(a, b);
    Dec {
        units: x + y,
        scale,
    }
}

fn r_sub(a: Dec, b: Dec) -> Dec {
    let (x, y, scale) = aligned(a, b);
    Dec {
        units: x - y,
        scale,
    }
}

fn r_mul(a: Dec, b: Dec) -> Dec {
    Dec {
        units: a.units * b.units,
        scale: a.scale + b.scale,
    }
}

/// `n / d` (`d` not zero) cut to an integer by `mode`.
fn cut(n: i128, d: i128, mode: Rounding) -> i128 {
    let (q, r) = (n / d, n % d);
    if r == 0 {
        return q;
    }
    let away = n.signum() * d.signum();
    let (twice, whole) = (2 * r.abs(), d.abs());
    let step = match mode {
        Rounding::Down => false,
        Rounding::Up => true,
        Rounding::Floor => away < 0,
        Rounding::Ceiling => away > 0,
        Rounding::HalfUp => twice >= whole,
        Rounding::HalfEven => twice > whole || (twice == whole && q % 2 != 0),
    };
    if step { q + away } else { q }
}

fn r_div(a: Dec, b: Dec, scale: u32, mode: Rounding) -> Option<Dec> {
    (b.units != 0).then(|| Dec {
        units: cut(
            a.units * pow10(scale + b.scale),
            b.units * pow10(a.scale),
            mode,
        ),
        scale,
    })
}

fn r_round(a: Dec, scale: u32, mode: Rounding) -> Dec {
    let units = if a.scale <= scale {
        a.units * pow10(scale - a.scale)
    } else {
        cut(a.units, pow10(a.scale - scale), mode)
    };
    Dec { units, scale }
}

// ---- the cases ----

/// Deterministic pseudo-random decimals: up to 7 digits, scale 0-3, either sign.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn dec(&mut self) -> String {
        let units = i128::from(self.next() % 2_000_001) - 1_000_000;
        let scale = u32::try_from(self.next() % 4).unwrap();
        text(Dec { units, scale })
    }
}

type Pair = (Option<String>, Option<String>);

fn some(s: &str) -> Option<String> {
    Some(s.to_owned())
}

/// Division operands for results at `scale`: random pairs, forced ties at that scale (an odd
/// numerator over `2 * 10^scale`), fractional and negative divisors, zero results, a zero divisor
/// and NULL operands.
fn div_pairs(rng: &mut Lcg, scale: u32) -> Vec<Pair> {
    let mut pairs: Vec<Pair> = (0..24)
        .map(|_| (Some(rng.dec()), Some(rng.dec())))
        .collect();
    let tie = text(Dec {
        units: 2 * pow10(scale),
        scale: 0,
    });
    let negative_tie = text(Dec {
        units: -2 * pow10(scale),
        scale: 0,
    });
    for odd in ["1", "-1", "3", "-3", "7", "-25"] {
        pairs.push((some(odd), Some(tie.clone())));
        pairs.push((some(odd), Some(negative_tie.clone())));
    }
    for (a, b) in [
        ("1", "3"),
        ("-1", "3"),
        ("2", "3"),
        ("-2", "-3"),
        ("1000", "0.3"),
        ("-7", "0.25"),
        ("5", "-1.5"),
        ("0.001", "-7"),
        ("0", "7"),
        ("-0.004", "1"),
        ("1", "0"),
        ("1", "0.000"),
    ] {
        pairs.push((some(a), some(b)));
    }
    pairs.push((None, some("2")));
    pairs.push((some("2"), None));
    pairs
}

/// Values to round to `scale`: random ones, forced ties at that scale (`..5` one digit further),
/// negatives that round to zero, values with fewer decimals (zero-padded) and NULL.
fn round_values(rng: &mut Lcg, scale: u32) -> Vec<Option<String>> {
    let mut values: Vec<Option<String>> = (0..24).map(|_| Some(rng.dec())).collect();
    for k in [0, 1, 2, 7, -1, -2, -8] {
        values.push(Some(text(Dec {
            units: 10 * k + if k < 0 { -5 } else { 5 },
            scale: scale + 1,
        })));
    }
    for v in ["-0.0004", "0.0004", "-0.4", "3", "-2.5", "0"] {
        values.push(some(v));
    }
    values.push(None);
    values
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

/// Checks every result against `expect`, both as decoded and as text, and that zero is never `-0`.
fn compare(
    what: &str,
    pairs: &[Pair],
    got: &[(Option<String>, Option<String>)],
    expect: &[Option<Dec>],
) {
    assert_eq!(got.len(), expect.len(), "{what}");
    for ((pair, (value, shown)), want) in pairs.iter().zip(got).zip(expect) {
        let want = want.map(text);
        assert_eq!(value, &want, "{what} {pair:?}");
        assert_eq!(shown, &want, "{what} {pair:?} (numeric::text)");
        if let Some(v) = value {
            assert!(
                !(v.starts_with('-') && v.bytes().all(|c| matches!(c, b'-' | b'0' | b'.'))),
                "{what} {pair:?}: {v}"
            );
        }
    }
}

fn both(pair: &Pair) -> Option<(Dec, Dec)> {
    Some((dec(pair.0.as_deref()?), dec(pair.1.as_deref()?)))
}

#[tokio::test]
async fn every_mode_and_scale_gives_the_exact_digits() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let mut rng = Lcg(0x5eed);
    for scale in 0..=3_u8 {
        let s = u32::from(scale);
        let pairs = div_pairs(&mut rng, s);
        let values: Vec<Pair> = round_values(&mut rng, s)
            .into_iter()
            .map(|v| (v, None))
            .collect();
        for mode in MODES {
            let what = format!("div {scale} {mode:?}");
            let e = Expr::Div {
                num: boxed(a()),
                den: boxed(b()),
                scale,
                mode,
            };
            let expect: Vec<Option<Dec>> = pairs
                .iter()
                .map(|p| both(p).and_then(|(x, y)| r_div(x, y, s, mode)))
                .collect();
            compare(&what, &pairs, &computed(&tx, e, &pairs).await?, &expect);

            let what = format!("round {scale} {mode:?}");
            let e = Expr::Round {
                arg: boxed(a()),
                scale,
                mode,
            };
            let expect: Vec<Option<Dec>> = values
                .iter()
                .map(|(v, _)| v.as_deref().map(|v| r_round(dec(v), s, mode)))
                .collect();
            compare(&what, &values, &computed(&tx, e, &values).await?, &expect);

            // A product cut to a scale: `mul` with `scale` and `mode`.
            let what = format!("mul {scale} {mode:?}");
            let e = Expr::Round {
                arg: boxed(Expr::Mul(boxed(a()), boxed(b()))),
                scale,
                mode,
            };
            let expect: Vec<Option<Dec>> = pairs
                .iter()
                .map(|p| both(p).map(|(x, y)| r_round(r_mul(x, y), s, mode)))
                .collect();
            compare(&what, &pairs, &computed(&tx, e, &pairs).await?, &expect);
        }
    }
    // Exact operators: the scale is the larger one (add, sub) or the sum (mul).
    let pairs = div_pairs(&mut rng, 2);
    for (what, e, f) in [
        (
            "add",
            Expr::Add(boxed(a()), boxed(b())),
            r_add as fn(Dec, Dec) -> Dec,
        ),
        ("sub", Expr::Sub(boxed(a()), boxed(b())), r_sub),
        ("mul", Expr::Mul(boxed(a()), boxed(b())), r_mul),
    ] {
        let expect: Vec<Option<Dec>> = pairs
            .iter()
            .map(|p| both(p).map(|(x, y)| f(x, y)))
            .collect();
        compare(what, &pairs, &computed(&tx, e, &pairs).await?, &expect);
    }
    // A literal is one parameter, exact as written.
    let one = vec![(some("2.5"), None)];
    let got = computed(
        &tx,
        Expr::Mul(boxed(a()), boxed(Expr::Lit("-0.210".into()))),
        &one,
    )
    .await?;
    assert_eq!(got, [(some("-0.5250"), some("-0.5250"))]);
    tx.rollback().await?;
    Ok(())
}

/// Beyond i128: expected digits written out (from an independent decimal implementation).
fn big_cases() -> Vec<(Expr, &'static str, &'static str, &'static str)> {
    let x = "1234567890123456789012345678901234567890.123";
    let y = "-9876543210987654321098765432109876543210.5";
    let div = |num: Expr, den: Expr, scale, mode| Expr::Div {
        num: boxed(num),
        den: boxed(den),
        scale,
        mode,
    };
    let round = |arg: Expr, scale, mode| Expr::Round {
        arg: boxed(arg),
        scale,
        mode,
    };
    let product = Expr::Mul(boxed(a()), boxed(b()));
    let tripled = Expr::Mul(boxed(a()), boxed(Expr::Lit("3".into())));
    vec![
        (
            Expr::Add(boxed(a()), boxed(b())),
            x,
            y,
            "-8641975320864197532086419753208641975320.377",
        ),
        (
            Expr::Sub(boxed(a()), boxed(b())),
            x,
            y,
            "11111111101111111110111111111011111111100.623",
        ),
        (
            product,
            x,
            y,
            "-12193263113702179522618503273386678859450544185293636133208238784788711395625659.8915",
        ),
        (
            div(a(), b(), 3, Rounding::HalfEven),
            x,
            "7",
            "176366841446208112716049382700176366841.446",
        ),
        (div(a(), b(), 2, Rounding::Floor), x, y, "-0.13"),
        (
            div(b(), a(), 30, Rounding::Ceiling),
            x,
            y,
            "-8.000000072900000663390006036849",
        ),
        (
            div(b(), a(), 0, Rounding::Up),
            "0.3",
            y,
            "-32921810703292181070329218107032921810702",
        ),
        (
            round(b(), 0, Rounding::HalfEven),
            x,
            y,
            "-9876543210987654321098765432109876543210",
        ),
        (
            round(b(), 0, Rounding::HalfUp),
            x,
            y,
            "-9876543210987654321098765432109876543211",
        ),
        (
            round(a(), 1, Rounding::Down),
            x,
            y,
            "1234567890123456789012345678901234567890.1",
        ),
        (
            round(tripled, 2, Rounding::HalfEven),
            x,
            y,
            "3703703670370370367037037036703703703670.37",
        ),
    ]
}

#[tokio::test]
async fn forty_digit_operands_stay_exact() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    for (e, p, q, want) in big_cases() {
        // One row: the plain `INSERT ... SELECT` form.
        let got = computed(&tx, e.clone(), &[(some(p), some(q))]).await?;
        assert_eq!(got, [(some(want), some(want))], "{e:?}");
    }
    tx.rollback().await?;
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
                scale: 2,
                mode: Rounding::HalfEven,
            },
        ),
        (
            id("weight"),
            Expr::Round {
                arg: boxed(Expr::Mul(boxed(weight), boxed(line("qty")))),
                scale: 3,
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
    }));
    let tags = Expr::Sum(Box::new(Sum {
        rows: Rows::Links {
            link: table("formula_order_tag", "f2"),
            source: id("source"),
            target: id("target"),
            from: table("formula_tag", "f3"),
        },
        of: Expr::col(col("f3", "weight")),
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
                scale: 2,
                mode: Rounding::HalfUp,
            },
        )],
        rows: vec![vec![d(qty), d("123.45")]],
        returning: vec![],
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
            scale: 0,
            mode,
        };
        let want: Vec<_> = divisions
            .iter()
            .map(|(_, _, w)| (some(w[m]), some(w[m])))
            .collect();
        assert_eq!(computed(&tx, e, &pairs).await?, want, "div {mode:?}");
        let e = Expr::Round {
            arg: boxed(a()),
            scale: 0,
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
