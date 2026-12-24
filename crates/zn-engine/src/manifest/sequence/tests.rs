#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

fn date(text: &str) -> Date {
    Date::parse(text).unwrap()
}

#[test]
fn a_format_renders_its_parts_and_never_cuts_the_counter() {
    let f = Format::parse("ORD-{yy}{month}-{n:4}").unwrap();
    assert_eq!(f.render(1, date("2026-12-01")), "ORD-2612-0001");
    assert_eq!(f.render(10_000, date("2026-12-31")), "ORD-2612-10000");
    let f = Format::parse("{{{year}-{day}}}/{n}").unwrap();
    assert_eq!(f.render(7, date("0099-01-05")), "{0099-05}/7");
    assert_eq!(
        f.parts(),
        [
            Part::Text("{".into()),
            Part::Year,
            Part::Text("-".into()),
            Part::Day,
            Part::Text("}/".into()),
            Part::Counter { width: 1 },
        ]
    );
    assert_eq!(
        Format::parse("{n:18}")
            .unwrap()
            .render(COUNTER_MAX, date("2026-01-01"))
            .len(),
        18
    );
}

#[test]
fn a_format_breaking_a_rule_is_refused() {
    let long = format!("{}{{n}}", "x".repeat(FORMAT_MAX_CHARS));
    for (text, want) in [
        (long.as_str(), FormatError::TooLong(FORMAT_MAX_CHARS + 3)),
        ("A-\u{7}{n}", FormatError::NotPrintable('\u{7}')),
        ("A-{yy}", FormatError::NoCounter),
        ("{n}-{n:2}", FormatError::TwoCounters),
        ("{n:0}", FormatError::Width("0".into())),
        ("{n:19}", FormatError::Width("19".into())),
        ("{n:}", FormatError::Width(String::new())),
        ("{n:+3}", FormatError::Width("+3".into())),
        ("{n:300}", FormatError::Width("300".into())),
        ("{week}{n}", FormatError::UnknownPart("week".into())),
        ("A}{n}", FormatError::UnpairedBrace),
        ("A{n", FormatError::UnpairedBrace),
        ("A{{n}", FormatError::UnpairedBrace),
        ("A{{n}}", FormatError::NoCounter),
        ("A{y{n}}", FormatError::UnpairedBrace),
    ] {
        assert_eq!(Format::parse(text), Err(want), "{text:?}");
    }
    for e in [
        FormatError::TooLong(70),
        FormatError::NoCounter,
        FormatError::TwoCounters,
        FormatError::Width("0".into()),
        FormatError::UnknownPart("week".into()),
        FormatError::UnpairedBrace,
        FormatError::NotPrintable('\n'),
    ] {
        assert_ne!(e.to_string(), "");
    }
}

#[test]
fn the_widest_value_counts_the_counter_at_eighteen_digits() {
    assert_eq!(Format::parse("ORD-{yy}{month}-{n:4}").unwrap().widest(), 27);
    assert_eq!(
        Format::parse("{year}/{day}{n}").unwrap().widest(),
        4 + 1 + 2 + 18
    );
    assert_eq!(Format::parse("é{n}").unwrap().widest(), 19);
}

#[test]
fn a_format_shows_the_period_it_resets_on() {
    let shows = |text: &str| {
        let f = Format::parse(text).unwrap();
        [Reset::Never, Reset::Year, Reset::Month, Reset::Day].map(|r| f.shows(r))
    };
    assert_eq!(shows("{n}"), [true, false, false, false]);
    assert_eq!(shows("{yy}-{n}"), [true, true, false, false]);
    assert_eq!(shows("{year}{month}{n}"), [true, true, true, false]);
    assert_eq!(shows("{month}{day}{n}"), [true, false, false, false]);
    assert_eq!(shows("{yy}{month}{day}{n}"), [true, true, true, true]);
}

#[test]
fn periods_and_dates() {
    let d = date("2026-02-09");
    assert_eq!(Reset::Never.period(d), "");
    assert_eq!(Reset::Year.period(d), "2026");
    assert_eq!(Reset::Month.period(d), "2026-02");
    assert_eq!(Reset::Day.period(d), "2026-02-09");
    assert!(Date::parse("2024-02-29").is_some());
    assert!(Date::parse("2000-02-29").is_some());
    for bad in [
        "2026-02-29",
        "1900-02-29",
        "2026-04-31",
        "2026-13-01",
        "2026-00-10",
        "0000-01-01",
        "2026-1-01",
        "2026-01",
        "26-01-01",
        "2026-01-0a",
        "2026-01-00",
        "abcd-01-01",
    ] {
        assert_eq!(Date::parse(bad), None, "{bad}");
    }
}

#[test]
fn the_declaration_reads_and_writes_every_key() {
    let json = serde_json::json!({
        "kind": "gapless", "format": "ORD-{n}", "reset": "never", "scope": ["company"],
        "date": null, "assign": { "when": { "state": ["confirmed"] } }, "start": 1
    });
    let s: Sequence = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(
        s.assign,
        Assign::When([("state".to_owned(), vec!["confirmed".to_owned()])].into())
    );
    assert_eq!(serde_json::to_value(&s).unwrap(), json);
    let create: Assign = serde_json::from_value(serde_json::json!("create")).unwrap();
    assert_eq!(create, Assign::Create);
    let unknown = serde_json::json!({
        "kind": "fast", "format": "{n}", "reset": "day", "scope": [], "assign": "create",
        "start": 1, "step": 2
    });
    assert!(serde_json::from_value::<Sequence>(unknown).is_err());
}

#[test]
fn a_declaration_without_its_date_key_is_refused() {
    let full = serde_json::json!({
        "kind": "fast", "format": "{n}", "reset": "never", "scope": [], "date": null,
        "assign": "create", "start": 1
    });
    assert!(serde_json::from_value::<Sequence>(full.clone()).is_ok());
    let mut missing = full;
    missing.as_object_mut().unwrap().remove("date");
    let err = serde_json::from_value::<Sequence>(missing).unwrap_err();
    assert!(err.to_string().contains("missing field `date`"), "{err}");
}
