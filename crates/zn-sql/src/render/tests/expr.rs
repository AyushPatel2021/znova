//! Formula expressions: the SQL of every node and mode, substitution in inserts and updates, the
//! recompute statement, and every refusal at its limit and one above.

#![allow(clippy::unnecessary_wraps)]

use super::*;
use crate::query::{Related, Rounding, Rows, Scale, Stored, Sum};

fn c(alias: &str, column: &str) -> Expr {
    Expr::col(col(alias, column))
}

fn lit(x: &str) -> Expr {
    Expr::Lit(x.into())
}

fn add(a: Expr, b: Expr) -> Expr {
    Expr::Add(Box::new(a), Box::new(b))
}

fn sub(a: Expr, b: Expr) -> Expr {
    Expr::Sub(Box::new(a), Box::new(b))
}

fn mul(a: Expr, b: Expr) -> Expr {
    Expr::Mul(Box::new(a), Box::new(b))
}

fn round(arg: Expr, scale: u8, mode: Rounding) -> Expr {
    Expr::Round {
        arg: Box::new(arg),
        scale: Scale::Digits(scale),
        mode,
    }
}

fn div(num: Expr, den: Expr, scale: u8, mode: Rounding) -> Expr {
    Expr::Div {
        num: Box::new(num),
        den: Box::new(den),
        scale: Scale::Digits(scale),
        mode,
    }
}

fn related(column: Col, from: TableRef, value: Expr) -> Expr {
    Expr::Related(Box::new(Related {
        column,
        from,
        value,
    }))
}

fn children(alias: &str, of: Expr) -> Expr {
    Expr::Sum(Box::new(Sum {
        rows: Rows::Children {
            from: table("demo_line", alias),
            inverse: id("order"),
        },
        of,
        mix: None,
    }))
}

fn dec(x: &str) -> Option<Value> {
    Some(Value::Decimal(x.into()))
}

