use serde_json::{Value, json};

use super::*;

fn table() -> &'static ViewOptions {
    view_options().unwrap_or_else(|e| panic!("{e}"))
}

/// The file as JSON, `edit` applied, read again.
fn edited(edit: impl FnOnce(&mut Value)) -> Result<ViewOptions, String> {
    let mut value: Value =
        serde_json::from_str(VIEW_OPTIONS_JSON).unwrap_or_else(|e| panic!("{e}"));
    edit(&mut value);
    read(&value.to_string())
}

fn refused(what: &str, says: &str, edit: impl FnOnce(&mut Value)) {
    let error = edited(edit).expect_err(what);
    assert!(
        error.starts_with("packages/sdk/src/view-options.json: "),
        "{what}: {error}"
    );
    assert!(error.contains(says), "{what}: {error}");
}

#[test]
fn the_sdk_file_reads_and_is_read_once() {
    let first = table();
    assert!(std::ptr::eq(first, table()));
    let classes: Vec<_> = first
        .devices
        .iter()
        .map(|d| (d.name.as_str(), d.max_width))
        .collect();
    assert_eq!(
        classes,
        [
            ("phone", Some(599)),
            ("tablet", Some(1023)),
            ("desktop", None)
        ]
    );
    assert_eq!(edited(|_| {}).as_ref(), Ok(first));
}

#[test]
fn an_unknown_missing_or_malformed_key_is_refused() {
    let sticky = |key: &'static str, value: Value| {
        move |v: &mut Value| v["kinds"]["list"]["sticky_columns"][key] = value
    };
    refused("a file key", "unknown field `extra`", |v| {
        v["extra"] = json!(1);
    });
    refused("a class key", "unknown field `min_width`", |v| {
        v["devices"][0]["min_width"] = json!(1);
    });
    refused(
        "an option key",
        "unknown field `label`",
        sticky("label", json!("x")),
    );
    refused(
        "a key of an int",
        "unknown field `step`",
        sticky(
            "type",
            json!({"kind": "int", "min": 0, "max": 8, "step": 2}),
        ),
    );
    refused(
        "a key of a size",
        "unknown field `max`",
        sticky("type", json!({"kind": "size", "max": 50})),
    );
    refused("a key of a bool", "unknown field `max`", |v| {
        v["kinds"]["list"]["resize"]["type"]["max"] = json!(1);
    });
    refused(
        "a type",
        "unknown variant `float`",
        sticky("type", json!({"kind": "float"})),
    );
    refused(
        "a preference",
        "unknown variant `tenant`",
        sticky("prefer", json!("tenant")),
    );
    refused("no default", "missing field `default`", |v| {
        if let Some(option) = v["kinds"]["list"]["resize"].as_object_mut() {
            option.remove("default");
        }
    });
}

#[test]
fn device_classes_are_named_once_and_widen_to_one_without_a_width() {
    let to = |classes: Value| move |v: &mut Value| v["devices"] = classes;
    refused("none", "no device class", to(json!([])));
    for bad in ["all", "Phone", "", "small-phone"] {
        refused(bad, "cannot name a device class", |v| {
            v["devices"][0]["name"] = json!(bad);
        });
    }
    refused("repeated", "\"phone\" is there twice", |v| {
        v["devices"][1]["name"] = json!("phone");
    });
    refused("not wider", "\"tablet\" ends at 599, not past 599", |v| {
        v["devices"][1]["max_width"] = json!(599);
    });
    refused("no width", "\"phone\" ends at 0, not past 0", |v| {
        v["devices"][0]["max_width"] = json!(0);
    });
    refused("two open", "\"tablet\" has no max_width", |v| {
        v["devices"][1] = json!({"name": "tablet"});
    });
    refused("none open", "\"desktop\", has a max_width", |v| {
        v["devices"][2]["max_width"] = json!(4000);
    });
    // The list's `presentation` names `phone`, so the classes keep it.
    let many = |n: usize| -> Value {
        (0..n)
            .map(|i| match i {
                0 => json!({"name": "phone", "max_width": 1}),
                i if i + 1 == n => json!({"name": format!("d{i}")}),
                i => json!({"name": format!("d{i}"), "max_width": i + 1}),
            })
            .collect()
    };
    assert!(edited(to(many(MAX_DEVICE_CLASSES))).is_ok());
    refused(
        "too many",
        "9 device classes, more than 8",
        to(many(MAX_DEVICE_CLASSES + 1)),
    );
}

#[test]
fn a_kind_the_registry_lacks_and_a_malformed_name_are_refused() {
    refused("a kind", "no view kind \"grid\"", |v| {
        v["kinds"]["grid"] = json!({});
    });
    refused("a name", "list \"Wide\": not a snake_case name", |v| {
        v["kinds"]["list"]["Wide"] = v["kinds"]["list"]["resize"].clone();
    });
}

