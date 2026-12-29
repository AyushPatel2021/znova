//! Money in rendered statements (docs/decisions.md 7.20): the currency cut inside its fence in
//! every mode, the sums' currency checks, the fit of every insert and update form, the re-fit of a
//! currency switch, and every refusal before anything is sent.

#![allow(clippy::unnecessary_wraps)]

use super::*;
use crate::query::{CurrencyTable, Fit, Mix, Money, Rounding, Rows, Scale, Sum};

fn c(alias: &str, column: &str) -> Expr {
    Expr::col(col(alias, column))
}

fn dec(x: &str) -> Option<Value> {
    Some(Value::Decimal(x.into()))
}

fn currencies() -> CurrencyTable {
    CurrencyTable {
        table: id("base_currency"),
        decimals: id("decimals"),
    }
}

fn money(alias: &str, value: Expr) -> Expr {
    Expr::Money(Box::new(Money {
        currency: col(alias, "currency"),
        table: currencies(),
        value,
    }))
}

fn cut(arg: Expr, mode: Rounding) -> Expr {
    Expr::Round {
        arg: Box::new(arg),
        scale: Scale::Currency,
        mode,
    }
}

fn fit(column: &str, at: u16) -> Fit {
    Fit {
        column: id(column),
        currency: id("currency"),
        table: currencies(),
        at,
    }
}

fn line_update(columns: &[&str], values: Vec<Option<Value>>) -> Update {
    Update {
        tenant: TenantId(7),
        from: table("sales_line", "l"),
        columns: columns.iter().map(|c| id(c)).collect(),
        computed: Vec::new(),
        rows: vec![(10, values)],
        filter: Cond::True,
        old: Vec::new(),
        money: vec![fit("charge", 2)],
    }
}

fn line_insert(columns: &[&str], rows: Vec<Vec<Option<Value>>>, returning: &[&str]) -> Insert {
    Insert {
        tenant: TenantId(7),
        table: id("sales_line"),
        alias: id("t0"),
        columns: columns.iter().map(|c| id(c)).collect(),
        computed: Vec::new(),
        rows,
        returning: returning.iter().map(|c| id(c)).collect(),
        money: vec![fit("charge", 2)],
    }
}

fn sum(owner: Option<Col>) -> Expr {
    Expr::Sum(Box::new(Sum {
        rows: Rows::Children {
            from: table("sales_line", "f1"),
            inverse: id("order"),
        },
        of: c("f1", "charge"),
        mix: Some(Mix {
            term: id("currency"),
            owner,
        }),
    }))
}

fn order_recompute(set: Vec<(Ident, Expr)>) -> Recompute {
    Recompute {
        tenant: TenantId(7),
        from: table("sales_order", "t0"),
        set,
        rows: Cond::In {
            col: col("t0", "id"),
            values: vec![Value::Int(1)],
            negated: false,
        },
    }
}

/// `amount` of a line update (its `qty` set to 2) computed by `e`, without fits.
fn computed(e: Expr) -> Update {
    let mut u = line_update(&["qty"], vec![dec("2")]);
    u.money.clear();
    u.computed = vec![(id("amount"), e)];
    u
}

fn sql_of(u: &Update) -> String {
    update(u).unwrap().sql
}

