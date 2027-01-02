use super::*;
use zn_sql::sequence::{Assign, Part};

fn id(s: &str) -> Ident {
    match Ident::new(s) {
        Ok(i) => i,
        Err(e) => panic!("{e}"),
    }
}

/// `O{yy}{month}-{n:3}`, monthly, per company, dated by `dated`, numbered at `confirmed`.
fn order() -> Numbered {
    Numbered {
        model: "sales:1".into(),
        field: "sales:2".into(),
        column: id("number"),
        parts: vec![
            Part::Text("O".into()),
            Part::Yy,
            Part::Month,
            Part::Text("-".into()),
            Part::Counter { width: 3 },
        ],
        reset: Reset::Month,
        scope: vec![id("company")],
        date: Some(id("dated")),
        assign: Assign::When {
            column: id("state"),
            values: vec!["confirmed".into(), "done".into()],
        },
        start: 1,
        kind: zn_sql::sequence::Kind::Gapless,
    }
}

fn text(v: &str) -> Value {
    Value::Text(v.to_owned())
}

#[test]
fn the_series_guard_keeps_the_scope_and_the_period() -> Result<(), ApiError> {
    assert_eq!(
        series_guard(&order(), &[id("note")], &[Some(text("x"))])?,
        None
    );
    let Some(Cond::Or(either)) = series_guard(
        &order(),
        &[id("company"), id("dated")],
        &[Some(Value::Int(4)), Some(Value::Date("2026-02-14".into()))],
    )?
    else {
        panic!("a guard");
    };
    assert_eq!(
        either[0],
        Cond::IsNull {
            col: col(&id("number"))?,
            negated: false
        }
    );
    let Cond::And(same) = &either[1] else {
        panic!("the same series");
    };
    assert_eq!(
        same,
        &[
            Cond::Cmp {
                col: col(&id("company"))?,
                op: CmpOp::Eq,
                value: Value::Int(4)
            },
            Cond::Cmp {
                col: col(&id("dated"))?,
                op: CmpOp::Ge,
                value: Value::Date("2026-02-01".into())
            },
            Cond::Cmp {
                col: col(&id("dated"))?,
                op: CmpOp::Le,
                value: Value::Date("2026-02-28".into())
            },
        ]
    );
    // A null scope value keeps only a null; a null date keeps no period.
    let Some(Cond::Or(either)) =
        series_guard(&order(), &[id("company"), id("dated")], &[None, None])?
    else {
        panic!("a guard");
    };
    assert_eq!(
        either[1],
        Cond::And(vec![
            Cond::IsNull {
                col: col(&id("company"))?,
                negated: false
            },
            Cond::False
        ])
    );
    // A series never reset keeps any date.
    let mut never = order();
    never.reset = Reset::Never;
    let Some(Cond::Or(either)) = series_guard(&never, &[id("dated")], &[None])? else {
        panic!("a guard");
    };
    assert_eq!(either[1], Cond::And(Vec::new()));
    Ok(())
}

#[test]
fn periods_run_from_their_first_to_their_last_day() {
    let d = |t: &str| Value::Date(t.to_owned());
    let p = |r, t: &str| period(r, &d(t));
    assert_eq!(
        p(Reset::Year, "2026-07-04"),
        Some(("2026-01-01".into(), "2026-12-31".into()))
    );
    assert_eq!(
        p(Reset::Month, "2028-02-10"),
        Some(("2028-02-01".into(), "2028-02-29".into()))
    );
    assert_eq!(
        p(Reset::Month, "2100-02-10"),
        Some(("2100-02-01".into(), "2100-02-28".into()))
    );
    assert_eq!(
        p(Reset::Month, "2000-02-10"),
        Some(("2000-02-01".into(), "2000-02-29".into()))
    );
    assert_eq!(
        p(Reset::Month, "2026-04-30"),
        Some(("2026-04-01".into(), "2026-04-30".into()))
    );
    assert_eq!(
        p(Reset::Month, "9999-12-31"),
        Some(("9999-12-01".into(), "9999-12-31".into()))
    );
    assert_eq!(
        p(Reset::Day, "2026-12-31"),
        Some(("2026-12-31".into(), "2026-12-31".into()))
    );
    assert_eq!(p(Reset::Never, "2026-12-31"), None);
    assert_eq!(p(Reset::Day, "2026-02-30"), None);
    assert_eq!(period(Reset::Day, &Value::Int(3)), None);
}

