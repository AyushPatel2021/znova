use super::*;
use crate::query::{CmpOp, Dir, Exists, OrderBy, Select, TableRef, TenantId};
use crate::render::{arms_fit, select};

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

fn col(a: &str, c: &str) -> Col {
    Col {
        alias: id(a),
        column: id(c),
    }
}

fn sel(columns: &[&str], filter: Cond) -> Select {
    Select {
        tenant: TenantId(7),
        from: TableRef {
            table: id("shop_order"),
            alias: id("t0"),
        },
        columns: columns.iter().map(|c| col("t0", c)).collect(),
        filter,
        order: vec![],
        limit: None,
        offset: None,
    }
}

fn term(t: CascadeTerm) -> Cond {
    Cond::Cascade(Box::new(t))
}

fn hiding(jobs: Jobs, row: bool, refs: &[(&str, &str)]) -> Cond {
    term(CascadeTerm::Without(Without {
        jobs,
        row: row.then(|| (id("shop_order"), col("t0", "id"))),
        refs: refs.iter().map(|(c, t)| (col("t0", c), id(t))).collect(),
    }))
}

fn relied(own_job: Option<i64>) -> Cond {
    term(CascadeTerm::NotRelied(NotRelied {
        table: id("shop_order"),
        id: col("t0", "id"),
        own_job,
    }))
}

/// The SQL after the select's own `WHERE` tenant filter, and the parameters.
fn where_of(filter: Cond) -> (String, Vec<Option<Value>>) {
    let st = select(&sel(&["id"], filter)).unwrap();
    let head = "SELECT \"t0\".\"id\" FROM \"shop_order\" AS \"t0\" WHERE \"t0\".\"tenant_id\" = $1::int8 AND ";
    assert!(st.sql.starts_with(head), "{}", st.sql);
    (st.sql[head.len()..].to_owned(), st.params)
}

fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

const WORK_PROBE: &str = "(SELECT 1 FROM \"zn_cascade_work\" AS \"zn$w\" WHERE \"zn$w\".\"tenant_id\" = $1::int8 AND \"zn$w\".\"model\" = ";

#[test]
fn a_jobs_own_hiding_term_probes_the_work_key_for_the_row_and_each_reference_without_a_gate() {
    let (sql, params) = where_of(hiding(
        Jobs::One(41),
        true,
        &[("customer", "shop_customer")],
    ));
    assert_eq!(
        sql,
        format!(
            "(({WORK_PROBE}$2::text AND \"zn$w\".\"id\" = \"t0\".\"id\" AND \"zn$w\".\"job\" = $3::int8 LIMIT 1) \
             IS NULL AND {WORK_PROBE}$4::text AND \"zn$w\".\"id\" = \"t0\".\"customer\" AND \"zn$w\".\"job\" = $5::int8 \
             LIMIT 1) IS NULL))"
        )
    );
    assert_eq!(
        params,
        [
            Some(Value::Int(7)),
            Some(text("shop_order")),
            Some(Value::Int(41)),
            Some(text("shop_customer")),
            Some(Value::Int(41)),
        ]
    );
}

#[test]
fn the_hiding_term_of_outside_writes_sits_behind_a_gate_and_joins_the_jobs_state() {
    let (sql, params) = where_of(hiding(Jobs::Hiding, false, &[("source", "shop_order")]));
    let states = "IN ('deleting', 'blocked')";
    assert_eq!(
        sql,
        format!(
            "(NOT EXISTS (SELECT FROM \"zn_cascade\" AS \"zn$g\" WHERE \"zn$g\".\"tenant_id\" = $1::int8 \
             AND \"zn$g\".\"state\" {states}) OR ({WORK_PROBE}$2::text AND \"zn$w\".\"id\" = \"t0\".\"source\" \
             AND (SELECT 1 FROM \"zn_cascade\" AS \"zn$j\" WHERE \"zn$j\".\"tenant_id\" = $1::int8 AND \
             \"zn$j\".\"id\" = \"zn$w\".\"job\" AND \"zn$j\".\"state\" {states} LIMIT 1) IS NOT NULL LIMIT 1) IS NULL))"
        )
    );
    assert_eq!(params, [Some(Value::Int(7)), Some(text("shop_order"))]);
}

