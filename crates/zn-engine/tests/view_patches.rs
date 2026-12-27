//! View patches and the merge (docs/decisions.md 4.4 parts 4 and 6): the traces of part 10 as tests,
//! each op and place, ids added and reused, stand-ins, the gone map and slots, each conflict in both
//! orders, merged bounds, the merged tree's rules, references judged by origin and by setter, and
//! every refusal of a patch file with its exact code and pointer and nothing else.
//!
//! The base view is part 10's `sales:order_form`; the patching modules each depend on `sales` only
//! unless a test says so, and apply by name after it. A module named with a leading `a` comes first,
//! which gives the mirror order of a pair.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{Finding, Severity, check, code};
use zn_engine::manifest::{
    MAX_MERGED_VIEW_DEPTH, MAX_MERGED_VIEW_NODES, MAX_PATCH_OPS, MAX_TARGET_STEPS,
    MAX_VIEW_ATTR_BYTES, MAX_VIEW_ATTRS, MAX_VIEW_DEPTH, MAX_VIEW_NODES, MAX_VIEW_PATCHES,
};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

const SALES: usize = 1;

/// The fixtures with part 10's base view and a `quoted_on` date on `sales:order`.
fn base() -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["models"][1]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("sales:order has fields"))
        .push(
            json!({"name": "quoted_on", "stable_id": 40, "label": "Quoted on",
            "help": "When the quote went out", "type": {"kind": "date"}, "pii": false}),
        );
    m[SALES]["views"] = json!([{"id": "sales:order_form", "kind": "form", "model": "sales:order",
        "template": [
            {"tag": "group", "line": 3, "attributes": {"id": "main"}, "children": [
                {"tag": "field", "line": 4, "attributes": {"name": "customer"}},
                {"tag": "field", "line": 5, "attributes": {"name": "quoted_on"}}]},
            {"tag": "tabs", "line": 7, "children": [
                {"tag": "tab", "line": 8, "attributes": {"id": "details"}, "children": [
                    {"tag": "field", "line": 8, "attributes": {"name": "lines"}}]}]}]}]);
    m
}

/// A module `name` depending on `depends`, extending `sales:order` with string `fields`, patching
/// `sales:order_form` with `ops` (none when `ops` is null).
fn patcher(name: &str, depends: &[&str], fields: &[&str], ops: &Json) -> Json {
    let mut m = json!({"format": 1, "module": {"name": name, "version": "0.1.0", "framework": "^0.1",
        "label": name, "summary": "Patches the order form", "depends": depends}});
    if !fields.is_empty() {
        let fields: Vec<Json> = fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                json!({"name": f, "stable_id": i + 1, "label": f, "help": "A field",
                    "type": {"kind": "string"}, "pii": false})
            })
            .collect();
        m["extensions"] = json!([{"target": "sales:order", "fields": fields}]);
    }
    if !ops.is_null() {
        m["view_patches"] = json!([{"id": format!("{name}:order_form_{name}"),
            "view": "sales:order_form", "line": 2, "ops": ops}]);
    }
    m
}

fn with(extra: Vec<Json>) -> Vec<Json> {
    let mut m = base();
    m.extend(extra);
    m
}

fn run(extra: Vec<Json>) -> Vec<Finding> {
    let manifests: Vec<_> = with(extra).into_iter().map(manifest).collect();
    check(&manifests)
}

/// The one finding, as `(code, module, pointer)`.
fn only(extra: Vec<Json>) -> (&'static str, String, String) {
    let found = run(extra);
    let [f] = found.as_slice() else {
        panic!("expected exactly one finding: {found:#?}");
    };
    (f.code, f.module.clone(), f.pointer.clone())
}

fn key(code: &'static str, module: &str, pointer: &str) -> (&'static str, String, String) {
    (code, module.to_owned(), pointer.to_owned())
}

fn load(extra: Vec<Json>) -> Registry {
    let manifests: Vec<_> = with(extra).into_iter().map(manifest).collect();
    Registry::load(&manifests, &Catalog::default())
        .unwrap_or_else(|f| panic!("the modules must load: {f:#?}"))
}

/// The merged order form's outline.
fn outline(extra: Vec<Json>) -> String {
    load(extra)
        .merged("sales:order_form")
        .unwrap_or_else(|| panic!("the order form is a written view"))
        .outline()
}

const BASE: &str = "main(customer quoted_on) tabs@1(details(lines))";

fn field(name: &str, line: u32) -> Json {
    json!({"tag": "field", "line": line, "attributes": {"name": name}})
}

fn add(target: &str, place: &str, content: &[Json]) -> Json {
    json!({"op": "add", "target": target, "place": place, "content": content, "line": 3})
}

fn set(target: &str, attributes: &Json) -> Json {
    json!({"op": "set", "target": target, "attributes": attributes, "line": 4})
}

fn remove(target: &str) -> Json {
    json!({"op": "remove", "target": target, "line": 3})
}

// ── part 10's traces ──

#[test]
fn trace_1_a_base_view_patched_by_two_modules() {
    let delivery = |name: &str| {
        patcher(
            name,
            &["sales"],
            &["delivery_address"],
            &json!([
                add("customer", "below", &[field("delivery_address", 3)]),
                set("quoted_on", &json!({"readonly": ""})),
            ]),
        )
    };
    let discounts = |name: &str, readonly: Option<&str>| {
        let mut keys = json!({"widget": "date_short"});
        if let Some(r) = readonly {
            keys["readonly"] = json!(r);
        }
        patcher(
            name,
            &["sales"],
            &["discount"],
            &json!([
                add("main > customer", "below", &[field("discount", 3)]),
                set("quoted_on", &keys),
            ]),
        )
    };
    let reg = load(vec![delivery("delivery"), discounts("discounts", None)]);
    let merged = reg
        .merged("sales:order_form")
        .unwrap_or_else(|| panic!("merged"));
    assert_eq!(
        merged.outline(),
        "main(customer discount delivery_address quoted_on=readonly=,widget=date_short) tabs@1(details(lines))"
    );
    assert_eq!(merged.count(), 9, "nine nodes with the root");
    // A field another module added, which discounts does not see.
    let hidden = patcher(
        "discounts",
        &["sales"],
        &[],
        &json!([add("customer", "below", &[field("delivery_address", 3)])]),
    );
    let quiet = patcher("delivery", &["sales"], &["delivery_address"], &Json::Null);
    assert_eq!(
        only(vec![quiet, hidden]),
        key(
            code::VIEW_REFERENCE,
            "discounts",
            "/view_patches/0/ops/0/content/0/attributes/name"
        )
    );
    // Two values of one key, refused in both orders.
    assert_eq!(
        only(vec![
            delivery("delivery"),
            discounts("discounts", Some("true"))
        ]),
        key(
            code::PATCH_CONFLICT,
            "discounts",
            "/view_patches/0/ops/1/attributes/readonly"
        )
    );
    assert_eq!(
        only(vec![
            delivery("delivery"),
            discounts("adiscounts", Some("true"))
        ]),
        key(
            code::PATCH_CONFLICT,
            "delivery",
            "/view_patches/0/ops/1/attributes/readonly"
        )
    );
    // The same value twice is accepted in either order.
    let same = outline(vec![
        delivery("delivery"),
        discounts("adiscounts", Some("")),
    ]);
    assert!(
        same.contains("quoted_on=readonly=,widget=date_short"),
        "{same}"
    );
}

#[test]
fn trace_2_a_patch_whose_target_another_module_removed() {
    let delivery = |depends: &[&str]| {
        patcher(
            "delivery",
            depends,
            &[],
            &json!([set("quoted_on", &json!({"readonly": ""}))]),
        )
    };
    let slim =
        |name: &str, depends: &[&str]| patcher(name, depends, &[], &json!([remove("quoted_on")]));
    assert_eq!(
        only(vec![delivery(&["sales"]), slim("slim", &["sales"])]),
        key(code::PATCH_CONFLICT, "slim", "/view_patches/0/ops/0")
    );
    assert_eq!(
        only(vec![delivery(&["sales"]), slim("aslim", &["sales"])]),
        key(
            code::PATCH_TARGET,
            "delivery",
            "/view_patches/0/ops/0/target"
        )
    );
    // delivery depends on slim: its op is stale.
    assert_eq!(
        only(vec![delivery(&["sales", "slim"]), slim("slim", &["sales"])]),
        key(
            code::PATCH_TARGET,
            "delivery",
            "/view_patches/0/ops/0/target"
        )
    );
    // slim depends on delivery: it chose to drop the element.
    assert_eq!(
        outline(vec![
            delivery(&["sales"]),
            slim("slim", &["sales", "delivery"])
        ]),
        "main(customer quoted_on=readonly=!) tabs@1(details(lines))"
    );
    // An add next to the removed element lands where it was, in either order.
    let beside = patcher(
        "delivery",
        &["sales"],
        &["delivery_address"],
        &json!([add("quoted_on", "below", &[field("delivery_address", 3)])]),
    );
    let want = "main(customer quoted_on! delivery_address) tabs@1(details(lines))";
    assert_eq!(
        outline(vec![beside.clone(), slim("slim", &["sales"])]),
        want
    );
    assert_eq!(outline(vec![beside, slim("aslim", &["sales"])]), want);
    // A second remover changes nothing.
    assert_eq!(
        outline(vec![slim("slim", &["sales"]), slim("aslim", &["sales"])]),
        "main(customer quoted_on!) tabs@1(details(lines))"
    );
}

