//! The sequence module's pure parts: kept values against a format, the renderer's text, the draw's
//! shape and refusals, the date fills, the counter table's DDL. Against Postgres: `tests/sequence.rs`.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::ddl::AppRole;

fn ident(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

/// `ORD-{yy}{month}-{n:4}`.
fn order_parts() -> Vec<Part> {
    vec![
        Part::Text("ORD-".into()),
        Part::Yy,
        Part::Month,
        Part::Text("-".into()),
        Part::Counter { width: 4 },
    ]
}

fn numbered(assign: Assign) -> Numbered {
    Numbered {
        model: "sales:2".into(),
        field: "sales:12".into(),
        column: ident("number"),
        parts: order_parts(),
        reset: Reset::Month,
        scope: vec![ident("company")],
        date: Some(ident("quoted_on")),
        assign,
        start: 1,
        kind: Kind::Gapless,
    }
}

#[test]
fn a_kept_value_names_its_counter_and_date_parts() {
    let k = kept(7, &order_parts(), "ORD-2612-0040").unwrap();
    assert_eq!(
        k,
        Kept {
            id: 7,
            n: 40,
            year: None,
            yy: Some(26),
            month: Some(12),
            day: None
        }
    );
    // Past its width the counter grows; padded to its width only.
    assert_eq!(kept(1, &order_parts(), "ORD-2612-12345").unwrap().n, 12345);
    for bad in [
        "ORD-2612-040",                 // shorter than its width
        "ORD-2612-00040",               // a leading zero past the width
        "ORD-2612-0000",                // zero
        "ORD-2613-0001",                // month 13
        "ord-2612-0001",                // literal case
        "ORD-2612-",                    // no counter
        "ORD-26x2-0001",                // a date part not digits
        "XORD-2612-0001",               // a literal off by one
        "ORD-2612-0001 ",               // trailing text
        "ORD-2612-1000000000000000000", // past the counter's maximum
    ] {
        assert_eq!(kept(1, &order_parts(), bad), None, "{bad}");
    }
    // A counter between fixed-width parts on both sides.
    let parts = vec![
        Part::Year,
        Part::Text("/".into()),
        Part::Counter { width: 1 },
        Part::Text("-".into()),
        Part::Day,
    ];
    let k = kept(3, &parts, "2027/42-31").unwrap();
    assert_eq!((k.year, k.n, k.day), (Some(2027), 42, Some(31)));
    // Literals that look like the parts are matched exactly, never as patterns.
    let tricky = vec![Part::Text("%_'".into()), Part::Counter { width: 2 }];
    assert_eq!(kept(1, &tricky, "%_'07").unwrap().n, 7);
    assert_eq!(kept(1, &tricky, "a_'07"), None);
    assert_eq!(kept(1, &[Part::Text("x".into())], "x"), None);
}

#[test]
fn the_renderer_binds_literals_and_pads_only_when_shorter() {
    let mut w = Writer::new(1);
    number(&mut w, &order_parts(), "n", "d").unwrap();
    let st = w.finish().unwrap();
    assert_eq!(
        st.sql,
        "($2::text || to_char(d, 'YY') || to_char(d, 'MM') || $3::text || CASE WHEN \
         length((n)::text) < 4 THEN lpad((n)::text, 4, '0') ELSE (n)::text END)"
    );
    assert_eq!(
        st.params,
        vec![
            Some(Value::Int(1)),
            Some(Value::Text("ORD-".into())),
            Some(Value::Text("-".into()))
        ]
    );
    let mut w = Writer::new(1);
    number(
        &mut w,
        &[Part::Counter { width: 1 }, Part::Year, Part::Day],
        "n",
        "d",
    )
    .unwrap();
    assert_eq!(
        w.finish().unwrap().sql,
        "((n)::text || to_char(d, 'YYYY') || to_char(d, 'DD'))"
    );
}

#[test]
fn a_format_that_cannot_render_is_refused_before_sending() {
    for parts in [
        vec![],
        vec![Part::Text("A".into())],
        vec![Part::Counter { width: 1 }, Part::Counter { width: 2 }],
        vec![Part::Counter { width: 0 }],
        vec![Part::Counter { width: 19 }],
        vec![Part::Text(String::new()), Part::Counter { width: 1 }],
    ] {
        let mut w = Writer::new(1);
        let e = number(&mut w, &parts, "n", "d").unwrap_err();
        assert_eq!(e.code(), "ZN-S350", "{parts:?}");
    }
}

#[test]
fn period_and_scope_keys_are_built_in_sql() {
    assert_eq!(period_key(Reset::Never, "d"), "''::text");
    assert_eq!(period_key(Reset::Year, "d"), "to_char(d, 'YYYY')");
    assert_eq!(period_key(Reset::Month, "d"), "to_char(d, 'YYYY-MM')");
    assert_eq!(period_key(Reset::Day, "d"), "to_char(d, 'YYYY-MM-DD')");
    assert_eq!(scope_key(&[]), "'[]'::jsonb");
    assert_eq!(
        scope_key(&["a".into(), "b".into()]),
        "jsonb_build_array(a, b)"
    );
    assert_eq!(today(), "(now() AT TIME ZONE 'UTC')::date");
}

#[test]
fn a_draw_locks_records_first_then_every_counter_in_key_order() {
    let create = numbered(Assign::Create);
    let d = Draw {
        tenant: TenantId(4),
        tables: vec![(
            ident("sales_order"),
            vec![Target {
                field: &create,
                ids: vec![10, 11],
                kept: vec![],
            }],
        )],
    };
    let st = draw(&d).unwrap();
    let sql = &st.sql;
    let at = |s: &str| sql.find(s).unwrap_or_else(|| panic!("{s} in {sql}"));
    assert!(at("FOR NO KEY UPDATE OF \"t\"") < at("INSERT INTO \"zn_sequence_counter\""));
    assert!(sql.contains(
        "ORDER BY \"g\".\"model\", \"g\".\"field\", \"g\".\"scope\", \"g\".\"period\" ON CONFLICT"
    ));
    assert!(sql.contains("jsonb_build_array(\"p\".\"company\")"));
    assert!(sql.contains("to_char(\"p\".\"quoted_on\", 'YYYY-MM')"));
    assert!(sql.contains("'ZNV07', 0, 0)"));
    assert!(sql.contains("'ZNV07', 0, 1)"));
    // A dated record its series' counter misses is refused, never left unnumbered (#657).
    assert!(sql.contains("'ZNV07', 0, 2)"));
    assert!(sql.contains("WHERE \"num\" IS NULL AND \"d\" IS NOT NULL"));
    assert!(!sql.contains("\"next\" IS NOT NULL"));
    assert!(sql.contains("UPDATE \"sales_order\" AS \"t\" SET \"number\" = COALESCE("));
    // Every statement is tenant-filtered and literals are parameters.
    assert_eq!(st.params[0], Some(Value::Int(4)));
    assert!(st.params.contains(&Some(Value::Text("ORD-".into()))));
    assert!(!sql.contains("ORD-"));
    assert!(sql.contains("\"t\".\"tenant_id\" = $1::int8"));
    // A `when` assignment picks only the records at its values.
    let when = numbered(Assign::When {
        column: ident("state"),
        values: vec!["confirmed".into()],
    });
    let d = Draw {
        tenant: TenantId(4),
        tables: vec![(
            ident("sales_order"),
            vec![Target {
                field: &when,
                ids: vec![10],
                kept: vec![],
            }],
        )],
    };
    let st = draw(&d).unwrap();
    assert!(st.sql.contains("AND \"t\".\"state\" = ANY("));
    assert!(
        st.params
            .contains(&Some(Value::Text("{\"confirmed\"}".into())))
    );
}

#[test]
fn a_draw_of_two_tables_takes_them_in_name_order_and_one_update_each() {
    let a = numbered(Assign::Create);
    let mut b = numbered(Assign::Create);
    b.model = "sales:9".into();
    b.field = "sales:1".into();
    b.date = None;
    b.scope = vec![];
    let d = Draw {
        tenant: TenantId(1),
        tables: vec![
            (
                ident("sales_quote"),
                vec![Target {
                    field: &b,
                    ids: vec![1],
                    kept: vec![],
                }],
            ),
            (
                ident("sales_order"),
                vec![Target {
                    field: &a,
                    ids: vec![2],
                    kept: vec![],
                }],
            ),
        ],
    };
    let sql = draw(&d).unwrap().sql;
    assert!(sql.find("FROM \"sales_order\"").unwrap() < sql.find("FROM \"sales_quote\"").unwrap());
    assert_eq!(sql.matches("UPDATE \"").count(), 2);
    assert!(sql.contains("'[]'::jsonb"));
    assert!(sql.contains(today()));
}

#[test]
fn a_draw_with_only_kept_numbers_raises_counters_and_updates_nothing() {
    let f = numbered(Assign::Create);
    let d = Draw {
        tenant: TenantId(1),
        tables: vec![(
            ident("sales_order"),
            vec![Target {
                field: &f,
                ids: vec![],
                kept: vec![kept(5, &f.parts, "ORD-2612-0040").unwrap()],
            }],
        )],
    };
    let st = draw(&d).unwrap();
    assert!(!st.sql.contains("UPDATE \""));
    assert!(st.params.contains(&Some(Value::Text("{40}".into()))));
    assert!(st.params.contains(&Some(Value::Text("{26}".into()))));
    assert!(st.params.contains(&Some(Value::Text("{NULL}".into()))));
}

#[test]
fn an_empty_draw_or_a_bad_start_is_refused() {
    let mut f = numbered(Assign::Create);
    let empty = Draw {
        tenant: TenantId(1),
        tables: vec![(
            ident("sales_order"),
            vec![Target {
                field: &f,
                ids: vec![],
                kept: vec![],
            }],
        )],
    };
    assert!(empty.is_empty());
    assert_eq!(draw(&empty).unwrap_err().code(), "ZN-S350");
    for start in [0, COUNTER_MAX + 1] {
        f.start = start;
        let d = Draw {
            tenant: TenantId(1),
            tables: vec![(
                ident("sales_order"),
                vec![Target {
                    field: &f,
                    ids: vec![1],
                    kept: vec![],
                }],
            )],
        };
        assert_eq!(draw(&d).unwrap_err().code(), "ZN-S350", "{start}");
    }
}

#[test]
fn fills_name_their_columns_and_rows() {
    let columns = [ident("a"), ident("quoted_on")];
    let fill = [InsertFill {
        column: ident("quoted_on"),
        rows: vec![true, false],
    }];
    let rows = fill_rows(&columns, 2, &fill).unwrap();
    assert!(filled(&rows, 1, 0) && !filled(&rows, 1, 1) && !filled(&rows, 0, 0));
    assert!(!filled(&rows, 9, 0));
    // A column the insert does not write, the wrong number of rows, twice.
    for bad in [
        vec![InsertFill {
            column: ident("b"),
            rows: vec![true, true],
        }],
        vec![InsertFill {
            column: ident("a"),
            rows: vec![true],
        }],
        vec![
            InsertFill {
                column: ident("a"),
                rows: vec![true, true],
            },
            InsertFill {
                column: ident("a"),
                rows: vec![true, true],
            },
        ],
    ] {
        assert_eq!(fill_rows(&columns, 2, &bad).unwrap_err().code(), "ZN-S350");
    }
    let mut w = Writer::new(1);
    cell(&mut w, None, true);
    cell(&mut w, None, false);
    cell(&mut w, Some(&Value::Date("2026-12-31".into())), true);
    assert_eq!(
        w.sql,
        format!(
            "COALESCE(NULL::date, {t})NULLCOALESCE($2::date, {t})",
            t = today()
        )
    );
}

#[test]
fn an_update_fill_sets_the_date_only_on_rows_that_draw() {
    let fill = UpdateFill {
        column: ident("quoted_on"),
        when: vec![FillWhen {
            number: ident("number"),
            enum_column: ident("state"),
            values: vec!["confirmed".into()],
        }],
    };
    let mut w = Writer::new(1);
    let columns = [ident("state")];
    let kinds = [Some(crate::param::Kind::Text)];
    fill_set(&mut w, &fill, &ident("t"), &columns, &kinds, "\"zn$rows\"");
    assert_eq!(
        w.sql,
        format!(
            "CASE WHEN (\"t\".\"number\" IS NULL AND (\"zn$rows\".\"state\")::text = \
             ANY($2::text[])) THEN COALESCE(\"t\".\"quoted_on\", {t}) ELSE \"t\".\"quoted_on\" END",
            t = today()
        )
    );
    assert!(check_fills(std::slice::from_ref(&fill)).is_ok());
    let bad = [
        UpdateFill {
            column: ident("d"),
            when: vec![],
        },
        fill.clone(),
    ];
    assert_eq!(check_fills(&bad[..1]).unwrap_err().code(), "ZN-S350");
    assert_eq!(
        check_fills(&[fill.clone(), fill]).unwrap_err().code(),
        "ZN-S350"
    );
}

#[test]
fn the_counter_table_is_tenant_led_never_deleted_and_hot() {
    let app = AppRole::new(ident("zn_app")).unwrap();
    let lists = framework_migrations(&app).unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].id, MIGRATION);
    let sql: Vec<String> = lists[0].ops.iter().map(DdlOp::unit).collect();
    let all = sql.join("\n");
    for want in [
        "CREATE TABLE \"zn_sequence_counter\"",
        "PRIMARY KEY (\"tenant_id\", \"model\", \"field\", \"scope\", \"period\")",
        "\"next\" BETWEEN 1 AND 999999999999999999",
        "FORCE ROW LEVEL SECURITY",
        "SET (fillfactor = 70)",
        "REVOKE DELETE ON \"zn_sequence_counter\" FROM \"zn_app\"",
        "'^ZNV0[1-7]$'",
    ] {
        assert!(all.contains(want), "{want} in {all}");
    }
}