#[test]
fn the_not_relied_probe_reads_the_value_key_prefix_and_skips_the_writers_own_job() {
    let states = "IN ('checking', 'deleting', 'blocked')";
    let gate = format!(
        "(NOT EXISTS (SELECT FROM \"zn_cascade\" AS \"zn$g\" WHERE \"zn$g\".\"tenant_id\" = $1::int8 AND \
         \"zn$g\".\"state\" {states}) OR (SELECT 1 FROM \"zn_cascade_value\" AS \"zn$v\" WHERE \
         \"zn$v\".\"tenant_id\" = $1::int8 AND \"zn$v\".\"model\" = $2::text AND \"zn$v\".\"id\" = \"t0\".\"id\""
    );
    let job = format!(
        "(SELECT 1 FROM \"zn_cascade\" AS \"zn$j\" WHERE \"zn$j\".\"tenant_id\" = $1::int8 AND \
         \"zn$j\".\"id\" = \"zn$v\".\"job\" AND \"zn$j\".\"state\" {states} LIMIT 1) IS NOT NULL LIMIT 1) IS NULL)"
    );
    let (sql, params) = where_of(relied(None));
    assert_eq!(sql, format!("{gate} AND {job}"));
    assert_eq!(params, [Some(Value::Int(7)), Some(text("shop_order"))]);
    let (sql, params) = where_of(relied(Some(41)));
    assert_eq!(
        sql,
        format!("{gate} AND \"zn$v\".\"job\" <> $3::int8 AND {job}")
    );
    assert_eq!(
        params,
        [
            Some(Value::Int(7)),
            Some(text("shop_order")),
            Some(Value::Int(41))
        ]
    );
}

#[test]
fn terms_negate_fold_and_rebase_like_any_condition() {
    let (sql, _) = where_of(Cond::Not(Box::new(relied(None))));
    assert!(
        sql.starts_with("((NOT EXISTS") && sql.ends_with(") IS NOT TRUE"),
        "{sql}"
    );
    // A constant beside a term folds away; the term stays.
    let (sql, _) = where_of(Cond::And(vec![Cond::True, relied(None)]));
    assert!(sql.starts_with("(NOT EXISTS"), "{sql}");
    let moved = relied(Some(3)).rebase(&id("t0"), &id("t9"));
    assert_eq!(
        moved,
        term(CascadeTerm::NotRelied(NotRelied {
            table: id("shop_order"),
            id: col("t9", "id"),
            own_job: Some(3),
        }))
    );
    let moved = hiding(Jobs::One(2), true, &[("a", "x")]).rebase(&id("t0"), &id("t9"));
    let Cond::Cascade(t) = moved else {
        panic!("still a term")
    };
    assert_eq!(t.cols(), [&col("t9", "id"), &col("t9", "a")]);
}

#[test]
fn a_term_out_of_shape_is_refused_before_anything_is_written() {
    let bad = |c: Cond| select(&sel(&["id"], c)).unwrap_err();
    assert_eq!(bad(hiding(Jobs::One(1), false, &[])).code(), "ZN-S398");
    assert_eq!(bad(hiding(Jobs::Hiding, false, &[])).code(), "ZN-S398");
    assert_eq!(bad(hiding(Jobs::One(0), true, &[])).code(), "ZN-S398");
    assert_eq!(bad(relied(Some(0))).code(), "ZN-S398");
    assert_eq!(
        bad(hiding(Jobs::One(1), false, &[])).to_string(),
        "ZN-S398: a delete job's overlay or term is malformed: a hiding term that names no column"
    );
    assert_eq!(
        bad(relied(Some(-4))).to_string(),
        "ZN-S398: a delete job's overlay or term is malformed: a job id below 1"
    );
    assert!(select(&sel(&["id"], hiding(Jobs::One(1), true, &[]))).is_ok());
    // A term's column must be in scope like any other.
    let stray = term(CascadeTerm::NotRelied(NotRelied {
        table: id("shop_order"),
        id: col("zz", "id"),
        own_job: None,
    }));
    assert_eq!(bad(stray).code(), "ZN-S309");
}

#[test]
fn every_state_list_is_a_safe_literal() {
    for state in HIDING.iter().chain(&PHASE) {
        assert!(
            !state.is_empty() && state.bytes().all(|b| b.is_ascii_lowercase()),
            "{state}"
        );
        assert!(crate::cascade::STATES.contains(state), "{state}");
    }
    assert!(HIDING.iter().all(|s| PHASE.contains(s)));
}