#[test]
fn trace_3_a_removes_p_and_b_sets_x_inside_p() {
    let delivery = patcher(
        "delivery",
        &["sales"],
        &[],
        &json!([set("quoted_on", &json!({"readonly": ""}))]),
    );
    let slim = |name: &str| patcher(name, &["sales"], &[], &json!([remove("main")]));
    assert_eq!(
        only(vec![delivery.clone(), slim("slim")]),
        key(code::PATCH_CONFLICT, "slim", "/view_patches/0/ops/0")
    );
    let found = run(vec![delivery, slim("aslim")]);
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(
        (f.code, f.module.as_str(), f.pointer.as_str()),
        (
            code::PATCH_TARGET,
            "delivery",
            "/view_patches/0/ops/0/target"
        )
    );
    assert!(
        f.message.contains("went when aslim removed \"main\""),
        "{}",
        f.message
    );
    // A move to a gone id is refused the same way.
    let mover = patcher(
        "delivery",
        &["sales"],
        &[],
        &json!([{"op": "move", "target": "lines", "to": "quoted_on", "place": "below", "line": 3}]),
    );
    assert_eq!(
        only(vec![mover, slim("aslim")]),
        key(code::PATCH_TARGET, "delivery", "/view_patches/0/ops/0/to")
    );
    // The swapper reuses a gone id.
    let swap = patcher(
        "aslim",
        &["sales"],
        &[],
        &json!([{"op": "swap", "target": "main", "content": [field("customer", 3)], "line": 3}]),
    );
    assert_eq!(
        outline(vec![swap]),
        "main!(customer) tabs@1(details(lines))"
    );
}

#[test]
fn trace_4_a_moves_customer_out_of_main_and_b_targets_main_customer() {
    let mover = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "move", "target": "customer", "to": "details", "place": "start", "line": 3}]),
        )
    };
    let discounts = |depends: &[&str]| {
        patcher(
            "discounts",
            depends,
            &["discount"],
            &json!([add("main > customer", "below", &[field("discount", 3)])]),
        )
    };
    let want = "main(^customer discount quoted_on) tabs@1(details(customer lines))";
    assert_eq!(outline(vec![mover("mover"), discounts(&["sales"])]), want);
    assert_eq!(outline(vec![mover("amover"), discounts(&["sales"])]), want);
    // discounts builds on the move: its path is stale.
    assert_eq!(
        only(vec![mover("amover"), discounts(&["sales", "amover"])]),
        key(
            code::PATCH_TARGET,
            "discounts",
            "/view_patches/0/ops/0/target"
        )
    );
    // A wrap is seen through the same way.
    let wrap = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "wrap", "target": "customer", "with": {"tag": "group", "line": 3, "attributes": {"id": "who"}}, "line": 3}]),
        )
    };
    let want = "main(who(customer) discount quoted_on) tabs@1(details(lines))";
    assert_eq!(outline(vec![wrap("wrapper"), discounts(&["sales"])]), want);
    assert_eq!(outline(vec![wrap("awrapper"), discounts(&["sales"])]), want);
}

#[test]
fn trace_5_an_index_past_the_end() {
    let delivery = patcher(
        "delivery",
        &["sales"],
        &["delivery_address"],
        &json!([add("main", "end", &[field("delivery_address", 3)])]),
    );
    let discounts = |name: &str, index: u32| {
        patcher(
            name,
            &["sales"],
            &["discount"],
            &json!([{"op": "add", "target": "main", "place": "index", "index": index, "content": [field("discount", 3)], "line": 3}]),
        )
    };
    let past = |name: &str| {
        let found = run(vec![delivery.clone(), discounts(name, 3)]);
        found
            .iter()
            .filter(|f| f.is_error())
            .map(|f| (f.code, f.module.clone(), f.pointer.clone()))
            .collect::<Vec<_>>()
    };
    let want = vec![key(
        code::PATCH_TARGET,
        "discounts",
        "/view_patches/0/ops/0/index",
    )];
    assert_eq!(past("discounts"), want);
    let want = vec![key(
        code::PATCH_TARGET,
        "adiscounts",
        "/view_patches/0/ops/0/index",
    )];
    assert_eq!(past("adiscounts"), want);
    let tree = "main(customer quoted_on discount delivery_address) tabs@1(details(lines))";
    assert_eq!(
        outline(vec![delivery.clone(), discounts("discounts", 2)]),
        tree
    );
    assert_eq!(
        outline(vec![delivery.clone(), discounts("adiscounts", 2)]),
        tree
    );
    let reg = load(vec![delivery, discounts("discounts", 2)]);
    let warned: Vec<(&str, &str)> = reg
        .warnings()
        .iter()
        .map(|f| (f.code, f.pointer.as_str()))
        .collect();
    assert_eq!(
        warned,
        vec![(code::VIEW_FRAGILE, "/view_patches/0/ops/0/index")]
    );
    // A stand-in still counts.
    let aslim = patcher("aslim", &["sales"], &[], &json!([remove("customer")]));
    assert_eq!(
        outline(vec![aslim, discounts("discounts", 2)]),
        "main(customer! quoted_on discount) tabs@1(details(lines))"
    );
}

// ── each op and place ──

#[test]
fn each_place_of_an_add_and_each_op() {
    let one = |ops: Json| outline(vec![patcher("extra", &["sales"], &["note"], &ops)]);
    assert_eq!(
        one(json!([add("quoted_on", "above", &[field("note", 3)])])),
        "main(customer note quoted_on) tabs@1(details(lines))"
    );
    assert_eq!(
        one(json!([add("main", "start", &[field("note", 3)])])),
        "main(note customer quoted_on) tabs@1(details(lines))"
    );
    assert_eq!(
        one(json!([add("main", "end", &[field("note", 3)])])),
        "main(customer quoted_on note) tabs@1(details(lines))"
    );
    assert_eq!(
        one(
            json!([{"op": "add", "target": "main", "place": "index", "index": 1, "content": [field("note", 3)], "line": 3}])
        ),
        "main(customer note quoted_on) tabs@1(details(lines))"
    );
    assert_eq!(
        one(
            json!([{"op": "add", "target": "main", "place": "index", "index": 0, "content": [field("note", 3)], "line": 3}])
        ),
        "main(note customer quoted_on) tabs@1(details(lines))"
    );
    assert_eq!(
        one(json!([remove("quoted_on")])),
        "main(customer quoted_on!) tabs@1(details(lines))"
    );
    assert_eq!(
        one(
            json!([{"op": "swap", "target": "quoted_on", "content": [field("note", 3)], "line": 3}])
        ),
        "main(customer quoted_on!(note)) tabs@1(details(lines))"
    );
    assert_eq!(
        one(
            json!([{"op": "move", "target": "quoted_on", "to": "customer", "place": "above", "line": 3}])
        ),
        "main(quoted_on customer ^quoted_on) tabs@1(details(lines))"
    );
    assert_eq!(
        one(
            json!([{"op": "move", "target": "quoted_on", "to": "details", "place": "end", "line": 3}])
        ),
        "main(customer ^quoted_on) tabs@1(details(lines quoted_on))"
    );
    assert_eq!(
        one(
            json!([{"op": "wrap", "target": "main", "with": {"tag": "div", "line": 3, "attributes": {"id": "box"}}, "line": 3}])
        ),
        "box(main(customer quoted_on)) tabs@1(details(lines))"
    );
    assert_eq!(
        one(
            json!([{"op": "set", "target": "customer", "attributes": {"label": "Who"}, "unset": ["help"], "line": 3}])
        ),
        "main(customer=label=Who quoted_on) tabs@1(details(lines))"
    );
    assert_eq!(
        one(json!([remove("tabs@1")])),
        "main(customer quoted_on) tabs@1!"
    );
    assert_eq!(outline(vec![]), BASE);
}