#[test]
fn optional_and_text_arrays_are_literals_postgres_reads() {
    assert_eq!(optional_array([Some(1), None, Some(-3)]), "{1,NULL,-3}");
    assert_eq!(optional_array([]), "{}");
    assert_eq!(
        text_array(&["a\"b".into(), "c\\d".into(), "x,y".into()]),
        r#"{"a\"b","c\\d","x,y"}"#
    );
}

// ── what a write numbers ──

fn when_numbered() -> Numbered {
    numbered(Assign::When {
        column: ident("state"),
        values: vec!["confirmed".into(), "done".into()],
    })
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "a cell of a row, as rows hold them"
)]
fn text(v: &str) -> Option<Value> {
    Some(Value::Text(v.to_owned()))
}

#[test]
fn a_numbering_groups_by_table_and_field_and_keeps_each_id_once() {
    let mut n = Numbering::default();
    assert!(n.is_empty());
    n.add(&ident("t_order"), when_numbered(), &[], Vec::new());
    assert!(n.is_empty(), "nothing due and nothing kept adds nothing");
    n.add(&ident("t_order"), when_numbered(), &[3, 1], Vec::new());
    n.add(&ident("t_order"), when_numbered(), &[1, 4], Vec::new());
    let mut other = when_numbered();
    other.field = "sales:9".into();
    let kept = Kept {
        id: 7,
        n: 40,
        year: None,
        yy: Some(26),
        month: Some(12),
        day: None,
    };
    n.add(&ident("t_order"), other, &[], vec![kept]);
    n.add(&ident("t_line"), when_numbered(), &[2], Vec::new());
    let d = n.draw(TenantId(5));
    assert_eq!(d.tenant, TenantId(5));
    assert_eq!(d.tables.len(), 2);
    let (table, targets) = &d.tables[0];
    assert_eq!(table.as_str(), "t_order");
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].ids, [3, 1, 4]);
    assert_eq!(targets[1].kept, [kept]);
    assert!(!d.is_empty());
}