#[test]
fn a_term_counts_a_node_per_probe_against_the_arm_budget() {
    let wide: Vec<(String, String)> = (0..crate::render::MAX_ARM_NODES)
        .map(|i| (format!("c{i}"), "x".to_owned()))
        .collect();
    let refs: Vec<(&str, &str)> = wide.iter().map(|(c, t)| (c.as_str(), t.as_str())).collect();
    assert!(arms_fit(&hiding(Jobs::One(1), false, &refs[..10]), 1));
    assert!(!arms_fit(&hiding(Jobs::One(1), false, &refs), 1));
    assert!(arms_fit(&relied(None), 2));
}

fn overlay(columns: &[(&str, ColumnType)]) -> Overlay {
    Overlay {
        job: 41,
        columns: columns.iter().map(|(c, t)| (id(c), *t)).collect(),
    }
}

fn read(columns: &[&str], filter: Cond, over: &[(&str, ColumnType)]) -> OverlaySelect {
    OverlaySelect {
        select: sel(columns, filter),
        overlay: overlay(over),
    }
}

#[test]
fn the_overlay_reads_each_overlaid_column_from_the_jobs_value_else_the_live_column() {
    let mut q = read(
        &["id", "name", "total", "data"],
        Cond::In {
            col: col("t0", "id"),
            values: vec![Value::Int(1), Value::Int(2)],
            negated: false,
        },
        &[
            ("total", ColumnType::Numeric(Some((14, 4)))),
            ("data", ColumnType::Jsonb),
        ],
    );
    q.select.order = vec![OrderBy {
        col: col("t0", "id"),
        dir: Dir::Asc,
        nulls_first: false,
    }];
    q.select.limit = Some(100);
    let st = overlay_select(&q).unwrap();
    assert_eq!(
        st.sql,
        "SELECT \"t0\".\"id\", \"t0\".\"name\", \
         CASE WHEN \"zn$o\".\"vals\" ? $2::text THEN (\"zn$o\".\"vals\" ->> $2::text)::numeric(14,4) ELSE \"t0\".\"total\" END, \
         CASE WHEN \"zn$o\".\"vals\" ? $3::text THEN nullif(\"zn$o\".\"vals\" -> $3::text, 'null'::jsonb) -> 0 ELSE \"t0\".\"data\" END \
         FROM \"shop_order\" AS \"t0\" LEFT JOIN LATERAL (SELECT \"zn$x\".\"vals\" FROM \"zn_cascade_value\" AS \"zn$x\" \
         WHERE \"zn$x\".\"tenant_id\" = $1::int8 AND \"zn$x\".\"model\" = $4::text AND \"zn$x\".\"id\" = \"t0\".\"id\" \
         AND \"zn$x\".\"job\" = $5::int8 LIMIT 1) AS \"zn$o\" ON TRUE \
         WHERE \"t0\".\"tenant_id\" = $1::int8 AND \"t0\".\"id\" = ANY($6::int8[]) ORDER BY \"t0\".\"id\" ASC NULLS LAST \
         LIMIT $7::int8"
    );
    assert_eq!(
        st.params,
        [
            Some(Value::Int(7)),
            Some(text("total")),
            Some(text("data")),
            Some(text("shop_order")),
            Some(Value::Int(41)),
            Some(text("{\"1\",\"2\"}")),
            Some(Value::Int(100)),
        ]
    );
}

#[test]
fn every_type_the_overlay_holds_has_its_cast() {
    let cases = [
        (ColumnType::Text, "text"),
        (ColumnType::Boolean, "boolean"),
        (ColumnType::Bigint, "int8"),
        (ColumnType::Numeric(None), "numeric"),
        (ColumnType::Numeric(Some((14, 4))), "numeric(14,4)"),
        (ColumnType::Date, "date"),
        (ColumnType::Timestamptz, "timestamptz"),
    ];
    for (ty, want) in cases {
        let st = overlay_select(&read(&["id", "v"], Cond::True, &[("v", ty)])).unwrap();
        assert!(
            st.sql
                .contains(&format!("->> $2::text)::{want} ELSE \"t0\".\"v\" END")),
            "{}",
            st.sql
        );
    }
}