#[test]
fn a_target_by_tag_and_id_and_a_path_through_several_steps() {
    let one = |target: &str| {
        outline(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([remove(target)]),
        )])
    };
    assert_eq!(
        one("tabs@1 > tab:details > field:lines"),
        "main(customer quoted_on) tabs@1(details(lines!))"
    );
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([remove("group:details")])
        )]),
        key(code::PATCH_TARGET, "extra", "/view_patches/0/ops/0/target")
    );
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([remove("tab:main > customer")])
        )]),
        key(code::PATCH_TARGET, "extra", "/view_patches/0/ops/0/target")
    );
}

// ── ids ──

#[test]
fn ids_of_added_elements() {
    // An added id already live.
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add(
                "main",
                "end",
                &[json!({"tag": "div", "line": 3, "attributes": {"id": "details"}})]
            )])
        )]),
        key(
            code::VIEW_ID,
            "extra",
            "/view_patches/0/ops/0/content/0/attributes/id"
        )
    );
    // A naming value already live.
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add("details", "end", &[field("customer", 3)])])
        )]),
        key(code::VIEW_ID, "extra", "/view_patches/0/ops/0/content/0")
    );
    // A swap may not reuse its target's own id, which the stand-in keeps.
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([{"op": "swap", "target": "main", "content": [json!({"tag": "div", "line": 3, "attributes": {"id": "main"}})], "line": 3}])
        )]),
        key(
            code::VIEW_ID,
            "extra",
            "/view_patches/0/ops/0/content/0/attributes/id"
        )
    );
    // An added element with no id is not addressable: a warning.
    let reg = load(vec![patcher(
        "extra",
        &["sales"],
        &[],
        &json!([add("main", "end", &[json!({"tag": "div", "line": 3})])]),
    )]);
    let warned: Vec<(&str, &str)> = reg
        .warnings()
        .iter()
        .map(|f| (f.code, f.pointer.as_str()))
        .collect();
    assert_eq!(
        warned,
        vec![(code::VIEW_FRAGILE, "/view_patches/0/ops/0/content/0")]
    );
}

// ── conflicts and their mirrors ──

#[test]
fn an_unset_is_a_write() {
    let unset = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "set", "target": "quoted_on", "unset": ["widget"], "line": 3}]),
        )
    };
    let widget = patcher(
        "delivery",
        &["sales"],
        &[],
        &json!([set("quoted_on", &json!({"widget": "date"}))]),
    );
    assert_eq!(
        only(vec![widget.clone(), unset("slim")]),
        key(
            code::PATCH_CONFLICT,
            "slim",
            "/view_patches/0/ops/0/unset/0"
        )
    );
    assert_eq!(
        only(vec![widget, unset("aslim")]),
        key(
            code::PATCH_CONFLICT,
            "delivery",
            "/view_patches/0/ops/0/attributes/widget"
        )
    );
    // Two unsets agree.
    assert_eq!(
        run(vec![unset("slim"), unset("aslim")]),
        Vec::<Finding>::new()
    );
}

#[test]
fn a_slot_is_its_movers_mark() {
    let mover = patcher(
        "mover",
        &["sales"],
        &[],
        &json!([{"op": "move", "target": "customer", "to": "details", "place": "end", "line": 3}]),
    );
    let remover = |name: &str| patcher(name, &["sales"], &[], &json!([remove("main")]));
    assert_eq!(
        only(vec![mover.clone(), remover("slim")]),
        key(code::PATCH_CONFLICT, "slim", "/view_patches/0/ops/0")
    );
    assert_eq!(
        only(vec![mover, remover("aslim")]),
        key(code::PATCH_TARGET, "mover", "/view_patches/0/ops/0/target")
    );
}

#[test]
fn two_moves_or_a_move_and_a_wrap_of_one_element() {
    let mover = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "move", "target": "customer", "to": "details", "place": "end", "line": 3}]),
        )
    };
    let wrap = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "wrap", "target": "customer", "with": {"tag": "div", "line": 3, "attributes": {"id": "box"}}, "line": 3}]),
        )
    };
    assert_eq!(
        only(vec![mover("amover"), mover("bmover")]),
        key(code::PATCH_CONFLICT, "bmover", "/view_patches/0/ops/0")
    );
    assert_eq!(
        only(vec![mover("amover"), wrap("bwrap")]),
        key(code::PATCH_CONFLICT, "bwrap", "/view_patches/0/ops/0")
    );
    assert_eq!(
        only(vec![wrap("awrap"), mover("bmover")]),
        key(code::PATCH_CONFLICT, "bmover", "/view_patches/0/ops/0")
    );
}

#[test]
fn a_remove_of_a_swapped_elements_stand_in() {
    let swap = patcher(
        "aswap",
        &["sales"],
        &["note"],
        &json!([{"op": "swap", "target": "quoted_on", "content": [field("note", 3)], "line": 3}]),
    );
    assert_eq!(
        only(vec![
            swap.clone(),
            patcher("slim", &["sales"], &[], &json!([remove("quoted_on")]))
        ]),
        key(code::PATCH_CONFLICT, "slim", "/view_patches/0/ops/0")
    );
    // A module that builds on the swapper removes its content.
    assert_eq!(
        outline(vec![
            swap,
            patcher(
                "slim",
                &["sales", "aswap"],
                &[],
                &json!([remove("quoted_on")])
            )
        ]),
        "main(customer quoted_on!) tabs@1(details(lines))"
    );
}

#[test]
fn a_swap_reusing_the_id_another_module_removed() {
    let remover = |name: &str| patcher(name, &["sales"], &[], &json!([remove("customer")]));
    let swap = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "swap", "target": "main", "content": [field("customer", 3)], "line": 3}]),
        )
    };
    assert_eq!(
        only(vec![remover("aslim"), swap("swapper")]),
        key(
            code::PATCH_CONFLICT,
            "swapper",
            "/view_patches/0/ops/0/content/0"
        )
    );
    assert_eq!(
        only(vec![remover("slim"), swap("aswapper")]),
        key(code::PATCH_TARGET, "slim", "/view_patches/0/ops/0/target")
    );
    // A removes Q holding X, B swaps P reusing X: accepted in both orders, the same tree.
    let q = |name: &str| patcher(name, &["sales"], &[], &json!([remove("details")]));
    let p = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "swap", "target": "tabs@1", "content": [field("lines", 3)], "line": 3}]),
        )
    };
    let want = "main(customer quoted_on) tabs@1!(lines)";
    assert_eq!(outline(vec![q("aq"), p("bp")]), want);
    assert_eq!(outline(vec![q("bq"), p("ap")]), want);
}

#[test]
fn a_remove_of_a_gone_target_is_accepted() {
    let inner = |name: &str| patcher(name, &["sales"], &[], &json!([remove("customer")]));
    let outer = |name: &str| patcher(name, &["sales"], &[], &json!([remove("main")]));
    let want = "main! tabs@1(details(lines))";
    assert_eq!(outline(vec![outer("aouter"), inner("binner")]), want);
    assert_eq!(outline(vec![inner("ainner"), outer("bouter")]), want);
}

// ── merged bounds and the merged tree's rules ──