#[test]
fn a_kind_or_an_option_written_twice_is_refused() {
    // Raw text: a parsed value holds each key once already.
    let twice = |what: &str, opening: &str, again: &str| {
        assert_eq!(VIEW_OPTIONS_JSON.matches(opening).count(), 1, "{opening}");
        let text = VIEW_OPTIONS_JSON.replacen(opening, &format!("{again}{opening}"), 1);
        let error = read(&text).expect_err(what);
        assert!(
            error.contains(&format!("the {what} is written twice")),
            "{what}: {error}"
        );
    };
    twice(
        "view kind \"calendar\"",
        "\"calendar\": {",
        "\"calendar\": {}, ",
    );
    twice(
        "option \"resize\"",
        "\"resize\": {",
        "\"resize\": {\"type\": {\"kind\": \"bool\"}, \"default\": true, \"devices\": false, \"prefer\": \"none\"}, ",
    );
}

#[test]
fn an_option_never_takes_the_name_of_a_root_attribute() {
    for name in ["model", "name", "label", "group_by", "start", "end"] {
        refused(
            name,
            &format!("list {name:?}: the name of an attribute"),
            |v| {
                v["kinds"]["list"][name] = v["kinds"]["list"]["resize"].clone();
            },
        );
    }
    // The sizes are the attributes that are options too.
    let sizes: Vec<_> = ViewKey::ALL.into_iter().filter(|k| k.is_size()).collect();
    assert_eq!(sizes.len(), 5);
    for size in sizes {
        let ok = edited(|v| {
            v["kinds"]["list"][size.name()] = v["kinds"]["list"]["page"].clone();
        });
        assert!(ok.is_ok(), "{ok:?}");
    }
}

#[test]
fn a_type_that_takes_nothing_or_repeats_itself_is_refused() {
    refused("min above max", "min 9 is above max 8", |v| {
        v["kinds"]["list"]["sticky_columns"]["type"]["min"] = json!(9);
    });
    refused("a negative min", "min -1 is below 0", |v| {
        v["kinds"]["list"]["sticky_columns"]["type"]["min"] = json!(-1);
    });
    for values in [json!([]), json!(["month", "month"])] {
        refused("an enum", "lists each of its values once", |v| {
            v["kinds"]["calendar"]["mode"]["type"]["values"] = values;
        });
    }
}

#[test]
fn an_enums_values_have_the_form_of_a_name() {
    // Written on the root beside device classes (`phone: cards, table`), so no `,`, `:` or space.
    for bad in [
        "",
        "Month",
        "4_days",
        "_day",
        "two weeks",
        "a,b",
        "a:b",
        "é",
    ] {
        refused(bad, &format!("the value {bad:?} is not of the form"), |v| {
            v["kinds"]["calendar"]["mode"]["type"]["values"] = json!(["month", bad]);
        });
    }
    let ok = edited(|v| {
        v["kinds"]["calendar"]["mode"]["type"]["values"] = json!(["month", "days_4"]);
    });
    assert!(ok.is_ok(), "{ok:?}");
}

#[test]
fn a_size_runs_to_the_renderers_bound_on_every_device() {
    let page = |value: Value| move |v: &mut Value| v["kinds"]["board"]["page"]["default"] = value;
    for ok in [json!(1), json!({"all": MAX_VIEW_PAGE, "phone": 1})] {
        assert!(edited(page(ok.clone())).is_ok(), "{ok}");
    }
    for bad in [
        json!(0),
        json!(MAX_VIEW_PAGE + 1),
        json!({"all": 20, "phone": 0}),
        json!("20"),
    ] {
        refused("a size", "is not a whole number from 1 to 10000", page(bad));
    }
}

#[test]
fn no_type_takes_a_longer_text_than_a_manifest_holds() {
    let says = "it takes a text of more than 64 characters";
    let name =
        |max: usize| move |v: &mut Value| v["kinds"]["chart"]["type"]["type"]["max"] = json!(max);
    assert!(edited(name(MAX_VIEW_OPTION_TEXT)).is_ok());
    refused("a name", says, name(MAX_VIEW_OPTION_TEXT + 1));
    let word = |n: usize| {
        move |v: &mut Value| {
            v["kinds"]["calendar"]["mode"]["type"]["values"] = json!(["month", "a".repeat(n)]);
        }
    };
    assert!(edited(word(MAX_VIEW_OPTION_TEXT)).is_ok());
    refused("a word", says, word(MAX_VIEW_OPTION_TEXT + 1));
}