#[test]
fn a_create_is_due_on_create_or_at_a_when_value_never_when_it_gives_its_number() {
    let mut on_create = when_numbered();
    on_create.assign = Assign::Create;
    let states = [text("draft"), text("confirmed"), None];
    let when = |r: usize| states.get(r);
    assert_eq!(
        due_rows(&on_create, 3, when, |r| r == 2),
        [true, true, false]
    );
    assert_eq!(
        due_rows(&when_numbered(), 3, when, |_| false),
        [false, true, false]
    );
    assert_eq!(due_rows(&when_numbered(), 1, |_| None, |_| false), [false]);
    assert_eq!(
        insert_fill(&when_numbered(), &[false, true]),
        Some(InsertFill {
            column: ident("quoted_on"),
            rows: vec![false, true]
        })
    );
    assert_eq!(insert_fill(&when_numbered(), &[false]), None);
    let mut undated = when_numbered();
    undated.date = None;
    assert_eq!(insert_fill(&undated, &[true]), None);
    let mut fills = Vec::new();
    merge_fill(
        &mut fills,
        InsertFill {
            column: ident("quoted_on"),
            rows: vec![true, false],
        },
    );
    merge_fill(
        &mut fills,
        InsertFill {
            column: ident("quoted_on"),
            rows: vec![false, true],
        },
    );
    assert_eq!(fills[0].rows, [true, true]);
}