#[test]
fn a_failed_draw_answers_by_its_cause() {
    let series = draw_error(&DbError::Series {
        rule: zn_sql::sequence::DATE_NULL,
        ids: vec![12, 13],
    });
    assert_eq!(
        (series.status, series.code),
        (StatusCode::CONFLICT, code::SEQUENCE_SERIES)
    );
    assert_eq!(
        series.extra.as_deref(),
        Some(&("id", serde_json::json!(12)))
    );
    assert!(
        series.message.contains("no series date"),
        "{}",
        series.message
    );
    // A missed series (#666) has its own text and fix, under the same code and id.
    let missed = draw_error(&DbError::Series {
        rule: zn_sql::sequence::SERIES_MISSED,
        ids: vec![14],
    });
    assert_eq!(
        (missed.status, missed.code),
        (StatusCode::CONFLICT, code::SEQUENCE_SERIES)
    );
    assert_eq!(
        missed.extra.as_deref(),
        Some(&("id", serde_json::json!(14)))
    );
    assert!(
        missed.message.contains("match no counter of their series"),
        "{}",
        missed.message
    );
    assert_ne!(missed.fix, series.fix);
    assert!(
        missed
            .fix
            .as_deref()
            .is_some_and(|f| f.contains("report it")),
        "{:?}",
        missed.fix
    );
    let max = draw_error(&DbError::CounterMax);
    assert_eq!((max.status, max.code), (StatusCode::CONFLICT, "ZN-S351"));
    let other = draw_error(&DbError::Connect("down".into()));
    assert_eq!(other.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        immutable("number", "/values/number".into()).status,
        StatusCode::CONFLICT
    );
    assert_eq!(series_moved(4).code, code::SEQUENCE_SERIES);
}

// ── draw metrics | #557 ──

#[test]
fn the_meter_counts_draws_per_kind_and_refusals_by_their_code_only() {
    let meter = SequenceMeter::default();
    assert_eq!(meter.snapshot(), SequenceStat::default());
    meter.drawn(&zn_sql::sequence::Drawn {
        numbered: 4,
        gapless: 3,
        fast: 2,
    });
    meter.drawn(&zn_sql::sequence::Drawn {
        numbered: 1,
        gapless: 0,
        fast: 1,
    });
    let answer = |c: &'static str| ApiError::new(StatusCode::CONFLICT, c, "x");
    for (_, c) in REFUSALS {
        meter.refused(&answer(c));
    }
    meter.refused(&answer(code::SEQUENCE_SERIES));
    meter.refused(&draw_error(&DbError::CounterMax));
    // Other answers, near ones included, count nothing.
    for c in ["ZN-H417", "ZN-H818", "ZN-H819", "ZN-S353", "ZN-S350"] {
        meter.refused(&answer(c));
    }
    assert_eq!(
        meter.snapshot(),
        SequenceStat {
            gapless: 3,
            fast: 3,
            explicit: 1,
            immutable: 1,
            series: 2,
            held: 1,
            exhausted: 2,
            taken: 1,
        }
    );
}

#[test]
fn every_refusal_answer_is_counted_under_its_reason() {
    let meter = SequenceMeter::default();
    meter.refused(&immutable("number", "/values/number".into()));
    meter.refused(&series_moved(4));
    meter.refused(&draw_error(&DbError::Series {
        rule: zn_sql::sequence::SERIES_MISSED,
        ids: vec![1],
    }));
    let s = meter.snapshot();
    assert_eq!((s.immutable, s.series, s.explicit), (1, 2, 0));
}

// ── The two-digit year | #1011 ──

/// The two-digit year and a given number's own date: a text and a fix each.
#[test]
fn a_year_outside_and_a_number_of_no_real_date_say_what_to_correct() {
    for (rule, message, fix) in [
        (
            zn_sql::sequence::YEAR_OUTSIDE,
            "more than 50 years back or 49 ahead",
            "check the year",
        ),
        (
            zn_sql::sequence::KEPT_PARTS,
            "shows no real date",
            "correct the number",
        ),
    ] {
        let answer = draw_error(&DbError::Series {
            rule,
            ids: vec![15],
        });
        assert_eq!(
            (answer.status, answer.code),
            (StatusCode::CONFLICT, code::SEQUENCE_SERIES)
        );
        assert_eq!(
            answer.extra.as_deref(),
            Some(&("id", serde_json::json!(15)))
        );
        assert!(answer.message.contains(message), "{}", answer.message);
        assert!(
            answer.fix.as_deref().is_some_and(|f| f.contains(fix)),
            "{:?}",
            answer.fix
        );
    }
}

/// A drawn number another record holds: the unique rule's code, whatever the index is called.
#[test]
fn a_taken_number_answers_the_unique_code() {
    let failed = |state: &str| DbError::Query {
        sqlstate: Some(state.to_owned()),
        constraint: Some("sales_order__number__uq".to_owned()),
        message: "refused".to_owned(),
    };
    let taken = draw_error(&failed("23505"));
    assert_eq!(
        (taken.status, taken.code),
        (StatusCode::CONFLICT, code::UNIQUE)
    );
    assert!(
        taken
            .fix
            .as_deref()
            .is_some_and(|f| f.contains("next free number")),
        "{:?}",
        taken.fix
    );
    assert_ne!(draw_error(&failed("23514")).code, code::UNIQUE);
}
