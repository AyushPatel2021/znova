//! What the authoring contract adds to the manifest (docs/decisions.md section 4, "Module authoring"):
//! each mistake in a formula compute (`ZN-E230`), a `follow` (`ZN-E231`), an extension's `disable`
//! (`ZN-E232`) and an action `when` (`ZN-E233`) gives its finding at exactly its pointer; a clean
//! formula, `follow` and `disable` load, `follow` compiles to the parent's rules, and `disable` takes the
//! logic check off its target.

mod common;

use common::{all_json, handle, manifest, scoped};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::compile::MAX_FOLLOW;
use zn_engine::physical::Catalog;
use zn_engine::registry::{Operation, Registry};

const SALES: usize = 1;
const SALES_INVOICING: usize = 3;
const ORDER: usize = 1;
const LINE: usize = 2;
/// `sales:order_line.subtotal`, a money field.
const SUBTOTAL: &str = "/models/2/fields/4";

fn findings(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

/// The pointers of the findings with `code`.
fn at(m: Vec<Json>, wanted: &str) -> Vec<String> {
    findings(m)
        .into_iter()
        .filter(|(c, _, _)| *c == wanted)
        .map(|(_, _, pointer)| pointer)
        .collect()
}

fn load(m: Vec<Json>) -> Registry {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|f| panic!("{f:#?}"))
}

// ── Formulas (ZN-E230) ──

fn q() -> Json {
    json!({"field": "quantity"})
}

/// The fixtures with `formula` as the compute of the line's `subtotal`, `depends` derived from it.
fn subtotal(formula: &Json, depends: &[&str]) -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["models"][LINE]["fields"][4]["compute"] =
        json!({"function": "computeTotal", "depends": depends, "formula": formula});
    m
}

#[test]
fn a_clean_formula_loads() {
    let formula = json!({"op": "mul", "args": [q(), {"value": "2.5"}], "scale": 0});
    assert_eq!(findings(subtotal(&formula, &["quantity"])), vec![]);
    let reg = load(subtotal(&formula, &["quantity"]));
    let line = reg.get(handle(&reg, "sales:order_line"));
    let compute = line
        .and_then(|l| l.field("subtotal"))
        .and_then(|f| f.compute.as_ref());
    assert!(compute.and_then(|c| c.formula.as_ref()).is_some());
}

#[test]
fn each_formula_mistake_has_its_pointer() {
    let f = format!("{SUBTOTAL}/compute/formula");
    let mut deep = q();
    for _ in 0..70 {
        deep = json!({"op": "round", "args": [deep], "scale": 2});
    }
    let cases: Vec<(String, Json, Vec<&str>)> = vec![
        (
            format!("{f}/args/1/field"),
            json!({"op": "mul", "args": [q(), {"field": "product"}]}),
            vec!["quantity", "product"],
        ),
        (
            format!("{f}/args/1/field"),
            json!({"op": "add", "args": [q(), {"field": "nope"}]}),
            vec!["quantity", "nope"],
        ),
        (
            format!("{f}/path"),
            json!({"op": "sum", "path": "product", "of": {"value": "1"}}),
            vec![],
        ),
        (
            format!("{f}/args"),
            json!({"op": "add", "args": [q()]}),
            vec!["quantity"],
        ),
        (
            f.clone(),
            json!({"op": "round", "args": [q()]}),
            vec!["quantity"],
        ),
        (
            format!("{f}/scale"),
            json!({"op": "add", "args": [q(), q()], "scale": 2}),
            vec!["quantity"],
        ),
        (
            format!("{f}/args/1/value"),
            json!({"op": "add", "args": [q(), {"value": "1e3"}]}),
            vec!["quantity"],
        ),
        (
            format!("{f}/args/1"),
            json!({"op": "div", "args": [q(), {"value": "-0.00"}], "scale": 2}),
            vec!["quantity"],
        ),
        (
            format!("{SUBTOTAL}/compute/depends"),
            json!({"op": "add", "args": [q(), q()]}),
            vec!["product"],
        ),
    ];
    for (pointer, formula, depends) in cases {
        assert_eq!(
            at(subtotal(&formula, &depends), code::FORMULA),
            vec![pointer.clone()],
            "{formula}"
        );
    }
    let found = at(subtotal(&deep, &["quantity"]), code::FORMULA);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found
            .iter()
            .all(|p| p.starts_with(&f) && p.ends_with("/args/0")),
        "{found:?}"
    );
}