#[test]
fn an_op_past_the_merged_bound_stops_the_merge() {
    // Each patch adds a div holding 9,997 texts (a full patch file); the view takes five.
    let texts: Vec<Json> = (0..9_997)
        .map(|i| json!({"text": format!("t{i}"), "line": 4}))
        .collect();
    let div =
        |id: &str| json!({"tag": "div", "line": 3, "attributes": {"id": id}, "children": texts});
    let patches: Vec<Json> = (0..6)
        .map(|i| {
            let name = format!("grow{i}");
            patcher(
                &name,
                &["sales"],
                &[],
                &json!([add("main", "end", &[div(&format!("box{i}"))])]),
            )
        })
        .collect();
    let found = run(patches);
    let keys: Vec<_> = found
        .iter()
        .map(|f| (f.code, f.module.as_str(), f.pointer.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![(code::MERGED_VIEW, "grow5", "/view_patches/0/ops/0")]
    );
    const {
        assert!(7 + 5 * 9_998 <= MAX_MERGED_VIEW_NODES, "five patches fit");
        assert!(MAX_MERGED_VIEW_NODES < 7 + 6 * 9_998, "the sixth crosses");
    }
}

#[test]
fn a_v_else_chain_broken_by_an_add_and_not_by_a_stand_in() {
    let mut m = base();
    m[SALES]["views"][0]["template"] = json!([
        {"tag": "p", "line": 3, "attributes": {"id": "yes"}, "directives": [{"name": "if", "expression": "a", "line": 3}]},
        {"tag": "p", "line": 4, "attributes": {"id": "no"}, "directives": [{"name": "else", "line": 4}]}
    ]);
    let between = patcher(
        "extra",
        &["sales"],
        &[],
        &json!([add(
            "yes",
            "below",
            &[json!({"tag": "div", "line": 3, "attributes": {"id": "x"}})]
        )]),
    );
    m.push(between);
    let found = check(&m.clone().into_iter().map(manifest).collect::<Vec<_>>());
    let keys: Vec<_> = found
        .iter()
        .map(|f| (f.code, f.module.as_str(), f.pointer.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![(code::MERGED_VIEW, "extra", "/view_patches/0/ops/0")]
    );
    // An element added then removed between them leaves a stand-in, which breaks nothing.
    let added = patcher(
        "aadd",
        &["sales"],
        &[],
        &json!([add(
            "yes",
            "below",
            &[json!({"tag": "div", "line": 3, "attributes": {"id": "x"}})]
        )]),
    );
    let gone = patcher("bgone", &["sales", "aadd"], &[], &json!([remove("x")]));
    m.pop();
    m.extend([added, gone]);
    assert_eq!(
        check(&m.into_iter().map(manifest).collect::<Vec<_>>()),
        Vec::<Finding>::new()
    );
}

// ── references by origin and by setter ──

#[test]
fn references_are_judged_by_the_module_that_wrote_them() {
    // A widget a patch sets is judged against the field's kind, at the setter's pointer.
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([set("quoted_on", &json!({"widget": "money"}))])
        )]),
        key(
            code::VIEW_REFERENCE,
            "extra",
            "/view_patches/0/ops/0/attributes/widget"
        )
    );
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([set("quoted_on", &json!({"widget": "nothing"}))])
        )]),
        key(
            code::VIEW_REFERENCE,
            "extra",
            "/view_patches/0/ops/0/attributes/widget"
        )
    );
    // An action of the model the patch's module sees, and one it does not have.
    let button = |action: &str| json!({"tag": "action-button", "line": 3, "attributes": {"id": "go", "action": action}});
    assert_eq!(
        run(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add("main", "end", &[button("confirm")])])
        )]),
        Vec::<Finding>::new()
    );
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add("main", "end", &[button("ship")])])
        )]),
        key(
            code::VIEW_REFERENCE,
            "extra",
            "/view_patches/0/ops/0/content/0/attributes/action"
        )
    );
}

#[test]
fn roles_and_scoped_fields_are_judged_by_the_patching_module() {
    // Roles the module sees, and one of a module it does not depend on.
    let only_for = |roles: &str| json!({"tag": "role-only", "line": 3, "attributes": {"id": "staff", "roles": roles}});
    assert_eq!(
        run(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add("main", "end", &[only_for("sales:manager")])])
        )]),
        Vec::<Finding>::new()
    );
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add(
                "main",
                "end",
                &[only_for("sales:manager invoicing:user")]
            )])
        )]),
        key(
            code::VIEW_REFERENCE,
            "extra",
            "/view_patches/0/ops/0/content/0/attributes/roles"
        )
    );
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add("main", "end", &[only_for("sales:nobody")])])
        )]),
        key(
            code::VIEW_REFERENCE,
            "extra",
            "/view_patches/0/ops/0/content/0/attributes/roles"
        )
    );
    // A field inside a scoping field reads the relation's target.
    let lines = json!({"tag": "field", "line": 3, "attributes": {"id": "items", "name": "lines"}, "children": [field("quantity", 4)]});
    assert_eq!(
        run(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add("main", "end", &[lines])])
        )]),
        Vec::<Finding>::new()
    );
    let wrong = json!({"tag": "field", "line": 3, "attributes": {"id": "items", "name": "lines"}, "children": [field("total", 4)]});
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add("main", "end", &[wrong])])
        )]),
        key(
            code::VIEW_REFERENCE,
            "extra",
            "/view_patches/0/ops/0/content/0/children/0/attributes/name"
        )
    );
}

// ── a patch file on its own ──

#[test]
fn each_refusal_of_a_patch_file() {
    let one = |ops: Json| only(vec![patcher("extra", &["sales"], &["note"], &ops)]);
    let at = |pointer: &str| key(code::VIEW_PATCH, "extra", pointer);
    assert_eq!(one(json!([])), at("/view_patches/0/ops"));
    let many: Vec<Json> = (0..=MAX_PATCH_OPS).map(|_| remove("customer")).collect();
    assert_eq!(one(json!(many)), at("/view_patches/0/ops"));
    assert_eq!(
        one(json!([{"op": "remove", "target": "customer", "to": "main", "line": 3}])),
        at("/view_patches/0/ops/0/to")
    );
    assert_eq!(
        one(json!([{"op": "add", "target": "main", "content": [field("note", 3)], "line": 3}])),
        at("/view_patches/0/ops/0")
    );
    assert_eq!(
        one(
            json!([{"op": "add", "target": "main", "place": "index", "content": [field("note", 3)], "line": 3}])
        ),
        at("/view_patches/0/ops/0")
    );
    assert_eq!(
        one(json!([{"op": "swap", "target": "main", "content": [], "line": 3}])),
        at("/view_patches/0/ops/0/content")
    );
    assert_eq!(
        one(json!([{"op": "move", "target": "customer", "line": 3}])),
        at("/view_patches/0/ops/0")
    );
    assert_eq!(
        one(json!([{"op": "wrap", "target": "customer", "line": 3}])),
        at("/view_patches/0/ops/0")
    );
    assert_eq!(
        one(json!([{"op": "set", "target": "customer", "line": 3}])),
        at("/view_patches/0/ops/0")
    );
    assert_eq!(
        one(json!([remove("Main")])),
        at("/view_patches/0/ops/0/target")
    );
    assert_eq!(
        one(json!([remove("main >customer")])),
        at("/view_patches/0/ops/0/target")
    );
    assert_eq!(
        one(json!([remove("field@0")])),
        at("/view_patches/0/ops/0/target")
    );
    let deep = ["main"; MAX_TARGET_STEPS + 1].join(" > ");
    assert_eq!(
        one(json!([remove(&deep)])),
        at("/view_patches/0/ops/0/target")
    );
    assert_eq!(
        one(json!([set("customer", &json!({"for": "x"}))])),
        at("/view_patches/0/ops/0/attributes/for")
    );
    assert_eq!(
        one(json!([set("customer", &json!({"helpText": "x"}))])),
        at("/view_patches/0/ops/0/attributes/helpText")
    );
    assert_eq!(
        one(
            json!([{"op": "set", "target": "customer", "directives": [{"name": "model", "expression": "x", "line": 3}], "line": 3}])
        ),
        at("/view_patches/0/ops/0/directives/0")
    );
    assert_eq!(
        one(json!([{"op": "set", "target": "customer", "unset": ["id"], "line": 3}])),
        at("/view_patches/0/ops/0/unset/0")
    );
    assert_eq!(
        one(json!([set("customer", &json!({"name": "total"}))])),
        at("/view_patches/0/ops/0/attributes/name")
    );
    assert_eq!(
        one(
            json!([{"op": "wrap", "target": "customer", "with": {"tag": "div", "line": 3}, "line": 3}])
        ),
        at("/view_patches/0/ops/0/with")
    );
}

