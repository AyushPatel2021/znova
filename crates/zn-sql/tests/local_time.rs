//! A local time in a zone (`Cond::Local`, docs/decisions.md 7.1 "A date's midnight in its own
//! offset", #810): Postgres resolves each date's midnight in the offset it has that day, from its own
//! zone data. Pinned against Postgres: a summer day in Berlin, Sydney on both sides of a change,
//! Kolkata's half-hour offset, Havana's repeated hour (the later occurrence) and Santiago's gap (the
//! offset before the change); and the comparison is an index condition on the column.
mod common;

use std::error::Error;
use std::fmt::Write as _;

use common::{col, firsts, items, setup};
use zn_sql::query::{CmpOp, Cond, LocalTime, Value};
use zn_sql::render::scoped_select;
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// `l.seen` within `[midnight of day, midnight of next)` in `zone`, and `l.name` of the case.
fn day_in(case: &str, zone: &str, day: &str, next: &str) -> Cond {
    let at = |local: &str| LocalTime {
        local: local.to_owned(),
        zone: std::sync::Arc::from(zone),
    };
    Cond::And(vec![
        Cond::Like {
            col: col("l", "name"),
            pattern: format!("{case}:%"),
            case_insensitive: false,
            negated: false,
        },
        Cond::Local {
            col: col("l", "seen"),
            op: CmpOp::Ge,
            at: at(day),
        },
        Cond::Local {
            col: col("l", "seen"),
            op: CmpOp::Lt,
            at: at(next),
        },
    ])
}

