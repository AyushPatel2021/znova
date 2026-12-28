use serde_json::json;

use super::*;

fn walk() -> Walk {
    Walk {
        s0: 3,
        level: 2,
        edge: 1,
        after: Some(After { src: 40, child: 41 }),
        joined: 5,
        found: 6,
    }
}

fn refusal(constraint: &str) -> Refusal {
    Refusal {
        model: "contacts_contact".into(),
        constraint: constraint.into(),
    }
}

/// One of each phase, the walk with and without its keyset.
fn every_phase() -> Vec<Cursor> {
    vec![
        Cursor::start(),
        Cursor::Walk(walk()),
        Cursor::Escape {
            s0: 4,
            joined: 2,
            escapees: 9,
        },
        Cursor::Fence,
        Cursor::Await,
        Cursor::Clear,
        Cursor::Zero,
        Cursor::Round { k: 3 },
        Cursor::Constraint,
        Cursor::Checked,
        Cursor::Recount,
        Cursor::Refused {
            refusal: None,
            clean: Clean::Work,
        },
        Cursor::Refused {
            refusal: Some(refusal("credit_within_limit")),
            clean: Clean::Value,
        },
        Cursor::Refused {
            refusal: None,
            clean: Clean::Kept,
        },
    ]
}

#[test]
fn every_phase_reads_back_as_written() {
    for c in every_phase() {
        let json = c.encode().unwrap_or_else(|e| panic!("{c:?}: {e}"));
        assert_eq!(json["p"], json!(c.phase()));
        assert_eq!(Cursor::decode(&json), Ok(c));
    }
}

#[test]
fn a_new_job_walks_its_first_generation_from_the_roots() {
    assert_eq!(
        Cursor::start().encode().ok(),
        Some(
            json!({"p": "walk", "s0": 1, "level": 0, "edge": 0, "src": null, "child": null,
                    "joined": 0, "found": 0})
        )
    );
}

#[test]
fn the_keys_the_statements_patch_are_always_there() {
    let start = Cursor::start().encode().unwrap_or_default();
    for key in ["src", "child", "joined", "found"] {
        assert!(start.get(key).is_some(), "{key}");
    }
    let escape = Cursor::Escape {
        s0: 2,
        joined: 0,
        escapees: 0,
    };
    assert!(
        escape
            .encode()
            .unwrap_or_default()
            .get("escapees")
            .is_some()
    );
}

#[test]
fn the_widest_walk_fits_far_below_the_bound() {
    let widest = Cursor::Walk(Walk {
        s0: i64::MIN,
        level: i64::MIN,
        edge: u32::MAX,
        after: Some(After {
            src: i64::MIN,
            child: i64::MIN,
        }),
        joined: i64::MIN,
        found: i64::MIN,
    });
    let json = widest.encode().unwrap_or_default();
    assert!(printed_octets(&json) < MAX_CURSOR_OCTETS / 2);
    assert_eq!(Cursor::decode(&json), Ok(widest));
}

#[test]
fn a_refusal_too_long_to_store_is_refused_not_cut() {
    let fits = |constraint: &str| {
        Cursor::Refused {
            refusal: Some(refusal(constraint)),
            clean: Clean::Work,
        }
        .encode()
    };
    // The cursor's own keys and texts, then a constraint name: find the longest that fits.
    let base = printed_octets(&fits("").unwrap_or_default());
    let room = MAX_CURSOR_OCTETS - base;
    let at_bound = fits(&"m".repeat(room)).unwrap_or_default();
    assert_eq!(printed_octets(&at_bound), MAX_CURSOR_OCTETS);
    assert_eq!(
        fits(&"m".repeat(room + 1)),
        Err(CursorError::TooLong(MAX_CURSOR_OCTETS + 1))
    );
    // Escaped characters count as Postgres prints them.
    assert!(matches!(
        fits(&"\u{1}".repeat(room / 6 + 1)),
        Err(CursorError::TooLong(_))
    ));
}

#[test]
fn a_stored_value_of_another_shape_is_malformed() {
    let malformed = |json: Json| matches!(Cursor::decode(&json), Err(CursorError::Malformed(_)));
    assert!(malformed(json!([1])), "not an object");
    assert!(malformed(json!({"s0": 1})), "no phase");
    assert!(malformed(json!({"p": "wander"})), "an unknown phase");
    assert!(malformed(json!({"p": "fence", "s0": 1})), "an unknown key");
    assert!(malformed(json!({"p": "round"})), "a missing key");
    assert!(
        malformed(json!({"p": "round", "k": "3"})),
        "a text for an integer"
    );
    assert!(
        malformed(
            json!({"p": "walk", "s0": 1, "level": 0, "edge": -1, "src": null,
                         "child": null, "joined": 0, "found": 0})
        ),
        "an edge out of range"
    );
    assert!(
        malformed(
            json!({"p": "walk", "s0": 1, "level": 0, "edge": 0, "src": 4,
                         "joined": 0, "found": 0})
        ),
        "half a keyset"
    );
    assert!(
        malformed(json!({"p": "refused", "clean": "dust"})),
        "an unknown clean-up step"
    );
    assert!(
        malformed(json!({"p": "refused", "clean": "work", "model": "m"})),
        "half a refusal"
    );
    assert!(
        malformed(
            json!({"p": "refused", "clean": "work", "model": "m", "constraint": "c",
                         "message": "no longer kept"})
        ),
        "a message, which the registry gives"
    );
    let long = json!({"p": "fence", "pad": "x".repeat(MAX_CURSOR_OCTETS)});
    assert!(matches!(
        Cursor::decode(&long),
        Err(CursorError::TooLong(_))
    ));
}

#[test]
fn octets_are_counted_as_postgres_prints_jsonb() {
    // `jsonb_out`: ", " between members, ": " after keys; escapes as serde's.
    assert_eq!(printed_octets(&json!({"a": 1, "b": [true, null]})), 27);
    assert_eq!(printed_octets(&json!("a\"b\\c\nd\u{1}é")), 20);
    assert_eq!(printed_octets(&json!([])), 2);
    assert_eq!(printed_octets(&json!({})), 2);
    assert_eq!(printed_octets(&json!(false)), 5);
}

#[test]
fn errors_say_what_is_wrong() {
    assert_eq!(
        CursorError::TooLong(600).to_string(),
        "a delete job's cursor of 600 octets is above 512"
    );
    assert!(
        CursorError::Malformed("no phase")
            .to_string()
            .ends_with("no phase")
    );
}
