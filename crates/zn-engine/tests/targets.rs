//! Where an opened screen appears (docs/decisions.md 4.5) and the actions an extension adds (2.2
//! "Actions"): an action's `targets` are checked against the table while the registry is built
//! (`ZN-E564`, `ZN-E565`), left out they are `["current"]`, and an action on another module's model is
//! the extending module's: its function in that module's bundle, its paths and `when` as that module
//! sees the model, its name unique on the model across modules (`ZN-E179`).

mod common;

use common::{all_json, handle, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;
use zn_engine::targets::Targets;

const SALES: usize = 1;
const INVOICING: usize = 2;
const SALES_INVOICING: usize = 3;
/// `sales:order` in the sales fixture.
const ORDER: usize = 1;
/// The sales fixture's one action, `sales:order.confirm`.
const CONFIRM: &str = "/models/1/actions/0";

fn findings(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

fn load(m: Vec<Json>) -> Result<Registry, Vec<zn_engine::check::Finding>> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    Registry::load(&manifests, &Catalog::default())
}

fn loaded(m: Vec<Json>) -> Registry {
    load(m).unwrap_or_else(|f| panic!("{f:#?}"))
}

fn targets_of(reg: &Registry, model: &str, action: &str) -> Vec<&'static str> {
    reg.get(handle(reg, model))
        .and_then(|m| m.action(action))
        .map_or_else(
            || panic!("no action {model}.{action}"),
            |a| a.targets.iter().collect(),
        )
}

fn with_targets(targets: &Json) -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["models"][ORDER]["actions"][0]["targets"] = targets.clone();
    m
}

/// An action `name` running `function`, on one record.
fn action(name: &str, function: &str) -> Json {
    json!({"name": name, "label": "Flag", "help": "Flags the record", "function": function,
           "ai": "never", "records": "one"})
}

// ── targets (ZN-E564, ZN-E565) ──

#[test]
fn every_action_left_without_targets_is_current_alone() {
    assert_eq!(findings(all_json()), vec![]);
    let reg = loaded(all_json());
    let mut seen = 0;
    for model in reg.models() {
        for action in &model.actions {
            assert_eq!(action.targets.iter().collect::<Vec<_>>(), ["current"]);
            assert_eq!(action.targets.default_target(), "current");
            seen += 1;
        }
    }
    assert!(seen > 0, "the fixtures hold an action");
}

#[test]
fn declared_targets_load_in_order_with_the_first_as_default() {
    let m = with_targets(&json!(["pane", "current"]));
    assert_eq!(findings(m.clone()), vec![]);
    let reg = loaded(m);
    assert_eq!(
        targets_of(&reg, "sales:order", "confirm"),
        ["pane", "current"]
    );
    let confirm = reg
        .get(handle(&reg, "sales:order"))
        .and_then(|o| o.action("confirm"));
    let t = confirm.map(|a| &a.targets);
    assert_eq!(t.map(Targets::default_target), Some("pane"));
    assert_eq!(t.map(|t| t.allows("new")), Some(false));
    for one in ["current", "new", "main", "pane", "fullscreen", "inline"] {
        let reg = loaded(with_targets(&json!([one])));
        assert_eq!(targets_of(&reg, "sales:order", "confirm"), [one]);
    }
}

#[test]
fn an_unknown_target_is_e564_at_its_place_and_the_load_refuses_it() {
    for bad in ["nope", "Current", ""] {
        let m = with_targets(&json!(["current", bad]));
        assert_eq!(
            findings(m.clone()),
            vec![(
                code::TARGET_NAME,
                "sales".to_owned(),
                format!("{CONFIRM}/targets/1")
            )],
            "{bad:?}"
        );
        let refused = load(m).err().unwrap_or_default();
        assert!(
            refused.iter().any(|f| f.code == code::TARGET_NAME),
            "{bad:?}: {refused:?}"
        );
    }
}

#[test]
fn an_empty_or_repeated_list_is_e565() {
    assert_eq!(
        findings(with_targets(&json!([]))),
        vec![(
            code::TARGETS_SET,
            "sales".to_owned(),
            format!("{CONFIRM}/targets")
        )]
    );
    assert_eq!(
        findings(with_targets(&json!(["pane", "new", "pane"]))),
        vec![(
            code::TARGETS_SET,
            "sales".to_owned(),
            format!("{CONFIRM}/targets/2")
        )]
    );
    assert!(load(with_targets(&json!([]))).is_err());
}

// ── actions an extension adds (ZN-E179, ZN-E153, ZN-E176) ──

/// The sales fixture with `actions` on its extension of `contacts:contact`.
fn sales_contact_actions(actions: &Json) -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["extensions"][0]["actions"] = actions.clone();
    m
}

#[test]
fn an_extension_action_joins_the_target_as_the_extending_modules() {
    let mut flag = action("flag", "confirmOrders");
    flag["reads"] = json!(["sale_warning", "name", "orders.state"]);
    flag["when"] = json!(["sale_warning", "=", "Call first"]);
    flag["targets"] = json!(["current", "pane"]);
    flag["writes"] = json!(["sale_warning"]);
    let m = sales_contact_actions(&json!([flag]));
    assert_eq!(findings(m.clone()), vec![]);
    let reg = loaded(m);
    let contact = reg
        .get(handle(&reg, "contacts:contact"))
        .and_then(|c| c.action("flag"));
    let origin = contact.map(|a| (a.origin.module.as_str(), a.origin.pointer.as_str()));
    assert_eq!(origin, Some(("sales", "/extensions/0/actions/0")));
    assert_eq!(
        targets_of(&reg, "contacts:contact", "flag"),
        ["current", "pane"]
    );
    // The owner's actions come first: the sales order keeps its own.
    assert_eq!(
        targets_of(&reg, "sales:order", "confirm"),
        ["current"],
        "an owned action is untouched"
    );
}