#[test]
fn a_formula_gives_a_decimal_and_sums_over_relations() {
    // On a string field: refused at the formula itself.
    let mut m = all_json();
    m[SALES]["models"][LINE]["fields"][1]["compute"] =
        json!({"function": "computeTotal", "depends": ["quantity"], "formula": q()});
    assert_eq!(
        at(m, code::FORMULA),
        vec!["/models/2/fields/1/compute/formula".to_owned()]
    );
    // The order total as a sum over its lines.
    let mut m = all_json();
    m[SALES]["models"][ORDER]["fields"][5]["compute"] = json!({"function": "computeTotal", "depends": ["lines.subtotal", "lines.currency", "currency", "currency.decimals"], "store": true,
        "formula": {"op": "round", "args": [{"op": "sum", "path": "lines", "of": {"field": "subtotal"}}], "scale": "currency"}});
    assert_eq!(findings(m), vec![]);
}

// ── follow (ZN-E231) ──

fn following(model: usize, field: &str) -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["models"][model]["follow"] = json!(field);
    m
}

#[test]
fn follow_names_a_ref_field_of_the_model() {
    let follow = "/models/2/follow".to_owned();
    assert_eq!(
        at(following(LINE, "order"), code::FOLLOW),
        Vec::<String>::new()
    );
    assert_eq!(
        at(following(LINE, "product"), code::FOLLOW),
        vec![follow.clone()]
    );
    assert_eq!(
        at(following(LINE, "nope"), code::FOLLOW),
        vec![follow.clone()]
    );
    // A ref another module added is not the model's own.
    let mut m = all_json();
    m[SALES_INVOICING]["extensions"][1]["fields"][0]["name"] = json!("parent");
    m[2]["models"][0]["follow"] = json!("parent");
    assert_eq!(at(m, code::FOLLOW), vec!["/models/0/follow".to_owned()]);
}

#[test]
fn follow_never_goes_round() {
    let mut m = following(ORDER, "currency");
    if let Some(fields) = m[SALES]["models"][0]["fields"].as_array_mut() {
        fields.push(json!({"name": "order", "stable_id": 3, "label": "Order", "help": "An order in this currency",
                           "type": {"kind": "ref", "target": "sales:order", "on_delete": "set_null"}}));
    }
    m[SALES]["models"][0]["follow"] = json!("order");
    assert_eq!(
        at(m, code::FOLLOW),
        vec!["/models/0/follow".to_owned(), "/models/1/follow".to_owned()]
    );
}

/// A chain of `n` models `sales:chain_0` -> `sales:chain_1` -> ..., each following the next.
fn chain(n: usize) -> Vec<Json> {
    let mut m = all_json();
    let mut added = Vec::new();
    for i in 0..n {
        let mut fields = vec![
            json!({"name": "name", "stable_id": 1, "label": "Name", "help": "The name", "type": {"kind": "string"}, "pii": false}),
        ];
        let mut model = json!({"id": format!("sales:chain_{i}"), "stable_id": 100 + i, "label": "Chain", "help": "A link", "display": "name"});
        if i + 1 < n {
            fields.push(json!({"name": "next", "stable_id": 2, "label": "Next", "help": "The next link",
                               "type": {"kind": "ref", "target": format!("sales:chain_{}", i + 1), "on_delete": "cascade"}, "required": true}));
            model["follow"] = json!("next");
        }
        model["fields"] = Json::Array(fields);
        added.push(model);
    }
    if let Some(models) = m[SALES]["models"].as_array_mut() {
        models.extend(added);
    }
    m
}