#[test]
fn an_update_is_due_only_when_it_writes_a_when_value() {
    let columns = [ident("state"), ident("note")];
    assert!(update_picks(
        &when_numbered(),
        &columns,
        &[text("done"), None]
    ));
    assert!(!update_picks(
        &when_numbered(),
        &columns,
        &[text("draft"), None]
    ));
    assert!(!update_picks(
        &when_numbered(),
        &[ident("note")],
        &[text("done")]
    ));
    let mut on_create = when_numbered();
    on_create.assign = Assign::Create;
    assert!(!update_picks(&on_create, &columns, &[text("done"), None]));
}

#[test]
fn update_fills_join_the_when_fields_of_one_date() {
    let mut second = when_numbered();
    second.column = ident("ref");
    second.assign = Assign::When {
        column: ident("phase"),
        values: vec!["open".into()],
    };
    let fields = [when_numbered(), second];
    assert_eq!(update_fills(&fields, &[ident("note")]), []);
    let both = update_fills(&fields, &[ident("state"), ident("phase")]);
    assert_eq!(both.len(), 1);
    assert_eq!(both[0].column, ident("quoted_on"));
    assert_eq!(both[0].when.len(), 2);
    assert_eq!(both[0].when[1].number, ident("ref"));
    let one = update_fills(&fields, &[ident("phase")]);
    assert_eq!(one[0].when.len(), 1);
    assert_eq!(one[0].when[0].enum_column, ident("phase"));
}