/// A day in a zone, rows stored at instants around its ends, and those inside it.
struct Case {
    name: &'static str,
    zone: &'static str,
    day: &'static str,
    next: &'static str,
    stored: [&'static str; 4],
    inside: [&'static str; 2],
}

const CASES: [Case; 7] = [
    // A summer day in Berlin is +02:00 whatever the offset today.
    Case {
        name: "berlin",
        zone: "Europe/Berlin",
        day: "2026-07-01",
        next: "2026-07-02",
        stored: [
            "2026-06-30T21:59:59Z",
            "2026-06-30T22:00:00Z",
            "2026-07-01T21:59:59Z",
            "2026-07-01T22:00:00Z",
        ],
        inside: ["2026-06-30T22:00:00Z", "2026-07-01T21:59:59Z"],
    },
    Case {
        name: "sydney",
        zone: "Australia/Sydney",
        day: "2026-07-01",
        next: "2026-07-02",
        stored: [
            "2026-06-30T13:59:59Z",
            "2026-06-30T14:00:00Z",
            "2026-07-01T13:59:59Z",
            "2026-07-01T14:00:00Z",
        ],
        inside: ["2026-06-30T14:00:00Z", "2026-07-01T13:59:59Z"],
    },
    // The southern autumn change: 5 April 2026 has 25 hours, +11:00 at its start, +10:00 at its end.
    Case {
        name: "sydney_change",
        zone: "Australia/Sydney",
        day: "2026-04-05",
        next: "2026-04-06",
        stored: [
            "2026-04-04T12:59:59Z",
            "2026-04-04T13:00:00Z",
            "2026-04-05T13:59:59Z",
            "2026-04-05T14:00:00Z",
        ],
        inside: ["2026-04-04T13:00:00Z", "2026-04-05T13:59:59Z"],
    },
    Case {
        name: "kolkata",
        zone: "Asia/Kolkata",
        day: "2026-07-01",
        next: "2026-07-02",
        stored: [
            "2026-06-30T18:29:59Z",
            "2026-06-30T18:30:00Z",
            "2026-07-01T18:29:59Z",
            "2026-07-01T18:30:00Z",
        ],
        inside: ["2026-06-30T18:30:00Z", "2026-07-01T18:29:59Z"],
    },
    // Havana repeats 00:00-01:00 on 3 November 2024: midnight is the later occurrence (05:00Z), so
    // 2 November has 25 hours and holds 04:30Z.
    Case {
        name: "havana_before",
        zone: "America/Havana",
        day: "2024-11-02",
        next: "2024-11-03",
        stored: [
            "2024-11-02T03:59:59Z",
            "2024-11-02T04:00:00Z",
            "2024-11-03T04:30:00Z",
            "2024-11-03T05:00:00Z",
        ],
        inside: ["2024-11-02T04:00:00Z", "2024-11-03T04:30:00Z"],
    },
    Case {
        name: "havana",
        zone: "America/Havana",
        day: "2024-11-03",
        next: "2024-11-04",
        stored: [
            "2024-11-03T04:30:00Z",
            "2024-11-03T05:00:00Z",
            "2024-11-04T04:59:59Z",
            "2024-11-04T05:00:00Z",
        ],
        inside: ["2024-11-03T05:00:00Z", "2024-11-04T04:59:59Z"],
    },
    // Santiago skips 00:00-01:00 on 8 September 2024: midnight is taken at the offset before the
    // change (-04:00, 04:00Z), so the day has 23 hours.
    Case {
        name: "santiago",
        zone: "America/Santiago",
        day: "2024-09-08",
        next: "2024-09-09",
        stored: [
            "2024-09-08T03:59:59Z",
            "2024-09-08T04:00:00Z",
            "2024-09-09T02:59:59Z",
            "2024-09-09T03:00:00Z",
        ],
        inside: ["2024-09-08T04:00:00Z", "2024-09-09T02:59:59Z"],
    },
];

/// The setup with one row per case and instant, named `<case>:<instant>`, in tenant 1, and
/// `filler` more rows an hour apart from 2020 for the plan.
fn schema(filler: u32) -> String {
    let mut sql = setup();
    for case in &CASES {
        for at in case.stored {
            let name = case.name;
            let _ = writeln!(
                sql,
                "INSERT INTO demo_item (tenant_id, name, seen) VALUES (1, '{name}:{at}', '{at}');"
            );
        }
    }
    let _ = write!(
        sql,
        "INSERT INTO demo_item (tenant_id, name, seen) SELECT 1 + g % 2, 'filler', \
         timestamptz '2020-01-01 00:00:00+00' + g * interval '1 hour' \
         FROM generate_series(1, {filler}) g;\n\
         CREATE INDEX demo_item_seen ON demo_item (tenant_id, seen);\n\
         ANALYZE demo_item;\n"
    );
    sql
}

#[tokio::test]
async fn each_date_is_its_own_midnight_in_the_zone() -> Result {
    let t = TestDb::new("sql", &schema(0)).await?;
    for case in &CASES {
        let filter = day_in(case.name, case.zone, case.day, case.next);
        let rows = t.db().select(&items(1, &["name"], filter)).await?;
        let want: Vec<Option<Value>> = case
            .inside
            .iter()
            .map(|at| Some(Value::Text(format!("{}:{at}", case.name))))
            .collect();
        assert_eq!(firsts(rows), want, "{}", case.name);
    }
    // Another tenant's rows never answer: the tenant still scopes the statement.
    let rows = t
        .db()
        .select(&items(
            2,
            &["name"],
            day_in("berlin", "Europe/Berlin", "2026-07-01", "2026-07-02"),
        ))
        .await?;
    assert!(rows.is_empty(), "{rows:?}");
    Ok(())
}

#[tokio::test]
async fn a_local_time_renders_as_timezone_of_two_text_parameters() -> Result {
    let st = scoped_select(&items(
        1,
        &["name"],
        Cond::Local {
            col: col("l", "seen"),
            op: CmpOp::Ne,
            at: LocalTime {
                local: "2026-07-01".to_owned(),
                zone: std::sync::Arc::from("Europe/Berlin"),
            },
        },
    ))?;
    assert!(
        st.sql
            .contains(r#""l"."seen" IS DISTINCT FROM timezone($2::text, $3::timestamp)"#),
        "{}",
        st.sql
    );
    assert_eq!(
        st.params[1..],
        [
            Some(Value::Text("Europe/Berlin".to_owned())),
            Some(Value::Text("2026-07-01".to_owned()))
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_day_is_an_index_condition_on_the_column() -> Result {
    let t = TestDb::new("sql", &schema(40_000)).await?;
    let st = scoped_select(&items(
        1,
        &["name"],
        day_in("berlin", "Europe/Berlin", "2026-07-01", "2026-07-02"),
    ))?;
    let plan = common::executed_plan(t.app_url(), None, &st).await?;
    let text = plan.join("\n");
    assert!(
        plan.iter()
            .any(|l| l.contains("Index Cond") && l.contains("seen") && l.contains("timezone")),
        "{text}"
    );
    assert!(!text.contains("Seq Scan"), "{text}");
    Ok(())
}