#[test]
fn follow_chains_at_most_the_depth_access_follows() {
    // MAX_FOLLOW hops (MAX_FOLLOW + 1 models) load; one more is refused at the head only.
    assert_eq!(
        at(chain(MAX_FOLLOW + 1), code::FOLLOW),
        Vec::<String>::new()
    );
    assert_eq!(
        at(chain(MAX_FOLLOW + 2), code::FOLLOW),
        vec!["/models/3/follow".to_owned()]
    );
}

#[test]
fn follow_needs_the_parent_row_to_pass_the_parent_rules() {
    let reg = load(following(LINE, "order"));
    let line = "sales:order_line";
    let parent = |inner: &str| format!("EXISTS(sales_order t1 ON t1.id = t0.order WHERE {inner})");
    let own = "EXISTS(contacts_contact t2 ON t2.id = t1.customer WHERE t2.owner = 7)";
    let rows = |roles: &[&str], op| {
        scoped(&reg, roles, line, op, None).unwrap_or_else(|e| panic!("{e:?}"))
    };
    // Reading a line needs reading its order; changing one needs updating it.
    assert_eq!(rows(&["sales:user"], Operation::Read), parent(own));
    assert_eq!(rows(&["sales:user"], Operation::Update), parent(own));
    assert_eq!(rows(&["sales:user"], Operation::Delete), parent(own));
    assert_eq!(rows(&["sales:user"], Operation::Create), parent(own));
    // A role with no rules on the order: the parent only has to exist.
    assert_eq!(
        rows(&["sales:manager", "sales:user"], Operation::Read),
        parent("TRUE")
    );
    // No right on the line itself: denied before any parent is looked at.
    assert_eq!(rows(&["invoicing:user"], Operation::Read), "DENY");
}

// ── disable (ZN-E232) ──

fn disabling(names: &[&str]) -> Vec<Json> {
    let mut m = all_json();
    m[SALES_INVOICING]["extensions"][0]["disable"] = json!(names);
    m
}

#[test]
fn disable_switches_a_logic_check_off() {
    let constraints = |reg: &Registry| -> Vec<String> {
        let order = reg
            .get(handle(reg, "sales:order"))
            .unwrap_or_else(|| panic!("no sales:order"));
        order
            .constraints
            .iter()
            .map(|c| c.name().to_owned())
            .collect()
    };
    assert_eq!(
        constraints(&load(all_json())),
        vec!["number_unique", "within_credit"]
    );
    assert_eq!(findings(disabling(&["within_credit"])), vec![]);
    assert_eq!(
        constraints(&load(disabling(&["within_credit"]))),
        vec!["number_unique"]
    );
}

#[test]
fn disable_names_logic_checks_of_its_target_in_order() {
    let base = "/extensions/0/disable";
    assert_eq!(
        at(disabling(&["within_credit", "a"]), code::DISABLE).first(),
        Some(&base.to_owned())
    );
    assert_eq!(
        at(
            disabling(&["within_credit", "within_credit"]),
            code::DISABLE
        )
        .first(),
        Some(&base.to_owned())
    );
    assert_eq!(
        at(disabling(&["nope"]), code::DISABLE),
        vec![format!("{base}/0")]
    );
    // A database constraint changes only through its owner's release.
    assert_eq!(
        at(disabling(&["number_unique"]), code::DISABLE),
        vec![format!("{base}/0")]
    );
}

// ── action when (ZN-E233) ──

#[test]
fn an_action_on_no_records_has_no_when() {
    let mut m = all_json();
    m[SALES]["models"][ORDER]["actions"][0]["when"] = json!(["state", "=", "draft"]);
    assert_eq!(findings(m.clone()), vec![]);
    m[SALES]["models"][ORDER]["actions"][0]["records"] = json!("none");
    assert_eq!(
        at(m, code::ACTION_WHEN),
        vec!["/models/1/actions/0/when".to_owned()]
    );
}

