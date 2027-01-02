//! Views against the registry (docs/decisions.md 4.2 part 11.4 and 11.5): the view types registry's
//! framework kinds (a golden table), what each model offers with its generated views, and every
//! refusal of `zn check` with its exact code and pointer and nothing else found: `ZN-E517` (the kind
//! and its keys), `ZN-E518` (the default grouping, by the group route's own groupable rule),
//! `ZN-E519` (the view itself) and `ZN-E571`-`ZN-E573` (its options; `ZN-E574` in
//! `src/check/view_options/tests.rs`, since no option is retired).

mod common;

use common::{all_json, handle, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{Finding, check, code};
use zn_engine::compile::group::{Ungroupable, term};
use zn_engine::manifest::{MAX_GROUP_DEFAULT_TERMS, MAX_VIEW_PAGE, MAX_VIEWS, View};
use zn_engine::physical::Catalog;
use zn_engine::registry::{Offer, Registry};
use zn_engine::view_options::{OptionType, view_options};
use zn_engine::view_types::{KindState, ViewKey, ViewKind, ViewTypes};

const VIEWS: &str = include_str!("fixtures/views.json");
/// A refusal case: what it shows, the edit, and what the message says.
type Case = (&'static str, fn(&mut [Json]), &'static str);
/// An edit of the fixtures that captures values.
type Edit = Box<dyn FnOnce(&mut [Json])>;
const CONTACTS: usize = 0;
const SALES: usize = 1;
const INVOICING: usize = 2;

/// The fixtures with the views of `fixtures/views.json`.
fn with_views() -> Vec<Json> {
    let views: Json = serde_json::from_str(VIEWS).unwrap_or_else(|e| panic!("views.json: {e}"));
    let mut m = all_json();
    m[CONTACTS]["views"] = views["contacts"].clone();
    m[SALES]["views"] = views["sales"].clone();
    m
}

fn run(m: Vec<Json>) -> Vec<Finding> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
}

fn load(m: Vec<Json>) -> Registry {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    Registry::load(&manifests, &Catalog::default())
        .unwrap_or_else(|findings| panic!("the views must load: {findings:#?}"))
}

