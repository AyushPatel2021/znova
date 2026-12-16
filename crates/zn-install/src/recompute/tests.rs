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

#[test]
fn halving_strictly_shrinks_a_page_to_one_row_in_at_most_log2_steps() {
    for start in [1, 2, 3, 7, 8, 2000, 9999, crate::PageRows::MAX] {
        let mut rows = NonZeroU32::new(start).unwrap_or(NonZeroU32::MIN);
        let mut halvings = 0;
        while let Some(half) = halve(rows) {
            assert!(half < rows, "{start}: {half} is below {rows}");
            rows = half;
            halvings += 1;
        }
        assert_eq!(rows.get(), 1, "{start}: it ends at one row");
        assert_eq!(
            halvings,
            start.ilog2(),
            "{start}: log2 halvings, then the hold"
        );
    }
    assert_eq!(halve(NonZeroU32::MIN), None, "one row cannot shrink");
    assert_eq!(
        halve(NonZeroU32::new(2000).unwrap_or(NonZeroU32::MIN)).map(NonZeroU32::get),
        Some(1000)
    );
}

#[test]
fn only_a_compute_past_the_deadline_or_the_memory_limit_becomes_a_page_limit_naming_its_rows() {
    let registry = examples();
    let model = registry
        .models()
        .first()
        .unwrap_or_else(|| panic!("the examples have models"));
    let page = Page {
        ids: vec![4, 9, 12],
        current: vec![vec![], vec![], vec![]],
    };
    let rows = NonZeroU32::new(8).unwrap_or(NonZeroU32::MIN);
    let logic = |code| InstallError::Logic {
        module: "m".into(),
        function: "f".into(),
        error: zn_runtime::LogicError::new(code, "x"),
    };
    match past_limit(logic(LogicCode::Timeout), model, &page, rows) {
        InstallError::PageLimit(p) => {
            assert_eq!(p.model, model.id);
            assert_eq!((p.module.as_str(), p.function.as_str()), ("m", "f"));
            assert_eq!(
                (p.rows, p.first, p.last),
                (3, 4, 12),
                "the rows the page held"
            );
            assert_eq!(p.error.code, LogicCode::Timeout);
        }
        other => panic!("{other}"),
    }
    for code in [LogicCode::Error, LogicCode::Expired, LogicCode::Load] {
        let kept = past_limit(logic(code), model, &page, rows);
        assert_eq!(kept.code(), "ZN-M081", "{code:?} stops the run as before");
    }
    // logic.memory halves like logic.timeout (decisions 5 "A page past the deadline").
    match past_limit(logic(LogicCode::Memory), model, &page, rows) {
        InstallError::PageLimit(p) => {
            assert_eq!((p.rows, p.first, p.last), (3, 4, 12));
            assert_eq!(p.error.code, LogicCode::Memory);
        }
        other => panic!("{other}"),
    }
    let memory_one = past_limit(logic(LogicCode::Memory), model, &one_row(), rows);
    assert!(
        crate::hold::holds(&memory_one),
        "one row out of memory holds"
    );
    assert!(
        memory_one.to_string().contains(
            " row 7: the call runs out of the logic memory limit even on a page of one row"
        ),
        "{memory_one}"
    );
    let memory_three = past_limit(logic(LogicCode::Memory), model, &page, rows);
    assert!(
        memory_three.to_string().contains(
            " ids 4 to 12: the call ran out of the logic memory limit on a page of 3 rows"
        ),
        "{memory_three}"
    );
    let other = past_limit(InstallError::Record("x".into()), model, &page, rows);
    assert_eq!(other.code(), "ZN-M079");
    let held = past_limit(logic(LogicCode::Timeout), model, &one_row(), rows);
    assert!(crate::hold::holds(&held), "one row past the deadline holds");
    assert!(
        held.to_string()
            .contains(" row 7: the call runs past the logic deadline even on a page of one row"),
        "{held}"
    );
    let three = past_limit(logic(LogicCode::Timeout), model, &page, rows);
    assert!(!crate::hold::holds(&three));
    assert!(
        three
            .to_string()
            .contains(" ids 4 to 12: the call ran past the logic deadline on a page of 3 rows"),
        "{three}"
    );
}