#[test]
fn each_refusal_of_a_patch_entry_in_the_registry() {
    let mut extra = patcher("extra", &["sales"], &[], &json!([remove("customer")]));
    extra["view_patches"][0]["id"] = json!("other:order_form_extra");
    assert_eq!(
        only(vec![extra]),
        key(code::VIEW_PATCH, "extra", "/view_patches/0/id")
    );
    let mut twice = patcher("extra", &["sales"], &[], &json!([remove("customer")]));
    let mut second = twice["view_patches"][0].clone();
    second["id"] = json!("extra:order_form_more");
    twice["view_patches"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("a list"))
        .push(second);
    assert_eq!(
        only(vec![twice]),
        key(code::VIEW_PATCH, "extra", "/view_patches/1/view")
    );
    let mut hidden = patcher("extra", &["contacts"], &[], &json!([remove("customer")]));
    hidden["view_patches"][0]["view"] = json!("sales:order_form");
    assert_eq!(
        only(vec![hidden]),
        key(code::PATCH_TARGET, "extra", "/view_patches/0/view")
    );
    let mut generated = patcher("extra", &["sales"], &[], &json!([remove("customer")]));
    generated["view_patches"][0]["view"] = json!("sales:currency_form");
    let found = run(vec![generated]);
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(
        (f.code, f.pointer.as_str()),
        (code::PATCH_TARGET, "/view_patches/0/view")
    );
    assert!(f.message.contains("generated"), "{}", f.message);
    let many: Vec<Json> = (0..=MAX_VIEW_PATCHES)
        .map(|i| json!({"id": format!("extra:p{i:04}"), "view": "sales:order_form", "line": 2, "ops": [remove("customer")]}))
        .collect();
    let mut lots = patcher("extra", &["sales"], &[], &Json::Null);
    lots["view_patches"] = json!(many);
    let found = run(vec![lots]);
    assert!(
        found
            .iter()
            .any(|f| f.code == code::VIEW_PATCH && f.pointer == "/view_patches"),
        "{found:#?}"
    );
    // At the bound the count is accepted: each patch after the first names the view again (its own
    // "two files" finding at `/view_patches/<i>/view`), never the list.
    let mut full = patcher("extra", &["sales"], &[], &Json::Null);
    full["view_patches"] = json!(many[..MAX_VIEW_PATCHES]);
    let found = run(vec![full]);
    assert!(
        found.iter().all(|f| f.pointer != "/view_patches"),
        "{found:#?}"
    );
    assert_eq!(found.len(), MAX_VIEW_PATCHES - 1, "one per repeated view");
}

#[test]
fn a_target_of_a_module_not_built_on_and_a_leaf() {
    let adder = patcher(
        "aadd",
        &["sales"],
        &["note"],
        &json!([add("main", "end", &[field("note", 3)])]),
    );
    let other = patcher("bother", &["sales"], &[], &json!([remove("note")]));
    assert_eq!(
        only(vec![adder, other]),
        key(code::PATCH_TARGET, "bother", "/view_patches/0/ops/0/target")
    );
    let mut m = base();
    m[SALES]["views"][0]["template"][0]["children"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("main has children"))
        .push(json!({"tag": "part", "line": 6, "attributes": {"view": "sales:order_form"}}));
    m.push(patcher(
        "extra",
        &["sales"],
        &[],
        &json!([add("order_form", "end", &[field("customer", 3)])]),
    ));
    let found = check(&m.into_iter().map(manifest).collect::<Vec<_>>());
    let keys: Vec<_> = found
        .iter()
        .map(|f| (f.code, f.module.as_str(), f.pointer.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![(code::PATCH_TARGET, "extra", "/view_patches/0/ops/0/target")]
    );
}

#[test]
fn warnings_name_their_severity() {
    let reg = load(vec![patcher(
        "extra",
        &["sales"],
        &[],
        &json!([remove("tabs@1")]),
    )]);
    assert!(
        reg.warnings()
            .iter()
            .all(|f| f.severity == Severity::Warning && f.code == code::VIEW_FRAGILE)
    );
    assert_eq!(reg.warnings().len(), 1);
}

// ── pairs the property test found, by name ──

#[test]
fn an_add_next_to_an_element_whose_unseen_wrapper_moved_lands_at_the_wrappers_slot() {
    let mover = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([
            {"op": "wrap", "target": "customer", "with": {"tag": "group", "line": 3, "attributes": {"id": "who"}}, "line": 3},
            {"op": "move", "target": "who", "to": "details", "place": "end", "line": 4}]),
        )
    };
    let adder = patcher(
        "delivery",
        &["sales"],
        &["delivery_address"],
        &json!([add("customer", "below", &[field("delivery_address", 3)])]),
    );
    let want = "main(^who delivery_address quoted_on) tabs@1(details(lines who(customer)))";
    assert_eq!(outline(vec![mover("mover"), adder.clone()]), want);
    assert_eq!(outline(vec![mover("amover"), adder]), want);
}

#[test]
fn a_set_meets_every_earlier_writer_of_its_key() {
    let twice = patcher(
        "discounts",
        &["sales"],
        &[],
        &json!([
            set("quoted_on", &json!({"widget": "date"})),
            set("quoted_on", &json!({"widget": "date_short"}))
        ]),
    );
    let once = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([set("quoted_on", &json!({"widget": "date"}))]),
        )
    };
    assert_eq!(
        only(vec![once("delivery"), twice.clone()]),
        key(
            code::PATCH_CONFLICT,
            "discounts",
            "/view_patches/0/ops/1/attributes/widget"
        )
    );
    assert_eq!(
        only(vec![once("zdelivery"), twice]),
        key(
            code::PATCH_CONFLICT,
            "zdelivery",
            "/view_patches/0/ops/0/attributes/widget"
        )
    );
}

#[test]
fn an_add_next_to_a_slot_another_module_removed_since_is_refused_in_both_orders() {
    let mover = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([
            {"op": "move", "target": "customer", "to": "details", "place": "end", "line": 3},
            remove("main")]),
        )
    };
    let adder = patcher(
        "delivery",
        &["sales"],
        &["delivery_address"],
        &json!([add("customer", "below", &[field("delivery_address", 3)])]),
    );
    assert_eq!(
        only(vec![mover("mover"), adder.clone()]),
        key(code::PATCH_CONFLICT, "mover", "/view_patches/0/ops/1")
    );
    let found = run(vec![mover("amover"), adder]);
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(
        (f.code, f.module.as_str(), f.pointer.as_str()),
        (
            code::PATCH_TARGET,
            "delivery",
            "/view_patches/0/ops/0/target"
        )
    );
    assert!(
        f.message.contains("inside \"main\", which amover removed"),
        "{}",
        f.message
    );
}

#[test]
fn a_move_into_itself_is_judged_where_the_module_sees_it() {
    let mover = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "move", "target": "quoted_on", "to": "details", "place": "end", "line": 3}]),
        )
    };
    let putter = patcher(
        "putter",
        &["sales"],
        &[],
        &json!([{"op": "move", "target": "main", "to": "quoted_on", "place": "end", "line": 3}]),
    );
    assert_eq!(
        only(vec![mover("mover"), putter.clone()]),
        key(code::PATCH_TARGET, "putter", "/view_patches/0/ops/0")
    );
    assert_eq!(
        only(vec![mover("amover"), putter]),
        key(code::PATCH_TARGET, "putter", "/view_patches/0/ops/0")
    );
}
#[test]
fn a_move_next_to_a_stand_in_lands_beside_it_in_either_order() {
    let mover = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "move", "target": "lines", "to": "quoted_on", "place": "below", "line": 3}]),
        )
    };
    let slim = patcher("slim", &["sales"], &[], &json!([remove("quoted_on")]));
    let want = "main(customer quoted_on! lines) tabs@1(details(^lines))";
    assert_eq!(outline(vec![mover("mover"), slim.clone()]), want);
    assert_eq!(outline(vec![mover("zmover"), slim]), want);
}

#[test]
fn a_remove_meets_another_modules_work_on_a_stand_in_or_a_gone_element() {
    // delivery sets a key, then removes the element itself (or what holds it); slim removes it too.
    for (ops, target) in [
        (
            json!([
                set("quoted_on", &json!({"label": "Quoted"})),
                remove("quoted_on")
            ]),
            "quoted_on",
        ),
        (
            json!([set("customer", &json!({"label": "Who"})), remove("main")]),
            "customer",
        ),
    ] {
        let delivery = patcher("delivery", &["sales"], &[], &ops);
        let slim = |name: &str| patcher(name, &["sales"], &[], &json!([remove(target)]));
        assert_eq!(
            only(vec![delivery.clone(), slim("slim")]),
            key(code::PATCH_CONFLICT, "slim", "/view_patches/0/ops/0")
        );
        assert_eq!(
            only(vec![delivery, slim("aslim")]),
            key(
                code::PATCH_TARGET,
                "delivery",
                "/view_patches/0/ops/0/target"
            )
        );
    }
}