// ── a create's numbering and the numbers given ──

#[test]
fn a_create_due_fills_its_date_only_when_a_row_is_due() {
    let mut fills = Vec::new();
    let states = [text("draft"), text("confirmed")];
    let (due, filled) = create_due(
        &when_numbered(),
        2,
        |r| states.get(r),
        |_| false,
        &mut fills,
    );
    assert_eq!((due, filled), (vec![false, true], true));
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].rows, [false, true]);
    // None due: no fill, the others kept.
    let (due, filled) = create_due(&when_numbered(), 2, |_| None, |_| false, &mut fills);
    assert_eq!((due, filled), (vec![false, false], false));
    assert_eq!(fills.len(), 1);
    // A field without a series date fills nothing even when due.
    let mut undated = when_numbered();
    undated.assign = Assign::Create;
    undated.date = None;
    let (due, filled) = create_due(&undated, 1, |_| None, |_| false, &mut fills);
    assert_eq!((due, filled), (vec![true], false));
}

#[test]
fn a_created_numbering_keeps_matching_numbers_and_reports_every_given_one() {
    let mut n = Numbering::default();
    let mut on_create = when_numbered();
    on_create.assign = Assign::Create;
    let given = [
        None,
        text("ORD-2612-0040"),
        text("LEGACY-7"),
        Some(Value::Int(5)),
    ];
    let (gave, kept) = n.created(
        &ident("t_order"),
        on_create.clone(),
        (&[true, false, false, false], &[10, 11, 12, 13]),
        |r| given.get(r).and_then(Option::as_ref),
    );
    assert_eq!((gave.as_slice(), kept), (&[11, 12, 13][..], 1));
    let d = n.draw(TenantId(5));
    assert_eq!(d.tables[0].1[0].ids, [10]);
    assert_eq!(d.tables[0].1[0].kept.len(), 1);
    assert_eq!(d.tables[0].1[0].kept[0].id, 11);
    // Nothing given: no record.
    let via = || crate::audit::Via::named("api").unwrap();
    assert!(n.explicit(via(), None).is_none());
    n.give(Some(3), "sales:order", "number", &[], 0);
    assert!(n.explicit(via(), None).is_none(), "no ids give nothing");
    // Given twice for one field (an order and a later page): one field, its ids and counts summed.
    n.give(Some(3), "sales:order", "number", &gave, kept);
    n.give(Some(3), "sales:order", "number", &[14], 1);
    n.give(Some(3), "sales:line", "ref_no", &[2], 0);
    let body = n.explicit(via(), None).unwrap().unwrap();
    let text = String::from_utf8(body.bytes()).unwrap();
    assert_eq!(
        text,
        "{\"actor\":3,\"detail\":{\"fields\":[{\"field\":\"number\",\"ids\":[[11,14]],\
         \"kept\":2,\"model\":\"sales:order\"},{\"field\":\"ref_no\",\"ids\":[[2,2]],\
         \"kept\":0,\"model\":\"sales:line\"}]},\"kind\":\"sequence.explicit\",\
         \"subject\":\"sales:order\",\"via\":\"api\"}"
    );
    // A write a tool made for an operator: the operator as `via`, no actor (7.7 "Who and how").
    let operator = crate::audit::Via::cli("ops").unwrap();
    let body = n.explicit(via(), Some(&operator)).unwrap().unwrap();
    let text = String::from_utf8(body.bytes()).unwrap();
    assert!(text.starts_with("{\"actor\":null,"), "{text}");
    assert!(text.ends_with("\"via\":\"cli:ops\"}"), "{text}");
}