/// The one finding `m` gives, as `(code, module, pointer)`, and its message and fix.
fn only(m: Vec<Json>) -> (Finding, (&'static str, String, String)) {
    let found = run(m);
    let [f] = found.as_slice() else {
        panic!("expected exactly one finding: {found:#?}");
    };
    let key = (f.code, f.module.clone(), f.pointer.clone());
    (f.clone(), key)
}

fn key(code: &'static str, module: &str, pointer: &str) -> (&'static str, String, String) {
    (code, module.to_owned(), pointer.to_owned())
}

/// Sets `value` at `pointer` (`/views/1/page`) of manifest `index`.
fn set(m: &mut [Json], index: usize, pointer: &str, value: Json) {
    let (parent, last) = pointer
        .rsplit_once('/')
        .unwrap_or_else(|| panic!("{pointer}"));
    let target = m[index]
        .pointer_mut(parent)
        .and_then(Json::as_object_mut)
        .unwrap_or_else(|| panic!("no object at {parent}"));
    target.insert(last.to_owned(), value);
}

/// Removes the key at `pointer` of manifest `index`.
fn unset(m: &mut [Json], index: usize, pointer: &str) {
    let (parent, last) = pointer
        .rsplit_once('/')
        .unwrap_or_else(|| panic!("{pointer}"));
    let target = m[index]
        .pointer_mut(parent)
        .and_then(Json::as_object_mut)
        .unwrap_or_else(|| panic!("no object at {parent}"));
    target.remove(last);
}

/// The fixtures with views, `edit` applied.
fn edited(edit: impl FnOnce(&mut [Json])) -> Vec<Json> {
    let mut m = with_views();
    edit(&mut m);
    m
}

/// Sets `flags` on the field `name` of `contacts:contact`.
fn flag(m: &mut [Json], name: &str, flags: &Json) {
    let fields = m[CONTACTS]
        .pointer_mut("/models/1/fields")
        .and_then(Json::as_array_mut)
        .unwrap_or_else(|| panic!("the contacts fixture has its fields"));
    let field = fields
        .iter_mut()
        .find(|f| f["name"] == name)
        .and_then(Json::as_object_mut)
        .unwrap_or_else(|| panic!("no field {name}"));
    for (k, v) in flags.as_object().into_iter().flatten() {
        field.insert(k.clone(), v.clone());
    }
}

fn offers(list: &[Offer]) -> Vec<(&str, &str, bool)> {
    list.iter()
        .map(|o| (o.id.as_str(), o.kind.as_str(), o.generated))
        .collect()
}

#[test]
fn the_fixture_views_load_with_no_finding() {
    assert_eq!(run(with_views()), Vec::<Finding>::new());
    let reg = load(with_views());
    assert_eq!(reg.views().len(), 7);
    let board = reg
        .view("contacts:contact_board")
        .unwrap_or_else(|| panic!("the board is stored"));
    assert_eq!(board.model, handle(&reg, "contacts:contact"));
    assert_eq!(board.name(), "contact_board");
    assert_eq!(board.origin.pointer, "/views/0");
    assert!(reg.view("contacts:contact_pivot").is_none());
    // The registry gives the sizes a view leaves unset.
    let kind = reg
        .view_types()
        .get("board")
        .unwrap_or_else(|| panic!("board is a kind"));
    assert_eq!(kind.size(&board.declared, ViewKey::Page), Some(10));
    assert_eq!(kind.size(&board.declared, ViewKey::Columns), Some(20));
    assert_eq!(kind.size(&board.declared, ViewKey::LanePage), Some(5));
    assert_eq!(kind.size(&board.declared, ViewKey::Start), None);
}

#[test]
fn the_framework_kinds_are_the_decided_ones() {
    let types = ViewTypes::framework();
    let rows: Vec<String> = types.kinds().iter().map(golden_row).collect();
    assert_eq!(
        rows,
        [
            "list v3 Records built takes=group_by,page needs= axis=false shown=All",
            "board v2 Records built takes=group_by,page,columns,lanes,lane_page needs= axis=false shown=FirstTwo",
            "calendar v2 Records built takes=group_by,start,end needs=start axis=false shown=FirstAsColours",
            "timeline v2 Records built takes=group_by,page,rows,start,end needs=start axis=false shown=First",
            "chart v2 Records built takes=group_by needs= defaults= axis=false shown=All",
            "pivot v1 Records built takes=group_by needs= defaults= axis=true shown=All",
            "map v1 Records reserved: VK9 (decisions 4.2 part 7) takes= needs= defaults= axis=false shown=None",
            "form v1 Record built takes= needs= defaults= axis=false shown=None",
            "search v1 Search built takes= needs= defaults= axis=false shown=None",
            "insights v1 Part reserved: 4.1 build step 2 takes= needs= defaults= axis=false shown=None",
            "preview v1 Part reserved: 4.1 build step 3 takes= needs= defaults= axis=false shown=None",
            "assistant v1 Part reserved: 4.1 build step 3 takes= needs= defaults= axis=false shown=None",
        ]
    );
    assert_eq!(types.rank("list"), Some(0));
    assert_eq!(types.rank("pivot"), Some(5));
    assert_eq!(types.rank("bord"), None);
    assert_eq!(
        types.built(),
        [
            "list", "board", "calendar", "timeline", "chart", "pivot", "form", "search"
        ]
    );
    let names: Vec<_> = ViewKey::ALL
        .iter()
        .map(|k| (k.name(), k.written()))
        .collect();
    assert_eq!(
        names,
        [
            ("group_by", "group-by"),
            ("page", "page"),
            ("columns", "columns"),
            ("lanes", "lanes"),
            ("lane_page", "lane-page"),
            ("rows", "rows"),
            ("start", "start"),
            ("end", "end")
        ]
    );
}

/// One kind on one line: name, version, place, state, keys, axis and terms shown. Its sizes' defaults
/// are its options', in their own golden test.
fn golden_row(k: &ViewKind) -> String {
    let keys = |has: &dyn Fn(ViewKey) -> bool| {
        let keys = ViewKey::ALL.into_iter().filter(|&key| has(key));
        keys.map(ViewKey::name).collect::<Vec<_>>().join(",")
    };
    let state = match &k.state {
        KindState::Built => "built".to_owned(),
        KindState::Reserved(step) => format!("reserved: {step}"),
    };
    format!(
        "{} v{} {:?} {state} takes={} needs={} axis={} shown={:?}",
        k.name,
        k.version,
        k.place,
        keys(&|key| k.takes(key)),
        keys(&|key| k.needs(key)),
        k.axis,
        k.shown
    )
}

#[test]
fn a_model_offers_its_views_in_kind_order_and_generated_views_fill_the_rest() {
    let reg = load(with_views());
    let of = |model: &str| {
        reg.offered(handle(&reg, model))
            .unwrap_or_else(|| panic!("{model} offers something"))
            .clone()
    };
    let contact = of("contacts:contact");
    // Kind order first, then the name, then the module: the two `contact_list` views by module.
    assert_eq!(
        offers(&contact.records),
        [
            ("contacts:contact_list", "list", false),
            ("sales:contact_list", "list", false),
            ("contacts:contact_board", "board", false),
            ("contacts:contact_calendar", "calendar", false)
        ]
    );
    assert_eq!(
        offers(&contact.record),
        [("contacts:contact_form", "form", false)]
    );
    assert_eq!(
        offers(&contact.search),
        [("contacts:contact_search", "search", true)]
    );
    let order = of("sales:order");
    assert_eq!(
        offers(&order.records),
        [
            ("sales:order_list", "list", false),
            ("sales:order_timeline", "timeline", false)
        ]
    );
    assert_eq!(offers(&order.record), [("sales:order_form", "form", true)]);
    // A model with no view gets the three generated views.
    let tag = of("contacts:tag");
    assert_eq!(offers(&tag.records), [("contacts:tag_list", "list", true)]);
    assert_eq!(offers(&tag.record), [("contacts:tag_form", "form", true)]);
    assert_eq!(
        offers(&tag.search),
        [("contacts:tag_search", "search", true)]
    );
}

#[test]
fn a_model_with_only_a_board_or_only_a_form_offers_just_that() {
    let m = edited(|m| {
        m[CONTACTS]["views"] = json!([
            {"id": "contacts:contact_board", "kind": "board", "model": "contacts:contact"},
            {"id": "contacts:tag_form", "kind": "form", "model": "contacts:tag"},
            {"id": "contacts:tag_search", "kind": "search", "model": "contacts:tag"}
        ]);
        unset(m, SALES, "/views");
    });
    let reg = load(m);
    let contact = reg
        .offered(handle(&reg, "contacts:contact"))
        .unwrap_or_else(|| panic!("offered"));
    // The board and no list to switch to; the form and search are generated.
    assert_eq!(
        offers(&contact.records),
        [("contacts:contact_board", "board", false)]
    );
    assert_eq!(
        offers(&contact.record),
        [("contacts:contact_form", "form", true)]
    );
    assert_eq!(
        offers(&contact.search),
        [("contacts:contact_search", "search", true)]
    );
    let tag = reg
        .offered(handle(&reg, "contacts:tag"))
        .unwrap_or_else(|| panic!("offered"));
    // Only a form and a search view written: the list is generated, since nothing shows the records.
    assert_eq!(offers(&tag.records), [("contacts:tag_list", "list", true)]);
    assert_eq!(offers(&tag.record), [("contacts:tag_form", "form", false)]);
    assert_eq!(
        offers(&tag.search),
        [("contacts:tag_search", "search", false)]
    );
}

// ── ZN-E519: the view itself ──

#[test]
fn more_than_max_views_is_refused_and_max_views_pass() {
    let many = |n: usize| {
        edited(|m| {
            let views: Vec<Json> = (0..n)
                .map(|i| json!({"id": format!("contacts:v{i:04}"), "kind": "list", "model": "contacts:tag"}))
                .collect();
            m[CONTACTS]["views"] = Json::Array(views);
        })
    };
    assert_eq!(run(many(MAX_VIEWS)), Vec::<Finding>::new());
    let (f, k) = only(many(MAX_VIEWS + 1));
    assert_eq!(k, key(code::VIEW, "contacts", "/views"));
    assert!(
        f.message.contains("513 views, more than 512"),
        "{}",
        f.message
    );
}

#[test]
fn a_view_id_must_be_the_modules_sorted_and_unique() {
    let cases: [Case; 5] = [
        (
            "another module",
            |m| set(m, CONTACTS, "/views/3/id", json!("sales:contact_list")),
            "is not named contacts:<name>",
        ),
        (
            "no module",
            |m| set(m, CONTACTS, "/views/3/id", json!("contact_list")),
            "is not named contacts:<name>",
        ),
        (
            "not snake_case",
            |m| set(m, CONTACTS, "/views/3/id", json!("contacts:Contact_list")),
            "is not snake_case",
        ),
        (
            "out of order",
            |m| set(m, CONTACTS, "/views/3/id", json!("contacts:contact_a")),
            "out of order or repeated",
        ),
        (
            "repeated",
            |m| set(m, CONTACTS, "/views/3/id", json!("contacts:contact_form")),
            "out of order or repeated",
        ),
    ];
    for (what, edit, says) in cases {
        let (f, k) = only(edited(edit));
        assert_eq!(k, key(code::VIEW, "contacts", "/views/3/id"), "{what}");
        assert!(f.message.contains(says), "{what}: {}", f.message);
    }
}

#[test]
fn a_view_model_must_exist_and_be_visible() {
    let (f, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/3/model", json!("contacts:person"));
    }));
    assert_eq!(k, key(code::VIEW, "contacts", "/views/3/model"));
    assert!(f.message.contains("unknown model \"contacts:person\""));
    assert!(
        f.fix
            .as_deref()
            .is_some_and(|x| x.contains("contacts:contact, contacts:tag"))
    );
    // invoicing does not depend on sales.
    let (f, k) = only(edited(|m| {
        m[INVOICING]["views"] =
            json!([{"id": "invoicing:order_list", "kind": "list", "model": "sales:order"}]);
    }));
    assert_eq!(k, key(code::VIEW, "invoicing", "/views/0/model"));
    assert!(
        f.message
            .contains("belongs to \"sales\", which is not in depends")
    );
}

