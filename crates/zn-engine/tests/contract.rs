//! The contract between `@znova/sdk` and the engine. The SDK compiles every module in `spec/examples/` to
//! `dist/manifest.json` (committed); this test proves the engine reads each one and writes it back
//! unchanged, that they pass `zn check`, that the filter vectors parse as both sides expect, that
//! `spec/*.schema.json` lists exactly the field kinds and operators the Rust types know, that every
//! logic bundle the manifests name is there, and that `spec/vectors/encoding.json` matches
//! `zn_engine::encoding`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use zn_engine::check::{Severity, check};
use zn_engine::encoding::{encoding, is_logic_decimal, system_encoding};
use zn_engine::filter::{Filter, Op};
use zn_engine::manifest::{Constraint, FieldKind, LOGIC_FILE, MAX_ACTION_PARAMS, Manifest};
use zn_engine::physical::SYSTEM_COLUMNS;

fn spec() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every example's compiled manifest, by module folder name, in name order (hidden folders left out).
fn examples() -> Vec<(String, Value)> {
    let dir = spec().join("examples");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|e| panic!("{e}"))
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        // Hidden folders are never modules: `.gen` holds the typed registry `zn-types` writes.
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let manifest = read_json(&dir.join(&name).join("dist/manifest.json"));
            (name, manifest)
        })
        .collect()
}

fn parse(name: &str, json: &Value) -> Manifest {
    serde_json::from_value(json.clone())
        .unwrap_or_else(|e| panic!("{name}: the engine rejects the SDK output: {e}"))
}

/// The wire name of a field kind. Exhaustive on purpose: a new kind fails to compile here until the
/// schema, the SDK and the examples know it.
fn kind_name(kind: &FieldKind) -> &'static str {
    match kind {
        FieldKind::String { .. } => "string",
        FieldKind::Text => "text",
        FieldKind::RichText => "rich_text",
        FieldKind::Email => "email",
        FieldKind::Phone => "phone",
        FieldKind::Url => "url",
        FieldKind::Bool => "bool",
        FieldKind::Int => "int",
        FieldKind::Decimal { .. } => "decimal",
        FieldKind::Money { .. } => "money",
        FieldKind::Date => "date",
        FieldKind::Datetime => "datetime",
        FieldKind::Enum { .. } => "enum",
        FieldKind::Ref { .. } => "ref",
        FieldKind::RefMany { .. } => "ref_many",
        FieldKind::Children { .. } => "children",
        FieldKind::Json => "json",
        FieldKind::File { .. } => "file",
    }
}

const KINDS: [&str; 18] = [
    "string",
    "text",
    "rich_text",
    "email",
    "phone",
    "url",
    "bool",
    "int",
    "decimal",
    "money",
    "date",
    "datetime",
    "enum",
    "ref",
    "ref_many",
    "children",
    "json",
    "file",
];

fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn sdk_manifests_round_trip_exactly() {
    let examples = examples();
    assert!(
        examples.len() >= 5,
        "expected the spec examples, found {}",
        examples.len()
    );
    for (name, json) in &examples {
        let manifest = parse(name, json);
        let back = serde_json::to_value(&manifest).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            &back, json,
            "{name}: the engine writes the manifest back differently"
        );
    }
}

/// The examples must pass the real `zn check`: a rule the checker adds that the SDK does not enforce
/// shows up here first. Do not drop it if it starts failing; fix the SDK, the example or the rule.
#[test]
fn sdk_manifests_pass_check() {
    let manifests: Vec<Manifest> = examples()
        .iter()
        .map(|(name, json)| parse(name, json))
        .collect();
    let errors: Vec<_> = check(&manifests)
        .into_iter()
        .filter(|finding| finding.severity == Severity::Error)
        // The examples show every part of the SDK and are never planned, so their `where` checks stay
        // until the planner renders them; `zn check` refuses them for a module that is installed.
        .filter(|finding| {
            finding.code != zn_engine::check::code::CHECK_NOT_PLANNED
                || !KNOWN_WHERE_CHECKS
                    .contains(&(finding.module.as_str(), finding.pointer.as_str()))
        })
        .collect();
    assert!(
        errors.is_empty(),
        "zn check rejects the spec examples: {errors:#?}"
    );
}