#[test]
fn a_numbering_notes_a_large_run_once_per_id() {
    let mut n = Numbering::default();
    let ids: Vec<i64> = (1..=10_000).collect();
    n.add(&ident("t_order"), when_numbered(), &ids, Vec::new());
    n.add(&ident("t_order"), when_numbered(), &ids, Vec::new());
    n.add(
        &ident("t_order"),
        when_numbered(),
        &[3, 3, 10_001],
        Vec::new(),
    );
    let d = n.draw(TenantId(5));
    assert_eq!(d.tables[0].1[0].ids.len(), 10_001);
    assert_eq!(d.tables[0].1[0].ids.last(), Some(&10_001));
}

// ── the draw's answer | #557 ──

#[test]
fn drawn_decodes_the_answer_and_refuses_another_shape() {
    let n = |v: i64| Some(Value::Int(v));
    let row = vec![n(0), n(5), n(3), n(2)];
    assert_eq!(
        drawn(std::slice::from_ref(&row)),
        Ok(Drawn {
            numbered: 5,
            gapless: 3,
            fast: 2
        })
    );
    for bad in [
        vec![],
        vec![row.clone(), row.clone()],
        vec![row[..3].to_vec()],
        vec![vec![n(0), n(5), n(3), None]],
        vec![vec![n(0), n(5), n(-1), n(2)]],
        vec![vec![n(0), n(5), Some(Value::Text("3".into())), n(2)]],
    ] {
        assert!(
            matches!(drawn(&bad), Err(crate::DbError::Decode(_))),
            "{bad:?}"
        );
    }
}

