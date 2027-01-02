use serde_json::{Value, json};

use super::*;

fn module(name: &str, version: &str, bridge: bool, depends: &[&str], rest: &Value) -> Manifest {
    let mut manifest = json!({
        "format": 1,
        "module": {"name": name, "version": version, "framework": "^0.1", "label": name,
                   "summary": name, "bridge": bridge, "depends": depends}
    });
    for (key, value) in rest.as_object().into_iter().flatten() {
        manifest[key] = value.clone();
    }
    serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn model(id: &str, stable_id: u32, fields: &Value) -> Value {
    json!({"id": id, "stable_id": stable_id, "label": id, "help": "A model", "fields": fields})
}

fn field(name: &str, stable_id: u32, kind: &str, target: Option<&str>) -> Value {
    let mut field = json!({"name": name, "stable_id": stable_id, "label": name, "help": "A field",
                           "type": {"kind": kind}});
    if let Some(target) = target {
        field["type"]["target"] = target.into();
        field["type"]["on_delete"] = "set_null".into();
    } else {
        field["pii"] = false.into();
    }
    field
}

/// `contacts` with its tag called `tag`.
fn contacts(tag: &str) -> Manifest {
    let models = json!([
        model(
            "contacts:contact",
            1,
            &json!([field("name", 1, "string", None)])
        ),
        model(tag, 2, &json!([field("name", 1, "string", None)])),
    ]);
    module("contacts", "1.0.0", false, &[], &json!({"models": models}))
}

fn sales() -> Manifest {
    module("sales", "1.0.0", false, &["contacts"], &json!({}))
}

/// The bridge: it extends the tag, and has a model of its own that refers to the tag and to itself.
fn joined(version: &str, tag: &str) -> Manifest {
    let models = json!([model(
        "joined:link",
        1,
        &json!([
            field("tag", 1, "ref", Some(tag)),
            field("above", 2, "ref", Some("joined:link")),
        ])
    )]);
    let extensions = json!([{"target": tag, "fields": [field("code", 1, "string", None)]}]);
    module(
        "joined",
        version,
        true,
        &["contacts", "sales"],
        &json!({"models": models, "extensions": extensions}),
    )
}

const TAG: &str = "contacts:tag";

fn recorded<'a>(installed: &'a [Manifest], held: &'a [Held]) -> Recorded<'a> {
    Recorded { installed, held }
}

fn names(manifests: &[Manifest]) -> Vec<&str> {
    manifests.iter().map(|m| m.module.name.as_str()).collect()
}

/// `contacts`, and `joined` held from a release where it was active.
fn held_once() -> (Vec<Manifest>, Vec<Held>) {
    let installed = [contacts(TAG), sales(), joined("1.0.0", TAG)];
    let target = [contacts(TAG), joined("1.0.0", TAG)];
    let judged = modules(&target, &recorded(&installed, &[]));
    (judged.installed_after(), judged.held().to_vec())
}

#[test]
fn a_bridge_that_never_was_active_holds_nothing() {
    let target = [joined("1.0.0", TAG), contacts(TAG)];
    let m = modules(&target, &recorded(&[contacts(TAG)], &[]));
    assert_eq!(names(m.active()), ["contacts"]);
    assert_eq!(names(m.before()), ["contacts"]);
    let waits = [Held {
        name: "joined".into(),
        version: "1.0.0".into(),
        missing: vec!["sales".into()],
        kept: None,
    }];
    assert_eq!(m.held(), waits);
    assert_eq!(m.kept(), []);
    // Active for the first time: new, and it says what it waited for.
    let target = [contacts(TAG), sales(), joined("1.0.0", TAG)];
    let m = modules(&target, &recorded(&[contacts(TAG)], &waits));
    assert_eq!(names(m.before()), ["contacts"]);
    assert_eq!(m.returning("joined"), Some(&["sales".to_owned()][..]));
    assert_eq!(m.returning("sales"), None);
}

#[test]
fn an_active_bridge_that_waits_now_is_held_as_it_was_last_active() {
    let installed = [contacts(TAG), sales(), joined("1.0.0", TAG)];
    // Its new version comes in the same run: what is kept is the one that was active.
    let target = [contacts(TAG), joined("1.1.0", TAG)];
    let m = modules(&target, &recorded(&installed, &[]));
    assert_eq!(names(m.active()), ["contacts"]);
    // `sales` is compared, so it is retired; the bridge is not.
    assert_eq!(names(m.before()), ["contacts", "sales"]);
    let [bridge] = m.held() else {
        panic!("{:?}", m.held())
    };
    assert_eq!(bridge.version, "1.1.0");
    let kept = bridge.kept.as_ref().expect("it was active");
    assert_eq!(kept.manifest, joined("1.0.0", TAG));
    assert_eq!(m.kept(), [joined("1.0.0", TAG)]);
    // The models of other modules by stable id, its own not among them.
    let tag = ModelKey {
        module: "contacts".into(),
        stable_id: 2,
    };
    assert_eq!(kept.owners, BTreeMap::from([(TAG.to_owned(), tag)]));
}

#[test]
fn a_held_bridge_keeps_what_it_kept_whatever_its_manifest_says_now() {
    let (installed, held) = held_once();
    let target = [
        contacts("contacts:label"),
        joined("2.0.0", "contacts:label"),
    ];
    let m = modules(&target, &recorded(&installed, &held));
    assert_eq!(m.held()[0].kept, held[0].kept);
    assert_eq!(m.held()[0].version, "2.0.0");
    assert_eq!(names(m.before()), ["contacts"]);
    // Recorded with its version of now and nothing else of it.
    let after = m.installed_after();
    assert_eq!(after, [target[0].clone(), target[1].header()]);
    assert_eq!(after[1].module.version, "2.0.0");
    assert!(after[1].models.is_empty() && after[1].extensions.is_empty());
    // `contacts` renames its tag in this run: until then the database has the old name.
    assert_eq!(m.kept(), [joined("1.0.0", TAG)]);
    let installed = [contacts("contacts:label"), installed[1].clone()];
    let m = modules(&target, &recorded(&installed, &held));
    assert_eq!(m.held()[0].kept, held[0].kept);
    assert_eq!(m.kept(), [joined("1.0.0", "contacts:label")]);
}

#[test]
fn a_bridge_that_returns_is_compared_with_what_it_kept() {
    let (installed, held) = held_once();
    let target = [contacts(TAG), sales(), joined("2.0.0", TAG)];
    let m = modules(&target, &recorded(&installed, &held));
    assert_eq!(names(m.active()), ["contacts", "sales", "joined"]);
    assert_eq!(m.held(), []);
    assert_eq!(m.before(), [contacts(TAG), joined("1.0.0", TAG)]);
    assert_eq!(m.kept(), []);
    assert_eq!(m.returning("joined"), Some(&["sales".to_owned()][..]));
}

#[test]
fn a_rename_made_while_it_waited_is_followed() {
    let (_, held) = held_once();
    // The release that renamed the tag ran while the bridge waited.
    let label = "contacts:label";
    let installed = [contacts(label), joined("1.0.0", TAG).header()];
    let target = [contacts(label), sales(), joined("1.0.0", label)];
    let m = modules(&target, &recorded(&installed, &held));
    assert_eq!(m.before()[1], joined("1.0.0", label));
    // Another model took the old id meanwhile: the stable id decides, not the name.
    let mut swapped = contacts(label);
    swapped.models[0].id = TAG.into();
    let installed = [swapped, installed[1].clone()];
    let m = modules(&target, &recorded(&installed, &held));
    assert_eq!(m.before()[1], joined("1.0.0", label));
}

#[test]
fn an_extension_whose_model_is_gone_is_left_out_on_the_return() {
    let (_, held) = held_once();
    let mut without = contacts(TAG);
    without.models.pop();
    let installed = [without.clone(), joined("1.0.0", TAG).header()];
    let target = [without, sales(), joined("1.0.0", TAG)];
    let m = modules(&target, &recorded(&installed, &held));
    let back = &m.before()[1];
    assert_eq!(back.extensions, []);
    assert_eq!(back.models, joined("1.0.0", TAG).models, "its own stay");
}

#[test]
fn a_held_bridge_taken_off_the_module_path_is_compared_so_it_is_retired() {
    let (installed, held) = held_once();
    let m = modules(&[contacts(TAG)], &recorded(&installed, &held));
    assert_eq!(names(m.before()), ["contacts", "joined"]);
    assert_eq!(m.held(), []);
    assert_eq!(m.returning("joined"), None);
    // One that holds nothing leaves nothing to compare.
    let nothing = [Held {
        kept: None,
        ..held[0].clone()
    }];
    let m = modules(&[contacts(TAG)], &recorded(&installed, &nothing));
    assert_eq!(names(m.before()), ["contacts"]);
}

#[test]
fn a_bridge_on_a_bridge_waits_and_returns_with_it() {
    let over = || {
        let extensions =
            json!([{"target": "joined:link", "fields": [field("note", 1, "string", None)]}]);
        module(
            "over",
            "1.0.0",
            true,
            &["joined"],
            &json!({"extensions": extensions}),
        )
    };
    let all = [contacts(TAG), sales(), joined("1.0.0", TAG), over()];
    let without = [contacts(TAG), joined("1.0.0", TAG), over()];
    let held = modules(&without, &recorded(&all, &[]));
    let missing: Vec<&[String]> = held.held().iter().map(|h| h.missing.as_slice()).collect();
    assert_eq!(missing, [["sales".to_owned()], ["joined".to_owned()]]);
    let installed = [contacts(TAG), all[2].header(), all[3].header()];
    let back = modules(&all, &recorded(&installed, held.held()));
    assert_eq!(
        names(back.active()),
        ["contacts", "sales", "joined", "over"]
    );
    assert_eq!(
        back.before(),
        [contacts(TAG), all[2].clone(), all[3].clone()],
        "the extension of a model that returns in the same run is kept"
    );
}

#[test]
fn held_bridges_round_trip_and_an_unknown_key_does_not_stop_the_reader() {
    let (_, held) = held_once();
    let text = serde_json::to_value(&held).expect("writes");
    assert_eq!(
        serde_json::from_value::<Vec<Held>>(text.clone()).expect("reads"),
        held
    );
    // A later release may add a key: this one still serves what it knows.
    let mut later = text;
    later[0]["since"] = 7.into();
    assert_eq!(
        serde_json::from_value::<Vec<Held>>(later).expect("reads"),
        held
    );
    let nothing = json!([{"name": "joined", "version": "1.0.0", "missing": ["sales"]}]);
    let read: Vec<Held> = serde_json::from_value(nothing).expect("reads");
    assert_eq!(read[0].kept, None);
}

#[test]
fn declared_manifests_are_stored_as_the_plain_list() {
    let list = vec![contacts(TAG), joined("1.0.0", TAG)];
    let declared = Declared::from(list.clone());
    let text = serde_json::to_value(&declared).expect("writes");
    assert_eq!(text, serde_json::to_value(&list).expect("writes"));
    assert_eq!(
        serde_json::from_value::<Declared>(text).expect("reads"),
        declared
    );
    assert!(declared == list && declared == list.as_slice() && declared != list[..1].to_vec());
    assert_eq!(declared.module("joined"), Some(&list[1]));
    assert_eq!(declared.module("sales"), None);
    assert_eq!(declared.dev_builds(), [] as [String; 0]);
    let mut off = list.clone();
    off[1].module.disabled = vec!["models/link.ts".into()];
    off[0].module.disabled = vec!["models/tag.ts".into()];
    assert_eq!(Declared::from(off).dev_builds(), ["contacts", "joined"]);
    assert!(!declared.is_empty() && Declared::default().is_empty());
    let versions: Vec<(&str, &str)> = declared.versions().collect();
    assert_eq!(versions, [("contacts", "1.0.0"), ("joined", "1.0.0")]);
    assert_eq!(declared.modules(&Recorded::default()).active().len(), 1);
    let registry = declared.registry(&Catalog::default()).expect("loads");
    assert_eq!(registry.inactive_bridges(), ["joined"]);
    assert_eq!(declared.as_listed(), list);
}