#[test]
fn a_one_row_page_on_its_first_try_gets_one_more_before_the_hold() {
    let rows = |n| NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN);
    let fresh = Tried::default();
    let halved = Tried {
        halved: true,
        again: false,
    };
    let again = Tried {
        halved: false,
        again: true,
    };
    assert_eq!(next_try(8, rows(8), fresh), Next::Halve(rows(4)));
    assert_eq!(
        next_try(3, rows(8), fresh),
        Next::Halve(rows(1)),
        "halved from the rows held"
    );
    assert_eq!(
        next_try(1, rows(8), fresh),
        Next::Again,
        "a last page of one row"
    );
    assert_eq!(next_try(1, rows(1), fresh), Next::Again, "one row per page");
    assert_eq!(next_try(1, rows(1), again), Next::Hold, "only one more");
    assert_eq!(
        next_try(1, rows(2), halved),
        Next::Hold,
        "its row was tried in bigger pages"
    );
    assert_eq!(
        next_try(0, rows(4), fresh),
        Next::Halve(rows(2)),
        "never zero"
    );
    // Bounded: from any size, the tries past the deadline at one cursor end in a hold.
    for start in [1, 2, 5, 10_000] {
        let (mut asked, mut here, mut tries) = (rows(start), Tried::default(), 1);
        loop {
            match next_try(asked.get(), asked, here) {
                Next::Halve(half) => {
                    asked = half;
                    here.halved = true;
                }
                Next::Again => here.again = true,
                Next::Hold => break,
            }
            tries += 1;
        }
        let most = if start == 1 { 2 } else { start.ilog2() + 1 };
        assert_eq!(tries, most, "{start}");
    }
}

/// A page that read one row, id 7.
fn one_row() -> Page {
    Page {
        ids: vec![7],
        current: vec![vec![]],
    }
}

#[test]
fn a_page_past_the_budget_halves_the_next_from_the_rows_it_held() {
    let rows = |n| NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN);
    let ms = Duration::from_millis;
    let budget = ms(500);
    assert_eq!(pace(ms(499), budget, 8, rows(8)), Pace::Within);
    assert_eq!(pace(ms(500), budget, 8, rows(8)), Pace::Within, "at it");
    assert_eq!(pace(ms(501), budget, 8, rows(8)), Pace::Halve(rows(4)));
    assert_eq!(
        pace(ms(501), budget, 3, rows(8)),
        Pace::Halve(rows(1)),
        "halved from the rows held"
    );
    assert_eq!(
        pace(ms(501), budget, 9, rows(8)),
        Pace::Halve(rows(4)),
        "never above asked"
    );
    assert_eq!(
        pace(ms(501), budget, 0, rows(4)),
        Pace::Halve(rows(2)),
        "never zero"
    );
    assert_eq!(pace(Duration::MAX, budget, 1, rows(8)), Pace::Smallest);
    assert_eq!(
        pace(ms(501), budget, 1, rows(1)),
        Pace::Smallest,
        "one row stays"
    );
    // Bounded: from any size, pages that all overrun reach one row in log2 halvings and stay.
    for start in [1, 2, 5, 2000, 10_000] {
        let (mut asked, mut halvings) = (rows(start), 0);
        while let Pace::Halve(half) = pace(Duration::MAX, budget, asked.get(), asked) {
            assert!(half < asked, "{start}: strictly smaller");
            asked = half;
            halvings += 1;
        }
        assert_eq!((asked, halvings), (rows(1), start.ilog2()), "{start}");
    }
}

#[test]
fn the_page_meter_steps_by_its_counter_or_follows_the_wall_clock() {
    let step = Duration::from_secs(3);
    let steps = Meter::new(PageClock::Steps(step));
    let readings: Vec<Duration> = (0..4).map(|_| steps.now()).collect();
    assert_eq!(
        readings,
        [Duration::ZERO, step, step * 2, step * 3],
        "one step per reading, whatever the time"
    );
    let still = Meter::new(PageClock::Steps(Duration::ZERO));
    assert_eq!((still.now(), still.now()), (Duration::ZERO, Duration::ZERO));
    let top = Meter::new(PageClock::Steps(Duration::MAX));
    let _ = top.now();
    assert_eq!(top.now(), Duration::MAX, "saturates");
    let wall = Meter::new(PageClock::Wall);
    let (a, b) = (wall.now(), wall.now());
    assert!(b >= a, "monotonic");
    assert_eq!(PageClock::default(), PageClock::Wall);
    assert_eq!(crate::Options::default().page_clock, PageClock::Wall);
}