#[test]
fn an_add_next_to_an_element_gone_with_an_unseen_wrapper_lands_beside_the_wrapper() {
    let wrapper = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([
            {"op": "wrap", "target": "customer", "with": {"tag": "div", "line": 3, "attributes": {"id": "who"}}, "line": 3},
            {"op": "swap", "target": "who", "content": [{"tag": "div", "line": 4, "attributes": {"id": "box"}}], "line": 4}]),
        )
    };
    let adder = patcher(
        "delivery",
        &["sales"],
        &["delivery_address"],
        &json!([add("customer", "below", &[field("delivery_address", 3)])]),
    );
    let want = "main(who!(box) delivery_address quoted_on) tabs@1(details(lines))";
    assert_eq!(outline(vec![wrapper("wrapper"), adder.clone()]), want);
    assert_eq!(outline(vec![wrapper("awrapper"), adder]), want);
}

#[test]
fn two_moves_that_would_make_a_cycle_are_refused_in_either_order() {
    let inner = |name: &str| {
        patcher(
            name,
            &["sales"],
            &[],
            &json!([{"op": "move", "target": "details", "to": "quoted_on", "place": "start", "line": 3}]),
        )
    };
    let outer = patcher(
        "putter",
        &["sales"],
        &[],
        &json!([{"op": "move", "target": "main", "to": "details", "place": "end", "line": 3}]),
    );
    assert_eq!(
        only(vec![inner("amover"), outer.clone()]),
        key(code::PATCH_TARGET, "putter", "/view_patches/0/ops/0")
    );
    assert_eq!(
        only(vec![inner("zmover"), outer]),
        key(code::PATCH_TARGET, "zmover", "/view_patches/0/ops/0")
    );
}

// ── the order of independent modules never matters ──

/// A xorshift generator: the cases are the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap_or(1)).unwrap_or(0)
    }

    fn pick<'a>(&mut self, items: &'a [String]) -> &'a str {
        items
            .get(self.below(items.len()))
            .map_or("", String::as_str)
    }
}

/// Up to four random ops of module `m` over the base ids and the ids `m` added itself.
fn random_ops(rng: &mut Rng, m: &str, base: &[String]) -> Vec<Json> {
    let mut ids: Vec<String> = base.to_vec();
    let places = ["above", "below", "start", "end"];
    let div = |id: &str| json!({"tag": "div", "line": 3, "attributes": {"id": id}});
    (0..=rng.below(4))
        .map(|i| {
            let target = rng.pick(&ids).to_owned();
            let place = places[rng.below(places.len())];
            match rng.below(6) {
                0 => {
                    let id = format!("{m}x{i}");
                    let op = json!({"op": "add", "target": target, "place": place, "content": [div(&id)], "line": 3});
                    ids.push(id);
                    op
                }
                1 => json!({"op": "remove", "target": target, "line": 3}),
                2 => {
                    let id = format!("{m}s{i}");
                    let op = json!({"op": "swap", "target": target, "content": [div(&id)], "line": 3});
                    ids.push(id);
                    op
                }
                3 => {
                    let value = if rng.below(2) == 0 { "one" } else { "two" };
                    json!({"op": "set", "target": target, "attributes": {"title": value}, "line": 3})
                }
                4 => {
                    let to = rng.pick(&ids).to_owned();
                    json!({"op": "move", "target": target, "to": to, "place": place, "line": 3})
                }
                _ => {
                    let id = format!("{m}w{i}");
                    let op = json!({"op": "wrap", "target": target, "with": div(&id), "line": 3});
                    ids.push(id);
                    op
                }
            }
        })
        .collect()
}

/// What must not depend on the order: every live element's id, its attributes and its parent's id,
/// and the order of the base elements no op moved within each parent.
fn shape(merged: &zn_engine::views::merge::Merged, moved: &[String]) -> Vec<String> {
    use zn_engine::views::merge::{Kind, State};
    let mut out = Vec::new();
    let mut todo = vec![(merged.root(), "root".to_owned())];
    while let Some((ix, parent)) = todo.pop() {
        let mut base_order = Vec::new();
        for &c in merged.children(ix) {
            let Some(node) = merged.node(c) else { continue };
            let Kind::Element(e) = &node.kind else {
                continue;
            };
            let id = e.id.clone().unwrap_or_default();
            if e.state == State::Live {
                let attributes: Vec<String> = e
                    .attributes
                    .iter()
                    .map(|(k, w)| format!("{k}={}", w.value))
                    .collect();
                out.push(format!("{id} in {parent} [{}]", attributes.join(" ")));
                if node.origin == 0 && !moved.contains(&id) {
                    base_order.push(id.clone());
                }
            }
            todo.push((c, id));
        }
        if !base_order.is_empty() {
            out.push(format!("order in {parent}: {}", base_order.join(" ")));
        }
    }
    out.sort();
    out
}

#[test]
fn independent_modules_give_one_tree_or_one_refusal_in_either_order() {
    use zn_engine::manifest::{Node, ViewPatch};
    use zn_engine::view_components::Components;
    use zn_engine::views::merge::{Base, Context, Patch, merge};

    let base_ids: Vec<String> = (0..4)
        .flat_map(|g| {
            std::iter::once(format!("g{g}")).chain((0..3).map(move |e| format!("e{g}{e}")))
        })
        .collect();
    let template: Vec<Node> = serde_json::from_value(json!((0..4)
        .map(|g| json!({"tag": "div", "line": 3, "attributes": {"id": format!("g{g}")},
            "children": (0..3).map(|e| json!({"tag": "div", "line": 4, "attributes": {"id": format!("e{g}{e}")}})).collect::<Vec<_>>()}))
        .collect::<Vec<_>>()))
    .unwrap_or_else(|e| panic!("the base template: {e}"));
    let builds_on = |m: &str, o: &str| m == o || o == "base";
    let ctx = Context {
        components: Components::framework_once(),
        builds_on: &builds_on,
        policy: None,
    };
    let base = Base {
        module: "base",
        pointer: "/views/0",
        template: &template,
    };
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut same, mut refused) = (0, 0);
    for case in 0..5_000 {
        let ops: Vec<Vec<Json>> = ["pa", "pb"]
            .iter()
            .map(|m| random_ops(&mut rng, m, &base_ids))
            .collect();
        let declared: Vec<ViewPatch> = ["pa", "pb"]
            .iter()
            .zip(&ops)
            .map(|(m, ops)| {
                serde_json::from_value(json!({"id": format!("{m}:order_form_{m}"), "view": "base:order_form", "line": 2, "ops": ops}))
                    .unwrap_or_else(|e| panic!("a patch: {e}"))
            })
            .collect();
        let moved: Vec<String> = ops
            .iter()
            .flatten()
            .filter(|o| o["op"] == "move")
            .filter_map(|o| o["target"].as_str().map(str::to_owned))
            .collect();
        let patch = |i: usize| Patch {
            module: ["pa", "pb"][i],
            pointer: ["/view_patches/0", "/view_patches/0"][i],
            declared: &declared[i],
        };
        let ab = merge(base, &[patch(0), patch(1)], &ctx);
        let ba = merge(base, &[patch(1), patch(0)], &ctx);
        let errors = |m: &zn_engine::views::merge::Merged| m.findings.iter().any(Finding::is_error);
        let (e1, e2) = (errors(&ab), errors(&ba));
        let context = || {
            format!(
                "case {case}: ops {}\nab {} {:#?}\nba {} {:#?}",
                json!(ops),
                ab.outline(),
                ab.findings,
                ba.outline(),
                ba.findings
            )
        };
        assert_eq!(e1, e2, "{}", context());
        if e1 {
            refused += 1;
        } else {
            assert_eq!(shape(&ab, &moved), shape(&ba, &moved), "{}", context());
            same += 1;
        }
    }
    // Both outcomes are exercised, so neither half of the property is vacuous.
    assert!(
        same > 500 && refused > 500,
        "{same} the same, {refused} refused"
    );
}

// ── each bound at its edge: accepted at the limit, refused one past it ──