#[test]
fn a_view_of_a_disabled_model_is_a_view_of_no_model() {
    let mut m = with_views();
    // Switching models/tag.ts off removes `contacts:tag`; the references to it say so (ZN-E184).
    let removed = m[CONTACTS]["models"]
        .as_array_mut()
        .map_or_else(|| panic!("models"), |models| models.remove(0));
    assert_eq!(removed["id"], "contacts:tag");
    m[CONTACTS]["module"]["disabled"] = json!(["models/tag.ts"]);
    m[CONTACTS]["views"] =
        json!([{"id": "contacts:labels", "kind": "list", "model": "contacts:tag"}]);
    let found = run(m);
    let at_views: Vec<_> = found
        .iter()
        .filter(|f| f.pointer.starts_with("/views"))
        .map(|f| (f.code, f.module.as_str(), f.pointer.as_str()))
        .collect();
    assert_eq!(
        at_views,
        [(code::VIEW, "contacts", "/views/0/model")],
        "{found:#?}"
    );
}

#[test]
fn a_blank_label_is_refused() {
    let (_, k) = only(edited(|m| set(m, CONTACTS, "/views/0/label", json!("  "))));
    assert_eq!(k, key(code::BLANK_TEXT, "contacts", "/views/0/label"));
}

#[test]
fn a_generated_views_name_is_that_models_view_of_that_kind() {
    // contact_list as a board, contact_form of another model.
    let (f, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/3/kind", json!("board"));
    }));
    assert_eq!(k, key(code::VIEW, "contacts", "/views/3"));
    assert!(f.message.contains("generated list view"), "{}", f.message);
    let (f, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/2/model", json!("contacts:tag"));
    }));
    assert_eq!(k, key(code::VIEW, "contacts", "/views/2"));
    assert!(
        f.message
            .contains("must be a form view of \"contacts:contact\""),
        "{}",
        f.message
    );
    // Another module may use the name: sales has no model `sales:contact`.
    assert_eq!(run(with_views()), Vec::<Finding>::new());
}

#[test]
fn only_a_generated_views_name_passes_63_bytes() {
    let long = format!("contacts:{}_search", "a".repeat(60));
    let (f, k) = only(edited(|m| {
        m[CONTACTS]["views"] = json!([{"id": long, "kind": "search", "model": "contacts:contact"}]);
    }));
    assert_eq!(k, key(code::VIEW, "contacts", "/views/0/id"));
    assert!(f.message.contains("has 67 bytes"), "{}", f.message);
    let edge = format!("contacts:{}", "a".repeat(63));
    assert_eq!(
        run(edited(|m| {
            m[CONTACTS]["views"] =
                json!([{"id": edge, "kind": "list", "model": "contacts:contact"}]);
        })),
        Vec::<Finding>::new()
    );
}

// ── ZN-E517: the kind and its keys ──

#[test]
fn an_unknown_kind_is_refused_and_nothing_else_is_reported() {
    let (f, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/0/kind", json!("bord"));
        // Neither the sizes nor a bad grouping are reported for an unknown kind.
        set(m, CONTACTS, "/views/0/group_by", json!(["employees"]));
        set(m, CONTACTS, "/views/0/page", json!(0));
    }));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/0/kind"));
    assert!(f.message.contains("no view kind \"bord\""));
    assert_eq!(
        f.fix.as_deref(),
        Some("use one of: list, board, calendar, timeline, chart, pivot, form, search")
    );
    // A generated view's name with a reserved kind: the kind alone, not the name rule too.
    let (_, k) = only(edited(|m| set(m, CONTACTS, "/views/3/kind", json!("map"))));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/3/kind"));
}