#[test]
fn an_action_when_is_type_checked_like_every_filter() {
    let mut m = all_json();
    m[SALES]["models"][ORDER]["actions"][0]["when"] = json!(["nope", "=", "draft"]);
    let found = findings(m);
    assert!(
        found.iter().any(|(c, module, p)| *c == code::UNKNOWN_FIELD
            && module == "sales"
            && p.starts_with("/models/1/actions/0/when")),
        "{found:?}"
    );
}

// ── action writes (ZN-E234, ZN-E235) ──

fn confirm_writes(writes: &Json) -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["models"][ORDER]["actions"][0]["writes"] = writes.clone();
    m
}

#[test]
fn writes_name_fields_the_action_may_set() {
    let at0 = |w: &Json| at(confirm_writes(w), code::ACTION_WRITES);
    let base = "/models/1/actions/0/writes";
    assert_eq!(at0(&json!(["ordered_on", "state"])), Vec::<String>::new());
    assert_eq!(at0(&json!(["state", "ordered_on"])), vec![base.to_owned()]);
    assert_eq!(at0(&json!(["state", "state"])), vec![base.to_owned()]);
    for bad in ["zz_nope", "total"] {
        assert_eq!(
            at0(&json!(["state", bad])),
            vec![format!("{base}/1")],
            "{bad}"
        );
    }
    // A field another module adds to the order is not one sales sees.
    assert_eq!(
        at0(&json!(["invoices", "state"])),
        vec![format!("{base}/0")]
    );
}

#[test]
fn an_action_on_records_without_writes_is_told_to_declare_them() {
    let mut m = all_json();
    m[SALES]["models"][ORDER]["actions"][0]
        .as_object_mut()
        .map(|a| a.remove("writes"));
    let found: Vec<_> = check(&m.into_iter().map(manifest).collect::<Vec<_>>())
        .into_iter()
        .filter(|f| f.code == code::WRITES_SUGGESTED)
        .map(|f| (f.severity, f.pointer))
        .collect();
    assert_eq!(
        found,
        vec![(
            zn_engine::check::Severity::Warning,
            "/models/1/actions/0".to_owned()
        )]
    );
    // An action on no records creates what it writes: nothing to suggest.
    let mut m = all_json();
    m[SALES]["models"][ORDER]["actions"][0]["records"] = json!("none");
    m[SALES]["models"][ORDER]["actions"][0]
        .as_object_mut()
        .map(|a| a.remove("writes"));
    assert_eq!(at(m, code::WRITES_SUGGESTED), Vec::<String>::new());
}

// ── follow: whose rules, and for which operation ──