/// Errors only (a switched-off file warns on every dev build).
fn errors(extra: Vec<Json>) -> Vec<(&'static str, String, String)> {
    run(extra)
        .into_iter()
        .filter(|f| f.severity == Severity::Error)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

/// `n` nested divs with ids `<prefix>1` (outermost) to `<prefix><n>`, holding `inner`.
fn chain(prefix: &str, n: usize, inner: &[Json]) -> Json {
    let mut node = Json::Null;
    for i in (1..=n).rev() {
        let children = if node.is_null() {
            json!(inner)
        } else {
            json!([node])
        };
        node = json!({"tag": "div", "line": 3, "attributes": {"id": format!("{prefix}{i}")}});
        if children.as_array().is_some_and(|c| !c.is_empty()) {
            node["children"] = children;
        }
    }
    node
}

#[test]
fn the_patch_files_own_bounds_at_their_edges() {
    let one = |ops: Json| run(vec![patcher("extra", &["sales"], &["note"], &ops)]);
    let at = |pointer: &str| vec![key(code::VIEW_PATCH, "extra", pointer)];
    let keys = |found: Vec<Finding>| -> Vec<(&'static str, String, String)> {
        found
            .into_iter()
            .map(|f| (f.code, f.module, f.pointer))
            .collect()
    };
    // Ops: `MAX_PATCH_OPS` removes of one element (the later ones change nothing).
    let ops: Vec<Json> = (0..MAX_PATCH_OPS).map(|_| remove("customer")).collect();
    assert_eq!(one(json!(ops)), Vec::<Finding>::new());
    // Nodes: the root, one op, a div and its texts make `MAX_VIEW_NODES`, then one more.
    let filled = |texts: usize| {
        let texts: Vec<Json> = (0..texts)
            .map(|i| json!({"text": format!("t{i}"), "line": 4}))
            .collect();
        json!([add(
            "quoted_on",
            "below",
            &[json!({"tag": "div", "line": 3,
            "attributes": {"id": "bulk"}, "children": texts})]
        )])
    };
    assert_eq!(one(filled(MAX_VIEW_NODES - 3)), Vec::<Finding>::new());
    assert_eq!(
        keys(one(filled(MAX_VIEW_NODES - 2))),
        at("/view_patches/0/ops")
    );
    // Depth: content starts at level 3 under `<patch>` and its op, so 30 levels reach the bound.
    let deep = |levels: usize| json!([add("quoted_on", "below", &[chain("d", levels, &[])])]);
    assert_eq!(one(deep(MAX_VIEW_DEPTH - 2)), Vec::<Finding>::new());
    let past = format!(
        "/view_patches/0/ops/0/content/0{}",
        "/children/0".repeat(MAX_VIEW_DEPTH - 2)
    );
    assert_eq!(keys(one(deep(MAX_VIEW_DEPTH - 1))), at(&past));
    // A set's keys: attributes, directives and unset keys count, the target apart.
    let keyed = |attributes: usize| {
        let attributes: serde_json::Map<String, Json> = (0..attributes)
            .map(|i| (format!("data-k{i}"), json!("x")))
            .collect();
        json!([{"op": "set", "target": "customer", "attributes": attributes,
            "unset": ["help", "widget"], "line": 3}])
    };
    assert_eq!(one(keyed(MAX_VIEW_ATTRS - 2)), Vec::<Finding>::new());
    assert_eq!(
        keys(one(keyed(MAX_VIEW_ATTRS - 1))),
        at("/view_patches/0/ops/0")
    );
    // Target steps: `MAX_TARGET_STEPS` pass the grammar and are judged as a path.
    let steps = ["main"; MAX_TARGET_STEPS].join(" > ");
    assert_eq!(
        keys(one(json!([remove(&steps)]))),
        vec![key(
            code::PATCH_TARGET,
            "extra",
            "/view_patches/0/ops/0/target"
        )]
    );
}

#[test]
fn each_value_of_an_op_at_its_bound() {
    let one = |ops: Json| run(vec![patcher("extra", &["sales"], &["note"], &ops)]);
    let long = "a".repeat(MAX_VIEW_ATTR_BYTES + 1);
    // Bounded before the grammar reads it, and judged no further: one finding each, no ZN-E536. A set's
    // attribute value and expression name a target that does not resolve, so the bound is proven to
    // come before target resolution (a later bound would add the target's own finding).
    for (op, pointer) in [
        (remove(&long), "/view_patches/0/ops/0/target"),
        (
            json!({"op": "move", "target": "customer", "to": long, "place": "end", "line": 3}),
            "/view_patches/0/ops/0/to",
        ),
        (
            json!({"op": "set", "target": "customer", "unset": ["help", long], "line": 3}),
            "/view_patches/0/ops/0/unset/1",
        ),
        (
            json!({"op": "set", "target": "nowhere", "attributes": {"label": long}, "line": 3}),
            "/view_patches/0/ops/0/attributes/label",
        ),
        (
            json!({"op": "set", "target": "nowhere", "line": 3,
                "directives": [{"name": "if", "expression": long, "line": 3}]}),
            "/view_patches/0/ops/0/directives/0",
        ),
    ] {
        let found = one(json!([op]));
        let [f] = found.as_slice() else {
            panic!("one finding at {pointer}: {found:#?}");
        };
        assert_eq!((f.code, f.pointer.as_str()), (code::VIEW_PATCH, pointer));
        assert!(f.message.contains("bytes"), "{}", f.message);
    }
    // At the bound a target is read by its grammar (an id is far shorter), an unset key is kept.
    let at_bound = "a".repeat(MAX_VIEW_ATTR_BYTES);
    let found = one(json!([remove(&at_bound)]));
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(f.pointer, "/view_patches/0/ops/0/target");
    assert!(!f.message.contains("bytes"), "{}", f.message);
    assert_eq!(
        one(json!([{"op": "set", "target": "customer", "unset": [at_bound], "line": 3}])),
        Vec::<Finding>::new()
    );
    // A set's attribute value and directive expression at the bound are kept.
    assert_eq!(
        one(
            json!([{"op": "set", "target": "customer", "attributes": {"label": at_bound}, "line": 3}])
        ),
        Vec::<Finding>::new()
    );
    assert_eq!(
        one(json!([{"op": "set", "target": "customer", "line": 3,
            "directives": [{"name": "if", "expression": at_bound, "line": 3}]}])),
        Vec::<Finding>::new()
    );
    // A `to` at the bound is read by its grammar, as a target is.
    let found = one(
        json!([{"op": "move", "target": "customer", "to": at_bound, "place": "end", "line": 3}]),
    );
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(f.pointer, "/view_patches/0/ops/0/to");
    assert!(!f.message.contains("bytes"), "{}", f.message);
    // An interpolation in added content.
    let holding = |n: usize| {
        json!([add(
            "quoted_on",
            "below",
            &[json!({"tag": "div", "line": 3,
            "attributes": {"id": "box"},
            "children": [{"interpolation": "a".repeat(n), "line": 3}]})]
        )])
    };
    assert_eq!(one(holding(MAX_VIEW_ATTR_BYTES)), Vec::<Finding>::new());
    assert_eq!(
        only(vec![patcher(
            "extra",
            &["sales"],
            &["note"],
            &holding(MAX_VIEW_ATTR_BYTES + 1)
        )]),
        key(
            code::VIEW_PATCH,
            "extra",
            "/view_patches/0/ops/0/content/0/children/0"
        )
    );
}

/// Two modules nesting divs below `tabs@1` down to level 61: `a1` at level 2 to `a30` at 31
/// (`deep_a`), then `b1` at 32 to `b30` at 61 inside `a30` (`deep_b`, on `deep_a`); then the `ops`
/// of `deep_c`.
fn deep(ops: &Json) -> Vec<Json> {
    vec![
        patcher(
            "deep_a",
            &["sales"],
            &[],
            &json!([add("tabs@1", "below", &[chain("a", 30, &[])])]),
        ),
        patcher(
            "deep_b",
            &["sales", "deep_a"],
            &[],
            &json!([add("a30", "end", &[chain("b", 30, &[])])]),
        ),
        patcher("deep_c", &["sales", "deep_b"], &[], ops),
    ]
}

#[test]
fn the_merged_depth_at_its_edge_for_an_add_a_swap_a_move_and_a_wrap() {
    let past = |op: usize| {
        vec![key(
            code::MERGED_VIEW,
            "deep_c",
            &format!("/view_patches/0/ops/{op}"),
        )]
    };
    const {
        assert!(
            MAX_MERGED_VIEW_DEPTH == 64,
            "the levels below are counted for 64"
        );
    };
    // An add at the end of b30 (61): three levels reach 64, four pass it.
    assert_eq!(
        errors(deep(&json!([add("b30", "end", &[chain("c", 3, &[])])]))),
        vec![]
    );
    assert_eq!(
        errors(deep(&json!([add("b30", "end", &[chain("c", 4, &[])])]))),
        past(0)
    );
    // A swap of b30 (61): its content takes b30's level, so four levels reach 64, five pass it.
    let swap = |n: usize| json!([{"op": "swap", "target": "b30", "content": [chain("c", n, &[])], "line": 3}]);
    assert_eq!(errors(deep(&swap(4))), vec![]);
    assert_eq!(errors(deep(&swap(5))), past(0));
    // A move of tabs@1 (three levels: tabs, details, lines) to the end of b30 reaches 64; into one
    // more div added there first it passes.
    let to_end = |target: &str| json!({"op": "move", "target": "tabs@1", "to": target, "place": "end", "line": 3});
    assert_eq!(errors(deep(&json!([to_end("b30")]))), vec![]);
    assert_eq!(
        errors(deep(&json!([
            add("b30", "end", &[chain("c", 1, &[])]),
            to_end("c1")
        ]))),
        past(1)
    );
    // A wrap of the deepest of a chain added at the end of b30: the wrapper pushes it one level down.
    let wrap = |n: usize| {
        json!([add("b30", "end", &[chain("c", n, &[])]),
            {"op": "wrap", "target": format!("c{n}"), "with": {"tag": "div", "line": 3,
                "attributes": {"id": "w"}}, "line": 3}])
    };
    assert_eq!(errors(deep(&wrap(2))), vec![]);
    assert_eq!(errors(deep(&wrap(3))), past(1));
}

#[test]
fn each_refusal_of_a_wrap() {
    let one = |with: Json, target: &str| {
        only(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([{"op": "wrap", "target": target, "with": with, "line": 3}]),
        )])
    };
    let at = |code: &'static str| key(code, "extra", "/view_patches/0/ops/0/with");
    // A wrapper that takes no children.
    assert_eq!(
        one(
            json!({"tag": "part", "line": 3, "attributes": {"id": "w", "view": "sales:order_form"}}),
            "customer"
        ),
        at(code::PATCH_TARGET)
    );
    // A wrapper that does not take the target.
    assert_eq!(
        one(
            json!({"tag": "tabs", "line": 3, "attributes": {"id": "w"}}),
            "customer"
        ),
        at(code::VIEW_COMPONENT)
    );
    // A parent that does not take the wrapper: `<tabs>` takes `<tab>` only.
    assert_eq!(
        one(
            json!({"tag": "group", "line": 3, "attributes": {"id": "w"}}),
            "details"
        ),
        at(code::VIEW_COMPONENT)
    );
}

