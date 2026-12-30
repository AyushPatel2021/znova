//! What the framework's own table cannot show: a retired option (none is today) and a table that
//! does not read. The rest is in `tests/views.rs`, through the whole check.

use std::borrow::Cow;

use serde_json::{Value, json};

use super::*;
use crate::view_options::view_options;
use crate::view_types::ViewTypes;

fn view(options: &Value) -> View {
    let written = json!({"id": "sales:order_list", "kind": "list", "model": "sales:order", "options": options});
    serde_json::from_value(written).unwrap_or_else(|e| panic!("{e}"))
}

/// The framework's list, its `resize` retired for `sticky_columns`.
fn retired_list() -> ViewKind {
    let mut kind = ViewTypes::framework()
        .get("list")
        .cloned()
        .unwrap_or_else(|| panic!("list is a kind"));
    let mut options = kind.options.into_owned();
    if let Some(resize) = options.get_mut("resize") {
        resize.retired = Some("sticky_columns".into());
    }
    kind.options = Cow::Owned(options);
    kind
}

fn run(table: Result<&ViewOptions, &str>, options: &Value) -> Vec<Finding> {
    let origin = Origin {
        module: "sales".into(),
        pointer: "/views/0".into(),
    };
    let mut findings = Vec::new();
    check(
        table,
        &retired_list(),
        &view(options),
        &origin,
        &mut findings,
    );
    findings
}

#[test]
fn a_retired_option_is_a_warning_naming_its_replacement() {
    let found = run(view_options(), &json!({"resize": false}));
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(
        (f.code, f.pointer.as_str(), f.is_error()),
        (code::VIEW_OPTION_RETIRED, "/views/0/options/resize", false)
    );
    assert_eq!(
        (f.message.as_str(), f.fix.as_deref()),
        (
            "resize is retired: sticky-columns replaces it",
            Some("set sticky-columns instead")
        )
    );
}

#[test]
fn a_retired_options_value_is_still_checked_and_no_fix_offers_it() {
    let found = run(view_options(), &json!({"resize": 1, "wide": true}));
    let codes: Vec<_> = found.iter().map(|f| f.code).collect();
    assert_eq!(
        codes,
        [
            code::VIEW_OPTION_RETIRED,
            code::VIEW_OPTION_VALUE,
            code::VIEW_OPTION
        ]
    );
    assert_eq!(
        found[2].fix.as_deref(),
        Some("remove it, or use one of: group-page, groups, page, presentation, sticky-columns")
    );
}

#[test]
fn a_table_that_does_not_read_is_one_error() {
    let found = run(Err("no device class"), &json!({"resize": 1, "wide": true}));
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(
        (f.code, f.pointer.as_str()),
        (code::VIEW_OPTION, "/views/0/options")
    );
    assert!(f.is_error() && f.message.contains("does not read: no device class"));
}
