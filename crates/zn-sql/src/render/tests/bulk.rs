//! Bulk insert rendering (docs/decisions.md 7.26 part 6, DD3): the statement's shape, its text the
//! same for any number of rows, and every refusal before anything is sent.

use super::*;
use crate::bulk::{Bulk, BulkModel, Kind, Parent, RunsInto};

/// `n` orders (name, amount, a date and a NULL-only note) of tenant 7.
fn orders(n: usize) -> BulkModel {
    BulkModel {
        insert: Insert {
            tenant: TenantId(7),
            table: id("sales_order"),
            alias: id("t0"),
            columns: vec![id("name"), id("amount"), id("note")],
            computed: Vec::new(),
            rows: (0..n)
                .map(|i| {
                    vec![
                        Some(Value::Text(format!("o{i}"))),
                        Some(Value::Decimal(format!("{i}.50"))),
                        None,
                    ]
                })
                .collect(),
            returning: Vec::new(),
            money: Vec::new(),
        },
        kinds: vec![Kind::Text, Kind::Decimal, Kind::Text],
        fill: Vec::new(),
        guard: Vec::new(),
        parent: None,
        runs: None,
    }
}

/// Lines of the orders at `positions`, each with a quantity.
fn lines(positions: &[i64]) -> BulkModel {
    BulkModel {
        insert: Insert {
            tenant: TenantId(7),
            table: id("sales_line"),
            alias: id("t0"),
            columns: vec![id("qty")],
            computed: Vec::new(),
            rows: positions
                .iter()
                .map(|p| vec![Some(Value::Int(*p))])
                .collect(),
            returning: Vec::new(),
            money: Vec::new(),
        },
        kinds: vec![Kind::Int],
        fill: Vec::new(),
        guard: Vec::new(),
        parent: Some(Parent {
            model: 0,
            column: id("order"),
            positions: positions.to_vec(),
        }),
        runs: None,
    }
}

fn page(models: Vec<BulkModel>) -> Bulk {
    Bulk {
        tenant: TenantId(7),
        models,
    }
}

/// The runs of model `k` as the statement computes them.
fn runs_cte(k: usize) -> String {
    format!(
        concat!(
            r#""zn$r{k}" AS (SELECT {k}::int8 AS "m", min("n") AS "first", min("id") AS "first_id", count(*) AS "length""#,
            r#" FROM (SELECT "zn$n" AS "n", "id", "id" - "zn$n" AS "d", "zn$n" - row_number() OVER (PARTITION BY"#,
            r#" "id" - "zn$n" ORDER BY "zn$n") AS "g" FROM "zn$m{k}") AS "zn$x" GROUP BY "d", "g")"#
        ),
        k = k
    )
}