#[test]
fn a_currency_cut_reads_the_decimals_once_inside_its_fence() {
    let s = update(&computed(money(
        "l",
        cut(c("l", "price"), Rounding::HalfUp),
    )))
    .unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "qty" = "zn$rows"."qty", "amount" = (SELECT "#,
            r#"round("l"."price"::numeric, "zn$m1"."d") FROM (SELECT zn_money_d("zn$k1"."r") AS "d" "#,
            r#"FROM (SELECT (SELECT "zn$c2"."decimals"::int8 FROM "base_currency" AS "zn$c2" WHERE "#,
            r#""zn$c2"."tenant_id" = $1::int8 AND "zn$c2"."tenant_id" = "l"."tenant_id" AND "#,
            r#""zn$c2"."id" = "l"."currency") AS "r" OFFSET 0) AS "zn$k1" OFFSET 0) AS "zn$m1") FROM "#,
            r#"(VALUES ($2::int8, $3::numeric)) AS "zn$rows" ("id", "qty") WHERE "l"."tenant_id" = "#,
            r#"$1::int8 AND "l"."id" = "zn$rows"."id""#,
        )
    );
    assert_eq!(
        s.params,
        [Some(Value::Int(7)), Some(Value::Int(10)), dec("2")]
    );
    // Down is `trunc` with the decimals as they are; the fenced modes read 10^d and 10^-d.
    assert!(
        sql_of(&computed(money("l", cut(c("l", "price"), Rounding::Down)))).contains(
            r#"(SELECT trunc("l"."price"::numeric, "zn$m1"."d") FROM (SELECT zn_money_d("#
        )
    );
    assert_eq!(
        sql_of(&computed(money(
            "l",
            cut(c("l", "price"), Rounding::HalfEven)
        ))),
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "qty" = "zn$rows"."qty", "amount" = (SELECT (SELECT CASE "#,
            r#"WHEN abs("v" - trunc("v", "zn$m1"."d")) * 2 = zn_unit10("zn$m1"."d") AND mod(trunc("v" "#,
            r#"* zn_pow10("zn$m1"."d")), 2) = 0 THEN trunc("v", "zn$m1"."d") ELSE round("v", "#,
            r#""zn$m1"."d") END FROM (SELECT "l"."price"::numeric AS "v" OFFSET 0) AS "zn$e2") FROM "#,
            r#"(SELECT zn_money_d("zn$k1"."r") AS "d" FROM (SELECT (SELECT "zn$c3"."decimals"::int8 "#,
            r#"FROM "base_currency" AS "zn$c3" WHERE "zn$c3"."tenant_id" = $1::int8 AND "#,
            r#""zn$c3"."tenant_id" = "l"."tenant_id" AND "zn$c3"."id" = "l"."currency") AS "r" OFFSET "#,
            r#"0) AS "zn$k1" OFFSET 0) AS "zn$m1") FROM (VALUES ($2::int8, $3::numeric)) AS "zn$rows" "#,
            r#"("id", "qty") WHERE "l"."tenant_id" = $1::int8 AND "l"."id" = "zn$rows"."id""#,
        )
    );
    assert!(
        sql_of(&computed(money("l", cut(c("l", "price"), Rounding::Up)))).contains(concat!(
            r#"(SELECT trunc("v", "zn$m1"."d") + sign("v" - trunc("v", "zn$m1"."d")) * "#,
            r#"zn_unit10("zn$m1"."d") FROM"#
        ))
    );
    let quotient = Expr::Div {
        num: Box::new(c("l", "price")),
        den: Box::new(c("l", "qty")),
        scale: Scale::Currency,
        mode: Rounding::HalfEven,
    };
    assert_eq!(
        sql_of(&computed(money("l", quotient))),
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "qty" = "zn$rows"."qty", "amount" = (SELECT (SELECT ("q" "#,
            r#"+ CASE WHEN abs("r") * 2 > abs("d") OR (abs("r") * 2 = abs("d") AND mod("q", 2) <> 0) "#,
            r#"THEN sign("n") * sign("d") ELSE 0 END) * zn_unit10("zn$m1"."d") FROM (SELECT div("n", "#,
            r#""d") AS "q", mod("n", "d") AS "r", "n", "d" FROM (SELECT "l"."price"::numeric * "#,
            r#"zn_pow10("zn$m1"."d") AS "n", NULLIF("zn$rows"."qty"::numeric, 0) AS "d" OFFSET 0) AS "#,
            r#""zn$e2" OFFSET 0) AS "zn$f2") FROM (SELECT zn_money_d("zn$k1"."r") AS "d" FROM (SELECT "#,
            r#"(SELECT "zn$c3"."decimals"::int8 FROM "base_currency" AS "zn$c3" WHERE "#,
            r#""zn$c3"."tenant_id" = $1::int8 AND "zn$c3"."tenant_id" = "l"."tenant_id" AND "#,
            r#""zn$c3"."id" = "l"."currency") AS "r" OFFSET 0) AS "zn$k1" OFFSET 0) AS "zn$m1") FROM "#,
            r#"(VALUES ($2::int8, $3::numeric)) AS "zn$rows" ("id", "qty") WHERE "l"."tenant_id" = "#,
            r#"$1::int8 AND "l"."id" = "zn$rows"."id""#,
        )
    );
}

#[test]
fn the_innermost_money_gives_a_cut_its_currency() {
    let inner = money("l", cut(c("l", "qty"), Rounding::Down));
    let e = money(
        "l",
        Expr::Add(
            Box::new(cut(c("l", "price"), Rounding::HalfUp)),
            Box::new(inner),
        ),
    );
    assert_eq!(
        sql_of(&computed(e)),
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "qty" = "zn$rows"."qty", "amount" = (SELECT "#,
            r#"(round("l"."price"::numeric, "zn$m1"."d") + (SELECT trunc("zn$rows"."qty"::numeric, "#,
            r#""zn$m2"."d") FROM (SELECT zn_money_d("zn$k2"."r") AS "d" FROM (SELECT (SELECT "#,
            r#""zn$c3"."decimals"::int8 FROM "base_currency" AS "zn$c3" WHERE "zn$c3"."tenant_id" = "#,
            r#"$1::int8 AND "zn$c3"."tenant_id" = "l"."tenant_id" AND "zn$c3"."id" = "l"."currency") "#,
            r#"AS "r" OFFSET 0) AS "zn$k2" OFFSET 0) AS "zn$m2")) FROM (SELECT zn_money_d("zn$k1"."r") "#,
            r#"AS "d" FROM (SELECT (SELECT "zn$c4"."decimals"::int8 FROM "base_currency" AS "zn$c4" "#,
            r#"WHERE "zn$c4"."tenant_id" = $1::int8 AND "zn$c4"."tenant_id" = "l"."tenant_id" AND "#,
            r#""zn$c4"."id" = "l"."currency") AS "r" OFFSET 0) AS "zn$k1" OFFSET 0) AS "zn$m1") FROM "#,
            r#"(VALUES ($2::int8, $3::numeric)) AS "zn$rows" ("id", "qty") WHERE "l"."tenant_id" = "#,
            r#"$1::int8 AND "l"."id" = "zn$rows"."id""#,
        )
    );
    // An update that writes the currency cuts to the new one.
    let mut u = computed(money("l", cut(c("l", "price"), Rounding::HalfUp)));
    u.columns = vec![id("currency")];
    u.rows = vec![(10, vec![Some(Value::Int(9))])];
    assert_eq!(
        sql_of(&u),
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "currency" = "zn$rows"."currency", "amount" = (SELECT "#,
            r#"round("l"."price"::numeric, "zn$m1"."d") FROM (SELECT zn_money_d("zn$k1"."r") AS "d" "#,
            r#"FROM (SELECT (SELECT "zn$c2"."decimals"::int8 FROM "base_currency" AS "zn$c2" WHERE "#,
            r#""zn$c2"."tenant_id" = $1::int8 AND "zn$c2"."tenant_id" = "l"."tenant_id" AND "#,
            r#""zn$c2"."id" = "zn$rows"."currency") AS "r" OFFSET 0) AS "zn$k1" OFFSET 0) AS "zn$m1") "#,
            r#"FROM (VALUES ($2::int8, $3::int8)) AS "zn$rows" ("id", "currency") WHERE "#,
            r#""l"."tenant_id" = $1::int8 AND "l"."id" = "zn$rows"."id""#,
        )
    );
}

#[test]
fn a_currency_cut_outside_money_is_refused() {
    let quotient = Expr::Div {
        num: Box::new(c("l", "price")),
        den: Box::new(c("l", "qty")),
        scale: Scale::Currency,
        mode: Rounding::Down,
    };
    for e in [cut(c("l", "price"), Rounding::HalfUp), quotient] {
        let refused = update(&computed(e)).unwrap_err();
        assert_eq!(refused, RenderError::NoDecimals);
        assert_eq!(refused.code(), "ZN-S360");
    }
    let mut r = order_recompute(vec![(id("total"), cut(c("t0", "net"), Rounding::Floor))]);
    assert_eq!(recompute(&r), Err(RenderError::NoDecimals));
    r.set[0].1 = money("t0", cut(c("t0", "net"), Rounding::Floor));
    assert!(recompute(&r).is_ok());
}

#[test]
fn money_charges_a_node_and_two_fences() {
    // 16 money roots: 32 fences, the most an expression may hold; a 17th is one fence pair over.
    let chain = |n: usize| {
        let mut e = money("l", c("l", "price"));
        for _ in 1..n {
            e = Expr::Add(Box::new(e), Box::new(money("l", c("l", "price"))));
        }
        e
    };
    assert!(update(&computed(chain(16))).is_ok());
    assert_eq!(
        update(&computed(chain(17))),
        Err(RenderError::ExprTooLarge {
            what: "fenced subqueries in one expression",
            max: 32,
        })
    );
}

#[test]
fn a_sum_checks_the_currency_of_every_row() {
    let r = order_recompute(vec![
        (
            id("total"),
            money(
                "t0",
                cut(sum(Some(col("t0", "currency"))), Rounding::HalfUp),
            ),
        ),
        (
            id("charges"),
            Expr::Round {
                arg: Box::new(sum(None)),
                scale: Scale::Digits(2),
                mode: Rounding::HalfUp,
            },
        ),
    ]);
    assert_eq!(
        recompute(&r).unwrap().sql,
        concat!(
            r#"UPDATE "sales_order" AS "zn$a" SET "total" = "zn$c"."v0", "charges" = "zn$c"."v1" FROM "#,
            r#"(SELECT "t0"."id", (SELECT round((SELECT CASE WHEN "#,
            r#"zn_money_mixed(bool_and("f1"."currency" = "t0"."currency") IS FALSE, "t0"."id", 0) = 0 "#,
            r#"THEN coalesce(sum("f1"."charge"::numeric), 0) END FROM "sales_line" AS "f1" WHERE "#,
            r#""f1"."tenant_id" = $1::int8 AND "f1"."tenant_id" = "t0"."tenant_id" AND "f1"."order" = "#,
            r#""t0"."id"), "zn$m1"."d") FROM (SELECT zn_money_d("zn$k1"."r") AS "d" FROM (SELECT "#,
            r#"(SELECT "zn$c2"."decimals"::int8 FROM "base_currency" AS "zn$c2" WHERE "#,
            r#""zn$c2"."tenant_id" = $1::int8 AND "zn$c2"."tenant_id" = "t0"."tenant_id" AND "#,
            r#""zn$c2"."id" = "t0"."currency") AS "r" OFFSET 0) AS "zn$k1" OFFSET 0) AS "zn$m1") AS "#,
            r#""v0", round((SELECT CASE WHEN zn_money_mixed(count(DISTINCT "f1"."currency") > 1, "#,
            r#""t0"."id", 1) = 0 THEN coalesce(sum("f1"."charge"::numeric), 0) END FROM "sales_line" "#,
            r#"AS "f1" WHERE "f1"."tenant_id" = $1::int8 AND "f1"."tenant_id" = "t0"."tenant_id" AND "#,
            r#""f1"."order" = "t0"."id"), 2) AS "v1" FROM "sales_order" AS "t0" WHERE "t0"."tenant_id" "#,
            r#"= $1::int8 AND "t0"."id" = ANY($2::int8[])) AS "zn$c" WHERE "zn$a"."tenant_id" = "#,
            r#"$1::int8 AND "zn$a"."id" = "zn$c"."id" AND ("zn$a"."total", "zn$a"."charges") IS "#,
            r#"DISTINCT FROM ("zn$c"."v0", "zn$c"."v1") RETURNING "zn$a"."id""#,
        )
    );
}

#[test]
fn every_insert_form_fits_its_money() {
    let nine = Some(Value::Int(9));
    let one = line_insert(
        &["currency", "charge"],
        vec![vec![nine.clone(), dec("1.5")]],
        &[],
    );
    assert_eq!(
        insert(&one).unwrap().sql,
        concat!(
            r#"INSERT INTO "sales_line" ("tenant_id", "currency", "charge") SELECT $1::int8, "#,
            r#""zn$rows"."currency", zn_money_fit("zn$rows"."charge"::numeric, (SELECT "#,
            r#""zn$c1"."decimals"::int8 FROM "base_currency" AS "zn$c1" WHERE "zn$c1"."tenant_id" = "#,
            r#"$1::int8 AND "zn$c1"."id" = "zn$rows"."currency"), 2) FROM (VALUES (1::int8, $2::int8, "#,
            r#"$3::numeric)) AS "zn$rows" ("zn$n", "currency", "charge")"#,
        )
    );
    let numbered = line_insert(
        &["currency", "charge"],
        vec![vec![nine.clone(), dec("1.5")], vec![None, dec("2")]],
        &["id"],
    );
    assert_eq!(
        insert(&numbered).unwrap().sql,
        concat!(
            r#"MERGE INTO "sales_line" USING (VALUES (1::int8, $2::int8, $3::numeric), (2::int8, NULL, "#,
            r#"$4::numeric)) AS "zn$rows" ("zn$n", "currency", "charge") ON FALSE WHEN NOT MATCHED "#,
            r#"THEN INSERT ("tenant_id", "currency", "charge") VALUES ($1::int8, "zn$rows"."currency", "#,
            r#"zn_money_fit("zn$rows"."charge"::numeric, (SELECT "zn$c1"."decimals"::int8 FROM "#,
            r#""base_currency" AS "zn$c1" WHERE "zn$c1"."tenant_id" = $1::int8 AND "zn$c1"."id" = "#,
            r#""zn$rows"."currency"), 2)) RETURNING "zn$rows"."zn$n", "sales_line"."id""#,
        )
    );
    // No currency written: none, so a value is refused there (`ZNM04`) and a null passes.
    assert_eq!(
        insert(&line_insert(&["charge"], vec![vec![dec("1.5")]], &["id"]))
            .unwrap()
            .sql,
        concat!(
            r#"INSERT INTO "sales_line" ("tenant_id", "charge") SELECT $1::int8, "#,
            r#"zn_money_fit("zn$rows"."charge"::numeric, (SELECT "zn$c1"."decimals"::int8 FROM "#,
            r#""base_currency" AS "zn$c1" WHERE "zn$c1"."tenant_id" = $1::int8 AND "zn$c1"."id" = "#,
            r#"NULL::int8), 2) FROM (VALUES (1::int8, $2::numeric)) AS "zn$rows" ("zn$n", "charge") "#,
            r#"RETURNING 1::int8 AS "zn$n", "id""#,
        )
    );
    // A computed money column: its formula, then its fit.
    let mut q = line_insert(&["currency", "qty"], vec![vec![nine, dec("1.5")]], &[]);
    q.computed = vec![(
        id("charge"),
        money("t0", cut(c("t0", "qty"), Rounding::HalfUp)),
    )];
    assert_eq!(
        insert(&q).unwrap().sql,
        concat!(
            r#"INSERT INTO "sales_line" ("tenant_id", "currency", "qty", "charge") SELECT $1::int8, "#,
            r#""zn$rows"."currency", "zn$rows"."qty", zn_money_fit((SELECT "#,
            r#"round("zn$rows"."qty"::numeric, "zn$m1"."d") FROM (SELECT zn_money_d("zn$k1"."r") AS "#,
            r#""d" FROM (SELECT (SELECT "zn$c2"."decimals"::int8 FROM "base_currency" AS "zn$c2" WHERE "#,
            r#""zn$c2"."tenant_id" = $1::int8 AND "zn$c2"."id" = "zn$rows"."currency") AS "r" OFFSET "#,
            r#"0) AS "zn$k1" OFFSET 0) AS "zn$m1")::numeric, (SELECT "zn$c3"."decimals"::int8 FROM "#,
            r#""base_currency" AS "zn$c3" WHERE "zn$c3"."tenant_id" = $1::int8 AND "zn$c3"."id" = "#,
            r#""zn$rows"."currency"), 2) FROM (VALUES (1::int8, $2::int8, $3::numeric)) AS "zn$rows" "#,
            r#"("zn$n", "currency", "qty")"#,
        )
    );
}

#[test]
fn an_update_fits_what_it_writes_and_refits_what_it_leaves() {
    assert_eq!(
        sql_of(&line_update(&["charge"], vec![dec("1.5")])),
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "charge" = zn_money_fit("zn$rows"."charge"::numeric, "#,
            r#"(SELECT "zn$c1"."decimals"::int8 FROM "base_currency" AS "zn$c1" WHERE "#,
            r#""zn$c1"."tenant_id" = $1::int8 AND "zn$c1"."tenant_id" = "l"."tenant_id" AND "#,
            r#""zn$c1"."id" = "l"."currency"), 2) FROM (VALUES ($2::int8, $3::numeric)) AS "zn$rows" "#,
            r#"("id", "charge") WHERE "l"."tenant_id" = $1::int8 AND "l"."id" = "zn$rows"."id""#,
        )
    );
    // The currency alone: the stored charge re-fitted to the new currency.
    assert_eq!(
        sql_of(&line_update(&["currency"], vec![Some(Value::Int(9))])),
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "currency" = "zn$rows"."currency", "charge" = "#,
            r#"zn_money_fit("l"."charge"::numeric, (SELECT "zn$c1"."decimals"::int8 FROM "#,
            r#""base_currency" AS "zn$c1" WHERE "zn$c1"."tenant_id" = $1::int8 AND "zn$c1"."tenant_id" "#,
            r#"= "l"."tenant_id" AND "zn$c1"."id" = "zn$rows"."currency"), 2) FROM (VALUES ($2::int8, "#,
            r#"$3::int8)) AS "zn$rows" ("id", "currency") WHERE "l"."tenant_id" = $1::int8 AND "#,
            r#""l"."id" = "zn$rows"."id""#,
        )
    );
    // Both, with the values before: the new charge fitted to the new currency.
    let mut q = line_update(&["currency", "charge"], vec![Some(Value::Int(9)), dec("1")]);
    q.old = vec![id("charge")];
    assert_eq!(
        sql_of(&q),
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "currency" = "zn$rows"."currency", "charge" = "#,
            r#"zn_money_fit("zn$rows"."charge"::numeric, (SELECT "zn$c1"."decimals"::int8 FROM "#,
            r#""base_currency" AS "zn$c1" WHERE "zn$c1"."tenant_id" = $1::int8 AND "zn$c1"."tenant_id" "#,
            r#"= "l"."tenant_id" AND "zn$c1"."id" = "zn$rows"."currency"), 2) FROM (VALUES ($2::int8, "#,
            r#"$3::int8, $4::numeric)) AS "zn$rows" ("id", "currency", "charge") WHERE "l"."tenant_id" "#,
            r#"= $1::int8 AND "l"."id" = "zn$rows"."id" RETURNING WITH (OLD AS "zn$old") "#,
            r#""zn$old"."id", "zn$old"."charge""#,
        )
    );
    // A computed money column, fitted to the stored currency.
    let mut q = line_update(&["qty"], vec![dec("2")]);
    q.computed = vec![(
        id("charge"),
        Expr::Mul(Box::new(c("l", "qty")), Box::new(c("l", "price"))),
    )];
    assert_eq!(
        sql_of(&q),
        concat!(
            r#"UPDATE "sales_line" AS "l" SET "qty" = "zn$rows"."qty", "charge" = "#,
            r#"zn_money_fit(("zn$rows"."qty"::numeric * "l"."price"::numeric)::numeric, (SELECT "#,
            r#""zn$c1"."decimals"::int8 FROM "base_currency" AS "zn$c1" WHERE "zn$c1"."tenant_id" = "#,
            r#"$1::int8 AND "zn$c1"."tenant_id" = "l"."tenant_id" AND "zn$c1"."id" = "l"."currency"), "#,
            r#"2) FROM (VALUES ($2::int8, $3::numeric)) AS "zn$rows" ("id", "qty") WHERE "#,
            r#""l"."tenant_id" = $1::int8 AND "l"."id" = "zn$rows"."id""#,
        )
    );
    // Neither the money nor its currency written: nothing to fit.
    assert!(!sql_of(&line_update(&["qty"], vec![dec("2")])).contains("zn_money_fit"));
}

