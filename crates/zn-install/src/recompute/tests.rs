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

fn pairs(due: &BTreeSet<(String, String)>) -> Vec<(&str, &str)> {
    due.iter().map(|(m, f)| (m.as_str(), f.as_str())).collect()
}

#[test]
fn a_new_module_or_new_logic_recomputes_every_stored_compute() {
    let target = manifest(&["amount"], false);
    let all = due_fields(&target, None, false);
    assert_eq!(
        pairs(&all),
        [("demo:item", "total"), ("other:thing", "score")],
        "live computes are never stored"
    );
    assert_eq!(due_fields(&target, Some(&target), true).len(), 2);
    assert!(
        due_fields(&target, Some(&target), false).is_empty(),
        "nothing changed"
    );
}

#[test]
fn only_a_changed_or_added_compute_is_due() {
    let before = manifest(&["amount"], false);
    let changed = manifest(&["amount", "id"], false);
    assert_eq!(
        pairs(&due_fields(&changed, Some(&before), false)),
        [("demo:item", "total")]
    );
    let added = manifest(&["amount"], true);
    assert_eq!(
        pairs(&due_fields(&added, Some(&before), false)),
        [("demo:item", "double")]
    );
}

/// The spec examples: `sales:order_line.amount` and `sales:order.total` (through `lines.amount`),
/// both formulas evaluated by their generated functions.
fn examples() -> Registry {
    let texts = [
        include_str!("../../../../spec/examples/base/dist/manifest.json"),
        include_str!("../../../../spec/examples/contacts/dist/manifest.json"),
        include_str!("../../../../spec/examples/sales/dist/manifest.json"),
    ];
    let manifests: Vec<Manifest> = texts
        .iter()
        .map(|t| serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    Registry::load(&manifests, &zn_engine::physical::Catalog::default())
        .unwrap_or_else(|e| panic!("{e:?}"))
}

fn functions(registry: &Registry, plan: &Plan, order: &[Due]) -> Vec<String> {
    order
        .iter()
        .map(|d| {
            let model = registry.get(d.model).map_or("?", |m| m.id.as_str());
            let function = d.group(plan).map_or("?", |g| g.function.as_str());
            format!("{model} {function}")
        })
        .collect()
}

fn due(pairs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    pairs
        .iter()
        .map(|(m, f)| ((*m).to_owned(), (*f).to_owned()))
        .collect()
}

#[test]
fn a_due_compute_makes_what_reads_it_through_a_path_due_and_runs_first() {
    let registry = examples();
    let plan = Plan::new(&registry);
    let order = schedule(&registry, &plan, &due(&[("sales:order_line", "amount")]));
    assert_eq!(
        functions(&registry, &plan, &order),
        [
            "sales:order_line sales$order_line$compute$amount",
            "sales:order sales$order$compute$total"
        ]
    );
    // Due in the other order, the line still runs before the order total that reads it.
    let both = due(&[("sales:order", "total"), ("sales:order_line", "amount")]);
    let order = schedule(&registry, &plan, &both);
    assert_eq!(
        functions(&registry, &plan, &order),
        [
            "sales:order_line sales$order_line$compute$amount",
            "sales:order sales$order$compute$total"
        ]
    );
    let alone = schedule(&registry, &plan, &due(&[("sales:order", "total")]));
    assert_eq!(
        functions(&registry, &plan, &alone),
        ["sales:order sales$order$compute$total"],
        "nothing reads the order total"
    );
    assert_eq!(schedule(&registry, &plan, &BTreeSet::new()), []);
    assert_eq!(
        schedule(&registry, &plan, &due(&[("sales:order", "number")])),
        [],
        "a field no compute writes"
    );
}

#[test]
fn a_page_write_stays_within_the_bind_parameters() {
    let max = zn_sql::render::MAX_PARAMS;
    // Postgres tables hold at most 1,600 columns.
    for columns in [1, 5, 6, 31, 32, 1000, 1600] {
        let per = write_rows(columns);
        assert!(
            per * (columns + 1) < max,
            "{columns}: {per} rows fit with the tenant"
        );
        assert!(
            (per + 1) * (columns + 1) + 1 > max,
            "{columns}: {per} rows is the most that fits"
        );
    }
    let default = crate::PageRows::DEFAULT.get().get() as usize;
    let most = crate::PageRows::MAX as usize;
    assert!(write_rows(31) >= default && write_rows(32) < default);
    assert!(write_rows(5) >= most && write_rows(6) < most);
    assert_eq!(write_rows(usize::MAX), 1, "never zero");
}

#[test]
fn a_page_keeps_its_patience_with_a_shorter_lock_wait() {
    // The longest a retry waits in all: every lock wait and every pause in full.
    let patience = |r: Retry, wait: Duration| -> Duration {
        (0..r.attempts - 1)
            .map(|n| r.delay(n))
            .fold(wait * r.attempts, |a, b| a + b)
    };
    let budget = patience(Retry::DEFAULT, zn_sql::db::INSTALL_LOCK);
    assert_eq!(
        budget,
        Duration::from_millis(37_750),
        "6 x 5 s and 0.25 to 4 s"
    );
    let page = page_retry(Retry::DEFAULT, Duration::from_millis(500));
    assert_eq!(page.attempts, 27);
    assert_eq!(
        page.max_delay,
        Duration::from_secs(1),
        "pauses of at most 1 s"
    );
    assert_eq!(page.first_delay, Retry::DEFAULT.first_delay);
    for wait in [1, 50, 500, 1999, 5000, 60_000] {
        let wait = Duration::from_millis(wait);
        let page = page_retry(Retry::DEFAULT, wait);
        assert!(patience(page, wait) >= budget, "{wait:?}: as patient");
        assert!(
            page.attempts >= Retry::DEFAULT.attempts,
            "never fewer tries"
        );
        let fewer = Retry {
            attempts: page.attempts - 1,
            ..page
        };
        assert!(
            page.attempts == Retry::DEFAULT.attempts || patience(fewer, wait) < budget,
            "{wait:?}: no try more than needed"
        );
    }
    let once = Retry {
        attempts: 1,
        ..Retry::DEFAULT
    };
    assert_eq!(
        page_retry(once, Duration::from_millis(1)),
        once,
        "one try stays one"
    );
    let instant = Retry {
        attempts: 3,
        first_delay: Duration::ZERO,
        max_delay: Duration::ZERO,
    };
    assert_eq!(
        page_retry(instant, Duration::from_millis(1)).attempts,
        15_000,
        "no pauses: as many 1 ms waits as three 5 s ones"
    );
}