#[test]
fn examples_cover_every_field_kind() {
    let mut seen: Vec<&str> = Vec::new();
    for (name, json) in examples() {
        let manifest = parse(&name, &json);
        let fields = manifest
            .models
            .iter()
            .flat_map(|m| &m.fields)
            .chain(manifest.extensions.iter().flat_map(|e| &e.fields));
        seen.extend(fields.map(|field| kind_name(&field.kind)));
    }
    for kind in KINDS {
        assert!(seen.contains(&kind), "no spec example uses a {kind} field");
    }
}

#[test]
fn schemas_list_the_rust_kinds_and_operators() {
    let manifest_schema = read_json(&spec().join("manifest.schema.json"));
    let defs = &manifest_schema["$defs"];
    assert_eq!(
        defs["action"]["properties"]["params"]["maxItems"],
        json!(MAX_ACTION_PARAMS)
    );
    let mut kinds: Vec<String> = [
        "kind_string",
        "kind_plain",
        "kind_decimal",
        "kind_money",
        "kind_enum",
        "kind_ref",
        "kind_ref_many",
        "kind_children",
        "kind_file",
    ]
    .iter()
    .flat_map(|def| {
        let kind = &defs[*def]["properties"]["kind"];
        strings(if kind["const"].is_null() {
            &kind["enum"]
        } else {
            &kind["const"]
        })
    })
    .collect();
    kinds.sort();
    let mut expected: Vec<String> = KINDS.iter().map(|k| (*k).to_owned()).collect();
    expected.sort();
    assert_eq!(
        kinds, expected,
        "manifest.schema.json field kinds differ from manifest::FieldKind"
    );

    let filter_schema = read_json(&spec().join("filter-ast.schema.json"));
    let ops = strings(&filter_schema["$defs"]["op"]["enum"]);
    let rust: Vec<String> = Op::ALL.iter().map(|op| op.as_str().to_owned()).collect();
    assert_eq!(
        ops, rust,
        "filter-ast.schema.json operators differ from filter::Op"
    );
}

#[test]
fn filter_vectors() {
    let vectors = read_json(&spec().join("vectors/filters.json"));
    let valid = vectors["valid"]
        .as_array()
        .unwrap_or_else(|| panic!("valid must be a list"));
    assert_ne!(valid.len(), 0, "no valid filter vectors");
    for src in valid {
        let filter = Filter::from_json(src).unwrap_or_else(|e| panic!("{src}: {e}"));
        assert_eq!(&filter.to_json(), src, "round trip");
    }
    let invalid = vectors["invalid"]
        .as_array()
        .unwrap_or_else(|| panic!("invalid must be a list"));
    assert_ne!(invalid.len(), 0, "no invalid filter vectors");
    for case in invalid {
        let err = Filter::from_json(&case["filter"])
            .err()
            .unwrap_or_else(|| panic!("{case}: must fail"));
        assert_eq!(
            Value::String(err.pointer.clone()),
            case["pointer"],
            "{case}: {err}"
        );
    }
}