#[test]
fn reserved_and_module_kinds_are_refused() {
    let (f, k) = only(edited(|m| set(m, CONTACTS, "/views/0/kind", json!("map"))));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/0/kind"));
    assert!(f.message.contains("reserved: VK9"), "{}", f.message);
    let (f, _) = only(edited(|m| {
        set(m, CONTACTS, "/views/0/kind", json!("insights"));
    }));
    assert!(f.message.contains("4.1 build step 2"), "{}", f.message);
    let (f, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/0/kind", json!("contacts:cards"));
    }));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/0/kind"));
    assert!(f.message.contains("a module's kind"), "{}", f.message);
}

#[test]
fn a_key_the_kind_does_not_take_or_needs_is_refused() {
    let (f, k) = only(edited(|m| set(m, CONTACTS, "/views/3/lanes", json!(10))));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/3/lanes"));
    assert!(f.message.contains("a list view takes no lanes"));
    // The sizes it takes are its options of the type `size` that are kind keys.
    assert_eq!(
        f.fix.as_deref(),
        Some("remove lanes; a list view takes group-by, page")
    );
    let (f, k) = only(edited(|m| set(m, CONTACTS, "/views/2/lane_page", json!(3))));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/2/lane_page"));
    assert!(
        f.fix
            .as_deref()
            .is_some_and(|x| x.contains("takes nothing but label"))
    );
    let (f, k) = only(edited(|m| unset(m, CONTACTS, "/views/1/start")));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/1/kind"));
    assert!(f.message.contains("a calendar view needs start"));
}

#[test]
fn a_grouping_on_a_kind_that_takes_none_is_one_finding() {
    // A grouping the default grouping's rules would refuse too (a term twice, an unknown field):
    // the kind's refusal alone, not `ZN-E518` beside it.
    let (f, k) = only(edited(|m| {
        set(
            m,
            CONTACTS,
            "/views/2/group_by",
            json!(["kind", "kind", "nothing"]),
        );
    }));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/2/group_by"));
    assert!(
        f.message.contains("a form view takes no group-by"),
        "{}",
        f.message
    );
}

#[test]
fn sizes_run_from_1_to_max_view_page() {
    for ok in [1, MAX_VIEW_PAGE] {
        assert_eq!(
            run(edited(|m| set(m, CONTACTS, "/views/0/page", json!(ok)))),
            Vec::<Finding>::new()
        );
    }
    for bad in [0, MAX_VIEW_PAGE + 1] {
        let (_, k) = only(edited(|m| {
            set(m, CONTACTS, "/views/0/lane_page", json!(bad));
        }));
        assert_eq!(
            k,
            key(code::VIEW_KIND, "contacts", "/views/0/lane_page"),
            "{bad}"
        );
    }
}

#[test]
fn start_and_end_are_stored_visible_dates_of_one_kind() {
    let start =
        |name: &'static str| move |m: &mut [Json]| set(m, CONTACTS, "/views/1/start", json!(name));
    for (what, edit, says) in [
        (
            "unknown",
            Box::new(start("born")) as Edit,
            "has no field \"born\"",
        ),
        (
            "not a date",
            Box::new(start("name")),
            "is not a date or datetime field",
        ),
        (
            "sensitive",
            Box::new(|m: &mut [Json]| {
                flag(
                    m,
                    "birthday",
                    &json!({"pii": true, "sensitive": true, "ai": false}),
                );
                set(m, CONTACTS, "/views/1/start", json!("birthday"));
            }),
            "is secret or sensitive",
        ),
    ] {
        let (f, k) = only(edited(edit));
        assert_eq!(
            k,
            key(code::VIEW_KIND, "contacts", "/views/1/start"),
            "{what}"
        );
        assert!(f.message.contains(says), "{what}: {}", f.message);
    }
    // A date of an extension the module does not see: invoicing's view of contacts:contact.
    let (f, k) = only(edited(|m| {
        let ext = m[SALES]
            .pointer_mut("/extensions/0/fields")
            .and_then(Json::as_array_mut);
        ext.unwrap_or_else(|| panic!("sales extends contacts")).push(
            json!({"name": "first_order", "stable_id": 3, "label": "First order", "help": "Day of the first order", "type": {"kind": "date"}, "pii": false}),
        );
        m[INVOICING]["views"] = json!([{"id": "invoicing:payers", "kind": "calendar", "model": "contacts:contact", "start": "first_order"}]);
    }));
    assert_eq!(k, key(code::VIEW_KIND, "invoicing", "/views/0/start"));
    assert!(
        f.message.contains("which this module does not see"),
        "{}",
        f.message
    );
    // `end`: another field of start's kind.
    let (f, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/1/end", json!("last_contacted"));
    }));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/1/end"));
    assert!(f.message.contains("end is start's field"), "{}", f.message);
    let (f, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/1/end", json!("birthday"));
    }));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/1/end"));
    assert!(
        f.message
            .contains("is a date, start \"last_contacted\" a datetime"),
        "{}",
        f.message
    );
    let (_, k) = only(edited(|m| set(m, CONTACTS, "/views/1/end", json!("score"))));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/1/end"));
}

#[test]
fn a_computed_date_without_storage_dates_no_view() {
    let (f, k) = only(edited(|m| {
        flag(m, "score", &json!({"type": {"kind": "date"}, "pii": false}));
        set(m, CONTACTS, "/views/1/start", json!("score"));
    }));
    assert_eq!(k, key(code::VIEW_KIND, "contacts", "/views/1/start"));
    assert!(f.message.contains("is not stored"), "{}", f.message);
    assert_eq!(
        f.fix.as_deref(),
        Some("use one of: birthday, last_contacted")
    );
}

