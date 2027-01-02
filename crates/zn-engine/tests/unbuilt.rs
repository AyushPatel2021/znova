//! Manifest keys this release reads and does not build yet (docs/decisions.md 4.2 part 11.3, "A new
//! manifest key ships in installed modules only in a release after the release that reads it"): each is
//! read by name with any value and written back as the same value, `zn check` and the registry load
//! refuse it at its pointer (`ZN-E625`), and a key outside the table is still no key of the manifest.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

const SALES: usize = 1;
const UNBUILT: &str = code::UNBUILT_KEY;

/// Every key, by the pointer of the object that takes it (the objects of [`modules`]).
const KEYS: &[(&str, &[&str])] = &[
    (
        "",
        &[
            "field_access",
            "migrations",
            "apps",
            "app_extensions",
            "setting_defaults",
        ],
    ),
    (
        "/models/1",
        &[
            "points",
            "guards",
            "database_rules",
            "archive",
            "duplicate",
            "tree",
            "settings",
        ],
    ),
    ("/models/1/capabilities", &["company"]),
    ("/models/1/fields/1", FIELD),
    ("/models/1/fields/3", FIELD),
    (
        "/models/1/fields/5/compute",
        &["points", "zones", "on_read"],
    ),
    (
        "/models/1/constraints/1",
        &["finds", "settings", "settings_of"],
    ),
    ("/models/1/actions/0", ACTION),
    ("/models/1/actions/0/params/0", &["fits"]),
    ("/extensions/0", EXTENSION),
    ("/extensions/0/fields/2", FIELD),
    (
        "/extensions/0/fields/2/compute",
        &["points", "zones", "on_read"],
    ),
    ("/extensions/0/fields/3/type", &["encodings"]),
    ("/extensions/0/actions/0", ACTION),
    ("/extensions/0/actions/0/params/0", &["fits"]),
    (
        "/schedules/0",
        &[
            "runs", "finds", "then", "changes", "splits", "files", "archived",
        ],
    ),
];

const FIELD: &[&str] = &[
    "fits",
    "default_reads",
    "duplicate",
    "default_settings",
    "by",
];

const EXTENSION: &[&str] = &[
    "constraints",
    "overrides",
    "fills",
    "guards",
    "steps",
    "fits",
    "database_rules",
];

const ACTION: &[&str] = &[
    "points",
    "runs",
    "batch",
    "finds",
    "then",
    "changes",
    "splits",
    "files",
    "form",
    "settings",
    "settings_of",
];