/// A field kind of each wire name, with the options it needs.
fn sample_kind(name: &str) -> FieldKind {
    let options = match name {
        "decimal" => json!({"kind": name, "precision": 12, "scale": 2}),
        "money" => json!({"kind": name, "currency": "currency"}),
        "enum" => json!({"kind": name, "values": [{"key": "a", "label": "A"}]}),
        "ref" | "ref_many" => json!({"kind": name, "target": "a:b"}),
        "children" => json!({"kind": name, "target": "a:b", "inverse": "c"}),
        _ => json!({"kind": name}),
    };
    serde_json::from_value(options).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn encoding_vectors_match_the_engine() {
    let vectors = read_json(&spec().join("vectors/encoding.json"));
    let kinds = vectors["kinds"]
        .as_object()
        .unwrap_or_else(|| panic!("kinds must be an object"));
    assert_eq!(
        kinds.len(),
        KINDS.len(),
        "encoding.json kinds differ from FieldKind"
    );
    for name in KINDS {
        let kind = sample_kind(name);
        assert_eq!(kind_name(&kind), name);
        let engine = serde_json::to_value(encoding(&kind)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(kinds.get(name), Some(&engine), "{name}");
    }
    let system = vectors["system"]
        .as_object()
        .unwrap_or_else(|| panic!("system must be an object"));
    for column in SYSTEM_COLUMNS {
        let engine = system_encoding(column).map(|e| serde_json::to_value(e).ok());
        assert_eq!(engine.flatten().as_ref(), system.get(column), "{column}");
    }
    assert_eq!(
        system.len(),
        SYSTEM_COLUMNS.len() - 1,
        "every system column but tenant_id"
    );
    for (list, want) in [("valid", true), ("invalid", false)] {
        for case in vectors["decimals"][list].as_array().into_iter().flatten() {
            let text = case
                .as_str()
                .unwrap_or_else(|| panic!("{case} is not a string"));
            assert_eq!(is_logic_decimal(text), want, "{text:?}");
        }
    }
}

/// Every manifest that names a logic bundle ships it: `dist/logic.js` beside the manifest, each export
/// declared in it, each source file present (an inlined SDK library in `packages/sdk/src`). (Its SHA-256 is checked by the SDK tests; the install
/// executor checks it before installing.)
#[test]
fn logic_bundles_exist_and_declare_their_exports() {
    let dir = spec().join("examples");
    let mut bundles = 0;
    for (name, json) in examples() {
        let Some(logic) = parse(&name, &json).logic else {
            continue;
        };
        bundles += 1;
        assert_eq!(logic.file, LOGIC_FILE, "{name}");
        let path = dir.join(&name).join(&logic.file);
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for export in &logic.exports {
            let declared = [
                format!("export function {export}("),
                format!("export const {export} ="),
            ];
            assert!(
                declared.iter().any(|d| text.contains(d.as_str())),
                "{name}: {export} is not declared in {}",
                logic.file
            );
        }
        for file in &logic.files {
            let source = match file.path.strip_prefix("@znova/sdk/") {
                Some(library) => spec()
                    .join("../packages/sdk/src")
                    .join(format!("{library}.ts")),
                None => dir.join(&name).join(&file.path),
            };
            assert!(source.is_file(), "{name}: {} is missing", file.path);
        }
    }
    assert!(bundles > 0, "no spec example has logic");
}

/// The examples use every part of the logic contract, so the SDK emits each one and the engine reads it.
#[test]
fn examples_cover_the_logic_contract() {
    let manifests: Vec<Manifest> = examples()
        .iter()
        .map(|(name, json)| parse(name, json))
        .collect();
    let models = || manifests.iter().flat_map(|m| &m.models);
    assert_eq!(
        manifests.iter().filter(|m| m.principal.is_some()).count(),
        1,
        "one principal"
    );
    assert!(models().any(|m| !m.actions.is_empty()), "no example action");
    assert!(
        models()
            .flat_map(|m| &m.actions)
            .any(|a| !a.params.is_empty()),
        "no example action argument"
    );
    assert!(
        manifests
            .iter()
            .flat_map(|m| m.logic.iter().flat_map(|l| &l.files))
            .any(|f| f.path.starts_with("@znova/sdk/")),
        "no example inlines an SDK library"
    );
    assert!(
        models().any(|m| m
            .constraints
            .iter()
            .any(|c| matches!(c, Constraint::Logic { .. }))),
        "no example logic constraint"
    );
    assert!(
        models()
            .flat_map(|m| &m.fields)
            .any(|f| f.default_function.is_some()),
        "no example function default"
    );
}

/// The `where` checks the spec examples keep, which `zn check` refuses until the planner renders them
/// (module, pointer); a new example with one fails `sdk_manifests_pass_check`.
const KNOWN_WHERE_CHECKS: [(&str, &str); 4] = [
    ("base", "/models/1/constraints/1"),
    ("contacts", "/models/0/constraints/0"),
    ("sales", "/models/0/constraints/0"),
    ("sales", "/models/1/constraints/0"),
];

/// The examples declare every privacy key (decisions 7.11 part 1), so the SDK writes each one, the engine
/// reads it back unchanged, and the registry builds the person graph from it.
#[test]
fn examples_cover_the_privacy_contract() {
    use zn_engine::manifest::Subject;
    use zn_engine::physical::Catalog;
    use zn_engine::registry::Registry;
    let manifests: Vec<Manifest> = examples()
        .iter()
        .map(|(name, json)| parse(name, json))
        .collect();
    let models = || manifests.iter().flat_map(|m| &m.models);
    let fields = || {
        models().flat_map(|m| &m.fields).chain(
            manifests
                .iter()
                .flat_map(|m| m.extensions.iter().flat_map(|e| &e.fields)),
        )
    };
    assert!(models().any(|m| m.person), "no example person model");
    assert!(
        models().any(|m| m.retention.is_some()),
        "no example retention"
    );
    assert!(
        fields().any(|f| f.sensitive && f.lookup),
        "no example lookup field"
    );
    assert!(
        fields().any(|f| f.erase.is_some()),
        "no example erase value"
    );
    assert!(fields().any(|f| f.ai), "no example ai field");
    assert!(
        fields().any(|f| matches!(f.subject, Some(Subject::Retain(_)))),
        "no example retain"
    );
    assert!(
        fields().any(|f| f.subject == Some(Subject::Anonymise)),
        "no example anonymise"
    );
    let reg = Registry::load(&manifests, &Catalog::default())
        .unwrap_or_else(|e| panic!("the examples do not load: {e:#?}"));
    assert_eq!(reg.erasures().len(), 1, "one person model in the examples");
    let erasure = &reg.erasures()[0];
    assert!(erasure.reached.len() > 1 && !erasure.edges.is_empty());
    assert_eq!(erasure.delete_order.len(), erasure.reached.len());
}

/// `spec/manifest.schema.json` lists exactly the keys of a view and of a group term the Rust types
/// write (decisions 4.2 part 11.3), and its top-level keys include `views` between `patches` and `logic`.
#[test]
fn the_schema_lists_the_rust_view_keys() {
    use std::collections::BTreeMap;
    use zn_engine::manifest::{
        Axis, Bucket, GroupTerm, MAX_VIEW_OPTION_TEXT, Node, OptionScalar, OptionValue, View,
    };
    let schema = read_json(&spec().join("manifest.schema.json"));
    let keys = |v: &Value| -> Vec<String> {
        let mut k: Vec<String> = v
            .as_object()
            .map_or_else(Vec::new, |o| o.keys().cloned().collect());
        k.sort();
        k
    };
    let every = View {
        id: "sales:order_board".into(),
        kind: "board".into(),
        model: "sales:order".into(),
        label: Some("Pipeline".into()),
        group_by: vec![GroupTerm::Term {
            field: "quoted_on".into(),
            bucket: Some(Bucket::Month),
            axis: Some(Axis::Columns),
        }],
        page: Some(1),
        columns: Some(1),
        lanes: Some(1),
        lane_page: Some(1),
        rows: Some(1),
        start: Some("quoted_on".into()),
        end: Some("closed_on".into()),
        options: BTreeMap::from([(
            "page".to_owned(),
            OptionValue::General(OptionScalar::Int(5)),
        )]),
        template: vec![Node::Text {
            text: "Total".into(),
            line: 2,
        }],
    };
    let written = serde_json::to_value(&every).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        keys(&schema["$defs"]["view"]["properties"]),
        keys(&written),
        "manifest.schema.json view keys differ from manifest::View"
    );
    let option = &schema["$defs"]["view_option"]["oneOf"];
    for text in [&option[0], &option[1]["additionalProperties"]] {
        assert_eq!(text["maxLength"], json!(MAX_VIEW_OPTION_TEXT));
    }
    let term = &schema["$defs"]["group_term"]["oneOf"][1]["properties"];
    assert_eq!(
        keys(term),
        keys(&written["group_by"][0]),
        "manifest.schema.json group term keys differ from manifest::GroupTerm"
    );
    // The top-level keys in the order the Rust type writes them (the schema's text, since a JSON map
    // here is sorted).
    let text =
        fs::read_to_string(spec().join("manifest.schema.json")).unwrap_or_else(|e| panic!("{e}"));
    let at = |k: &str| text.find(&format!("\n    \"{k}\": {{"));
    assert!(
        at("patches").is_some() && at("patches") < at("views") && at("views") < at("logic"),
        "views sits between patches and logic"
    );
}

/// `spec/manifest.schema.json` lists exactly the keys of a template node (each form), a directive,
/// a view patch and an op the Rust types write (docs/decisions.md 4.4 part 1), and its top-level
/// keys hold `view_patches` between `views` and `logic`.
#[test]
fn the_schema_lists_the_rust_template_and_patch_keys() {
    use std::collections::BTreeMap;
    use zn_engine::manifest::{Directive, Element, Node, Op, OpKind, Place, ViewPatch};
    let schema = read_json(&spec().join("manifest.schema.json"));
    let defs = &schema["$defs"];
    let keys = |v: &Value| -> Vec<String> {
        let mut k: Vec<String> = v
            .as_object()
            .map_or_else(Vec::new, |o| o.keys().cloned().collect());
        k.sort();
        k
    };
    let directive = Directive {
        name: "on".into(),
        argument: Some("click".into()),
        modifiers: vec!["stop".into()],
        expression: Some("go()".into()),
        line: 3,
    };
    let element = Element {
        tag: "group".into(),
        line: 2,
        attributes: BTreeMap::from([("id".to_owned(), "main".to_owned())]),
        directives: vec![directive.clone()],
        children: vec![
            Node::Text {
                text: "Total".into(),
                line: 4,
            },
            Node::Interpolation {
                interpolation: "record.total".into(),
                line: 5,
            },
        ],
    };
    let element_json = written(&Node::Element(element.clone()));
    assert_eq!(
        keys(&defs["view_element"]["properties"]),
        keys(&element_json),
        "manifest.schema.json element keys differ from manifest::Element"
    );
    assert_eq!(
        keys(&defs["view_node"]["oneOf"][1]["properties"]),
        keys(&element_json["children"][0]),
        "manifest.schema.json text keys differ from manifest::Node::Text"
    );
    assert_eq!(
        keys(&defs["view_node"]["oneOf"][2]["properties"]),
        keys(&element_json["children"][1]),
        "manifest.schema.json interpolation keys differ from manifest::Node::Interpolation"
    );
    assert_eq!(
        keys(&defs["view_directive"]["properties"]),
        keys(&written(&directive)),
        "manifest.schema.json directive keys differ from manifest::Directive"
    );
    let op = Op {
        op: OpKind::Add,
        target: "customer".into(),
        to: Some("details".into()),
        place: Some(Place::Index),
        index: Some(0),
        attributes: BTreeMap::from([("label".to_owned(), "Sum".to_owned())]),
        directives: vec![directive],
        unset: vec!["help".into()],
        content: Some(vec![]),
        with: Some(element),
        line: 6,
    };
    let patch = ViewPatch {
        id: "sales:order_form_more".into(),
        view: "sales:order_form".into(),
        line: 1,
        ops: vec![op],
    };
    let patch_json = written(&patch);
    assert_eq!(
        keys(&defs["view_patch"]["properties"]),
        keys(&patch_json),
        "manifest.schema.json view patch keys differ from manifest::ViewPatch"
    );
    assert_eq!(
        keys(&defs["view_op"]["properties"]),
        keys(&patch_json["ops"][0]),
        "manifest.schema.json op keys differ from manifest::Op"
    );
    let text =
        fs::read_to_string(spec().join("manifest.schema.json")).unwrap_or_else(|e| panic!("{e}"));
    let at = |k: &str| text.find(&format!("\n    \"{k}\": {{"));
    assert!(
        at("views").is_some()
            && at("views") < at("view_patches")
            && at("view_patches") < at("logic"),
        "view_patches sits between views and logic"
    );
}

/// Every manifest entry of `spec/vectors/views.json` reads as the Rust types read a view or a view
/// patch and writes back unchanged, so the shared cases (docs/decisions.md 4.4 part 3) stay in the
/// contract's form before each half adds its runner; every case names its side and its expectation.
#[test]
fn the_view_vectors_entries_are_in_the_contract_s_form() {
    use zn_engine::manifest::{View, ViewPatch};
    let vectors = read_json(&spec().join("vectors/views.json"));
    let cases = vectors["cases"].as_array().map_or(&[][..], Vec::as_slice);
    assert!(!cases.is_empty(), "views.json holds cases");
    for case in cases {
        let name = case["name"].as_str().unwrap_or_default();
        assert!(
            matches!(case["side"].as_str(), Some("both" | "check" | "build")),
            "{name}: side"
        );
        assert!(
            case["expect"] == "ok" || case["expect"]["code"].is_string(),
            "{name}: expect"
        );
        let files = case["modules"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|m| m["files"].as_array().into_iter().flatten());
        for file in files {
            let mut file = file.clone();
            common::expand_fill(&mut file).unwrap_or_else(|e| panic!("{name}: fill: {e}"));
            let entry = &file["entry"];
            let back = if entry.get("ops").is_some() {
                serde_json::from_value::<ViewPatch>(entry.clone())
                    .map(|p| serde_json::to_value(p).unwrap_or_default())
            } else {
                serde_json::from_value::<View>(entry.clone())
                    .map(|v| serde_json::to_value(v).unwrap_or_default())
            };
            match back {
                Ok(written) => assert_eq!(&written, entry, "{name}: written back unchanged"),
                Err(e) => panic!("{name}: {e}"),
            }
            // The source as the build reads it: one `<template>` block holding the root (4.4).
            let source = file["source"].as_str().unwrap_or_default();
            assert!(
                source.starts_with("<template>\n") && source.contains("\n</template>\n"),
                "{name}: the source is wrapped in its <template> block"
            );
            // The root on line 2, so a patch's line is 2 and a view's first node is below it.
            if entry.get("ops").is_some() {
                assert_eq!(entry["line"], 2, "{name}: a patch root sits on line 2");
            } else if let Some(first) = entry["template"][0]["line"].as_u64() {
                assert!(first >= 3, "{name}: a view's nodes are below its root");
            }
        }
    }
    let urls = read_json(&spec().join("vectors/url.json"));
    for case in urls["cases"].as_array().into_iter().flatten() {
        for mode in ["mail", "app"] {
            assert!(
                matches!(case[mode].as_str(), Some("ok" | "refused")),
                "url.json {}: {mode}",
                case["value"]
            );
        }
    }
}

/// `value` as the Rust types write it.
fn written<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_else(|e| panic!("{e}"))
}