// ── ZN-E518: the default grouping ──

#[test]
fn at_most_max_group_default_terms() {
    let fields = [
        "name",
        "email",
        "is_company",
        "kind",
        "employer",
        "credit_limit",
        "birthday",
        "last_contacted",
        "notes",
    ];
    let terms = |n: usize| json!(fields[..n]);
    assert_eq!(
        run(edited(|m| set(
            m,
            CONTACTS,
            "/views/3/group_by",
            terms(MAX_GROUP_DEFAULT_TERMS)
        ))),
        Vec::<Finding>::new()
    );
    let (f, k) = only(edited(|m| {
        set(
            m,
            CONTACTS,
            "/views/3/group_by",
            terms(MAX_GROUP_DEFAULT_TERMS + 1),
        );
    }));
    assert_eq!(k, key(code::VIEW_GROUP, "contacts", "/views/3/group_by"));
    assert!(f.message.contains("9 terms, more than 8"), "{}", f.message);
}

#[test]
fn a_term_twice_is_refused() {
    let (f, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/3/group_by", json!(["kind", "kind"]));
    }));
    assert_eq!(k, key(code::VIEW_GROUP, "contacts", "/views/3/group_by/1"));
    assert!(f.message.contains("appears twice"));
}

#[test]
fn each_groupable_rule_from_both_sides() {
    for ok in ["kind", "employer", "email", "credit_limit", "birthday"] {
        assert_eq!(
            run(edited(|m| set(
                m,
                CONTACTS,
                "/views/3/group_by",
                json!([ok])
            ))),
            Vec::<Finding>::new(),
            "{ok}"
        );
    }
    let plain = |name: &'static str| -> Edit {
        Box::new(move |m: &mut [Json]| set(m, CONTACTS, "/views/3/group_by", json!([name])))
    };
    let cases: Vec<(&str, Edit, &str)> = vec![
        ("unknown", plain("stage"), "has no field \"stage\""),
        ("children", plain("employees"), "has no column"),
        ("ref_many", plain("tags"), "has no column"),
        ("computed without storage", plain("score"), "has no column"),
        ("json", plain("data"), "is a json or file field"),
        (
            "file",
            Box::new(|m: &mut [Json]| {
                flag(m, "data", &json!({"type": {"kind": "file"}}));
                set(m, CONTACTS, "/views/3/group_by", json!(["data"]));
            }),
            "is a json or file field",
        ),
        ("secret", plain("api_token"), "is secret"),
        (
            "sensitive",
            Box::new(|m: &mut [Json]| {
                flag(
                    m,
                    "birthday",
                    &json!({"pii": true, "sensitive": true, "ai": false}),
                );
                set(m, CONTACTS, "/views/3/group_by", json!(["birthday"]));
            }),
            "is sensitive",
        ),
    ];
    for (what, edit, says) in cases {
        let (f, k) = only(edited(edit));
        assert_eq!(
            k,
            key(code::VIEW_GROUP, "contacts", "/views/3/group_by/0"),
            "{what}"
        );
        assert!(f.message.contains(says), "{what}: {}", f.message);
        assert!(
            f.fix.as_deref().is_some_and(|x| x.contains("kind")),
            "{what}"
        );
    }
    // An extension's field from a module outside depends: invoicing does not see sales.
    let (f, k) = only(edited(|m| {
        m[INVOICING]["views"] = json!([{"id": "invoicing:payers", "kind": "list", "model": "contacts:contact", "group_by": ["sale_warning"]}]);
    }));
    assert_eq!(k, key(code::VIEW_GROUP, "invoicing", "/views/0/group_by/0"));
    assert!(
        f.message.contains("which this module does not see"),
        "{}",
        f.message
    );
}

#[test]
fn a_bucket_or_an_axis_is_refused_as_not_yet() {
    let (f, k) = only(edited(|m| {
        set(
            m,
            CONTACTS,
            "/views/3/group_by",
            json!([{"field": "birthday", "bucket": "month"}]),
        );
    }));
    assert_eq!(k, key(code::VIEW_GROUP, "contacts", "/views/3/group_by/0"));
    assert!(f.message.contains("VK2 (#601)"), "{}", f.message);
    // Before VK6 an axis is refused whatever the kind, a pivot's included.
    for kind in ["pivot", "board"] {
        let (f, k) = only(edited(|m| {
            m[CONTACTS]["views"] = json!([{"id": "contacts:contact_cube", "kind": kind, "model": "contacts:contact", "group_by": ["kind", {"field": "employer", "axis": "columns"}]}]);
        }));
        assert_eq!(
            k,
            key(code::VIEW_GROUP, "contacts", "/views/0/group_by/1"),
            "{kind}"
        );
        assert!(f.message.contains("VK6 (#605)"), "{kind}: {}", f.message);
    }
}

#[test]
fn the_shared_predicate_answers_the_route_and_the_check_alike() {
    let mut m = all_json();
    flag(
        &mut m,
        "birthday",
        &json!({"pii": true, "sensitive": true, "ai": false}),
    );
    let reg = load(m);
    let contact = reg
        .model("contacts:contact")
        .unwrap_or_else(|| panic!("contact"));
    assert!(term(contact, "kind").is_ok());
    for name in ["stage", "employees", "tags", "score", "api_token"] {
        assert!(
            matches!(term(contact, name), Err(Ungroupable::Unreadable)),
            "{name}"
        );
    }
    assert!(
        matches!(term(contact, "birthday"), Err(Ungroupable::Sensitive(f)) if f.name == "birthday")
    );
    assert!(matches!(term(contact, "data"), Err(Ungroupable::Kind(f)) if f.name == "data"));
}