#[test]
fn an_overlay_out_of_shape_is_refused_with_s398() {
    let n = || ColumnType::Bigint;
    let why = |q: &OverlaySelect| match overlay_select(q) {
        Err(RenderError::Overlay(why)) => why,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        why(&read(&["id", "v"], Cond::True, &[])),
        "no column to overlay"
    );
    assert_eq!(
        why(&read(&["id", "v"], Cond::True, &[("v", n()), ("v", n())])),
        "a column overlaid twice"
    );
    assert_eq!(
        why(&read(&["id"], Cond::True, &[("id", n())])),
        "a key column overlaid"
    );
    assert_eq!(
        why(&read(&["tenant_id"], Cond::True, &[("tenant_id", n())])),
        "a key column overlaid"
    );
    for ty in [ColumnType::Bytea, ColumnType::Int4Array] {
        assert_eq!(
            why(&read(&["id", "v"], Cond::True, &[("v", ty)])),
            "a type the overlay cannot hold"
        );
    }
    assert_eq!(
        why(&read(&["id"], Cond::True, &[("v", n())])),
        "an overlaid column the select does not read"
    );
    let mut zero = read(&["id", "v"], Cond::True, &[("v", n())]);
    zero.overlay.job = 0;
    assert_eq!(why(&zero), "a job id below 1");
    let on = "a filter or order on an overlaid column";
    let v = col("t0", "v");
    let filters = [
        Cond::Cmp {
            col: v.clone(),
            op: CmpOp::Eq,
            value: Value::Int(1),
        },
        Cond::IsNull {
            col: v.clone(),
            negated: false,
        },
        Cond::Row {
            terms: vec![(v.clone(), Value::Int(1))],
            op: CmpOp::Gt,
        },
        Cond::RowIn {
            cols: vec![v.clone()],
            rows: vec![vec![Value::Int(1)]],
        },
        Cond::Not(Box::new(Cond::Or(vec![
            Cond::False,
            Cond::IsNull {
                col: v.clone(),
                negated: true,
            },
        ]))),
        Cond::Exists(Box::new(Exists {
            from: TableRef {
                table: id("shop_line"),
                alias: id("t1"),
            },
            join: vec![(col("t1", "order"), v.clone())],
            filter: Cond::True,
        })),
        term(CascadeTerm::NotRelied(NotRelied {
            table: id("shop_order"),
            id: v.clone(),
            own_job: None,
        })),
    ];
    for filter in filters {
        assert_eq!(
            why(&read(&["id", "v"], filter.clone(), &[("v", n())])),
            on,
            "{filter:?}"
        );
    }
    let mut ordered = read(&["id", "v"], Cond::True, &[("v", n())]);
    ordered.select.order = vec![OrderBy {
        col: v,
        dir: Dir::Desc,
        nulls_first: true,
    }];
    assert_eq!(why(&ordered), on);
}

#[test]
fn an_overlay_beside_other_columns_and_terms_renders() {
    let n = || ColumnType::Bigint;
    // A filter on another column, a related table's column of the same name and a term on the id
    // are fine.
    let fine = Cond::And(vec![
        Cond::Cmp {
            col: col("t0", "name"),
            op: CmpOp::Eq,
            value: Value::Text("a".to_owned()),
        },
        Cond::Exists(Box::new(Exists {
            from: TableRef {
                table: id("shop_line"),
                alias: id("t1"),
            },
            join: vec![(col("t1", "order"), col("t0", "id"))],
            filter: Cond::IsNull {
                col: col("t1", "v"),
                negated: false,
            },
        })),
        relied(Some(41)),
    ]);
    assert!(overlay_select(&read(&["id", "v"], fine, &[("v", n())])).is_ok());
}

#[test]
fn the_overlay_keeps_the_selects_own_refusals() {
    let mut q = read(&["id", "v"], Cond::True, &[("v", ColumnType::Bigint)]);
    q.select.limit = Some(crate::render::MAX_LIMIT + 1);
    assert_eq!(overlay_select(&q).unwrap_err().code(), "ZN-S301");
    let q = read(&[], Cond::True, &[("v", ColumnType::Bigint)]);
    assert_eq!(overlay_select(&q).unwrap_err().code(), "ZN-S302");
    let mut q = read(&["id", "v"], Cond::True, &[("v", ColumnType::Bigint)]);
    q.select.columns.push(col("zz", "x"));
    assert_eq!(overlay_select(&q).unwrap_err().code(), "ZN-S309");
}

/// The hiding term's states and the `ZN-H446` gate's agree: every hiding state is in the phase,
/// and the phase's one other state is `checking`, whose records stay visible (the check pass has
/// decided nothing) while its values are relied on.
#[test]
fn the_hiding_states_are_the_phase_past_its_check() {
    assert!(HIDING.iter().all(|s| PHASE.contains(s)), "{HIDING:?}");
    let visible: Vec<&str> = PHASE
        .iter()
        .copied()
        .filter(|s| !HIDING.contains(s))
        .collect();
    assert_eq!(visible, ["checking"]);
}