/// The fixture modules, `sales` with a schedule, an argument on its action, and a computed field, a file
/// field and an action on its extension; `sales` as the types write it, without the defaults the fixture spells out.
fn modules() -> Vec<Json> {
    let mut m = all_json();
    let sales = &mut m[SALES];
    sales["schedules"] = json!([{
        "name": "nightly", "label": "Nightly", "help": "Looks at draft orders every night",
        "cron": "0 2 * * *", "function": "confirmOrders", "run_as": "sales:manager",
        "model": "sales:order", "reads": ["state"]
    }]);
    let params = json!([{"name": "payer", "label": "Payer", "help": "Who pays",
                         "type": {"kind": "ref", "target": "contacts:contact"}}]);
    sales["models"][1]["actions"][0]["params"] = params.clone();
    let extension = &mut sales["extensions"][0];
    let fields = extension["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("the extension has fields"));
    assert_eq!(fields.len(), 2, "the computed field is field 2");
    fields.push(json!({
        "name": "rank", "stable_id": 90, "label": "Rank", "help": "Place among the contacts",
        "type": {"kind": "int"},
        "compute": {"function": "computeTotal", "depends": ["name"], "store": true}
    }));
    fields.push(json!({
        "name": "statement", "stable_id": 91, "label": "Statement", "help": "The last statement sent",
        "type": {"kind": "file"}
    }));
    extension["actions"] = json!([{
        "name": "review", "label": "Review", "help": "Looks at a contact",
        "function": "confirmOrders", "ai": "confirm", "records": "many", "reads": ["name"],
        "params": params
    }]);
    let written = serde_json::to_value(manifest(m[SALES].clone()));
    m[SALES] = written.unwrap_or_else(|e| panic!("{e}"));
    m
}

/// `modules()` with `key` of the object at `at` of `sales` set to `value`.
fn with(at: &str, key: &str, value: Json) -> Vec<Json> {
    let mut m = modules();
    insert(&mut m, at, key, value);
    m
}

fn insert(m: &mut [Json], at: &str, key: &str, value: Json) {
    m[SALES]
        .pointer_mut(at)
        .and_then(Json::as_object_mut)
        .unwrap_or_else(|| panic!("no object at {at}"))
        .insert(key.to_owned(), value);
}

/// What `zn check` finds: code, module and pointer.
fn findings(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let manifests: Vec<Manifest> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

/// Values of every JSON type, nested ones too: the reader knows the name of a key, never its shape.
fn values() -> [Json; 7] {
    [
        json!([{"name": "rule", "$row": {"deep": [1, -2.5, null, true, "x"]}, "take": "all"}]),
        json!({"sales:order_line": {"set": ["price"], "create": true}}),
        json!([]),
        json!("text"),
        json!(false),
        // Whole numbers a double does not hold: one past 2^53, and the largest and smallest kept.
        json!([9_007_199_254_740_993_u64, u64::MAX, i64::MIN]),
        Json::Null,
    ]
}

#[test]
fn each_key_is_written_back_as_it_was_read() {
    for (at, keys) in KEYS {
        for key in *keys {
            for value in values() {
                let m = with(at, key, value.clone());
                let read: Manifest = serde_json::from_value(m[SALES].clone())
                    .unwrap_or_else(|e| panic!("{at}/{key} {value}: {e}"));
                let back = serde_json::to_value(&read).unwrap_or_else(|e| panic!("{e}"));
                assert_eq!(back, m[SALES], "{at}/{key} {value}");
            }
        }
    }
}

/// `null` is a value here, not an absent key: read as absent it would be dropped without a word.
#[test]
fn each_key_is_refused_at_its_pointer_and_adds_no_other_finding() {
    let clean = findings(modules());
    assert!(
        !clean.iter().any(|(code, ..)| *code == UNBUILT),
        "{clean:?}"
    );
    for (at, keys) in KEYS {
        for key in *keys {
            for value in values() {
                let mut found = findings(with(at, key, value.clone()));
                found.retain(|f| !clean.contains(f));
                let want = [(UNBUILT, "sales".to_owned(), format!("{at}/{key}"))];
                assert_eq!(found, want, "{value}");
            }
        }
    }
}

#[test]
fn all_keys_together_give_one_finding_each_and_no_registry() {
    let mut m = modules();
    let mut want = Vec::new();
    for (at, keys) in KEYS {
        for key in *keys {
            insert(&mut m, at, key, json!([]));
            want.push(format!("{at}/{key}"));
        }
    }
    want.sort();
    let manifests: Vec<Manifest> = m.into_iter().map(manifest).collect();
    let refused = Registry::load(&manifests, &Catalog::default())
        .err()
        .unwrap_or_else(|| panic!("a module with an unbuilt key is never served"));
    let refused: Vec<_> = refused.iter().filter(|f| f.code == UNBUILT).collect();
    let got: Vec<&str> = refused.iter().map(|f| f.pointer.as_str()).collect();
    assert_eq!(got, want);
    for f in refused {
        assert!(f.is_error(), "{f:?}");
        assert!(f.message.contains("not built yet"), "{}", f.message);
        assert!(f.fix.is_some(), "{f:?}");
    }
}

/// An extension that holds only such a key adds something: it is not also told that it is empty.
#[test]
fn an_extension_with_only_an_unbuilt_key_is_not_empty() {
    let bare = |key: Option<&str>| {
        let mut m = all_json();
        let mut extension = json!({"target": "contacts:contact", "fields": []});
        if let Some(key) = key {
            extension[key] = json!([]);
        }
        m[SALES]["extensions"] = json!([extension]);
        findings(m)
            .into_iter()
            .filter(|(code, _, at)| ["ZN-E153", UNBUILT].contains(code) && at.starts_with("/ext"))
            .map(|(code, ..)| code)
            .collect::<Vec<_>>()
    };
    assert_eq!(bare(None), ["ZN-E153"]);
    for key in EXTENSION {
        assert_eq!(bare(Some(key)), [UNBUILT], "{key}");
    }
}

#[test]
fn a_key_outside_the_table_is_still_unknown() {
    let refused = |at: &str, key: &str| {
        let m = with(at, key, json!([]));
        let e = serde_json::from_value::<Manifest>(m[SALES].clone())
            .err()
            .unwrap_or_else(|| panic!("{at}/{key} is read"));
        assert!(e.to_string().contains(&format!("`{key}`")), "{at}: {e}");
    };
    for (at, _) in KEYS {
        refused(at, "pionts");
    }
    // A key of the table in an object it does not belong to.
    for (at, key) in [
        ("/models/1", "steps"),
        ("/models/1", "finds"),
        ("/models/1/fields/5", "points"),
        ("/models/1/fields/5/compute", "finds"),
        ("/models/1/fields/0/type", "encodings"),
        ("/models/1", "migrations"),
        ("/models/1", "fits"),
        ("/models/1", "suggest"),
        ("/models/1/actions/0", "fits"),
        ("/models/1/actions/0/params/0", "default_reads"),
        ("/extensions/0", "default_reads"),
        ("/models/1/constraints/0", "finds"),
        ("/models/1/constraints/1", "runs"),
        ("/models/1/actions/0", "steps"),
        ("/extensions/0", "points"),
        ("/schedules/0", "batch"),
        ("/schedules/0", "points"),
        ("", "finds"),
        ("", "settings"),
        ("/models/1", "by"),
        ("/models/1", "company"),
        ("/models/1", "archived"),
        ("/models/1", "on_read"),
        ("/models/1/capabilities", "settings"),
        ("/models/1/fields/1", "archive"),
        ("/models/1/fields/5", "on_read"),
        ("/models/1/actions/0", "default_settings"),
        ("/models/1/constraints/0", "settings"),
        ("/extensions/0", "tree"),
        ("/extensions/0", "duplicate"),
        ("/schedules/0", "archive"),
        ("/schedules/0", "settings"),
    ] {
        refused(at, key);
    }
}

/// A compute worked out on read has no function in the bundle: it is read without one, written back
/// without one, and refused for that key alone. Without either it is refused as before.
#[test]
fn a_compute_on_read_needs_no_function() {
    for at in [
        "/models/1/fields/5/compute",
        "/extensions/0/fields/2/compute",
    ] {
        let bare = |on_read: Option<Json>| {
            let mut m = modules();
            let compute = m[SALES]
                .pointer_mut(at)
                .and_then(Json::as_object_mut)
                .unwrap_or_else(|| panic!("no compute at {at}"));
            assert!(compute.remove("function").is_some(), "{at}");
            if let Some(on_read) = on_read {
                compute.insert("on_read".to_owned(), on_read);
            }
            m
        };
        let clean = findings(modules());
        let added = |m: Vec<Json>| {
            let mut found = findings(m);
            found.retain(|f| !clean.contains(f));
            found
        };
        for value in values() {
            let m = bare(Some(value.clone()));
            let read = manifest(m[SALES].clone());
            let back = serde_json::to_value(&read).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(back, m[SALES], "{at} {value}");
            let want = [(UNBUILT, "sales".to_owned(), format!("{at}/on_read"))];
            assert_eq!(added(m), want, "{value}");
        }
        let want = [(
            code::COMPUTE_FUNCTION,
            "sales".to_owned(),
            format!("{at}/function"),
        )];
        assert_eq!(added(bare(None)), want);
    }
}