#[test]
fn a_page_is_one_merge_per_model_its_runs_and_one_answer() {
    let s = bulk_insert(&page(vec![orders(3), lines(&[1, 1, 3])])).unwrap();
    let expected = [
        concat!(
            r#"WITH "zn$m0" AS (MERGE INTO "sales_order" USING (SELECT "zn$u"."zn$n" AS "zn$n","#,
            r#" "zn$u"."name" AS "name", "zn$u"."amount" AS "amount", "zn$u"."note" AS "note""#,
            r#" FROM unnest($2::text[], $3::numeric[], $4::text[]) WITH ORDINALITY AS "zn$u""#,
            r#" ("name", "amount", "note", "zn$n")) AS "zn$rows" ON FALSE WHEN NOT MATCHED THEN"#,
            r#" INSERT ("tenant_id", "name", "amount", "note") VALUES ($1::int8, "zn$rows"."name","#,
            r#" "zn$rows"."amount", "zn$rows"."note") RETURNING "zn$rows"."zn$n", "sales_order"."id"),"#,
            r#" "zn$m1" AS (MERGE INTO "sales_line" USING (SELECT "zn$u"."zn$n" AS "zn$n","#,
            r#" "zn$u"."qty" AS "qty", "zn$p"."id" AS "zn$parent" FROM unnest($5::int8[], $6::int8[])"#,
            r#" WITH ORDINALITY AS "zn$u" ("qty", "zn$pos", "zn$n") JOIN "zn$m0" AS "zn$p" ON"#,
            r#" "zn$p"."zn$n" = "zn$u"."zn$pos" ORDER BY "zn$u"."zn$n") AS "zn$rows" ON FALSE WHEN"#,
            r#" NOT MATCHED THEN INSERT ("tenant_id", "qty", "order") VALUES ($1::int8,"#,
            r#" "zn$rows"."qty", "zn$rows"."zn$parent") RETURNING "zn$rows"."zn$n","#,
            r#" "sales_line"."id"), "#
        )
        .to_owned(),
        runs_cte(0),
        ", ".to_owned(),
        runs_cte(1),
        concat!(
            r#" SELECT "m", "first", "first_id", "length" FROM "zn$r0" UNION ALL SELECT "m","#,
            r#" "first", "first_id", "length" FROM "zn$r1" ORDER BY 1, 2"#
        )
        .to_owned(),
    ]
    .concat();
    assert_eq!(s.sql, expected);
    // One array per column, the NULL-only note still typed, NULL unquoted and every value quoted.
    assert_eq!(
        s.params,
        vec![
            Some(Value::Int(7)),
            Some(Value::Text(r#"{"o0","o1","o2"}"#.into())),
            Some(Value::Text(r#"{"0.50","1.50","2.50"}"#.into())),
            Some(Value::Text("{NULL,NULL,NULL}".into())),
            Some(Value::Text(r#"{"1","1","3"}"#.into())),
            Some(Value::Text("{1,1,3}".into())),
        ]
    );
}

#[test]
fn the_text_is_the_same_for_one_row_and_fifty_thousand() {
    let positions: Vec<i64> = (1..=50_000).collect();
    let one = bulk_insert(&page(vec![orders(1), lines(&[1])])).unwrap();
    let many = bulk_insert(&page(vec![orders(50_000), lines(&positions)])).unwrap();
    assert_eq!(one.sql, many.sql);
    assert_eq!(one.params.len(), many.params.len());
    assert_ne!(one.params, many.params);
    // An empty child keeps its CTE: the text never depends on the data.
    let none = bulk_insert(&page(vec![orders(2), lines(&[])])).unwrap();
    assert_eq!(none.sql, one.sql);
    assert_eq!(none.params[5], Some(Value::Text("{}".into())));
}

#[test]
fn text_values_that_look_like_array_syntax_stay_strings() {
    let mut m = orders(1);
    m.insert.rows = ["NULL", "\"", "\\", "{", ",", "é"]
        .iter()
        .map(|t| vec![Some(Value::Text((*t).into())), None, None])
        .collect();
    let s = bulk_insert(&page(vec![m])).unwrap();
    assert_eq!(
        s.params[1],
        Some(Value::Text(r#"{"NULL","\"","\\","{",",","é"}"#.into()))
    );
}

/// A model with a series date fill, a guarded reference, a same-row formula, a money fit and a
/// runs sink.
fn dressed() -> BulkModel {
    BulkModel {
        insert: Insert {
            tenant: TenantId(7),
            table: id("sales_order"),
            alias: id("t0"),
            columns: vec![id("due"), id("contact"), id("price"), id("currency")],
            computed: vec![(
                id("total"),
                Expr::Mul(
                    Box::new(Expr::col(col("t0", "price"))),
                    Box::new(Expr::Lit("2".into())),
                ),
            )],
            rows: vec![
                vec![
                    None,
                    Some(Value::Int(4)),
                    Some(Value::Decimal("1.5".into())),
                    Some(Value::Int(1)),
                ],
                vec![Some(Value::Date("2026-01-02".into())), None, None, None],
            ],
            returning: Vec::new(),
            money: vec![crate::query::Fit {
                column: id("total"),
                currency: id("currency"),
                table: crate::query::CurrencyTable {
                    table: id("base_currency"),
                    decimals: id("decimals"),
                },
                at: 3,
            }],
        },
        kinds: vec![Kind::Date, Kind::Int, Kind::Decimal, Kind::Int],
        fill: vec![crate::sequence::InsertFill {
            column: id("due"),
            rows: vec![true, false],
        }],
        guard: vec![crate::cascade::InsertGuard {
            column: id("contact"),
            target: id("contact"),
            rows: vec![true, false],
        }],
        parent: None,
        runs: Some(RunsInto {
            table: id("id_map"),
            keys: vec![
                (id("run"), Value::Int(9)),
                (id("model"), Value::Text("order".into())),
            ],
            first_item: 101,
        }),
    }
}

#[test]
fn fills_guards_formulas_fits_and_a_runs_sink_ride_in_the_same_statement() {
    let s = bulk_insert(&page(vec![dressed()])).unwrap();
    let sql = &s.sql;
    // The fill and the guard are the insert's own cells behind each row's flag.
    assert!(
        sql.contains(concat!(
            r#"CASE WHEN "zn$u"."zn$f0" THEN COALESCE("zn$u"."due", (now() AT TIME ZONE 'UTC')::date)"#,
            r#" ELSE "zn$u"."due" END AS "due""#
        )),
        "{sql}"
    );
    assert!(
        sql.contains(concat!(
            r#"CASE WHEN "zn$u"."zn$g1" AND "zn$u"."contact" IS NOT NULL AND EXISTS (SELECT FROM"#,
            r#" "zn_cascade_work" WHERE "zn_cascade_work"."tenant_id" = $1::int8 AND"#,
            r#" "zn_cascade_work"."model" = $2::text AND "zn_cascade_work"."id" = "zn$u"."contact")"#,
            r#" THEN 0::int8 ELSE "zn$u"."contact" END AS "contact""#
        )),
        "{sql}"
    );
    // The flags follow the columns, in the unnest's own order.
    assert!(
        sql.contains(concat!(
            r#"unnest($3::date[], $4::int8[], $5::numeric[], $6::int8[], $7::bool[], $8::bool[])"#,
            r#" WITH ORDINALITY AS "zn$u" ("due", "contact", "price", "currency", "zn$f0", "zn$g1","#,
            r#" "zn$n")"#
        )),
        "{sql}"
    );
    assert_eq!(s.params[6], Some(Value::Text("{t,f}".into())));
    // The formula and its money fit read the new row.
    assert!(
        sql.contains(r#"INSERT ("tenant_id", "due", "contact", "price", "currency", "total")"#)
    );
    assert!(sql.contains("zn_money_fit("), "{sql}");
    assert!(sql.contains(r#""zn$rows"."currency""#), "{sql}");
    // The runs sink: the keys and the page's first item, then the runs.
    assert!(
        sql.contains(concat!(
            r#""zn$w0" AS (INSERT INTO "id_map" ("tenant_id", "run", "model", "first_item","#,
            r#" "first_id", "length") SELECT $1::int8, $"#
        )),
        "{sql}"
    );
    assert!(
        sql.contains(r#" + "first" - 1, "first_id", "length" FROM "zn$r0")"#),
        "{sql}"
    );
    let tail = &s.params[s.params.len() - 3..];
    assert_eq!(
        tail,
        &[
            Some(Value::Int(9)),
            Some(Value::Text("order".into())),
            Some(Value::Int(101))
        ]
    );
}

#[test]
fn two_models_may_name_their_rows_by_one_alias() {
    let mut second = dressed();
    second.runs = None;
    let s = bulk_insert(&page(vec![dressed(), second])).unwrap();
    assert_eq!(s.sql.matches("MERGE INTO").count(), 2);
}

#[test]
fn a_page_out_of_shape_is_refused_before_anything_is_sent() {
    let code = |q: Bulk| bulk_insert(&q).unwrap_err().code();
    assert_eq!(code(page(vec![])), "ZN-S302");
    assert_eq!(code(page(vec![orders(0)])), "ZN-S302");
    let mut bare = lines(&[1]);
    bare.insert.columns.clear();
    bare.insert.rows = vec![vec![]];
    bare.kinds.clear();
    // No column but a parent: the positions alone carry the rows.
    assert!(bulk_insert(&page(vec![orders(1), bare.clone()])).is_ok());
    bare.parent = None;
    assert_eq!(code(page(vec![orders(1), bare])), "ZN-S302");
    let mut short = orders(1);
    short.kinds.pop();
    assert_eq!(code(page(vec![short])), "ZN-S303");
    let mut narrow = orders(2);
    narrow.insert.rows[1].pop();
    assert_eq!(code(page(vec![narrow])), "ZN-S303");
    let mut mixed = orders(2);
    mixed.insert.rows[1][1] = Some(Value::Int(1));
    assert_eq!(code(page(vec![mixed])), "ZN-S308");
    let mut system = orders(1);
    system.insert.columns[0] = id("id");
    assert_eq!(code(page(vec![system])), "ZN-S305");
    let mut twice = orders(1);
    twice.insert.columns[1] = id("name");
    assert_eq!(code(page(vec![twice])), "ZN-S304");
}

#[test]
fn a_parent_out_of_shape_is_refused() {
    let code = |q: Bulk| bulk_insert(&q).unwrap_err();
    let bulk_parent = |q: Bulk| match code(q) {
        RenderError::BulkParent { model, row, why } => (model, row, why),
        other => panic!("{other}"),
    };
    // A position 0, past the parent's rows, negative; positions not one per row.
    assert_eq!(bulk_parent(page(vec![orders(3), lines(&[1, 0])])).1, 1);
    assert_eq!(bulk_parent(page(vec![orders(3), lines(&[4])])).1, 0);
    assert_eq!(bulk_parent(page(vec![orders(3), lines(&[1, 2, -1])])).1, 2);
    let mut uneven = lines(&[1, 2]);
    uneven.parent.as_mut().unwrap().positions.pop();
    assert!(
        bulk_parent(page(vec![orders(3), uneven]))
            .2
            .contains("one per row")
    );
    // A parent that is the model itself or a later one.
    let mut own = lines(&[1]);
    own.parent.as_mut().unwrap().model = 1;
    assert_eq!(
        bulk_parent(page(vec![orders(1), own])),
        (1, 0, "a parent that is not an earlier model")
    );
    let mut root = lines(&[1]);
    root.parent.as_mut().unwrap().model = 0;
    assert_eq!(bulk_parent(page(vec![root])).0, 0);
    // The parent column written by the insert too, or computed.
    let mut written = lines(&[1]);
    written.parent.as_mut().unwrap().column = id("qty");
    assert!(
        bulk_parent(page(vec![orders(1), written]))
            .2
            .contains("also written")
    );
    let mut computed = lines(&[1]);
    computed.insert.computed = vec![(id("order"), Expr::Lit("1".into()))];
    assert!(
        bulk_parent(page(vec![orders(1), computed]))
            .2
            .contains("also written")
    );
    let mut system = lines(&[1]);
    system.parent.as_mut().unwrap().column = id("tenant_id");
    assert_eq!(code(page(vec![orders(1), system])).code(), "ZN-S305");
    // Another tenant, `returning` given.
    let mut other = orders(1);
    other.insert.tenant = TenantId(8);
    assert!(bulk_parent(page(vec![other])).2.contains("another tenant"));
    let mut returning = orders(1);
    returning.insert.returning = vec![id("id")];
    assert!(bulk_parent(page(vec![returning])).2.contains("returning"));
}

#[test]
fn fills_guards_and_runs_sinks_out_of_shape_are_refused() {
    let code = |m: BulkModel| bulk_insert(&page(vec![m])).unwrap_err().code();
    let mut not_date = dressed();
    not_date.kinds[0] = Kind::Timestamp;
    not_date.insert.rows[1][0] = Some(Value::Timestamp("2026-01-02T00:00:00Z".into()));
    assert_eq!(code(not_date), "ZN-S350");
    let mut unwritten = dressed();
    unwritten.fill[0].column = id("elsewhere");
    assert_eq!(code(unwritten), "ZN-S350");
    let mut uneven = dressed();
    uneven.guard[0].rows.pop();
    assert_eq!(code(uneven), "ZN-S317");
    let mut twice = dressed();
    if let Some(sink) = twice.runs.as_mut() {
        sink.keys.push((id("run"), Value::Int(1)));
    }
    assert_eq!(code(twice), "ZN-S318");
    let mut fixed = dressed();
    if let Some(sink) = fixed.runs.as_mut() {
        sink.keys.push((id("first_item"), Value::Int(1)));
    }
    assert_eq!(code(fixed), "ZN-S318");
    let mut tenant = dressed();
    if let Some(sink) = tenant.runs.as_mut() {
        sink.keys.push((id("tenant_id"), Value::Int(1)));
    }
    assert_eq!(code(tenant), "ZN-S318");
}

#[test]
fn a_page_whose_parameters_pass_one_message_is_refused_whatever_each_array() {
    let within = super::super::bulk::bulk_insert_within;
    let bytes = super::super::bulk::bind_bytes;
    // Two text arrays of 600 bytes each: either one alone fits a bound of 1,000, both do not.
    let wide = |n: usize| {
        let mut m = orders(1);
        m.insert.columns = vec![id("a"), id("b")];
        m.insert.rows = vec![vec![
            Some(Value::Text("x".repeat(n))),
            Some(Value::Text("y".repeat(n))),
        ]];
        m.kinds = vec![Kind::Text, Kind::Text];
        m
    };
    let q = page(vec![wide(600)]);
    let sent = bulk_insert(&q).unwrap();
    let total = bytes(&sent.params);
    // The tenant `7` as text (6 + 1) and the two arrays, each `{"x..x"}` (6 + 604).
    assert_eq!(total, 7 + 2 * 610);
    assert!(sent.params.iter().all(|p| match p {
        Some(Value::Text(t)) => t.len() < 1_000,
        _ => true,
    }));
    assert_eq!(within(&q, total).unwrap(), sent, "at the bound");
    assert_eq!(
        within(&q, total - 1).unwrap_err(),
        RenderError::PageTooLarge {
            bytes: total,
            max: total - 1
        }
    );
    assert_eq!(within(&q, 1_000).unwrap_err().code(), "ZN-S319");
    // The count is one total over every model's arrays: a child's positions count too.
    let q = page(vec![orders(2), lines(&[1, 2])]);
    let total = bytes(&bulk_insert(&q).unwrap().params);
    assert!(within(&q, total).is_ok());
    assert_eq!(within(&q, total - 1).unwrap_err().code(), "ZN-S319");
    let alone = bytes(&bulk_insert(&page(vec![orders(2)])).unwrap().params);
    assert!(alone < total, "{alone} < {total}");
}

#[test]
fn a_parameter_counts_its_format_code_length_word_and_text_form() {
    let bytes = super::super::bulk::bind_bytes;
    let one = |v: Option<Value>| bytes(&[v]);
    // Every parameter is sent in the text format: its text form's bytes, never a binary width.
    assert_eq!(one(None), 6);
    assert_eq!(one(Some(Value::Bool(true))), 6 + 4);
    assert_eq!(one(Some(Value::Bool(false))), 6 + 5);
    assert_eq!(one(Some(Value::Int(1))), 6 + 1);
    assert_eq!(one(Some(Value::Int(i64::MIN))), 6 + 20);
    assert_eq!(one(Some(Value::Float(1.5))), 6 + 3);
    assert_eq!(one(Some(Value::Float(f64::NEG_INFINITY))), 6 + 9);
    // The largest float8 is 309 digits as text, not 8 bytes.
    assert_eq!(one(Some(Value::Float(f64::MAX))), 6 + 309);
    assert_eq!(one(Some(Value::Date("2026-12-29".into()))), 6 + 10);
    assert_eq!(
        one(Some(Value::Timestamp(
            "2026-12-29T00:00:00.123456+05:30".into()
        ))),
        6 + 32
    );
    assert_eq!(one(Some(Value::Text("abc".into()))), 6 + 3);
    assert_eq!(one(Some(Value::Decimal("-12.34".into()))), 6 + 6);
    assert_eq!(one(Some(Value::Json(serde_json::json!({"a": [1]})))), 6 + 9);
    assert_eq!(bytes(&[None, Some(Value::Int(1))]), 13);
    assert_eq!(bytes(&[]), 0);
}

#[test]
fn a_page_counts_its_scalars_as_text_near_the_bound() {
    let within = super::super::bulk::bulk_insert_within;
    let bytes = super::super::bulk::bind_bytes;
    // A 19-digit tenant and runs sink offset: each is 19 bytes as sent, not an int8's 8.
    let tenant = TenantId(i64::MAX);
    let mut m = orders(1);
    m.insert.tenant = tenant;
    m.runs = Some(RunsInto {
        table: id("generated_ids"),
        keys: Vec::new(),
        first_item: i64::MAX,
    });
    let q = Bulk {
        tenant,
        models: vec![m],
    };
    let sent = bulk_insert(&q).unwrap();
    let total = bytes(&sent.params);
    let scalars: usize = sent
        .params
        .iter()
        .filter(|p| matches!(p, Some(Value::Int(_))))
        .map(|p| bytes(std::slice::from_ref(p)))
        .sum();
    assert_eq!(scalars, 2 * (6 + 19), "the tenant and the sink's offset");
    assert_eq!(within(&q, total).unwrap(), sent, "at the bound");
    assert_eq!(
        within(&q, total - 1).unwrap_err(),
        RenderError::PageTooLarge {
            bytes: total,
            max: total - 1
        }
    );
}

#[test]
fn parameters_grow_with_columns_and_models_never_rows() {
    // 256 columns in each of 256 models are 65,537 parameters with the tenant; one model fewer fits.
    let mut wide = orders(1);
    wide.insert.columns = (0..256).map(|i| id(&format!("c{i}"))).collect();
    wide.insert.rows = vec![vec![None; 256]];
    wide.kinds = vec![Kind::Text; 256];
    let over = page(vec![wide.clone(); 256]);
    assert_eq!(bulk_insert(&over).unwrap_err().code(), "ZN-S306");
    let fits = page(vec![wide; 255]);
    assert_eq!(bulk_insert(&fits).unwrap().params.len(), 255 * 256 + 1);
}

#[test]
fn each_value_is_written_as_the_shared_array_literal_writes_it() {
    let values = vec![
        Some(Value::Bool(true)),
        Some(Value::Bool(false)),
        Some(Value::Int(-42)),
        Some(Value::Float(1.25)),
        Some(Value::Float(f64::NAN)),
        Some(Value::Float(f64::INFINITY)),
        Some(Value::Float(f64::NEG_INFINITY)),
        Some(Value::Float(1e300)),
        Some(Value::Text("a\"b\\c{,} NULL é".into())),
        Some(Value::Decimal("-0.0100".into())),
        Some(Value::Date("2026-01-02".into())),
        Some(Value::Timestamp("2026-01-02T03:04:05Z".into())),
        Some(Value::Json(
            serde_json::json!({"k": "v\"\\", "n": null, "a": [1, 2.5]}),
        )),
        None,
    ];
    let rows: Vec<Vec<Option<Value>>> = values.iter().map(|v| vec![v.clone()]).collect();
    assert_eq!(
        super::super::bulk::column_array(&rows, 0),
        super::super::collisions::array_text(values.iter().map(Option::as_ref))
    );
    assert_eq!(super::super::bulk::column_array(&[], 0), "{}");
}

#[test]
fn a_values_counted_length_is_its_text_forms_for_every_kind() {
    let len = super::super::bulk::text_len;
    let values = [
        Value::Bool(true),
        Value::Bool(false),
        Value::Int(0),
        Value::Int(-1),
        Value::Int(1),
        Value::Int(9),
        Value::Int(10),
        Value::Int(-10),
        Value::Int(99),
        Value::Int(100),
        Value::Int(i64::MAX),
        Value::Int(i64::MIN),
        Value::Int(i64::MIN + 1),
        Value::Float(0.0),
        Value::Float(-0.0),
        Value::Float(1.5),
        Value::Float(-2.25),
        Value::Float(1e21),
        Value::Float(1e-7),
        Value::Float(5e-324),
        Value::Float(f64::MAX),
        Value::Float(f64::MIN),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
        Value::Text(String::new()),
        Value::Text("é\"quoted\"".into()),
        Value::Decimal("-12.340".into()),
        Value::Date("2026-12-29".into()),
        Value::Timestamp("2026-12-29T00:00:00+05:30".into()),
        Value::Json(
            serde_json::json!({"a": "line\nbreak \"q\" \u{1}", "b": [1, -2.5, null, true]}),
        ),
        Value::Json(serde_json::json!("é")),
    ];
    for v in &values {
        assert_eq!(len(v), crate::param::text(v).len(), "{v:?}");
    }
}