/// `spec/manifest.schema.json` lists exactly the constraint kinds of `manifest::Constraint`, and the
/// `caller` branch exactly the keys a caller check writes with every optional key set (decisions 2.2).
#[test]
fn the_schema_lists_the_rust_constraint_kinds_and_caller_keys() {
    use zn_engine::filter::Filter;
    use zn_engine::manifest::Constraint;
    let schema = read_json(&spec().join("manifest.schema.json"));
    let branches = schema["$defs"]["constraint"]["oneOf"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let kinds: Vec<String> = branches
        .iter()
        .filter_map(|b| b["properties"]["kind"]["const"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(kinds, ["unique", "check", "logic", "caller"]);
    let filter: Filter = serde_json::from_value(serde_json::json!(
        ["company", "in", {"$ctx": "companies"}]
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let every = Constraint::Caller {
        name: "own_company".into(),
        filter,
        message: "Pick one of your companies".into(),
        field: Some("company".into()),
    };
    let written = serde_json::to_value(&every).unwrap_or_else(|e| panic!("{e}"));
    let keys = |v: &Value| -> Vec<String> {
        let mut k: Vec<String> = v
            .as_object()
            .map_or_else(Vec::new, |o| o.keys().cloned().collect());
        k.sort();
        k
    };
    let caller = branches
        .iter()
        .find(|b| b["properties"]["kind"]["const"] == "caller")
        .unwrap_or_else(|| panic!("the schema has a caller branch"));
    assert_eq!(keys(&caller["properties"]), keys(&written));
    assert_eq!(
        caller["required"],
        serde_json::json!(["kind", "name", "filter", "message"])
    );
}

/// The group a parsed filter is, by its JSON key; a new `Filter` variant fails to build here
/// until the schema test below knows it.
fn group_of(filter: &Filter) -> &'static str {
    match filter {
        Filter::And(_) => "and",
        Filter::Or(_) => "or",
        Filter::Not(_) => "not",
        Filter::Cond(_) => "condition",
        Filter::Window(_) => "window",
    }
}

#[test]
fn filter_schema_groups_are_the_parsers() {
    let schema = read_json(&spec().join("filter-ast.schema.json"));
    let defs = &schema["$defs"];
    let names: Vec<String> = defs["filter"]["oneOf"]
        .as_array()
        .unwrap_or_else(|| panic!("filter must be a oneOf"))
        .iter()
        .map(|item| {
            item["$ref"]
                .as_str()
                .and_then(|r| r.strip_prefix("#/$defs/"))
                .unwrap_or_else(|| panic!("{item}: a $ref into $defs"))
                .to_owned()
        })
        .collect();
    assert_eq!(names, ["and", "or", "not", "condition", "window"]);
    let window =
        json!({"start": "due_on", "end": "done_on", "from": "2026-01-01", "to": "2026-02-01"});
    for name in &names {
        let def = &defs[name.as_str()];
        let sample = match name.as_str() {
            "and" | "or" => json!({ name.as_str(): [] }),
            "not" => json!({"not": {"and": []}}),
            "condition" => json!(["a", "=", 1]),
            _ => json!({ name.as_str(): window.clone() }),
        };
        let parsed = Filter::from_json(&sample).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(group_of(&parsed), name, "{sample}");
        if name != "condition" {
            assert_eq!(def["required"], json!([name]), "{name}");
            assert_eq!(def["additionalProperties"], json!(false), "{name}");
        }
    }
    // The window's own keys: the schema's required ones are the ones the parser needs.
    let inner = &defs["window"]["properties"]["window"];
    assert_eq!(inner["additionalProperties"], json!(false));
    let props: Vec<&String> = inner["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("window properties"))
        .keys()
        .collect();
    let required = strings(&inner["required"]);
    for key in props {
        let mut without = window.clone();
        if let Some(map) = without.as_object_mut() {
            map.remove(key);
        }
        let parsed = Filter::from_json(&json!({ "window": without }));
        assert_eq!(
            parsed.is_err(),
            required.contains(key),
            "{key}: required in the schema exactly when the parser needs it"
        );
    }
}

/// The keys a Rust type of the manifest takes: serde names them all when it refuses an unknown one. The
/// value of `tag` picks the variant of a tagged type, and the tag is then a key too.
fn rust_keys<T: serde::de::DeserializeOwned>(tag: Option<(&str, &str)>) -> Vec<String> {
    let mut probe = json!({"zz_unknown": 0});
    if let Some((key, value)) = tag {
        probe[key] = json!(value);
    }
    let text = serde_json::from_value::<T>(probe)
        .err()
        .map_or_else(String::new, |e| e.to_string());
    let mut names = text.split('`').skip(1).step_by(2).map(str::to_owned);
    assert_eq!(names.next().as_deref(), Some("zz_unknown"), "{text}");
    let mut keys: Vec<String> = names.chain(tag.map(|(key, _)| key.to_owned())).collect();
    keys.sort();
    keys
}

/// `spec/manifest.schema.json` lists exactly the keys of a manifest, a model, an extension, a field, a
/// file field's type, a model's capabilities, a compute, an action, its argument, a schedule and a logic check the Rust types
/// take, the ones that are not built yet too: those take any value and say so (docs/decisions.md 4.2 part 11.3, `ZN-E625`).
#[test]
fn the_schema_lists_the_rust_model_and_logic_keys() {
    use zn_engine::manifest::{
        Action, Capabilities, Compute, Field, Model, ModelExtension, Param, Schedule,
    };
    let schema = read_json(&spec().join("manifest.schema.json"));
    let defs = &schema["$defs"];
    let logic = defs["constraint"]["oneOf"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|b| b["properties"]["kind"]["const"] == "logic")
        })
        .unwrap_or_else(|| panic!("the schema has a logic branch"));
    let step: &[&str] = &[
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
    let cases: [(&str, &Value, Vec<String>, &[&str]); 11] = [
        (
            "manifest",
            &schema,
            rust_keys::<Manifest>(None),
            &[
                "field_access",
                "migrations",
                "apps",
                "app_extensions",
                "setting_defaults",
            ],
        ),
        (
            "file field",
            &defs["kind_file"],
            rust_keys::<FieldKind>(Some(("kind", "file"))),
            &["encodings"],
        ),
        (
            "model",
            &defs["model"],
            rust_keys::<Model>(None),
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
        (
            "extension",
            &defs["extension"],
            rust_keys::<ModelExtension>(None),
            &[
                "constraints",
                "overrides",
                "fills",
                "guards",
                "steps",
                "fits",
                "database_rules",
            ],
        ),
        (
            "field",
            &defs["field"],
            rust_keys::<Field>(None),
            &[
                "fits",
                "default_reads",
                "duplicate",
                "default_settings",
                "by",
            ],
        ),
        (
            "capabilities",
            &defs["capabilities"],
            rust_keys::<Capabilities>(None),
            &["company"],
        ),
        ("param", &defs["param"], rust_keys::<Param>(None), &["fits"]),
        (
            "compute",
            &defs["compute"],
            rust_keys::<Compute>(None),
            &["points", "zones", "on_read"],
        ),
        ("action", &defs["action"], rust_keys::<Action>(None), step),
        (
            "schedule",
            &defs["schedule"],
            rust_keys::<Schedule>(None),
            &[
                "runs", "finds", "then", "changes", "splits", "files", "archived",
            ],
        ),
        (
            "logic constraint",
            logic,
            rust_keys::<Constraint>(Some(("kind", "logic"))),
            &["finds", "settings", "settings_of"],
        ),
    ];
    for (name, def, rust, unbuilt) in cases {
        same_keys(name, def, &rust, unbuilt);
    }
}

/// The object `def` of the schema lists exactly the keys `rust`, and of them exactly `unbuilt` as not
/// built yet, with any value.
fn same_keys(name: &str, def: &Value, rust: &[String], unbuilt: &[&str]) {
    let listed = def["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("{name} has properties"));
    let mut keys: Vec<String> = listed.keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys, rust,
        "manifest.schema.json {name} keys differ from Rust"
    );
    for (key, value) in listed {
        let text = value["description"].as_str().unwrap_or_default();
        assert_eq!(
            text.starts_with("Not built yet"),
            unbuilt.contains(&key.as_str()),
            "{name} {key}"
        );
        if unbuilt.contains(&key.as_str()) {
            let only: Vec<&String> = value
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k)
                .collect();
            assert_eq!(only, ["description"], "{name} {key} takes any value");
        }
    }
}