/// One line row (id 10) whose `qty` is set to 2, with `amount` computed by `e`.
fn upd_with(e: Expr) -> Update {
    Update {
        tenant: TenantId(7),
        from: table("demo_line", "l"),
        columns: vec![id("qty")],
        computed: vec![(id("amount"), e)],
        rows: vec![(10, vec![dec("2")])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    }
}

/// The SQL of `e` as `amount` of [`upd_with`], and the parameters after the tenant.
fn formula(e: Expr) -> (String, Vec<Option<Value>>) {
    let s = update(&upd_with(e)).unwrap();
    let head = r#"UPDATE "demo_line" AS "l" SET "qty" = "zn$rows"."qty", "amount" = "#;
    assert!(s.sql.starts_with(head), "{}", s.sql);
    let tail = " FROM (VALUES (";
    let end = s.sql.rfind(tail).unwrap();
    assert_eq!(s.params[0], Some(Value::Int(7)));
    (s.sql[head.len()..end].to_owned(), s.params[1..].to_vec())
}

fn sql(e: Expr) -> String {
    formula(e).0
}

/// The fenced form of a `round` of `"l"."price"` to 2 decimals.
fn fenced_round(cut: &str) -> String {
    format!(r#"(SELECT {cut} FROM (SELECT "l"."price"::numeric AS "v" OFFSET 0) AS "zn$e1")"#)
}

/// The form of `price / qty` to 2 decimals with the adjusted quotient `q`.
fn fenced_div(q: &str) -> String {
    format!(
        concat!(
            r#"(SELECT ({}) * 0.01 FROM (SELECT div("n", "d") AS "q", mod("n", "d") AS "r", "n", "d" "#,
            r#"FROM (SELECT "l"."price"::numeric * 100 AS "n", NULLIF("zn$rows"."qty"::numeric, 0) "#,
            r#"AS "d" OFFSET 0) AS "zn$e1" OFFSET 0) AS "zn$f1")"#
        ),
        q
    )
}

#[test]
fn columns_literals_and_exact_operators() {
    // A column the update sets reads its new value; any other the stored one.
    assert_eq!(sql(c("l", "qty")), r#""zn$rows"."qty"::numeric"#);
    assert_eq!(sql(c("l", "price")), r#""l"."price"::numeric"#);
    let (text, params) = formula(lit("-0.21"));
    assert_eq!(text, "$2::numeric");
    assert_eq!(params[0], dec("-0.21"));
    assert_eq!(
        sql(add(
            c("l", "qty"),
            sub(c("l", "price"), mul(lit("2"), c("l", "fee")))
        )),
        concat!(
            r#"("zn$rows"."qty"::numeric + ("l"."price"::numeric - ($2::numeric * "#,
            r#""l"."fee"::numeric)))"#
        )
    );
}

#[test]
fn rounding_half_up_and_down_are_inline() {
    assert_eq!(
        sql(round(c("l", "price"), 2, Rounding::HalfUp)),
        r#"round("l"."price"::numeric, 2)"#
    );
    assert_eq!(
        sql(round(c("l", "price"), 0, Rounding::Down)),
        r#"trunc("l"."price"::numeric, 0)"#
    );
}

#[test]
fn rounding_other_modes_are_fenced() {
    let t = r#"trunc("v", 2)"#;
    let cases = [
        (Rounding::Up, format!(r#"{t} + sign("v" - {t}) * 0.01"#)),
        (
            Rounding::Floor,
            format!(r#"{t} - CASE WHEN "v" < {t} THEN 0.01 ELSE 0 END"#),
        ),
        (
            Rounding::Ceiling,
            format!(r#"{t} + CASE WHEN "v" > {t} THEN 0.01 ELSE 0 END"#),
        ),
        (
            Rounding::HalfEven,
            format!(
                r#"CASE WHEN abs("v" - {t}) * 2 = 0.01 AND mod(trunc("v" * 100), 2) = 0 THEN {t} ELSE round("v", 2) END"#
            ),
        ),
    ];
    for (mode, cut) in cases {
        assert_eq!(
            sql(round(c("l", "price"), 2, mode)),
            fenced_round(&cut),
            "{mode:?}"
        );
    }
    // Scale 0: the unit is 1 and the power 1.
    assert_eq!(
        sql(round(c("l", "price"), 0, Rounding::Up)),
        r#"(SELECT trunc("v", 0) + sign("v" - trunc("v", 0)) * 1 FROM (SELECT "l"."price"::numeric AS "v" OFFSET 0) AS "zn$e1")"#
    );
}

#[test]
fn division_is_exact_in_every_mode() {
    let away = r#"sign("n") * sign("d")"#;
    let cases = [
        (Rounding::Down, r#""q""#.to_owned()),
        (
            Rounding::Up,
            format!(r#""q" + CASE WHEN "r" <> 0 THEN {away} ELSE 0 END"#),
        ),
        (
            Rounding::Floor,
            format!(r#""q" - CASE WHEN "r" <> 0 AND {away} < 0 THEN 1 ELSE 0 END"#),
        ),
        (
            Rounding::Ceiling,
            format!(r#""q" + CASE WHEN "r" <> 0 AND {away} > 0 THEN 1 ELSE 0 END"#),
        ),
        (
            Rounding::HalfUp,
            format!(r#""q" + CASE WHEN abs("r") * 2 >= abs("d") THEN {away} ELSE 0 END"#),
        ),
        (
            Rounding::HalfEven,
            format!(
                r#""q" + CASE WHEN abs("r") * 2 > abs("d") OR (abs("r") * 2 = abs("d") AND mod("q", 2) <> 0) THEN {away} ELSE 0 END"#
            ),
        ),
    ];
    for (mode, q) in cases {
        let text = sql(div(c("l", "price"), c("l", "qty"), 2, mode));
        assert_eq!(text, fenced_div(&q), "{mode:?}");
        assert!(!text.contains(" / "), "{text}");
    }
}

#[test]
fn nested_fences_are_numbered_in_order() {
    let e = round(
        div(
            round(c("l", "price"), 3, Rounding::Floor),
            c("l", "qty"),
            1,
            Rounding::Down,
        ),
        0,
        Rounding::HalfEven,
    );
    let text = sql(e);
    let at = |s: &str| text.find(s).unwrap();
    // Outer round first, then the division, then the inner round.
    assert!(at(r#""zn$e1""#) > at(r#""zn$e2""#), "{text}");
    assert!(at(r#""zn$f2""#) > at(r#""zn$e3""#), "{text}");
    assert!(!text.contains("zn$e4"), "{text}");
}

#[test]
fn related_values_are_tenant_filtered_twice() {
    let weight = related(
        col("l", "product"),
        table("demo_product", "f1"),
        c("f1", "weight"),
    );
    assert_eq!(
        sql(weight),
        concat!(
            r#"(SELECT "f1"."weight"::numeric FROM "demo_product" AS "f1" WHERE "f1"."tenant_id" = $1::int8 "#,
            r#"AND "f1"."tenant_id" = "l"."tenant_id" AND "f1"."id" = "l"."product")"#
        )
    );
    // Two hops, the ref column set by this update reads its new value.
    let factor = related(
        col("l", "qty"),
        table("demo_product", "f1"),
        related(
            col("f1", "unit"),
            table("demo_unit", "f2"),
            c("f2", "factor"),
        ),
    );
    assert_eq!(
        sql(factor),
        concat!(
            r#"(SELECT (SELECT "f2"."factor"::numeric FROM "demo_unit" AS "f2" WHERE "f2"."tenant_id" = $1::int8 "#,
            r#"AND "f2"."tenant_id" = "f1"."tenant_id" AND "f2"."id" = "f1"."unit") FROM "demo_product" AS "f1" "#,
            r#"WHERE "f1"."tenant_id" = $1::int8 AND "f1"."tenant_id" = "l"."tenant_id" AND "f1"."id" = "zn$rows"."qty")"#
        )
    );
}

#[test]
fn related_alias_errors() {
    // The ref column must be on a row in scope, never on the related table itself.
    let own = related(
        col("f1", "product"),
        table("demo_product", "f1"),
        c("f1", "weight"),
    );
    assert_eq!(
        update(&upd_with(own)),
        Err(RenderError::UnknownAlias("f1".into()))
    );
    // Shadowing the target alias.
    let shadow = related(col("l", "product"), table("demo_product", "l"), c("l", "w"));
    assert_eq!(
        update(&upd_with(shadow)),
        Err(RenderError::DuplicateName("l".into()))
    );
    // A column on an alias nobody opened.
    assert_eq!(
        update(&upd_with(c("x", "y"))),
        Err(RenderError::UnknownAlias("x".into()))
    );
}

#[test]
fn update_substitutes_new_values_and_inlines_earlier_formulas() {
    let q = Update {
        tenant: TenantId(7),
        from: table("demo_line", "l"),
        columns: vec![id("qty"), id("note")],
        computed: vec![
            (id("amount"), mul(c("l", "qty"), c("l", "price"))),
            (id("total"), add(c("l", "amount"), c("l", "note"))),
        ],
        rows: vec![(10, vec![dec("3"), None])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    };
    let s = update(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"UPDATE "demo_line" AS "l" SET "qty" = "zn$rows"."qty", "note" = NULL, "#,
            r#""amount" = ("zn$rows"."qty"::numeric * "l"."price"::numeric), "#,
            r#""total" = (("zn$rows"."qty"::numeric * "l"."price"::numeric) + NULL::numeric) "#,
            r#"FROM (VALUES ($2::int8, $3::numeric)) AS "zn$rows" ("id", "qty") "#,
            r#"WHERE "l"."tenant_id" = $1::int8 AND "l"."id" = "zn$rows"."id""#
        )
    );
    assert_eq!(
        s.params,
        [Some(Value::Int(7)), Some(Value::Int(10)), dec("3")]
    );
}

fn line_insert(rows: Vec<Vec<Option<Value>>>, returning: Vec<Ident>) -> Insert {
    Insert {
        tenant: TenantId(7),
        table: id("demo_line"),
        alias: id("t0"),
        columns: vec![id("qty"), id("price")],
        computed: vec![(id("amount"), mul(c("t0", "qty"), c("t0", "price")))],
        rows,
        returning,
        money: Vec::new(),
    }
}

#[test]
fn insert_computes_formulas_from_the_new_rows() {
    let s = insert(&line_insert(vec![vec![dec("2"), dec("1.50")]], vec![])).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"INSERT INTO "demo_line" ("tenant_id", "qty", "price", "amount") SELECT $1::int8, "#,
            r#""zn$rows"."qty", "zn$rows"."price", ("zn$rows"."qty"::numeric * "zn$rows"."price"::numeric) "#,
            r#"FROM (VALUES (1::int8, $2::numeric, $3::numeric)) AS "zn$rows" ("zn$n", "qty", "price")"#
        )
    );
    assert_eq!(s.params, [Some(Value::Int(7)), dec("2"), dec("1.50")]);
    // One row with `returning`: the plain form returns its number 1.
    let s = insert(&line_insert(vec![vec![dec("2"), None]], vec![id("id")])).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"INSERT INTO "demo_line" ("tenant_id", "qty", "price", "amount") SELECT $1::int8, "#,
            r#""zn$rows"."qty", NULL, ("zn$rows"."qty"::numeric * NULL::numeric) "#,
            r#"FROM (VALUES (1::int8, $2::numeric)) AS "zn$rows" ("zn$n", "qty") "#,
            r#"RETURNING 1::int8 AS "zn$n", "id""#
        )
    );
    // Several rows without `returning`, and no column with a value at all.
    let mut q = line_insert(vec![vec![None, None], vec![None, None]], vec![]);
    q.computed = vec![(id("amount"), lit("1"))];
    assert_eq!(
        insert(&q).unwrap().sql,
        concat!(
            r#"INSERT INTO "demo_line" ("tenant_id", "qty", "price", "amount") SELECT $1::int8, NULL, NULL, "#,
            r#"$2::numeric FROM (VALUES (1::int8), (2::int8)) AS "zn$rows" ("zn$n")"#
        )
    );
}

#[test]
fn numbered_insert_carries_the_formulas() {
    let s = insert(&line_insert(
        vec![vec![dec("2"), dec("1.50")], vec![dec("1"), None]],
        vec![id("id")],
    ))
    .unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"MERGE INTO "demo_line" USING (VALUES (1::int8, $2::numeric, $3::numeric), (2::int8, $4::numeric, NULL)) "#,
            r#"AS "zn$rows" ("zn$n", "qty", "price") ON FALSE WHEN NOT MATCHED THEN INSERT "#,
            r#"("tenant_id", "qty", "price", "amount") VALUES ($1::int8, "zn$rows"."qty", "zn$rows"."price", "#,
            r#"("zn$rows"."qty"::numeric * "zn$rows"."price"::numeric)) "#,
            r#"RETURNING "zn$rows"."zn$n", "demo_line"."id""#
        )
    );
    assert_eq!(s.params.len(), 4);
}

#[test]
fn insert_related_needs_no_stored_row() {
    // The new row has no tenant_id column yet: its tenant is $1, already required of the target.
    let mut q = line_insert(vec![vec![dec("2"), dec("5")]], vec![]);
    q.computed = vec![(
        id("amount"),
        related(
            col("t0", "price"),
            table("demo_product", "f1"),
            c("f1", "weight"),
        ),
    )];
    let s = insert(&q).unwrap();
    assert!(
        s.sql.contains(concat!(
            r#"(SELECT "f1"."weight"::numeric FROM "demo_product" AS "f1" WHERE "f1"."tenant_id" = $1::int8 "#,
            r#"AND "f1"."id" = "zn$rows"."price")"#
        )),
        "{}",
        s.sql
    );
    // The related table may not shadow the target alias.
    q.computed[0].1 = related(col("t0", "price"), table("demo_product", "t0"), lit("1"));
    assert_eq!(insert(&q), Err(RenderError::DuplicateName("t0".into())));
}

fn recompute_of(set: Vec<(Ident, Expr)>) -> Recompute {
    Recompute {
        tenant: TenantId(7),
        from: table("demo_order", "t0"),
        set,
        rows: Cond::In {
            col: col("t0", "id"),
            values: vec![Value::Int(1), Value::Int(2)],
            negated: false,
        },
    }
}

#[test]
fn recompute_writes_only_changed_rows() {
    let total = children("f1", c("f1", "amount"));
    let s = recompute(&recompute_of(vec![
        (id("total"), total),
        (id("net"), sub(c("t0", "total"), c("t0", "discount"))),
    ]))
    .unwrap();
    let sum = concat!(
        r#"(SELECT coalesce(sum("f1"."amount"::numeric), 0) FROM "demo_line" AS "f1" WHERE "#,
        r#""f1"."tenant_id" = $1::int8 AND "f1"."tenant_id" = "t0"."tenant_id" AND "f1"."order" = "t0"."id")"#
    );
    assert_eq!(
        s.sql,
        format!(
            concat!(
                r#"UPDATE "demo_order" AS "zn$a" SET "total" = "zn$c"."v0", "net" = "zn$c"."v1" "#,
                r#"FROM (SELECT "t0"."id", {sum} AS "v0", ({sum} - "t0"."discount"::numeric) AS "v1" "#,
                r#"FROM "demo_order" AS "t0" WHERE "t0"."tenant_id" = $1::int8 AND "t0"."id" = ANY($2::int8[])) "#,
                r#"AS "zn$c" WHERE "zn$a"."tenant_id" = $1::int8 AND "zn$a"."id" = "zn$c"."id" "#,
                r#"AND ("zn$a"."total", "zn$a"."net") IS DISTINCT FROM ("zn$c"."v0", "zn$c"."v1") "#,
                r#"RETURNING "zn$a"."id""#
            ),
            sum = sum
        )
    );
    assert_eq!(
        s.params,
        [
            Some(Value::Int(7)),
            Some(Value::Text(r#"{"1","2"}"#.into()))
        ]
    );
    assert!(!s.sql.contains("version"));
}

#[test]
fn recompute_sums_linked_rows() {
    let tags = Expr::Sum(Box::new(Sum {
        rows: Rows::Links {
            link: table("demo_order_tag", "f2"),
            source: id("source"),
            target: id("target"),
            from: table("demo_tag", "f3"),
        },
        of: c("f3", "weight"),
        mix: None,
    }));
    let mut q = recompute_of(vec![(id("weight"), tags)]);
    q.rows = Cond::True;
    assert_eq!(
        recompute(&q).unwrap().sql,
        concat!(
            r#"UPDATE "demo_order" AS "zn$a" SET "weight" = "zn$c"."v0" FROM (SELECT "t0"."id", "#,
            r#"(SELECT coalesce(sum("f3"."weight"::numeric), 0) FROM "demo_order_tag" AS "f2" JOIN "demo_tag" AS "f3" "#,
            r#"ON "f3"."tenant_id" = "f2"."tenant_id" AND "f3"."id" = "f2"."target" WHERE "f2"."tenant_id" = $1::int8 "#,
            r#"AND "f2"."tenant_id" = "t0"."tenant_id" AND "f2"."source" = "t0"."id") AS "v0" "#,
            r#"FROM "demo_order" AS "t0" WHERE "t0"."tenant_id" = $1::int8) AS "zn$c" "#,
            r#"WHERE "zn$a"."tenant_id" = $1::int8 AND "zn$a"."id" = "zn$c"."id" "#,
            r#"AND ("zn$a"."weight") IS DISTINCT FROM ("zn$c"."v0") RETURNING "zn$a"."id""#
        )
    );
}

#[test]
fn recompute_errors() {
    assert_eq!(
        recompute(&recompute_of(vec![])),
        Err(RenderError::Empty("recompute columns"))
    );
    assert_eq!(
        recompute(&recompute_of(vec![
            (id("a"), lit("1")),
            (id("a"), lit("2"))
        ])),
        Err(RenderError::DuplicateName("a".into()))
    );
    assert_eq!(
        recompute(&recompute_of(vec![(id("id"), lit("1"))])),
        Err(RenderError::SystemColumn("id".into()))
    );
    assert_eq!(
        recompute(&recompute_of(vec![(id("total"), c("t0", "total"))])),
        Err(misuse("total", "reads itself"))
    );
    assert_eq!(
        recompute(&recompute_of(vec![(id("a"), lit("1.0.0"))])),
        Err(RenderError::MalformedDecimal)
    );
    // A shadowing alias inside a sum.
    assert_eq!(
        recompute(&recompute_of(vec![(id("a"), children("t0", lit("1")))])),
        Err(RenderError::DuplicateName("t0".into()))
    );
    // The rows' condition renders on the engine's alias.
    let mut q = recompute_of(vec![(id("a"), lit("1"))]);
    q.rows = Cond::IsNull {
        col: col("zz", "x"),
        negated: false,
    };
    assert_eq!(recompute(&q), Err(RenderError::UnknownAlias("zz".into())));
}

fn misuse(column: &str, why: &'static str) -> RenderError {
    RenderError::ComputedMisuse {
        column: column.into(),
        why,
    }
}

#[test]
fn computed_columns_must_be_ordered_and_known() {
    let mut q = upd_with(lit("1"));
    q.computed = vec![(id("a"), c("l", "b")), (id("b"), lit("1"))];
    assert_eq!(
        update(&q),
        Err(misuse("a", "reads a computed column after it"))
    );
    q.computed = vec![(id("a"), add(lit("1"), c("l", "a")))];
    assert_eq!(update(&q), Err(misuse("a", "reads itself")));
    // An insert has no stored row: every input must be in `columns` or computed before.
    let mut ins = line_insert(vec![vec![dec("1"), dec("2")]], vec![]);
    ins.computed = vec![(id("amount"), c("t0", "discount"))];
    assert_eq!(
        insert(&ins),
        Err(misuse(
            "amount",
            "reads a column of the new row that is neither in columns nor computed before it"
        ))
    );
    // A ref column of the new row is an input too.
    ins.computed = vec![(
        id("amount"),
        related(col("t0", "product"), table("demo_product", "f1"), lit("1")),
    )];
    assert_eq!(
        insert(&ins),
        Err(misuse(
            "amount",
            "reads a column of the new row that is neither in columns nor computed before it"
        ))
    );
    ins.computed = vec![
        (id("amount"), mul(c("t0", "qty"), c("t0", "price"))),
        (id("total"), add(c("t0", "amount"), lit("1"))),
    ];
    assert!(insert(&ins).is_ok());
}

#[test]
fn sums_belong_to_recompute() {
    let why = "holds a sum: aggregates are recomputed after the child writes";
    assert_eq!(
        update(&upd_with(children("f1", c("f1", "amount")))),
        Err(misuse("amount", why))
    );
    let mut ins = line_insert(vec![vec![dec("1"), dec("2")]], vec![]);
    ins.computed = vec![(
        id("amount"),
        related(
            col("t0", "price"),
            table("demo_order", "f2"),
            children("f1", c("f1", "amount")),
        ),
    )];
    assert_eq!(insert(&ins), Err(misuse("amount", why)));
}

#[test]
fn computed_names_are_columns_too() {
    let mut q = upd_with(lit("1"));
    q.computed[0].0 = id("qty");
    assert_eq!(update(&q), Err(RenderError::DuplicateName("qty".into())));
    q.computed = vec![(id("a"), lit("1")), (id("a"), lit("2"))];
    assert_eq!(update(&q), Err(RenderError::DuplicateName("a".into())));
    q.computed = vec![(id("tenant_id"), lit("1"))];
    assert_eq!(
        update(&q),
        Err(RenderError::SystemColumn("tenant_id".into()))
    );
    let mut ins = line_insert(vec![vec![dec("1"), dec("2")]], vec![id("id")]);
    ins.computed[0].0 = id("price");
    assert_eq!(
        insert(&ins),
        Err(RenderError::DuplicateName("price".into()))
    );
}

#[test]
fn literals_must_be_canonical() {
    for bad in ["01", "1.", ".5", "1e3", "+1", " 1", "", "-"] {
        assert_eq!(
            update(&upd_with(add(c("l", "qty"), lit(bad)))),
            Err(RenderError::MalformedDecimal),
            "{bad:?}"
        );
        let mut ins = line_insert(vec![vec![dec("1"), dec("2")]], vec![]);
        ins.computed[0].1 = lit(bad);
        assert_eq!(insert(&ins), Err(RenderError::MalformedDecimal), "{bad:?}");
    }
    // The message never quotes the literal (it is a bound value).
    assert!(!RenderError::MalformedDecimal.to_string().contains("1e3"));
}

/// `Add` over `n` copies of `"l"."price"`: `2n - 1` nodes.
fn chain(n: usize) -> Expr {
    let mut e = c("l", "price");
    for _ in 1..n {
        e = add(e, c("l", "price"));
    }
    e
}

fn too_large(what: &'static str, max: usize) -> RenderError {
    RenderError::ExprTooLarge { what, max }
}

#[test]
fn node_limit_at_and_above() {
    assert_eq!(MAX_EXPR_NODES, 256);
    // 255 nodes and a round: 256.
    let at = round(chain(128), 2, Rounding::HalfUp);
    assert!(update(&upd_with(at.clone())).is_ok());
    let above = round(at, 2, Rounding::Down);
    assert_eq!(
        update(&upd_with(above)),
        Err(too_large("nodes in one expression", 256))
    );
}

#[test]
fn node_limit_counts_inlined_formulas() {
    // `b` is 3 nodes written, but reads `a` (200 nodes) twice: 401 once inlined.
    let mut q = upd_with(lit("1"));
    q.computed = vec![
        (id("a"), round(chain(100), 2, Rounding::HalfUp)),
        (id("b"), add(c("l", "a"), c("l", "a"))),
    ];
    assert_eq!(update(&q), Err(too_large("nodes in one expression", 256)));
    // A ref column of the target substituted by a formula is counted at its size too.
    q.computed[1].1 = related(col("l", "a"), table("demo_product", "f1"), lit("1"));
    assert!(update(&q).is_ok());
    q.computed[0].1 = round(chain(127), 2, Rounding::HalfUp);
    q.computed[1].1 = add(
        lit("1"),
        related(col("l", "a"), table("demo_product", "f1"), lit("1")),
    );
    // 1 + 1 + (1 + 254 + 1) = 258.
    assert_eq!(update(&q), Err(too_large("nodes in one expression", 256)));
}

#[test]
fn fence_limit_at_and_above() {
    assert_eq!(MAX_EXPR_FENCES, 32);
    // 16 divisions: 32 fences.
    let mut at = div(c("l", "price"), c("l", "qty"), 2, Rounding::Down);
    for _ in 1..16 {
        at = add(at, div(c("l", "price"), c("l", "qty"), 2, Rounding::Down));
    }
    let s = update(&upd_with(at.clone())).unwrap();
    assert!(s.sql.contains("zn$f16") && !s.sql.contains("zn$e17"));
    // One more fenced round: 33.
    let above = round(at, 2, Rounding::Ceiling);
    assert_eq!(
        update(&upd_with(above)),
        Err(too_large("fenced subqueries in one expression", 32))
    );
    // half_up and down open no fence.
    let mut inline = round(c("l", "price"), 2, Rounding::HalfUp);
    for _ in 0..40 {
        inline = round(inline, 2, Rounding::Down);
    }
    assert!(update(&upd_with(inline)).is_ok());
}

#[test]
fn the_parameter_limit_stays_the_final_check() {
    let mut q = line_insert(vec![], vec![]);
    q.columns = vec![id("qty")];
    q.computed = vec![(id("amount"), mul(c("t0", "qty"), lit("2")))];
    // The tenant, the literal and one value per row.
    q.rows = vec![vec![dec("1")]; MAX_PARAMS - 2];
    assert!(insert(&q).is_ok());
    q.rows.push(vec![dec("1")]);
    assert_eq!(insert(&q), Err(RenderError::TooManyParams(MAX_PARAMS + 1)));
}

#[test]
fn one_formula_renders_the_same_text_for_any_values() {
    let e = |alias: &str, x: &str| {
        round(
            mul(c(alias, "qty"), sub(lit("1"), lit(x))),
            2,
            Rounding::HalfEven,
        )
    };
    let a = update(&upd_with(e("l", "0.21"))).unwrap();
    let mut other = upd_with(e("l", "0.5"));
    other.rows = vec![(99, vec![dec("-7.25")])];
    let b = update(&other).unwrap();
    assert_eq!(a.sql, b.sql);
    assert_ne!(a.params, b.params);
    let r = |x: &str| recompute(&recompute_of(vec![(id("total"), e("t0", x))]));
    assert_eq!(r("1").unwrap().sql, r("2.5").unwrap().sql);
}

#[test]
fn recompute_ids_are_one_integer_per_row() {
    assert_eq!(
        returned_ids(&[vec![Some(Value::Int(3))], vec![Some(Value::Int(5))]]),
        Ok(vec![3, 5])
    );
    assert_eq!(returned_ids(&[]), Ok(vec![]));
    for bad in [
        vec![],
        vec![None],
        vec![Some(Value::Text("3".into()))],
        vec![Some(Value::Int(3)), Some(Value::Int(4))],
    ] {
        let e = returned_ids(&[bad]).unwrap_err();
        assert_eq!(e.code(), "ZN-S322");
    }
}

#[test]
fn literal_digits_at_and_above_the_limit() {
    assert_eq!(MAX_LITERAL_DIGITS, 40);
    let digits = |n: usize| "9".repeat(n);
    let at = [
        digits(40),
        format!("-{}", digits(40)),
        format!("{}.{}", digits(37), digits(3)),
        format!("0.{}", digits(39)),
    ];
    for x in &at {
        assert!(update(&upd_with(lit(x))).is_ok(), "{x}");
    }
    let above = [
        digits(41),
        format!("-{}", digits(41)),
        format!("{}.{}", digits(37), digits(4)),
        // The leading zero and zeros after the point count: the bound holds the text length.
        format!("0.{}1", "0".repeat(39)),
    ];
    for x in &above {
        let refused = update(&upd_with(lit(x))).unwrap_err();
        assert_eq!(refused, RenderError::MalformedDecimal, "{x}");
        assert!(!refused.to_string().contains("999"), "{refused}");
        let mut ins = line_insert(vec![vec![dec("1"), dec("2")]], vec![]);
        ins.computed[0].1 = lit(x);
        assert_eq!(insert(&ins), Err(RenderError::MalformedDecimal), "{x}");
        assert_eq!(
            recompute(&recompute_of(vec![(id("total"), lit(x))])),
            Err(RenderError::MalformedDecimal),
            "{x}"
        );
    }
}

#[test]
fn statement_node_limit_at_and_above() {
    assert_eq!(MAX_STATEMENT_NODES, 2048);
    // Eight formulas of 256 nodes each: 2048 in the statement.
    let full = || round(chain(128), 2, Rounding::HalfUp);
    let mut q = upd_with(lit("1"));
    q.computed = (0..8).map(|i| (id(&format!("f{i}")), full())).collect();
    assert!(update(&q).is_ok());
    q.computed.push((id("f8"), lit("1")));
    assert_eq!(update(&q), Err(too_large("nodes in one statement", 2048)));
    // An inlined formula counts again where it is read.
    q.computed = (0..7).map(|i| (id(&format!("f{i}")), full())).collect();
    q.computed.push((id("f7"), c("l", "f0")));
    assert!(update(&q).is_ok());
    q.computed.push((id("f8"), c("l", "f0")));
    assert_eq!(update(&q), Err(too_large("nodes in one statement", 2048)));
}

/// A tree `depth` levels deep, nested on the left (`left`) or on the right.
fn deep(depth: usize, left: bool) -> Expr {
    let mut e = lit("1");
    for _ in 0..depth {
        e = if left {
            add(e, lit("1"))
        } else {
            add(lit("1"), e)
        };
    }
    e
}

#[test]
fn a_very_deep_formula_is_refused_without_walking_it() {
    // Charged node by node before the operands are visited: refused after 256 levels, never a
    // stack overflow. The test's own trees are leaked: dropping a Box tree this deep recurses.
    for left in [true, false] {
        let q = upd_with(deep(100_000, left));
        assert_eq!(update(&q), Err(too_large("nodes in one expression", 256)));
        std::mem::forget(q);
        let mut ins = line_insert(vec![vec![dec("1"), dec("2")]], vec![]);
        ins.computed[0].1 = deep(100_000, left);
        assert_eq!(insert(&ins), Err(too_large("nodes in one expression", 256)));
        std::mem::forget(ins);
        let r = recompute_of(vec![(id("total"), deep(100_000, left))]);
        assert_eq!(
            recompute(&r),
            Err(too_large("nodes in one expression", 256))
        );
        std::mem::forget(r);
    }
    let mut nested = c("l", "price");
    for _ in 0..100_000 {
        nested = round(nested, 2, Rounding::Down);
    }
    let q = upd_with(nested);
    assert_eq!(update(&q), Err(too_large("nodes in one expression", 256)));
    std::mem::forget(q);
}

fn fixed(alias: &str, column: &str, precision: u8, scale: u8) -> Expr {
    Expr::Col {
        col: col(alias, column),
        stored: Stored::Fixed { precision, scale },
    }
}

#[test]
fn new_values_are_read_as_their_column_stores_them() {
    // A new value is cast to the column's declared type, exactly as the store rounds it.
    assert_eq!(
        sql(fixed("l", "qty", 10, 3)),
        r#""zn$rows"."qty"::numeric(10, 3)"#
    );
    // A stored value already is.
    assert_eq!(sql(fixed("l", "price", 12, 2)), r#""l"."price"::numeric"#);
    let mut q = upd_with(lit("1"));
    q.columns.push(id("note"));
    q.rows[0].1.push(None);
    q.computed[0].1 = fixed("l", "note", 4, 2);
    assert!(
        update(&q)
            .unwrap()
            .sql
            .contains(r#""amount" = NULL::numeric"#)
    );
    // In an insert too.
    let mut ins = line_insert(vec![vec![dec("3"), dec("2.5")]], vec![]);
    ins.computed[0].1 = mul(fixed("t0", "qty", 10, 3), lit("2"));
    assert!(
        insert(&ins)
            .unwrap()
            .sql
            .contains(r#"("zn$rows"."qty"::numeric(10, 3) * $2::numeric)"#)
    );
    // Precision 0 is no type.
    assert_eq!(
        update(&upd_with(fixed("l", "qty", 0, 0))),
        Err(misuse(
            "amount",
            "reads a column declared with numeric precision 0"
        ))
    );
}

#[test]
fn one_insert_formula_renders_the_same_text_for_any_values() {
    let with = |x: &str, rows: Vec<Vec<Option<Value>>>| {
        let mut q = line_insert(rows, vec![]);
        q.computed[0].1 = round(
            mul(fixed("t0", "qty", 10, 3), sub(lit("1"), lit(x))),
            2,
            Rounding::HalfEven,
        );
        insert(&q).unwrap()
    };
    let a = with("0.21", vec![vec![dec("2"), dec("1.50")]]);
    let b = with("0.5", vec![vec![dec("-7.25"), dec("3")]]);
    assert_eq!(a.sql, b.sql);
    assert_ne!(a.params, b.params);
    // The numbered form too.
    let rows = |x: &str| vec![vec![dec(x), dec("1")], vec![dec("2"), None]];
    let mut a = line_insert(rows("1"), vec![id("id")]);
    let mut b = line_insert(rows("9.5"), vec![id("id")]);
    a.computed[0].1 = mul(c("t0", "qty"), lit("0.1"));
    b.computed[0].1 = mul(c("t0", "qty"), lit("0.7"));
    assert_eq!(insert(&a).unwrap().sql, insert(&b).unwrap().sql);
}