#[test]
fn an_extension_holding_only_actions_is_not_empty_and_one_holding_nothing_is() {
    let mut m = all_json();
    m[SALES_INVOICING]["extensions"][0]["fields"] = json!([]);
    m[SALES_INVOICING]["extensions"][0]["actions"] = json!([action("bill", "billOrders")]);
    let found = findings(m);
    assert!(
        !found.iter().any(|(c, _, _)| *c == code::EXTENSION_EMPTY),
        "{found:?}"
    );
    let mut m = all_json();
    m[SALES_INVOICING]["extensions"][0]["fields"] = json!([]);
    let found = findings(m);
    assert!(
        found.contains(&(
            code::EXTENSION_EMPTY,
            "sales_invoicing".to_owned(),
            "/extensions/0/fields".to_owned()
        )),
        "{found:?}"
    );
}

#[test]
fn an_extension_actions_function_is_one_its_own_bundle_exports() {
    // sales_invoicing has no logic: the function is not the owner's to export.
    let mut m = all_json();
    m[SALES_INVOICING]["extensions"][0]["actions"] = json!([action("bill", "confirmOrders")]);
    let found = findings(m);
    assert!(
        found.contains(&(
            code::NOT_EXPORTED,
            "sales_invoicing".to_owned(),
            "/extensions/0/actions/0/function".to_owned()
        )),
        "{found:?}"
    );
}

#[test]
fn an_action_name_is_unique_on_the_model_across_modules_and_in_one_extension() {
    let mut m = all_json();
    m[SALES_INVOICING]["extensions"][0]["actions"] = json!([action("confirm", "billOrders")]);
    let found: Vec<_> = findings(m)
        .into_iter()
        .filter(|(c, _, _)| *c == code::ACTION_NAME)
        .collect();
    assert_eq!(
        found,
        vec![(
            code::ACTION_NAME,
            "sales_invoicing".to_owned(),
            "/extensions/0/actions/0/name".to_owned()
        )]
    );
    let twice = json!([
        action("flag", "confirmOrders"),
        action("flag", "confirmOrders")
    ]);
    let found: Vec<_> = findings(sales_contact_actions(&twice))
        .into_iter()
        .filter(|(c, _, _)| *c == code::ACTION_NAME)
        .collect();
    assert_eq!(
        found,
        vec![(
            code::ACTION_NAME,
            "sales".to_owned(),
            "/extensions/0/actions/1/name".to_owned()
        )]
    );
}

#[test]
fn an_extension_actions_paths_when_and_targets_are_judged_as_its_module_sees_the_model() {
    // invoicing does not depend on sales, so it does not see the field sales adds to the contact.
    let mut m = all_json();
    let mut flag = action("flag", "flagContacts");
    flag["reads"] = json!(["orders"]);
    m[INVOICING]["extensions"] =
        json!([{"target": "contacts:contact", "fields": [], "actions": [flag]}]);
    let found = findings(m);
    assert!(
        found.iter().any(|(_, module, p)| module == "invoicing"
            && p.starts_with("/extensions/0/actions/0/reads")),
        "{found:?}"
    );
    let mut m = all_json();
    let mut flag = action("flag", "flagContacts");
    flag["when"] = json!(["sale_warning", "=", "Call first"]);
    m[INVOICING]["extensions"] =
        json!([{"target": "contacts:contact", "fields": [], "actions": [flag]}]);
    let found = findings(m);
    assert!(
        found
            .iter()
            .any(|(_, module, p)| module == "invoicing"
                && p.starts_with("/extensions/0/actions/0/when")),
        "{found:?}"
    );
    let mut flag = action("flag", "confirmOrders");
    flag["targets"] = json!(["nope"]);
    flag["writes"] = json!(["sale_warning"]);
    assert_eq!(
        findings(sales_contact_actions(&json!([flag]))),
        vec![(
            code::TARGET_NAME,
            "sales".to_owned(),
            "/extensions/0/actions/0/targets/0".to_owned()
        )]
    );
}

/// An extension that only switches a check off is not empty either (decisions 2.2 "Actions an
/// extension adds": `ZN-E153` asks for fields, actions or `disable`), and it loads: the check is
/// gone from the target.
#[test]
fn an_extension_holding_only_disable_is_not_empty() {
    let mut m = all_json();
    m[SALES_INVOICING]["extensions"][0]["fields"] = json!([]);
    m[SALES_INVOICING]["extensions"][0]["disable"] = json!(["within_credit"]);
    let found = findings(m.clone());
    assert!(
        !found.iter().any(|(c, _, _)| *c == code::EXTENSION_EMPTY),
        "{found:?}"
    );
    let reg = loaded(m);
    let names: Vec<&str> = reg
        .get(handle(&reg, "sales:order"))
        .map_or_else(Vec::new, |o| {
            o.constraints
                .iter()
                .map(zn_engine::manifest::Constraint::name)
                .collect()
        });
    assert_eq!(names, ["number_unique"]);
}
