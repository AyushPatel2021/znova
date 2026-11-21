//! The contract between `@znova/sdk` and the engine. The SDK compiles every module in `spec/examples/` to
//! `dist/manifest.json` (committed); this test proves the engine reads each one and writes it back
//! unchanged, that they pass `zn check`, that the filter vectors parse as both sides expect, and that
//! `spec/*.schema.json` lists exactly the field kinds and operators the Rust types know.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use zn_engine::check::{Severity, check};
use zn_engine::filter::{Filter, Op};
use zn_engine::manifest::{FieldKind, Manifest};

fn spec() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every example's compiled manifest, by module folder name, in name order.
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