#[test]
fn within_a_kind_the_name_comes_before_the_module() {
    // sales installs after contacts, yet its `a_board` comes first: the name orders a kind's views,
    // the module only breaks a tie of names.
    let m = edited(|m| {
        m[SALES]["views"] = json!([
            {"id": "sales:a_board", "kind": "board", "model": "contacts:contact"},
            {"id": "sales:contact_board", "kind": "board", "model": "contacts:contact"}
        ]);
    });
    let reg = load(m);
    let contact = reg
        .offered(handle(&reg, "contacts:contact"))
        .unwrap_or_else(|| panic!("offered"));
    assert_eq!(
        offers(&contact.records),
        [
            ("contacts:contact_list", "list", false),
            ("sales:a_board", "board", false),
            ("contacts:contact_board", "board", false),
            ("sales:contact_board", "board", false),
            ("contacts:contact_calendar", "calendar", false)
        ]
    );
}

/// A module grouping by a field it adds to another module's model: seen, so a declared path, and a
/// text field no index holds, so exactly one `ZN-E330` (a warning), never a visibility error (#602).
#[test]
fn a_grouping_by_a_modules_own_extension_field_is_one_unindexed_path() {
    let (f, k) = only(edited(|m| {
        set(m, SALES, "/views/0/group_by", json!(["sale_warning"]));
    }));
    assert_eq!(k, key(code::UNINDEXED_PATH, "sales", "/views/0/group_by/0"));
    assert_eq!(f.severity, zn_engine::check::Severity::Warning);
    assert!(
        f.message
            .starts_with("the grouping of view sales:contact_list \"sale_warning\""),
        "{}",
        f.message
    );
}

// ── ZN-E571 to ZN-E573: the options (part 12) ──

/// The options of every framework kind, one per line: type, default, whether it may differ per
/// device class and who may change it. A change here is a change of the kind's contract, so the
/// kind's `version` moves with it.
#[test]
fn the_framework_kinds_options_are_the_decided_ones() {
    let types = ViewTypes::framework();
    let mut rows = Vec::new();
    for kind in types.kinds() {
        for (name, o) in kind.options.iter() {
            let takes = match &o.value {
                OptionType::Int { min, max } => format!("{min}-{max}"),
                OptionType::Size {} => "size".to_owned(),
                OptionType::Bool {} => "bool".to_owned(),
                OptionType::Enum { values } => values.join("|"),
                OptionType::Name { max } => format!("name({max})"),
            };
            let default = serde_json::to_string(&o.default).unwrap_or_else(|e| panic!("{e}"));
            let mut row = format!("{} {name} {takes} {default} {:?}", kind.name, o.prefer);
            if o.devices {
                row.push_str(" devices");
            }
            assert_eq!(o.retired, None, "{row}");
            rows.push(row);
        }
    }
    assert_eq!(
        rows,
        [
            "list group_page size 80 None devices",
            "list groups size 20 None devices",
            "list page size 80 Session devices",
            r#"list presentation cards|table {"all":"table","phone":"cards"} Device devices"#,
            "list resize bool true None",
            r#"list sticky_columns 0-8 {"all":0,"phone":1} None devices"#,
            "board columns size 20 None devices",
            "board lane_page size 5 None devices",
            "board lanes size 10 None devices",
            r#"board page size {"all":20,"phone":10} None devices"#,
            r#"calendar mode month|week|day "month" Layout"#,
            "timeline page size 20 None devices",
            "timeline rows size 20 None devices",
            r#"timeline zoom day|week|month|quarter|year "month" Layout"#,
            r#"chart type name(32) "bar" Layout"#,
        ]
    );
    // Every kind of the file reached its registry entry.
    let table = view_options().unwrap_or_else(|e| panic!("{e}"));
    for (kind, options) in &table.kinds {
        assert_eq!(
            types.get(kind).map(|k| k.options.as_ref()),
            Some(options),
            "{kind}"
        );
    }
}

/// The size keys of the registry and the options of the type `size` are one thing: a kind takes a
/// size exactly when it declares that option, which gives it its default.
#[test]
fn a_kind_takes_a_size_exactly_when_it_declares_the_option() {
    let mut sizes = Vec::new();
    for kind in ViewTypes::framework().kinds() {
        for key in ViewKey::ALL {
            let at = format!("{} {}", kind.name, key.name());
            let declared = key.is_size() && kind.options.contains_key(key.name());
            if !declared {
                assert_eq!(kind.default_of(key), None, "{at}");
                assert!(!(key.is_size() && kind.takes(key)), "{at}");
                continue;
            }
            assert!(kind.takes(key), "{at}");
            assert_eq!(kind.options[key.name()].value, OptionType::Size {}, "{at}");
            let size = kind.default_of(key).unwrap_or_else(|| panic!("{at}"));
            sizes.push(format!("{at} {size}"));
        }
    }
    assert_eq!(
        sizes,
        [
            "list page 80",
            "board page 20",
            "board columns 20",
            "board lanes 10",
            "board lane_page 5",
            "timeline page 20",
            "timeline rows 20",
        ]
    );
}

/// An option of another type under a size's name is no size: the kind takes no such key.
#[test]
fn an_option_of_another_type_gives_the_kind_no_size() {
    let mut kind = framework_kind("list");
    let options = kind.options.to_mut();
    let page = options.get_mut("page").unwrap_or_else(|| panic!("page"));
    page.value = OptionType::Int { min: 1, max: 100 };
    assert!(!kind.takes(ViewKey::Page));
    assert_eq!(kind.default_of(ViewKey::Page), None);
    let view = view_of(json!({"page": 30}), Some(40));
    assert_eq!(kind.size(&view, ViewKey::Page), None);
}