#[test]
fn the_draw_answers_its_numbers_per_kind() {
    let gapless = numbered(Assign::Create);
    let fast = Numbered {
        kind: Kind::Fast,
        column: Ident::new("code").unwrap_or_else(|e| panic!("{e}")),
        ..numbered(Assign::Create)
    };
    let d = Draw {
        tenant: TenantId(1),
        tables: vec![(
            Ident::new("doc").unwrap_or_else(|e| panic!("{e}")),
            vec![
                Target {
                    field: &gapless,
                    ids: vec![1],
                    kept: vec![],
                },
                Target {
                    field: &fast,
                    ids: vec![2],
                    kept: vec![],
                },
            ],
        )],
    };
    let sql = draw(&d).unwrap_or_else(|e| panic!("{e}")).sql;
    assert!(
        sql.ends_with(
            " AS \"numbered\", (0 + (SELECT count(*) FROM \"r0\"))::int8 AS \"gapless\", (0 + \
             (SELECT count(*) FROM \"r1\"))::int8 AS \"fast\""
        ),
        "{sql}"
    );
    // A kind with no target answers 0.
    let only = Draw {
        tenant: TenantId(1),
        tables: vec![(
            Ident::new("doc").unwrap_or_else(|e| panic!("{e}")),
            vec![Target {
                field: &gapless,
                ids: vec![1],
                kept: vec![],
            }],
        )],
    };
    let sql = draw(&only).unwrap_or_else(|e| panic!("{e}")).sql;
    assert!(
        sql.ends_with(" AS \"gapless\", (0)::int8 AS \"fast\""),
        "{sql}"
    );
}

// ── The two-digit year and a kept number's own date | #1011 ──

#[test]
fn only_a_resetting_two_digit_year_of_a_declared_date_is_windowed() {
    let field = numbered(Assign::Create);
    assert!(field.windowed());
    let with = |change: fn(&mut Numbered)| {
        let mut f = numbered(Assign::Create);
        change(&mut f);
        f.windowed()
    };
    assert!(!with(|f| f.reset = Reset::Never), "one counter, no repeat");
    assert!(!with(|f| f.date = None), "today's year");
    assert!(!with(|f| f.parts.push(Part::Year)), "the whole year shows");
    assert!(!with(|f| f.parts.retain(|p| *p != Part::Yy)), "no year");
}

/// The rules in the order the draw judges them; a rule no target can break is not sent.
#[test]
fn a_draw_sends_only_the_rules_its_fields_can_break_in_order() {
    let rules = |change: fn(&mut Numbered), given: bool| -> Vec<String> {
        let mut f = numbered(Assign::Create);
        change(&mut f);
        let d = Draw {
            tenant: TenantId(1),
            tables: vec![(
                ident("sales_order"),
                vec![Target {
                    field: &f,
                    ids: vec![1],
                    kept: if given {
                        vec![kept(2, &f.parts, "ORD-2612-0040").unwrap()]
                    } else {
                        vec![]
                    },
                }],
            )],
        };
        let sql = draw(&d).unwrap().sql;
        sql.split("'ZNV07', 0, ")
            .skip(1)
            .map(|rest| rest.chars().take(1).collect())
            .collect()
    };
    assert_eq!(rules(|_| (), true), ["0", "3", "1", "2"]);
    assert_eq!(rules(|_| (), false), ["0", "3", "1", "2"]);
    assert_eq!(
        rules(|f| f.reset = Reset::Never, true),
        ["0", "1", "2"],
        "no window"
    );
    assert_eq!(rules(|f| f.date = None, true), ["0", "4", "2"]);
    assert_eq!(rules(|f| f.date = None, false), ["0", "2"]);
}