#[test]
fn a_misused_fit_is_refused_before_sending() {
    let misuse = |column: &str, why| RenderError::ComputedMisuse {
        column: column.to_owned(),
        why,
    };
    let with = |fits: Vec<Fit>| {
        let mut q = line_update(&["charge"], vec![dec("1")]);
        q.money = fits;
        update(&q)
    };
    assert_eq!(
        with(vec![fit("id", 0)]),
        Err(RenderError::SystemColumn("id".into()))
    );
    assert_eq!(
        with(vec![fit("charge", 0), fit("charge", 1)]),
        Err(RenderError::DuplicateName("charge".into()))
    );
    let mut own = fit("charge", 0);
    own.currency = id("charge");
    assert_eq!(
        with(vec![own]),
        Err(misuse("charge", "is fitted to itself as its currency"))
    );
    for system in ["id", "tenant_id"] {
        let mut f = fit("charge", 0);
        f.currency = id(system);
        assert_eq!(
            with(vec![f]),
            Err(misuse(
                "charge",
                "is fitted to a system column as its currency"
            ))
        );
    }
    // An insert fits only what it writes.
    let q = line_insert(&["currency", "qty"], vec![vec![None, dec("1")]], &[]);
    let refused = insert(&q).unwrap_err();
    assert_eq!(
        refused,
        misuse("charge", "is fitted but the insert does not write it")
    );
    assert_eq!(refused.code(), "ZN-S312");
}