#[test]
fn each_refusal_of_a_patch_id_and_a_switched_off_view() {
    let id = |pointer: &str| vec![key(code::VIEW_PATCH, "extra", pointer)];
    // A name over 63 bytes.
    let mut long = patcher("extra", &["sales"], &[], &json!([remove("customer")]));
    long["view_patches"][0]["id"] = json!(format!("extra:{}", "a".repeat(64)));
    assert_eq!(errors(vec![long]), id("/view_patches/0/id"));
    // Out of order, and repeated: the later one is named (its view is not judged then).
    for second in ["extra:a", "extra:b"] {
        let mut pair = patcher("extra", &["sales"], &[], &Json::Null);
        pair["view_patches"] = json!([
            {"id": "extra:b", "view": "sales:order_form", "line": 2, "ops": [remove("customer")]},
            {"id": second, "view": "sales:no_view", "line": 2, "ops": [remove("customer")]}]);
        assert_eq!(errors(vec![pair]), id("/view_patches/1/id"), "{second}");
    }
    // A patch id that is also a view of the module.
    let mut both = patcher("extra", &["sales"], &[], &json!([remove("customer")]));
    both["views"] = json!([{"id": "extra:order_form_extra", "kind": "form", "model": "sales:order",
        "template": [field("customer", 3)]}]);
    assert_eq!(errors(vec![both]), id("/view_patches/0/id"));
    // A view its module switched off has no tree to patch.
    let mut m = base();
    m[SALES]["views"] = json!([]);
    m[SALES]["module"]["disabled"] = json!(["views/order_form.vue"]);
    m.push(patcher(
        "extra",
        &["sales"],
        &[],
        &json!([remove("customer")]),
    ));
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let found: Vec<_> = check(&manifests)
        .into_iter()
        .filter(|f| f.severity == Severity::Error)
        .collect();
    let [f] = found.as_slice() else {
        panic!("one error: {found:#?}");
    };
    assert_eq!(
        (f.code, f.module.as_str(), f.pointer.as_str()),
        (code::PATCH_TARGET, "extra", "/view_patches/0/view")
    );
    assert!(f.message.contains("switched off"), "{}", f.message);
}

#[test]
fn an_added_element_without_an_id_is_named_once_at_the_top_of_its_content() {
    let bare = json!({"tag": "div", "line": 3, "children": [
        {"tag": "b", "line": 3}, {"tag": "i", "line": 3, "children": [{"tag": "u", "line": 3}]}]});
    let found = run(vec![patcher(
        "extra",
        &["sales"],
        &[],
        &json!([add("quoted_on", "below", &[bare])]),
    )]);
    let keys: Vec<_> = found
        .iter()
        .map(|f| (f.code, f.severity, f.pointer.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![(
            code::VIEW_FRAGILE,
            Severity::Warning,
            "/view_patches/0/ops/0/content/0"
        )]
    );
    // Under an element with an id, nothing is named.
    let held = chain("box", 1, &[json!({"tag": "b", "line": 3})]);
    assert_eq!(
        run(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([add("quoted_on", "below", &[held])]),
        )]),
        Vec::<Finding>::new()
    );
}

// ── a long v-if chain, judged in one pass over each parent's children ──

#[test]
fn a_long_v_else_if_chain_keeps_its_findings() {
    const LINKS: usize = 4_000;
    let link = |i: usize, name: &str| {
        let mut d = json!({"name": name, "line": 3});
        if name != "else" {
            d["expression"] = json!("a");
        }
        json!({"tag": "p", "line": 3, "attributes": {"id": format!("c{i}")}, "directives": [d]})
    };
    let mut template: Vec<Json> = (0..LINKS)
        .map(|i| link(i, if i == 0 { "if" } else { "else-if" }))
        .collect();
    template.push(link(LINKS, "else"));
    let mut m = base();
    m[SALES]["views"][0]["template"] = json!(template);
    let div = |id: &str| json!({"tag": "div", "line": 3, "attributes": {"id": id}});
    let found = |patches: Vec<Json>| -> Vec<(&'static str, String, String)> {
        let mut all = m.clone();
        all.extend(patches);
        check(&all.into_iter().map(manifest).collect::<Vec<_>>())
            .into_iter()
            .map(|f| (f.code, f.module, f.pointer))
            .collect()
    };
    // Untouched, every link follows the one before it.
    assert_eq!(found(vec![]), vec![]);
    // A removed link leaves a stand-in, which breaks nothing; nor does an add after the v-else.
    let last = format!("c{LINKS}");
    assert_eq!(
        found(vec![patcher(
            "extra",
            &["sales"],
            &[],
            &json!([remove("c2000"), add(&last, "below", &[div("tail")])]),
        )]),
        vec![]
    );
    // An element added inside the chain breaks only the link after it, each blamed on its add.
    assert_eq!(
        found(vec![
            patcher(
                "aone",
                &["sales"],
                &[],
                &json!([add("c1000", "below", &[div("x")])])
            ),
            patcher(
                "btwo",
                &["sales"],
                &[],
                &json!([remove("c3000"), add("c3998", "below", &[div("y")])]),
            ),
        ]),
        vec![
            key(code::MERGED_VIEW, "aone", "/view_patches/0/ops/0"),
            key(code::MERGED_VIEW, "btwo", "/view_patches/0/ops/1"),
        ]
    );
}

#[test]
fn the_patched_view_name_at_its_bound() {
    let long = "a".repeat(MAX_VIEW_ATTR_BYTES + 1);
    let at_bound = "a".repeat(MAX_VIEW_ATTR_BYTES);
    // The patched view's name: past the bound refused for its length, at it looked up (no such view).
    let named = |name: &str| {
        let mut m = patcher("extra", &["sales"], &[], &json!([remove("customer")]));
        m["view_patches"][0]["view"] = json!(name);
        run(vec![m])
    };
    let found = named(&long);
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(
        (f.code, f.pointer.as_str()),
        (code::VIEW_PATCH, "/view_patches/0/view")
    );
    assert!(f.message.contains("bytes"), "{}", f.message);
    let found = named(&at_bound);
    let [f] = found.as_slice() else {
        panic!("one finding: {found:#?}");
    };
    assert_eq!(
        (f.code, f.pointer.as_str()),
        (code::PATCH_TARGET, "/view_patches/0/view")
    );
    assert!(!f.message.contains("bytes"), "{}", f.message);
}