#[test]
fn a_size_is_the_top_level_one_then_the_options_general_one_then_the_kinds() {
    let board = framework_kind("board");
    let page = |options: Json, top: Option<u32>| board.size(&view_of(options, top), ViewKey::Page);
    assert_eq!(page(json!({}), None), Some(20));
    assert_eq!(page(json!({"page": 30}), None), Some(30));
    assert_eq!(
        page(json!({"page": {"all": 30, "phone": 5}}), None),
        Some(30)
    );
    // A value for a phone alone says nothing of the others: the kind's own.
    assert_eq!(page(json!({"page": {"phone": 5}}), None), Some(20));
    // Both is `ZN-E572`; read anyway, the top level stands.
    assert_eq!(page(json!({"page": 30}), Some(40)), Some(40));
    // Another option of the view is not this size.
    assert_eq!(page(json!({"columns": 30}), None), Some(20));
    // No size, and a size the kind does not take, whatever the view holds.
    let list = framework_kind("list");
    let view = view_of(json!({"lanes": 7}), None);
    assert_eq!(board.size(&view, ViewKey::Start), None);
    assert_eq!(list.size(&view, ViewKey::Lanes), None);
    let mut top = view_of(json!({}), None);
    top.lanes = Some(7);
    assert_eq!(list.size(&top, ViewKey::Lanes), None);
}

#[test]
fn a_list_sets_its_page_at_its_top_level_or_in_its_options() {
    for at in ["/views/3/page", "/views/3/options"] {
        let value = if at.ends_with("page") {
            json!(40)
        } else {
            json!({"page": {"all": 40, "phone": 15}})
        };
        let m = edited(|m| set(m, CONTACTS, at, value));
        assert_eq!(run(m.clone()), Vec::<Finding>::new(), "{at}");
        let reg = load(m);
        let list = reg
            .view("contacts:contact_list")
            .unwrap_or_else(|| panic!("the list is stored"));
        let kind = reg
            .view_types()
            .get("list")
            .unwrap_or_else(|| panic!("list is a kind"));
        assert_eq!(kind.size(&list.declared, ViewKey::Page), Some(40), "{at}");
    }
}

fn framework_kind(name: &str) -> ViewKind {
    ViewTypes::framework()
        .get(name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} is a kind"))
}

/// A view with `options`, left out when empty, and `page` at its top level.
fn view_of(options: Json, page: Option<u32>) -> View {
    let mut written = json!({"id": "sales:order_any", "kind": "board", "model": "sales:order"});
    if options.as_object().is_some_and(|o| !o.is_empty()) {
        written["options"] = options;
    }
    if let Some(page) = page {
        written["page"] = json!(page);
    }
    serde_json::from_value(written).unwrap_or_else(|e| panic!("{e}"))
}

/// The fixtures with `options` on the view at `pointer` of the contacts module.
fn with_options(view: usize, options: Json) -> Vec<Json> {
    edited(|m| set(m, CONTACTS, &format!("/views/{view}/options"), options))
}

/// The views of `fixtures/views.json` by kind, in the contacts module.
const BOARD: usize = 0;
const CALENDAR: usize = 1;
const FORM: usize = 2;
const LIST: usize = 3;

#[test]
fn every_option_at_its_bounds_is_accepted_and_loads() {
    for (view, options) in [
        (
            LIST,
            json!({"page": 1, "groups": MAX_VIEW_PAGE, "group_page": 1, "resize": false,
                "sticky_columns": {"all": 0, "phone": 8}, "presentation": "cards"}),
        ),
        (
            LIST,
            json!({"page": MAX_VIEW_PAGE, "sticky_columns": 8,
                "presentation": {"phone": "table", "tablet": "cards", "desktop": "table"}}),
        ),
        // The board sets `page` and `lanes` at its top level; the other sizes may be options.
        (BOARD, json!({"columns": 1, "lane_page": MAX_VIEW_PAGE})),
        (
            BOARD,
            json!({"columns": {"all": MAX_VIEW_PAGE, "phone": 1}, "lane_page": {"tablet": 2}}),
        ),
        (CALENDAR, json!({"mode": "week"})),
    ] {
        let m = with_options(view, options.clone());
        assert_eq!(run(m.clone()), Vec::<Finding>::new(), "{options}");
        load(m);
    }
    let chart = |name: &str| {
        edited(|m| {
            m[CONTACTS]["views"] = json!([{"id": "contacts:contact_chart", "kind": "chart",
                "model": "contacts:contact", "options": {"type": name}}]);
        })
    };
    assert_eq!(run(chart(&"a".repeat(32))), Vec::<Finding>::new());
    for bad in ["a".repeat(33), "Bar".to_owned(), String::new()] {
        let (f, k) = only(chart(&bad));
        assert_eq!(
            k,
            key(code::VIEW_OPTION_VALUE, "contacts", "/views/0/options/type")
        );
        assert!(f.message.contains("a name of at most 32"), "{}", f.message);
    }
}

#[test]
fn an_option_the_kind_does_not_declare_is_refused() {
    let (f, k) = only(with_options(LIST, json!({"lanes": 5})));
    assert_eq!(
        k,
        key(code::VIEW_OPTION, "contacts", "/views/3/options/lanes")
    );
    assert_eq!(f.message, "a list view has no option \"lanes\"");
    assert_eq!(
        f.fix.as_deref(),
        Some(
            "remove it, or use one of: group-page, groups, page, presentation, resize, sticky-columns"
        )
    );
    // A kind with no options, and a name that needs escaping in a pointer.
    let (f, k) = only(with_options(FORM, json!({"a/b~c": 5})));
    assert_eq!(
        k,
        key(code::VIEW_OPTION, "contacts", "/views/2/options/a~1b~0c")
    );
    assert_eq!(
        f.fix.as_deref(),
        Some("remove it; a form view has no options")
    );
    // A root key is no option, on the kind that takes it included.
    let (_, k) = only(with_options(CALENDAR, json!({"start": "birthday"})));
    assert_eq!(
        k,
        key(code::VIEW_OPTION, "contacts", "/views/1/options/start")
    );
}