fn recut_of(fits: Vec<Fit>, rows: u32) -> crate::query::RecutPage {
    crate::query::RecutPage {
        tenant: TenantId(7),
        table: id("sales_line"),
        fits,
        after: 40,
        rows,
    }
}

#[test]
fn a_recut_page_reads_without_a_lock_and_rechecks_what_it_recuts() {
    // The read takes no row lock (#939): the `UPDATE` locks only the rows it re-cuts, each
    // re-tested on the target row with its own currency's decimals and cut from its own value.
    let s = recut_page(&recut_of(vec![fit("charge", 0)], 500)).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"WITH "zn$p" AS MATERIALIZED (SELECT "zn$r"."id", "zn$r"."charge" AS "v0", (SELECT "#,
            r#""zn$c1"."decimals"::int8 FROM "base_currency" AS "zn$c1" WHERE "zn$c1"."tenant_id" = "#,
            r#"$1::int8 AND "zn$c1"."tenant_id" = "zn$r"."tenant_id" AND "zn$c1"."id" = "#,
            r#""zn$r"."currency") AS "d0" FROM "sales_line" AS "zn$r" WHERE "zn$r"."tenant_id" = "#,
            r#"$1::int8 AND "zn$r"."id" > $2::int8 ORDER BY "zn$r"."id" LIMIT $3::int8), "zn$u" AS "#,
            r#"(UPDATE "sales_line" AS "zn$a" SET "charge" = coalesce((SELECT CASE WHEN "zn$k2"."d" "#,
            r#"BETWEEN 0 AND 18 AND scale("zn$a"."charge") > "zn$k2"."d" THEN CASE WHEN "#,
            r#"round("zn$a"."charge", "zn$k2"."d"::int4) = "zn$a"."charge" THEN round("zn$a"."charge", "#,
            r#""zn$k2"."d"::int4) END END FROM (SELECT (SELECT "zn$c3"."decimals"::int8 FROM "#,
            r#""base_currency" AS "zn$c3" WHERE "zn$c3"."tenant_id" = $1::int8 AND "zn$c3"."tenant_id" "#,
            r#"= "zn$a"."tenant_id" AND "zn$c3"."id" = "zn$a"."currency") AS "d") AS "zn$k2"), "#,
            r#""zn$a"."charge") FROM "zn$p" WHERE "zn$a"."tenant_id" = $1::int8 AND "zn$a"."id" = "#,
            r#""zn$p"."id" AND (CASE WHEN "zn$p"."d0" BETWEEN 0 AND 18 AND scale("zn$p"."v0") > "#,
            r#""zn$p"."d0" THEN round("zn$p"."v0", "zn$p"."d0"::int4) = "zn$p"."v0" ELSE false END) AND "#,
            r#"((SELECT CASE WHEN "zn$k4"."d" BETWEEN 0 AND 18 AND scale("zn$a"."charge") > "zn$k4"."d" "#,
            r#"THEN CASE WHEN round("zn$a"."charge", "zn$k4"."d"::int4) = "zn$a"."charge" THEN "#,
            r#"round("zn$a"."charge", "zn$k4"."d"::int4) END END FROM (SELECT (SELECT "#,
            r#""zn$c5"."decimals"::int8 FROM "base_currency" AS "zn$c5" WHERE "zn$c5"."tenant_id" = "#,
            r#"$1::int8 AND "zn$c5"."tenant_id" = "zn$a"."tenant_id" AND "zn$c5"."id" = "#,
            r#""zn$a"."currency") AS "d") AS "zn$k4") IS NOT NULL) RETURNING 1) SELECT (SELECT "#,
            r#"max("id") FROM "zn$p"), (SELECT count(*) FROM "zn$p"), (SELECT count(*) FROM "zn$u"), "#,
            r#"(SELECT count(*) FROM "zn$p" WHERE "zn$p"."v0" IS NOT NULL AND NOT CASE WHEN "zn$p"."d0" "#,
            r#"BETWEEN 0 AND 18 AND scale("zn$p"."v0") IS NOT NULL THEN round("zn$p"."v0", "#,
            r#""zn$p"."d0"::int4) = "zn$p"."v0" ELSE false END)"#,
        )
    );
    assert_eq!(
        s.params,
        [
            Some(Value::Int(7)),
            Some(Value::Int(40)),
            Some(Value::Int(500))
        ]
    );
    // Two fits: two values read, two set, either re-cut writes the row (re-tested on the target
    // with each its own currency), one count each.
    let mut amount = fit("amount", 1);
    amount.currency = id("other_currency");
    let two = recut_page(&recut_of(vec![fit("charge", 0), amount], 1))
        .unwrap()
        .sql;
    for part in [
        r#""zn$r"."amount" AS "v1", (SELECT "zn$c2"."decimals"::int8"#,
        r#""zn$c2"."id" = "zn$r"."other_currency") AS "d1""#,
        r#""zn$a"."charge"), "amount" = coalesce((SELECT CASE WHEN"#,
        r#"ELSE false END OR CASE WHEN "zn$p"."d1" BETWEEN"#,
        r#"IS NOT NULL OR (SELECT CASE WHEN"#,
        r#""zn$a"."other_currency") AS "d")"#,
        r#"(SELECT count(*) FROM "zn$p" WHERE "zn$p"."v1" IS NOT NULL AND NOT"#,
    ] {
        assert!(two.contains(part), "{part}: {two}");
    }
}