#[test]
fn a_default_fits_its_type_and_covers_every_device() {
    for value in [json!(9), json!(-1), json!("1"), json!(true)] {
        refused("a default", "is not a whole number from 0 to 8", |v| {
            v["kinds"]["list"]["sticky_columns"]["default"] = value;
        });
    }
    let presentation =
        |value: Value| move |v: &mut Value| v["kinds"]["list"]["presentation"]["default"] = value;
    refused(
        "a class's default",
        "the default \"grid\" is not one of cards, table",
        presentation(json!({"all": "table", "phone": "grid"})),
    );
    refused(
        "no general default",
        "without a general one",
        presentation(json!({"phone": "cards"})),
    );
    refused(
        "an unknown class",
        "\"watch\", which is no device class",
        presentation(json!({"all": "table", "watch": "cards"})),
    );
    refused("one value for all", "on an option that takes none", |v| {
        v["kinds"]["list"]["resize"]["default"] = json!({"all": true, "phone": false});
    });
}

#[test]
fn a_retired_option_names_one_in_use() {
    let retire =
        |by: &'static str| move |v: &mut Value| v["kinds"]["list"]["resize"]["retired"] = json!(by);
    let ok = edited(retire("sticky_columns")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        ok.kinds["list"]["resize"].retired.as_deref(),
        Some("sticky_columns")
    );
    let says = "which is no option in use of the kind";
    refused("an unknown one", says, retire("widths"));
    refused("itself", says, retire("resize"));
}

#[test]
fn each_type_takes_its_own_values_alone() {
    let int = OptionType::Int { min: 0, max: 8 };
    let size = OptionType::Size {};
    let largest = i64::from(MAX_VIEW_PAGE);
    let choice = OptionType::Enum {
        values: vec!["day".into(), "week".into()],
    };
    let name = OptionType::Name { max: 4 };
    let text = |t: &str| OptionScalar::Text(t.to_owned());
    let of = |n: i64| OptionScalar::Int(n);
    let yes = OptionScalar::Bool(true);
    assert!(int.accepts(&of(0)) && int.accepts(&of(8)));
    for bad in [of(-1), of(9), text("1"), yes.clone()] {
        assert!(!int.accepts(&bad), "{bad}");
    }
    assert!(size.accepts(&of(1)) && size.accepts(&of(largest)));
    for bad in [of(0), of(largest + 1), text("1"), yes.clone()] {
        assert!(!size.accepts(&bad), "{bad}");
    }
    assert!(OptionType::Bool {}.accepts(&yes));
    assert!(!OptionType::Bool {}.accepts(&text("true")) && !OptionType::Bool {}.accepts(&of(1)));
    assert!(choice.accepts(&text("week")));
    assert!(!choice.accepts(&text("Week")) && !choice.accepts(&of(1)));
    for ok in ["bar", "a_1_", "line"] {
        assert!(name.accepts(&text(ok)), "{ok}");
    }
    for bad in ["", "lines", "Bar", "1a", "_a", "a-b", "é"] {
        assert!(!name.accepts(&text(bad)), "{bad}");
    }
    assert!(!name.accepts(&yes));
    assert_eq!(
        [int, size, OptionType::Bool {}, choice, name].map(|t| t.describe()),
        [
            "a whole number from 0 to 8",
            "a whole number from 1 to 10000",
            "true or false",
            "one of day, week",
            "a name of at most 4 characters (lowercase letters, digits and _, a letter first)"
        ]
    );
}

#[test]
fn an_option_named_like_a_size_is_a_size() {
    for size in ViewKey::ALL.into_iter().filter(|k| k.is_size()) {
        for kind in [
            json!({"kind": "int", "min": 1, "max": 100}),
            json!({"kind": "bool"}),
        ] {
            refused(
                size.name(),
                &format!("list {:?}: the name of a size", size.name()),
                |v| {
                    v["kinds"]["list"][size.name()] = json!({"type": kind, "default": 20,
                        "devices": false, "prefer": "none"});
                },
            );
        }
    }
}

/// `spec/vectors/view-options.json`, which the SDK's `accepts` runs too: both languages take the
/// same values of every type.
#[test]
fn the_shared_cases_take_the_same_values_as_the_sdk() {
    let text = include_str!("../../../../spec/vectors/view-options.json");
    let vectors: Value = serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}"));
    let cases = vectors["cases"]
        .as_array()
        .unwrap_or_else(|| panic!("no cases"));
    for kind in ["int", "size", "bool", "enum", "name"] {
        for takes in [true, false] {
            let held = |c: &Value| c["type"]["kind"] == kind && c["takes"] == takes;
            assert!(cases.iter().any(held), "{kind}: no case for {takes}");
        }
    }
    let wrong: Vec<&Value> = cases
        .iter()
        .filter(|case| {
            let of: OptionType = serde_json::from_value(case["type"].clone())
                .unwrap_or_else(|e| panic!("{case}: {e}"));
            // A value that is no scalar is one no option takes.
            let takes = serde_json::from_value::<OptionScalar>(case["value"].clone())
                .is_ok_and(|value| of.accepts(&value));
            case["takes"] != takes
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}
