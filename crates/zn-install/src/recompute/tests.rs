use serde_json::json;

use super::*;

fn manifest(total_depends: &[&str], with_new: bool) -> Manifest {
    let mut fields = vec![
        json!({"name": "amount", "stable_id": 1, "label": "Amount", "help": "Amount",
               "type": {"kind": "decimal", "precision": 12, "scale": 2}}),
        json!({"name": "total", "stable_id": 2, "label": "Total", "help": "Total",
               "type": {"kind": "decimal", "precision": 12, "scale": 2},
               "compute": {"function": "sum", "depends": total_depends, "store": true}}),
        json!({"name": "shown", "stable_id": 3, "label": "Shown", "help": "Live",
               "type": {"kind": "text"}, "pii": false,
               "compute": {"function": "show", "depends": ["amount"]}}),
    ];
    if with_new {
        fields.push(
            json!({"name": "double", "stable_id": 4, "label": "Double", "help": "Twice",
               "type": {"kind": "decimal", "precision": 12, "scale": 2},
               "compute": {"function": "sum", "depends": ["amount"], "store": true}}),
        );
    }
    let value = json!({
        "format": 1,
        "module": {"name": "demo", "version": "1.0.0", "framework": "^0.1", "label": "Demo",
                   "summary": "Demo"},
        "models": [{"id": "demo:item", "stable_id": 1, "label": "Item", "help": "An item",
                    "fields": fields}],
        "extensions": [{"target": "other:thing", "fields": [
            {"name": "score", "stable_id": 1, "label": "Score", "help": "Score", "type": {"kind": "int"},
             "compute": {"function": "score", "depends": ["id"], "store": true}}]}]
    });
    serde_json::from_value(value).unwrap_or_else(|e| panic!("{e}"))
}

fn names(groups: &[Group]) -> Vec<(String, String, Vec<String>)> {
    groups
        .iter()
        .map(|g| (g.model.clone(), g.function.clone(), g.fields.clone()))
        .collect()
}

#[test]
fn a_new_module_or_new_logic_recomputes_every_stored_compute() {
    let target = manifest(&["amount"], false);
    let all = groups(&target, None, false);
    assert_eq!(
        names(&all),
        [
            ("demo:item".into(), "sum".into(), vec!["total".into()]),
            ("other:thing".into(), "score".into(), vec!["score".into()]),
        ],
        "live computes are never stored"
    );
    assert_eq!(groups(&target, Some(&target), true).len(), 2);
    assert!(
        groups(&target, Some(&target), false).is_empty(),
        "nothing changed"
    );
}

#[test]
fn a_changed_or_added_compute_recomputes_its_whole_group() {
    let before = manifest(&["amount"], false);
    let changed = manifest(&["amount", "id"], false);
    let due = groups(&changed, Some(&before), false);
    assert_eq!(
        names(&due),
        [("demo:item".into(), "sum".into(), vec!["total".into()])]
    );
    assert_eq!(due[0].depends, ["amount", "id"]);
    let added = manifest(&["amount"], true);
    let due = groups(&added, Some(&before), false);
    assert_eq!(
        names(&due),
        [(
            "demo:item".into(),
            "sum".into(),
            vec!["total".into(), "double".into()]
        )],
        "the result holds every field naming the function"
    );
    assert_eq!(due[0].depends, ["amount"]);
}