#[test]
fn follow_gives_no_line_to_a_role_without_a_right_on_the_order() {
    let with_clerk = |mut m: Vec<Json>| {
        m[SALES]["roles"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no roles"))
            .push(json!({"id": "sales:clerk", "label": "Clerk", "help": "Keys in order lines", "implies": []}));
        m[SALES]["access"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("no access"))
            .push(json!({"model": "sales:order_line", "role": "sales:clerk", "read": true, "update": true}));
        load(m)
    };
    let followed = with_clerk(following(LINE, "order"));
    let plain = with_clerk(all_json());
    for op in [Operation::Read, Operation::Update] {
        let rows = |reg: &Registry| scoped(reg, &["sales:clerk"], "sales:order_line", op, None);
        assert_eq!(rows(&followed), Ok("FALSE".to_owned()), "{op:?}");
        // Without follow the same role has every line: the order's rights are what close it.
        assert_eq!(rows(&plain), Ok("TRUE".to_owned()), "{op:?}");
    }
}

#[test]
fn follow_takes_the_orders_read_rules_to_read_and_its_update_rules_to_change() {
    let mut m = following(LINE, "order");
    // Salespeople read their customers' orders but change only drafts.
    m[SALES]["rules"][0]["ops"] = json!({"read": true});
    m[SALES]["rules"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no rules"))
        .push(
            json!({"name": "drafts_only", "model": "sales:order", "roles": ["sales:user"],
                     "filter": ["state", "=", "draft"], "ops": {"update": true}}),
        );
    let reg = load(m);
    let rows = |op| {
        scoped(&reg, &["sales:user"], "sales:order_line", op, None)
            .unwrap_or_else(|e| panic!("{e:?}"))
    };
    let parent = |inner: &str| format!("EXISTS(sales_order t1 ON t1.id = t0.order WHERE {inner})");
    assert_eq!(
        rows(Operation::Read),
        parent("EXISTS(contacts_contact t2 ON t2.id = t1.customer WHERE t2.owner = 7)")
    );
    for op in [Operation::Update, Operation::Create, Operation::Delete] {
        assert_eq!(rows(op), parent("t1.state = 'draft'"), "{op:?}");
    }
}

// ── What one entry prefetches (ZN-E236) ──

#[test]
fn a_logic_path_list_is_bounded_in_length_and_depth() {
    let with_reads = |reads: Json| {
        let mut m = all_json();
        m[SALES]["models"][ORDER]["actions"][0]["reads"] = reads;
        m
    };
    let reads = "/models/1/actions/0/reads";
    // 64 paths and 4 fields per path pass.
    let many: Vec<Json> = (0..64).map(|_| json!("state")).collect();
    assert_eq!(
        at(with_reads(json!(many)), code::LOGIC_PATHS),
        Vec::<String>::new()
    );
    let one_more: Vec<Json> = (0..65).map(|_| json!("state")).collect();
    assert_eq!(
        at(with_reads(json!(one_more)), code::LOGIC_PATHS),
        vec![reads.to_owned()]
    );
    let deep = json!(["customer.employer.employer.employer.name"]);
    assert_eq!(
        at(with_reads(deep), code::LOGIC_PATHS),
        vec![format!("{reads}/0")]
    );
    let four = json!(["customer.employer.employer.name"]);
    assert_eq!(
        at(with_reads(four), code::LOGIC_PATHS),
        Vec::<String>::new()
    );
}

#[test]
fn the_arguments_of_an_action_are_bounded_in_number() {
    let params = |n: usize| -> Json {
        (0..n)
            .map(|i| json!({"name": format!("a{i}"), "label": "Note", "help": "A note", "type": {"kind": "text"}, "pii": false}))
            .collect()
    };
    let on_model = |n| {
        let mut m = all_json();
        m[SALES]["models"][ORDER]["actions"][0]["params"] = params(n);
        m
    };
    let on_extension = |n| {
        let mut m = all_json();
        let mut action = m[SALES]["models"][ORDER]["actions"][0].clone();
        action["name"] = json!("escalate");
        action["params"] = params(n);
        m[SALES_INVOICING]["extensions"][0]["actions"] = json!([action]);
        m
    };
    assert_eq!(at(on_model(64), code::ACTION_PARAMS), Vec::<String>::new());
    assert_eq!(
        at(on_model(65), code::ACTION_PARAMS),
        vec!["/models/1/actions/0/params".to_owned()]
    );
    // Every argument past the bound is still checked: a repeated name is found beside it.
    let mut repeated = on_model(65);
    repeated[SALES]["models"][ORDER]["actions"][0]["params"][64]["name"] = json!("a0");
    assert_eq!(
        at(repeated.clone(), code::ACTION_PARAMS),
        vec!["/models/1/actions/0/params".to_owned()]
    );
    assert_eq!(
        at(repeated, code::ACTION_PARAM),
        vec!["/models/1/actions/0/params/64/name".to_owned()]
    );
    assert_eq!(
        at(on_extension(64), code::ACTION_PARAMS),
        Vec::<String>::new()
    );
    assert_eq!(
        at(on_extension(65), code::ACTION_PARAMS),
        vec!["/extensions/0/actions/0/params".to_owned()]
    );
}

#[test]
fn an_empty_writes_list_is_refused_never_read_as_undeclared() {
    // Present but empty would otherwise mean "declares nothing", so the action could set any field.
    let m = confirm_writes(&json!([]));
    assert_eq!(
        at(m.clone(), code::ACTION_WRITES),
        vec!["/models/1/actions/0/writes".to_owned()]
    );
    assert_eq!(at(m.clone(), code::WRITES_SUGGESTED), Vec::<String>::new());
    // The manifest type keeps it as an empty list, not as "left out", and the registry refuses it.
    let sales = m.get(SALES).cloned().map(manifest);
    let writes = sales
        .as_ref()
        .and_then(|s| s.models.get(ORDER))
        .and_then(|o| o.actions.first())
        .map(|a| a.writes.clone());
    assert_eq!(writes, Some(Some(Vec::new())));
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    assert!(Registry::load(&manifests, &Catalog::default()).is_err());
}

// ── Formula rounding modes (ZN-E272) and the scale limit ──

#[test]
fn a_mode_only_on_a_cut_and_a_scale_up_to_255() {
    let f = format!("{SUBTOTAL}/compute/formula");
    for formula in [
        json!({"op": "mul", "args": [q(), {"value": "2.5"}], "scale": 0, "mode": "half_even"}),
        json!({"op": "div", "args": [q(), {"value": "3"}], "scale": 0, "mode": "floor"}),
    ] {
        assert_eq!(
            findings(subtotal(&formula, &["quantity"])),
            vec![],
            "{formula}"
        );
    }
    // A cut to 255 digits is a scale, with a mode or without: only the money field refuses it.
    for formula in [
        json!({"op": "round", "args": [q()], "scale": 255, "mode": "ceiling"}),
        json!({"op": "mul", "args": [q(), q()], "scale": 255}),
    ] {
        assert_eq!(
            findings(subtotal(&formula, &["quantity"])),
            vec![(code::MONEY_TARGET, "sales".to_owned(), f.clone())],
            "{formula}"
        );
    }
    // A mode without a cut; the quantity's own decimals, uncut, are refused into money beside it.
    let mode = (code::FORMULA_MODE, "sales".to_owned(), format!("{f}/mode"));
    for formula in [
        json!({"op": "add", "args": [q(), q()], "mode": "down"}),
        json!({"op": "sub", "args": [q(), q()], "mode": "up"}),
        json!({"op": "mul", "args": [q(), q()], "mode": "half_even"}),
    ] {
        assert_eq!(
            findings(subtotal(&formula, &["quantity"])),
            vec![
                (code::MONEY_TARGET, "sales".to_owned(), f.clone()),
                mode.clone()
            ],
            "{formula}"
        );
    }
    // The default mode, written out.
    let written = json!({"op": "round", "args": [q()], "scale": 0, "mode": "half_up"});
    assert_eq!(findings(subtotal(&written, &["quantity"])), vec![mode]);
    // Nested: the pointer names the node.
    let nested = json!({"op": "round", "args": [{"op": "add", "args": [q(), q()], "mode": "down"}], "scale": 2});
    assert_eq!(
        at(subtotal(&nested, &["quantity"]), code::FORMULA_MODE),
        vec![format!("{f}/args/0/mode")]
    );
    // One above the limit: its own finding (ZN-E273), nothing else.
    let over = json!({"op": "div", "args": [q(), {"value": "3"}], "scale": 256, "mode": "down"});
    assert_eq!(
        findings(subtotal(&over, &["quantity"])),
        vec![(
            code::FORMULA_SCALE_MAX,
            "sales".to_owned(),
            format!("{f}/scale")
        )]
    );
}