#[test]
fn a_value_the_option_does_not_take_is_refused_where_it_is() {
    let size = "a whole number from 1 to 10000";
    let sticky = "a whole number from 0 to 8";
    let cases = [
        (LIST, json!({"page": 0}), "page", "page is 0, not", size),
        (
            LIST,
            json!({"group_page": MAX_VIEW_PAGE + 1}),
            "group_page",
            "group-page is 10001, not",
            size,
        ),
        (
            LIST,
            json!({"page": "80"}),
            "page",
            "page is \"80\", not",
            size,
        ),
        (
            LIST,
            json!({"resize": 1}),
            "resize",
            "resize is 1, not",
            "true or false",
        ),
        (
            LIST,
            json!({"presentation": "grid"}),
            "presentation",
            "presentation is \"grid\", not",
            "one of cards, table",
        ),
        (
            LIST,
            json!({"sticky_columns": -1}),
            "sticky_columns",
            "sticky-columns is -1, not",
            sticky,
        ),
        (
            LIST,
            json!({"sticky_columns": {"phone": 9}}),
            "sticky_columns/phone",
            "sticky-columns for phone is 9, not",
            sticky,
        ),
        (
            LIST,
            json!({"sticky_columns": {"all": 9, "phone": 2}}),
            "sticky_columns/all",
            "sticky-columns for all is 9, not",
            sticky,
        ),
        (
            BOARD,
            json!({"columns": {"all": 20, "phone": 0}}),
            "columns/phone",
            "columns for phone is 0, not",
            size,
        ),
        (
            CALENDAR,
            json!({"mode": "year"}),
            "mode",
            "mode is \"year\", not",
            "one of month, week, day",
        ),
    ];
    for (view, options, at, says, takes) in cases {
        let (f, k) = only(with_options(view, options));
        assert_eq!(
            k,
            key(
                code::VIEW_OPTION_VALUE,
                "contacts",
                &format!("/views/{view}/options/{at}")
            )
        );
        assert_eq!(f.message, format!("{says} {takes}"));
        assert!(f.fix.as_deref().is_some_and(|x| x.ends_with(takes)));
        assert!(f.is_error());
    }
    let (f, k) = only(with_options(
        LIST,
        json!({"sticky_columns": {"all": 1, "watch": 99}}),
    ));
    assert_eq!(
        k,
        key(
            code::VIEW_OPTION_VALUE,
            "contacts",
            "/views/3/options/sticky_columns/watch"
        )
    );
    assert!(f.message.contains("no device class"), "{}", f.message);
    assert_eq!(f.fix.as_deref(), Some("use one of: phone, tablet, desktop"));
}

#[test]
fn a_size_is_set_at_the_top_level_or_in_the_options_never_both() {
    for page in [json!(10), json!({"phone": 10})] {
        let (f, k) = only(with_options(BOARD, json!({"page": page})));
        assert_eq!(
            k,
            key(code::VIEW_OPTION_VALUE, "contacts", "/views/0/options/page")
        );
        assert!(f.message.contains("page is set twice"), "{}", f.message);
    }
    let (_, k) = only(edited(|m| {
        set(m, CONTACTS, "/views/3/page", json!(10));
        set(m, CONTACTS, "/views/3/options", json!({"page": 10}));
    }));
    assert_eq!(
        k,
        key(code::VIEW_OPTION_VALUE, "contacts", "/views/3/options/page")
    );
    // A list takes no lanes: each place's own refusal, not "set twice" beside them.
    let found = run(edited(|m| {
        set(m, CONTACTS, "/views/3/lanes", json!(10));
        set(m, CONTACTS, "/views/3/options", json!({"lanes": 10}));
    }));
    let at: Vec<_> = found.iter().map(|f| (f.code, f.pointer.as_str())).collect();
    assert_eq!(
        at,
        [
            (code::VIEW_KIND, "/views/3/lanes"),
            (code::VIEW_OPTION, "/views/3/options/lanes")
        ]
    );
}

#[test]
fn a_value_per_device_on_an_option_that_takes_one_value_is_refused_once() {
    for (view, name, value) in [
        (LIST, "resize", json!({"all": true, "phone": false})),
        (CALENDAR, "mode", json!({"phone": "day"})),
        // Its values are not judged beside it.
        (CALENDAR, "mode", json!({"phone": "year", "watch": 1})),
    ] {
        let mut options = json!({});
        options[name] = value;
        let (f, k) = only(with_options(view, options));
        assert_eq!(
            k,
            key(
                code::VIEW_OPTION_DEVICES,
                "contacts",
                &format!("/views/{view}/options/{name}")
            )
        );
        assert!(
            f.message.contains("one value for every device"),
            "{}",
            f.message
        );
    }
}

#[test]
fn a_view_of_an_unknown_reserved_or_module_kind_gets_no_option_finding() {
    for kind in ["bord", "map", "contacts:cards"] {
        let (_, k) = only(edited(|m| {
            set(m, CONTACTS, "/views/0/kind", json!(kind));
            set(
                m,
                CONTACTS,
                "/views/0/options",
                json!({"wide": {"watch": 0}}),
            );
        }));
        assert_eq!(
            k,
            key(code::VIEW_KIND, "contacts", "/views/0/kind"),
            "{kind}"
        );
    }
}

#[test]
fn every_wrong_option_of_a_view_is_reported_and_none_loads() {
    let m = with_options(
        LIST,
        json!({"lanes": 1, "page": {"phone": 0}, "presentation": "grid", "resize": {"phone": true}, "sticky_columns": {"tv": 1, "phone": 9}}),
    );
    let found: Vec<_> = run(m.clone())
        .into_iter()
        .map(|f| (f.code, f.pointer))
        .collect();
    let at = |name: &str| format!("/views/3/options/{name}");
    assert_eq!(
        found,
        [
            (code::VIEW_OPTION, at("lanes")),
            (code::VIEW_OPTION_VALUE, at("page/phone")),
            (code::VIEW_OPTION_VALUE, at("presentation")),
            (code::VIEW_OPTION_DEVICES, at("resize")),
            (code::VIEW_OPTION_VALUE, at("sticky_columns/phone")),
            (code::VIEW_OPTION_VALUE, at("sticky_columns/tv")),
        ]
    );
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    assert!(Registry::load(&manifests, &Catalog::default()).is_err());
}