// ── which rows a job relies on (#833 step 4) ──

fn reliance_of(ids: &[i64], own_job: Option<i64>, filter: Cond) -> Reliance {
    Reliance {
        tenant: TenantId(7),
        from: TableRef {
            table: id("shop_order"),
            alias: id("t0"),
        },
        columns: vec![],
        ids: ids.to_vec(),
        own_job,
        filter,
    }
}

#[test]
fn the_reliance_read_answers_the_not_relied_probes_job_for_the_ids_asked() {
    let states = "IN ('checking', 'deleting', 'blocked')";
    let st = reliance(&reliance_of(&[3, 5], None, Cond::True)).unwrap();
    assert_eq!(
        st.sql,
        format!(
            "SELECT \"t0\".\"id\", CASE WHEN EXISTS (SELECT FROM \"zn_cascade\" AS \"zn$g\" WHERE \
             \"zn$g\".\"tenant_id\" = $1::int8 AND \"zn$g\".\"state\" {states}) THEN (SELECT \
             \"zn$v\".\"job\" FROM \"zn_cascade_value\" AS \"zn$v\" WHERE \"zn$v\".\"tenant_id\" = \
             $1::int8 AND \"zn$v\".\"model\" = $2::text AND \"zn$v\".\"id\" = \"t0\".\"id\" AND (SELECT \
             1 FROM \"zn_cascade\" AS \"zn$j\" WHERE \"zn$j\".\"tenant_id\" = $1::int8 AND \
             \"zn$j\".\"id\" = \"zn$v\".\"job\" AND \"zn$j\".\"state\" {states} LIMIT 1) IS NOT NULL \
             LIMIT 1) END FROM \"shop_order\" AS \"t0\" WHERE \"t0\".\"tenant_id\" = $1::int8 AND \
             \"t0\".\"id\" = ANY($3::int8[]) ORDER BY \"t0\".\"id\""
        )
    );
    assert_eq!(
        st.params,
        [
            Some(Value::Int(7)),
            Some(text("shop_order")),
            Some(text("{\"3\",\"5\"}"))
        ]
    );
    // The writer's own job left out, and a filter after the ids.
    let st = reliance(&reliance_of(
        &[3],
        Some(41),
        hiding(Jobs::Hiding, true, &[]),
    ))
    .unwrap();
    assert!(
        st.sql
            .contains("\"zn$v\".\"job\" <> $3::int8 AND (SELECT 1"),
        "{}",
        st.sql
    );
    assert!(
        st.sql
            .contains("\"t0\".\"id\" = ANY($4::int8[]) AND (NOT EXISTS"),
        "{}",
        st.sql
    );
}

#[test]
fn the_reliance_read_reads_its_columns_after_the_job() {
    let mut r = reliance_of(&[3], None, Cond::True);
    r.columns = vec![col("t0", "total"), col("t0", "name")];
    let st = reliance(&r).unwrap();
    assert!(
        st.sql
            .contains(" END, \"t0\".\"total\", \"t0\".\"name\" FROM \"shop_order\""),
        "{}",
        st.sql
    );
    r.columns = vec![col("zz", "total")];
    assert_eq!(reliance(&r).unwrap_err().code(), "ZN-S309");
}

#[test]
fn a_reliance_read_out_of_shape_is_refused() {
    let bad = |r: Reliance| reliance(&r).unwrap_err();
    assert_eq!(bad(reliance_of(&[], None, Cond::True)).code(), "ZN-S302");
    let page: Vec<i64> = (1..=i64::try_from(crate::render::MAX_ROW_IN_ROWS).unwrap()).collect();
    assert!(reliance(&reliance_of(&page, None, Cond::True)).is_ok());
    let over: Vec<i64> = (0..=i64::try_from(crate::render::MAX_ROW_IN_ROWS).unwrap()).collect();
    assert_eq!(bad(reliance_of(&over, None, Cond::True)).code(), "ZN-S314");
    assert_eq!(
        bad(reliance_of(&[1], Some(0), Cond::True)).code(),
        "ZN-S398"
    );
    let stray = Cond::IsNull {
        col: col("zz", "id"),
        negated: false,
    };
    assert_eq!(bad(reliance_of(&[1], None, stray)).code(), "ZN-S309");
}