#[test]
fn a_recut_page_is_refused_before_sending() {
    let code = |q| recut_page(&q).err().map(|e| e.code());
    assert_eq!(code(recut_of(vec![], 10)), Some("ZN-S302"));
    assert_eq!(code(recut_of(vec![fit("charge", 0)], 0)), Some("ZN-S302"));
    assert!(recut_page(&recut_of(vec![fit("charge", 0)], MAX_LIMIT)).is_ok());
    assert_eq!(
        recut_page(&recut_of(vec![fit("charge", 0)], MAX_LIMIT + 1)),
        Err(RenderError::LimitTooHigh {
            limit: MAX_LIMIT + 1,
            max: MAX_LIMIT,
        })
    );
    assert_eq!(code(recut_of(vec![fit("id", 0)], 10)), Some("ZN-S305"));
    assert_eq!(
        code(recut_of(vec![fit("charge", 0), fit("charge", 1)], 10)),
        Some("ZN-S304")
    );
}

#[test]
fn a_recut_answer_is_one_row_of_integers() {
    let int = |n: i64| Some(Value::Int(n));
    assert_eq!(
        crate::render::money::recut_answer(&[vec![int(9), int(3), int(1), int(2)]], 1).unwrap(),
        crate::query::Recut {
            last: Some(9),
            rows: 3,
            recut: 1,
            unfit: vec![2],
        }
    );
    assert_eq!(
        crate::render::money::recut_answer(&[vec![None, int(0), int(0), int(0), int(0)]], 2)
            .unwrap()
            .last,
        None
    );
    for (rows, fits) in [
        (vec![], 1),
        (vec![vec![int(9), int(3), int(1), int(2)]; 2], 1),
        (vec![vec![int(9), int(3), int(1)]], 1),
        (
            vec![vec![Some(Value::Text("9".into())), int(3), int(1), int(2)]],
            1,
        ),
        (vec![vec![int(9), None, int(1), int(2)]], 1),
        (vec![vec![int(9), int(3), int(-1), int(2)]], 1),
        (vec![vec![int(9), int(3), int(1), dec("2")]], 1),
    ] {
        let e = crate::render::money::recut_answer(&rows, fits).unwrap_err();
        assert_eq!(e.code(), "ZN-S322", "{rows:?}");
    }
}
