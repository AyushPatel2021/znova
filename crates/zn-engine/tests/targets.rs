//! Where an opened screen appears (docs/decisions.md 4.5) and the actions an extension adds (2.2
//! "Actions"): an action's `targets` are checked against the table while the registry is built
//! (`ZN-E564`, `ZN-E565`), left out they are `["current"]`, and an action on another module's model is
//! the extending module's: its function in that module's bundle, its paths and `when` as that module
//! sees the model, its name unique on the model across modules (`ZN-E179`). A view's `action-button`
//! picks one of its action's targets (`ZN-E566`, 4.5 part 3).

mod common;

use common::{all_json, handle, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;
use zn_engine::targets::{TARGETS, Targets};
use zn_engine::view_components::{Components, PropKind, Scope};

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

// ── the target a view picks (ZN-E566) ──

/// The fixtures, `confirm` declaring `new` and `pane`, with the order form holding `template`, and a
/// module `extra` after sales that patches the form with `ops` (none when empty).
fn with_form(template: &Json, ops: &Json) -> Vec<Json> {
    let mut m = with_targets(&json!(["new", "pane"]));
    m[SALES]["views"] = json!([{"id": "sales:order_form", "kind": "form", "model": "sales:order",
        "template": template}]);
    if ops.as_array().is_some_and(|ops| !ops.is_empty()) {
        m.push(json!({"format": 1,
            "module": {"name": "extra", "version": "0.1.0", "framework": "^0.1", "label": "Extra",
                "summary": "Patches the order form", "depends": ["sales"]},
            "view_patches": [{"id": "extra:order_form_extra", "view": "sales:order_form", "line": 2,
                "ops": ops}]}));
    }
    m
}

fn button(attributes: &Json) -> Json {
    json!({"tag": "action-button", "line": 3, "attributes": attributes})
}

/// The `ZN-E566` at `pointer` of `module`, alone.
fn refused(module: &str, pointer: &str) -> Vec<(&'static str, String, String)> {
    vec![(code::VIEW_TARGET, module.to_owned(), pointer.to_owned())]
}

#[test]
fn a_button_picks_a_target_its_action_declares() {
    let at = "/views/0/template/0/attributes/target";
    for t in TARGETS {
        let picked = button(&json!({"action": "confirm", "target": t.name}));
        let found = findings(with_form(&json!([picked]), &json!([])));
        if ["new", "pane"].contains(&t.name) {
            assert_eq!(found, vec![], "{}", t.name);
        } else {
            assert_eq!(found, refused("sales", at), "{}", t.name);
        }
    }
    for miss in ["popup", "New", "", "new pane", " new"] {
        let picked = button(&json!({"action": "confirm", "target": miss}));
        let found = findings(with_form(&json!([picked]), &json!([])));
        assert_eq!(found, refused("sales", at), "{miss:?}");
    }
    // None picked: the action's own first.
    let plain = button(&json!({"action": "confirm"}));
    assert_eq!(findings(with_form(&json!([plain]), &json!([]))), vec![]);
}

#[test]
fn an_action_that_declares_no_targets_allows_current_alone() {
    for (target, allowed) in [("current", true), ("new", false)] {
        let picked = button(&json!({"action": "confirm", "target": target}));
        let mut m = with_form(&json!([picked]), &json!([]));
        if let Some(action) = m[SALES]["models"][ORDER]["actions"][0].as_object_mut() {
            action.remove("targets");
        }
        assert_eq!(findings(m).is_empty(), allowed, "{target}");
    }
}

#[test]
fn a_refused_target_says_what_the_action_declares() {
    let said = |target: &str| {
        let picked = button(&json!({"action": "confirm", "target": target}));
        let manifests: Vec<_> = with_form(&json!([picked]), &json!([]))
            .into_iter()
            .map(manifest)
            .collect();
        let found = check(&manifests)
            .into_iter()
            .find(|f| f.code == code::VIEW_TARGET)
            .unwrap_or_else(|| panic!("{target} is refused"));
        assert!(found.is_error());
        (found.message, found.fix.unwrap_or_default())
    };
    assert_eq!(
        said("main"),
        (
            "the action \"confirm\" does not declare the target \"main\"".to_owned(),
            "use one it declares (new, pane), or add \"main\" to the action's targets".to_owned()
        )
    );
    assert_eq!(
        said("popup"),
        (
            "\"popup\" is not a target".to_owned(),
            "use one the action \"confirm\" declares: new, pane".to_owned()
        )
    );
}

#[test]
fn a_bound_target_is_refused_in_a_view_in_added_content_and_in_a_set() {
    for (name, argument) in [("bind", "target"), ("model", "target")] {
        let bound = json!({"tag": "action-button", "line": 3, "attributes": {"action": "confirm"},
            "directives": [{"name": name, "argument": argument, "expression": "where", "line": 3}]});
        assert_eq!(
            findings(with_form(&json!([bound]), &json!([]))),
            refused("sales", "/views/0/template/0/directives/0"),
            "v-{name}"
        );
        let group = json!([{"tag": "group", "line": 3, "attributes": {"id": "main"}}]);
        let add =
            json!([{"op": "add", "target": "main", "place": "end", "content": [bound], "line": 3}]);
        assert_eq!(
            findings(with_form(&group, &add)),
            refused("extra", "/view_patches/0/ops/0/content/0/directives/0"),
            "v-{name}"
        );
    }
    let go = json!([button(&json!({"id": "go", "action": "confirm"}))]);
    let set = json!([{"op": "set", "target": "go", "line": 3, "directives": [
        {"name": "bind", "argument": "target", "expression": "where", "line": 3}]}]);
    assert_eq!(
        findings(with_form(&go, &set)),
        refused("extra", "/view_patches/0/ops/0/directives/0")
    );
    // Another reference bound through v-model is that reference's code.
    let bound = json!([{"tag": "action-button", "line": 3, "attributes": {"action": "confirm"},
        "directives": [{"name": "model", "argument": "label", "expression": "x", "line": 3}]}]);
    assert_eq!(findings(with_form(&bound, &json!([]))), vec![]);
    let field = json!([{"tag": "field", "line": 3, "attributes": {"name": "number"},
        "directives": [{"name": "model", "argument": "widget", "expression": "x", "line": 3}]}]);
    assert_eq!(
        findings(with_form(&field, &json!([]))),
        vec![(
            code::VIEW_REFERENCE,
            "sales".to_owned(),
            "/views/0/template/0/directives/0".to_owned()
        )]
    );
}

/// The module that broke the pair is blamed: the one that wrote the target, or the later one whose
/// `set` named another action beside a target that was right until then.
#[test]
fn the_module_that_broke_the_pair_is_blamed() {
    let go = |attributes: Json| {
        let mut b = button(&attributes);
        b["attributes"]["id"] = json!("go");
        json!([b])
    };
    let set = |attributes: Json| json!([{"op": "set", "target": "go", "attributes": attributes, "line": 3}]);
    let plain = || go(json!({"action": "confirm"}));
    let picked = || go(json!({"action": "confirm", "target": "pane"}));
    assert_eq!(
        findings(with_form(&plain(), &set(json!({"target": "pane"})))),
        vec![]
    );
    assert_eq!(
        findings(with_form(&plain(), &set(json!({"target": "main"})))),
        refused("extra", "/view_patches/0/ops/0/attributes/target")
    );
    // Another action of the model, which declares no targets.
    let with_ship = |ops: Json| {
        let mut m = with_form(&picked(), &ops);
        if let Some(actions) = m[SALES]["models"][ORDER]["actions"].as_array_mut() {
            let mut ship = action("ship", "confirmOrders");
            ship["writes"] = json!(["state"]);
            actions.push(ship);
        }
        findings(m)
    };
    assert_eq!(
        with_ship(set(json!({"action": "ship"}))),
        refused("extra", "/view_patches/0/ops/0/attributes/action")
    );
    assert_eq!(
        with_ship(set(json!({"action": "ship", "target": "current"}))),
        vec![]
    );
    assert_eq!(
        with_ship(set(json!({"action": "ship", "target": "new"}))),
        refused("extra", "/view_patches/0/ops/0/attributes/target")
    );
    assert_eq!(
        with_ship(
            json!([{"op": "set", "target": "go", "attributes": {"action": "ship"},
            "unset": ["target"], "line": 3}])
        ),
        vec![]
    );
}

/// An action that is unknown, unseen or missing is its own finding, with none for the target beside it.
#[test]
fn a_target_beside_an_action_that_does_not_hold_is_one_finding() {
    let action_at = "/views/0/template/0/attributes/action";
    let unknown = button(&json!({"action": "ship", "target": "main"}));
    assert_eq!(
        findings(with_form(&json!([unknown]), &json!([]))),
        vec![(
            code::VIEW_REFERENCE,
            "sales".to_owned(),
            action_at.to_owned()
        )]
    );
    let missing = button(&json!({"target": "main"}));
    assert_eq!(
        findings(with_form(&json!([missing]), &json!([]))),
        vec![(
            code::VIEW_COMPONENT,
            "sales".to_owned(),
            "/views/0/template/0".to_owned()
        )]
    );
    // `flag` is an action of sales_invoicing, which sales does not see.
    let unseen = button(&json!({"action": "flag", "target": "main"}));
    let mut m = with_form(&json!([unseen]), &json!([]));
    m[SALES_INVOICING]["extensions"][0]["actions"] = json!([action("flag", "priceInvoices")]);
    let found: Vec<_> = findings(m)
        .into_iter()
        .filter(|(_, module, _)| module == "sales")
        .collect();
    assert_eq!(
        found,
        vec![(
            code::VIEW_REFERENCE,
            "sales".to_owned(),
            action_at.to_owned()
        )]
    );
}

#[test]
fn a_target_is_judged_on_the_model_the_button_reads() {
    let inside = |target: &str| {
        let lines = json!([{"tag": "field", "line": 3, "attributes": {"name": "lines"},
            "children": [button(&json!({"action": "confirm", "target": target}))]}]);
        let mut m = with_form(&lines, &json!([]));
        let models = m[SALES]["models"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("sales has models"));
        let line = models
            .iter_mut()
            .find(|model| model["id"] == "sales:order_line")
            .unwrap_or_else(|| panic!("sales has order lines"));
        let mut own = action("confirm", "confirmOrders");
        own["targets"] = json!(["inline"]);
        own["writes"] = json!(["quantity"]);
        line["actions"] = json!([own]);
        findings(m)
    };
    assert_eq!(inside("inline"), vec![]);
    assert_eq!(
        inside("pane"),
        refused("sales", "/views/0/template/0/children/0/attributes/target")
    );
}

/// The SDK judges its own module's actions with the same components (`packages/sdk/src/view-targets.ts`):
/// every component with a prop of the kind `Target` with the prop that names its action, and every one
/// whose children read its field's target.
#[test]
fn the_sdk_knows_the_components_that_pick_a_target() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/sdk/src/view-targets.ts"
    );
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let named = |c: &zn_engine::view_components::Component, kind: PropKind| {
        let mut props = c.props.iter().filter(|p| p.kind == kind);
        let name = props.next().map(|p| p.name.clone());
        assert!(props.next().is_none(), "{} has two {kind:?} props", c.name);
        name
    };
    let mut picking = Vec::new();
    let mut scoping = Vec::new();
    for c in Components::framework_once().components() {
        if let Some(target) = named(c, PropKind::Target) {
            let action = named(c, PropKind::Action)
                .unwrap_or_else(|| panic!("{} picks a target of no action", c.name));
            picking.push(format!(
                "\"{}\": {{ action: \"{action}\", target: \"{target}\" }}",
                c.name
            ));
        }
        if c.scope == Scope::FieldTarget {
            let field = named(c, PropKind::Field)
                .unwrap_or_else(|| panic!("{} scopes by no field", c.name));
            scoping.push(format!("{}: \"{field}\"", c.name));
        }
    }
    for (constant, entries) in [
        ("TARGET_COMPONENTS", picking),
        ("SCOPE_COMPONENTS", scoping),
    ] {
        assert!(!entries.is_empty(), "{constant}");
        let line = text
            .lines()
            .find(|l| l.starts_with(&format!("export const {constant}:")))
            .unwrap_or_else(|| panic!("{path} declares no {constant}"));
        let value = format!("= {{ {} }};", entries.join(", "));
        assert!(line.ends_with(&value), "{line}\nis not\n{value}");
    }
}
