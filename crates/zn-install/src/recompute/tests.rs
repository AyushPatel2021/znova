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
        let per = write_rows(columns, 0);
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
    assert!(write_rows(31, 0) >= default && write_rows(32, 0) < default);
    assert!(write_rows(5, 0) >= most && write_rows(6, 0) < most);
    assert!(write_rows(5, 5) >= most && write_rows(6, 1) < most);
    assert_eq!(write_rows(usize::MAX, 0), 1, "never zero");
    assert_eq!(write_rows(1, usize::MAX), 1, "never zero");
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
    match past_limit(logic(LogicCode::Timeout), &plain(), model, &page, rows) {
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
        let kept = past_limit(logic(code), &plain(), model, &page, rows);
        assert_eq!(kept.code(), "ZN-M081", "{code:?} stops the run as before");
    }
    // logic.memory halves like logic.timeout (decisions 5 "A page past the deadline").
    match past_limit(logic(LogicCode::Memory), &plain(), model, &page, rows) {
        InstallError::PageLimit(p) => {
            assert_eq!((p.rows, p.first, p.last), (3, 4, 12));
            assert_eq!(p.error.code, LogicCode::Memory);
        }
        other => panic!("{other}"),
    }
    let memory_one = past_limit(logic(LogicCode::Memory), &plain(), model, &one_row(), rows);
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
    let memory_three = past_limit(logic(LogicCode::Memory), &plain(), model, &page, rows);
    assert!(
        memory_three.to_string().contains(
            " ids 4 to 12: the call ran out of the logic memory limit on a page of 3 rows"
        ),
        "{memory_three}"
    );
    let other = past_limit(
        InstallError::Record("x".into()),
        &plain(),
        model,
        &page,
        rows,
    );
    assert_eq!(other.code(), "ZN-M079");
    let held = past_limit(logic(LogicCode::Timeout), &plain(), model, &one_row(), rows);
    assert!(crate::hold::holds(&held), "one row past the deadline holds");
    assert!(
        held.to_string()
            .contains(" row 7: the call runs past the logic deadline even on a page of one row"),
        "{held}"
    );
    let three = past_limit(logic(LogicCode::Timeout), &plain(), model, &page, rows);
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
        ..Tried::default()
    };
    let again = Tried {
        halved: false,
        again: true,
        ..Tried::default()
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
    let at = |held, read, asked| {
        let mut p = Pacer::new(rows(8));
        p.rows = rows(asked);
        (p.committed(held, budget, read), p.rows)
    };
    assert_eq!(at(ms(499), 8, 8), (Pace::Within, rows(8)));
    assert_eq!(at(ms(500), 8, 8), (Pace::Within, rows(8)), "at it");
    assert_eq!(at(ms(501), 8, 8), (Pace::Halve(rows(4)), rows(4)));
    assert_eq!(
        at(ms(501), 3, 8),
        (Pace::Halve(rows(1)), rows(1)),
        "halved from the rows held"
    );
    assert_eq!(
        at(ms(501), 9, 8),
        (Pace::Halve(rows(4)), rows(4)),
        "never above asked"
    );
    assert_eq!(
        at(ms(501), 0, 4),
        (Pace::Halve(rows(2)), rows(2)),
        "never zero"
    );
    assert_eq!(at(Duration::MAX, 1, 8), (Pace::Smallest, rows(8)));
    assert_eq!(
        at(ms(501), 1, 1),
        (Pace::Smallest, rows(1)),
        "one row stays"
    );
    // Bounded: from any size, pages that all overrun reach one row in log2 halvings and stay.
    for start in [1, 2, 5, 2000, 10_000] {
        let mut p = Pacer::new(rows(start));
        let mut halvings = 0;
        while let Pace::Halve(half) = p.committed(Duration::MAX, budget, p.rows.get()) {
            assert_eq!(p.rows, half);
            halvings += 1;
        }
        assert_eq!((p.rows, halvings), (rows(1), start.ilog2()), "{start}");
    }
}

#[test]
fn calm_pages_grow_the_rows_back_to_the_ceiling_and_no_further() {
    let rows = |n| NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN);
    let ms = Duration::from_millis;
    let budget = ms(500);
    let mut p = Pacer::new(rows(8));
    assert_eq!(p.committed(ms(900), budget, 8), Pace::Halve(rows(4)));
    assert_eq!(p.committed(ms(900), budget, 4), Pace::Halve(rows(2)));
    for _ in 1..CALM_PAGES {
        assert_eq!(
            p.committed(ms(250), budget, 2),
            Pace::Within,
            "half the budget is calm"
        );
    }
    assert_eq!(p.committed(ms(0), budget, 2), Pace::Grow(rows(4)));
    // A page between half the budget and the budget breaks the run of calm pages.
    for _ in 1..CALM_PAGES {
        assert_eq!(p.committed(ms(0), budget, 4), Pace::Within);
    }
    assert_eq!(p.committed(ms(251), budget, 4), Pace::Within);
    for _ in 1..CALM_PAGES {
        assert_eq!(p.committed(ms(0), budget, 4), Pace::Within);
    }
    assert_eq!(p.committed(ms(0), budget, 4), Pace::Grow(rows(8)));
    for _ in 0..3 * CALM_PAGES {
        assert_eq!(
            p.committed(ms(0), budget, 8),
            Pace::Within,
            "never above the ceiling"
        );
    }
    assert_eq!(p.rows, rows(8));
    // A doubling stops at the ceiling: 5 halves to 2, grows to 4, then to 5.
    let mut odd = Pacer::new(rows(5));
    assert_eq!(odd.committed(ms(900), budget, 5), Pace::Halve(rows(2)));
    for _ in 1..CALM_PAGES {
        odd.committed(ms(0), budget, 2);
    }
    assert_eq!(odd.committed(ms(0), budget, 2), Pace::Grow(rows(4)));
    for _ in 1..CALM_PAGES {
        odd.committed(ms(0), budget, 4);
    }
    assert_eq!(odd.committed(ms(0), budget, 4), Pace::Grow(rows(5)));
}

#[test]
fn a_compute_limit_sets_a_ceiling_the_budget_never_grows_past() {
    let rows = |n| NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN);
    let ms = Duration::from_millis;
    let mut p = Pacer::new(rows(8));
    assert_eq!(p.committed(ms(900), ms(500), 8), Pace::Halve(rows(4)));
    p.limited(rows(2));
    assert_eq!((p.ceiling, p.rows), (rows(2), rows(2)));
    for _ in 0..4 * CALM_PAGES {
        assert_eq!(p.committed(ms(0), ms(500), 2), Pace::Within);
    }
    assert_eq!(p.rows, rows(2), "the ceiling stays for the pass");
    assert_eq!(p.cancelled(), Some(rows(1)));
    assert_eq!(p.cancelled(), None, "one row cannot shrink");
    for _ in 1..CALM_PAGES {
        p.committed(ms(0), ms(500), 1);
    }
    assert_eq!(
        p.committed(ms(0), ms(500), 1),
        Pace::Grow(rows(2)),
        "a cancel grows back"
    );
}

#[test]
fn a_page_statement_stays_under_the_writers_lock_wait() {
    let ms = Duration::from_millis;
    assert_eq!(
        statement_ceiling(ms(500), ms(500), ms(2000)),
        ms(1000),
        "the defaults"
    );
    assert_eq!(
        statement_ceiling(ms(1500), ms(500), ms(2000)),
        ms(1999),
        "under the writers"
    );
    assert_eq!(statement_ceiling(ms(1), ms(1), ms(2000)), ms(2));
    assert_eq!(
        statement_ceiling(ms(1), ms(1), ms(1)),
        ms(1),
        "never under 1 ms"
    );
    assert_eq!(statement_ceiling(ms(1), ms(1), ms(0)), ms(1));
    assert_eq!(
        statement_ceiling(Duration::MAX, Duration::MAX, ms(2000)),
        ms(1999),
        "no overflow"
    );
    let db = |sqlstate: &str| InstallError::Db {
        step: "s".into(),
        error: zn_sql::DbError::Query {
            sqlstate: Some(sqlstate.to_owned()),
            constraint: None,
            message: "x".into(),
        },
    };
    assert!(cancelled(&db("57014")));
    assert!(
        !cancelled(&db("55P03")),
        "a lock wait is retried, not halved"
    );
    assert!(!cancelled(&InstallError::Record("57014".into())));
}

#[test]
fn the_wall_clock_times_a_page_from_its_own_locking_read() {
    let wall = Clock::Wall;
    let meter = Meter::new(&wall);
    let early = Instant::now();
    let late = Instant::now();
    assert!(
        meter.held(late) <= meter.held(early),
        "a later try is timed from its own start"
    );
    assert_eq!(Clock::of(&crate::Options::default()), Clock::Wall);
}

#[cfg(feature = "test-clock")]
#[test]
fn a_scripted_clock_gives_its_holds_in_turn_then_the_last() {
    let ms = Duration::from_millis;
    let options = crate::Options {
        page_clock: crate::PageClock::Holds(vec![ms(3), ms(1)]),
        ..crate::Options::default()
    };
    let clock = Clock::of(&options);
    let meter = Meter::new(&clock);
    let now = Instant::now();
    let holds: Vec<Duration> = (0..4).map(|_| meter.held(now)).collect();
    assert_eq!(holds, [ms(3), ms(1), ms(1), ms(1)]);
    let none = Clock::of(&crate::Options {
        page_clock: crate::PageClock::Holds(vec![]),
        ..crate::Options::default()
    });
    assert_eq!(Meter::new(&none).held(now), Duration::ZERO);
    assert_eq!(crate::PageClock::default(), crate::PageClock::Wall);
    assert_eq!(crate::Options::default().page_clock, crate::PageClock::Wall);
}

#[test]
fn a_batch_over_the_input_limit_or_its_answer_memory_halves_like_a_compute_past_a_limit() {
    let registry = examples();
    let model = registry
        .models()
        .first()
        .unwrap_or_else(|| panic!("the examples have models"));
    let group = Group {
        module: "m".into(),
        function: "f".into(),
        fields: vec![],
        depends: vec![],
    };
    let page = Page {
        ids: vec![4, 9, 12],
        current: vec![vec![], vec![], vec![]],
    };
    let rows = NonZeroU32::new(8).unwrap_or(NonZeroU32::MIN);
    let budget = || zn_logic::LogicFault::Budget {
        model: "x:y".into(),
        limit: 10,
        read: 12,
    };
    let memory = || zn_logic::LogicFault::Db {
        step: "reading x:y".into(),
        error: zn_sql::DbError::AnswerMemory {
            tenant_share: true,
            waited_ms: 0,
        },
    };
    for fault in [budget(), memory()] {
        match over_input(fault, &group, model, &page, rows) {
            InstallError::PageLimit(p) => {
                assert_eq!((p.module.as_str(), p.function.as_str()), ("m", "f"));
                assert_eq!((p.rows, p.first, p.last), (3, 4, 12));
                assert_eq!(p.error.code, LogicCode::InputBudget);
            }
            other => panic!("{other}"),
        }
    }
    let held = over_input(memory(), &group, model, &one_row(), rows);
    assert!(crate::hold::holds(&held), "one row holds its tenant");
    assert!(
        held.to_string().contains(
            " row 7: the call reads a batch over the logic input limit or its answer memory even \
             on a page of one row (ZN-L612 logic.input_budget: the records read for the call got \
             no answer memory (ZN-S335"
        ),
        "{held}"
    );
    let other = zn_logic::LogicFault::Db {
        step: "reading x:y".into(),
        error: zn_sql::DbError::Decode("odd".into()),
    };
    assert_eq!(
        over_input(other, &group, model, &page, rows).code(),
        "ZN-M080",
        "any other database error stops the run as before"
    );
}

// ── A refused build waited out once | #559 ──

fn logic_error(error: zn_runtime::LogicError) -> InstallError {
    InstallError::Logic {
        module: "m".into(),
        function: "f".into(),
        error,
    }
}

#[test]
fn only_a_refused_build_is_waited_out_and_never_past_the_cap() {
    let ms = Duration::from_millis;
    let cap = ms(300);
    let refused = |wait| {
        logic_error(zn_runtime::LogicError::new(LogicCode::Unavailable, "refused").retry_in(wait))
    };
    assert_eq!(refused_build(&refused(ms(20)), cap), Some(ms(20)));
    assert_eq!(refused_build(&refused(cap), cap), Some(cap), "at the cap");
    assert_eq!(
        refused_build(&refused(ms(301)), cap),
        Some(cap),
        "past it: the cap"
    );
    assert_eq!(
        refused_build(&refused(ms(20)), Duration::ZERO),
        Some(Duration::ZERO)
    );
    // A busy pool's refusal carries no window, and no other error is waited out.
    let busy = logic_error(zn_runtime::LogicError::new(LogicCode::Unavailable, "busy"));
    assert_eq!(refused_build(&busy, cap), None);
    let timeout =
        logic_error(zn_runtime::LogicError::new(LogicCode::Timeout, "slow").retry_in(ms(20)));
    assert_eq!(refused_build(&timeout, cap), None);
    assert_eq!(refused_build(&InstallError::Record("x".into()), cap), None);
}

#[test]
fn the_wall_clock_refuses_no_call() {
    let group = Group {
        module: "m".into(),
        function: "f".into(),
        fields: vec![],
        depends: vec![],
    };
    let wall = Clock::Wall;
    assert!(Meter::new(&wall).refused(&group).is_none());
}

#[cfg(feature = "test-clock")]
#[test]
fn a_script_of_refused_builds_answers_the_calls_in_turn_then_lets_them_through() {
    let ms = Duration::from_millis;
    let group = Group {
        module: "m".into(),
        function: "f".into(),
        fields: vec![],
        depends: vec![],
    };
    let clock = Clock::of(&crate::Options {
        page_clock: crate::PageClock::Refused(vec![Some(ms(7)), None]),
        ..crate::Options::default()
    });
    let meter = Meter::new(&clock);
    let answers: Vec<Option<(LogicCode, Option<Duration>)>> = (0..3)
        .map(|_| {
            meter.refused(&group).map(|e| match e {
                InstallError::Logic { error, .. } => (error.code, error.retry_after()),
                other => panic!("{other}"),
            })
        })
        .collect();
    assert_eq!(
        answers,
        [Some((LogicCode::Unavailable, Some(ms(7)))), None, None]
    );
}

/// An update of `rows` rows of `columns` values each, the first `refs` of them references whose
/// new targets (every row's own id, so as many as rows) its filter checks as a recompute page's
/// write does, rendered.
fn checked_write(
    columns: usize,
    refs: usize,
    rows: usize,
) -> Result<zn_sql::query::Statement, Box<dyn std::error::Error>> {
    let names: Vec<Ident> = (0..columns)
        .map(|i| ident(&format!("c{i}")))
        .collect::<Result<_, _>>()?;
    let rows: Vec<(i64, Vec<Option<Value>>)> = (1..=i64::try_from(rows)?)
        .map(|id| (id, vec![Some(Value::Int(id)); columns]))
        .collect();
    let ids: Vec<i64> = rows.iter().map(|(id, _)| *id).collect();
    let mut checks = Vec::with_capacity(refs);
    for i in 0..refs {
        checks.push(zn_sql::cascade::free_targets(
            &ident(&format!("target_{i}"))?,
            &ids,
        )?);
    }
    let update = Update {
        tenant: zn_sql::query::TenantId(1),
        from: TableRef {
            table: ident("demo_item")?,
            alias: ident("r")?,
        },
        columns: names,
        computed: Vec::new(),
        rows,
        filter: if checks.is_empty() {
            Cond::True
        } else {
            Cond::And(checks)
        },
        old: Vec::new(),
        money: Vec::new(),
    };
    Ok(zn_sql::render::update(&update)?)
}

#[test]
fn a_page_write_checking_references_reserves_their_binds() -> Result<(), Box<dyn std::error::Error>>
{
    // Rule 18 at the limit: the rows `write_rows` gives render within the bind parameters with
    // every checked reference's two binds, and one row more does not, for one reference among 6
    // columns (a page of 10,000 rows is many statements) and for several among more.
    let max = zn_sql::render::MAX_PARAMS;
    for (columns, refs) in [(6, 1), (6, 6), (31, 3), (1600, 1)] {
        let per = write_rows(columns, refs);
        let at = checked_write(columns, refs, per)?;
        assert!(at.params.len() <= max, "{columns}/{refs}: {per} rows fit");
        assert!(
            checked_write(columns, refs, per + 1).is_err(),
            "{columns}/{refs}: {per} rows is the most that fits"
        );
    }
    assert!(write_rows(6, 1) < crate::PageRows::MAX as usize);
    Ok(())
}

#[test]
fn a_pass_writing_a_currency_leaves_out_a_re_fit_a_later_pass_recomputes() {
    let registry = whole_totals();
    let plan = Plan::new(&registry);
    let order = registry
        .model("sales:order")
        .unwrap_or_else(|| panic!("no order"));
    let column = |name: &str| {
        order
            .field(name)
            .and_then(RegistryField::column)
            .cloned()
            .unwrap_or_else(|| panic!("no {name}"))
    };
    let fitted = |later: &[Due]| -> Vec<String> {
        pass_fits(&registry, &plan, order, &[column("currency")], later)
            .unwrap_or_else(|e| panic!("{e:?}"))
            .iter()
            .map(|f| f.column.as_str().to_owned())
            .collect()
    };
    // The line amounts are due, so the order total runs after the line pass: a pass writing the
    // order's currency before it leaves the total's re-fit out, for that later pass (#940); the
    // total is a whole number here, so its depends miss the currency.
    let schedule = schedule(&registry, &plan, &due(&[("sales:order_line", "amount")]));
    assert_eq!(schedule.len(), 2, "{schedule:?}");
    assert_eq!(fitted(&schedule[1..]), Vec::<String>::new());
    // With no later pass recomputing it, its stored value is final: re-fitted in the statement.
    assert_eq!(fitted(&[]), ["total"]);
    // A later pass of another model's group does not count.
    assert_eq!(fitted(&schedule[..1]), ["total"]);
    // A write of the amount itself is fitted in its statement whatever comes later.
    let written = [column("currency"), column("total")];
    let fits = pass_fits(&registry, &plan, order, &written, &schedule[1..])
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(fits.len(), 1, "{fits:?}");
}

/// [`examples`] with the order total cut to a whole number in place of its currency's decimals: a
/// money formula whose depends miss its currency.
fn whole_totals() -> Registry {
    let read = |t: &str| -> serde_json::Value {
        serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}"))
    };
    let mut sales = read(include_str!(
        "../../../../spec/examples/sales/dist/manifest.json"
    ));
    let total = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .and_then(|m| m["fields"].as_array_mut())
        .and_then(|f| f.iter_mut().find(|f| f["name"] == "total"))
        .unwrap_or_else(|| panic!("no total"));
    total["compute"]["formula"]["scale"] = json!(0);
    total["compute"]["depends"] = json!(["lines.amount"]);
    let manifests: Vec<Manifest> = [
        read(include_str!(
            "../../../../spec/examples/base/dist/manifest.json"
        )),
        read(include_str!(
            "../../../../spec/examples/contacts/dist/manifest.json"
        )),
        sales,
    ]
    .into_iter()
    .map(|m| serde_json::from_value(m).unwrap_or_else(|e| panic!("{e}")))
    .collect();
    Registry::load(&manifests, &zn_engine::physical::Catalog::default())
        .unwrap_or_else(|e| panic!("{e:?}"))
}

/// A total cut to its currency follows a switch of it: that recompute always comes, so a pass
/// writing the currency never re-fits its old value, whatever runs later.
#[test]
fn a_pass_writing_a_currency_leaves_out_a_total_cut_to_it() {
    let registry = examples();
    let plan = Plan::new(&registry);
    let order = registry
        .model("sales:order")
        .unwrap_or_else(|| panic!("no order"));
    let currency = order
        .field("currency")
        .and_then(RegistryField::column)
        .cloned()
        .unwrap_or_else(|| panic!("no currency"));
    let schedule = schedule(&registry, &plan, &due(&[("sales:order_line", "amount")]));
    for later in [&schedule[1..], &schedule[..1], &[]] {
        let fits = pass_fits(
            &registry,
            &plan,
            order,
            std::slice::from_ref(&currency),
            later,
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(fits.len(), 0, "{fits:?}");
    }
}

/// A group that names no field.
fn plain() -> Group {
    Group {
        module: "m".into(),
        function: "f".into(),
        fields: vec![],
        depends: vec![],
    }
}

/// The sales example's order, with the group of a stored formula and one of a field without one.
fn totals(registry: &Registry) -> (&Model, Group, Group) {
    let order = registry
        .models()
        .iter()
        .find(|m| m.id == "sales:order")
        .unwrap_or_else(|| panic!("no order"));
    let group = |formula: bool| {
        let field = order
            .fields()
            .iter()
            .find(|f| f.compute.as_ref().is_some_and(|c| c.formula.is_some()) == formula)
            .unwrap_or_else(|| panic!("no such field: {formula}"));
        Group {
            fields: vec![field.name.clone()],
            ..plain()
        }
    };
    (order, group(true), group(false))
}

#[test]
fn a_page_leaves_out_the_records_it_keeps_with_their_values() {
    let page = || Page {
        ids: vec![4, 7, 9, 12],
        current: [4, 7, 9, 12]
            .map(|id| vec![Some(Value::Int(id * 10))])
            .into(),
    };
    for (mixed, stay) in [
        (vec![], vec![4, 7, 9, 12]),
        (vec![4, 9], vec![7, 12]),
        (vec![12], vec![4, 7, 9]),
        (vec![4, 7, 9, 12], vec![]),
    ] {
        let mut left = page();
        left.leave_out(&mixed);
        assert_eq!(left.ids, stay, "{mixed:?}");
        let values: Vec<_> = stay
            .iter()
            .map(|id| vec![Some(Value::Int(id * 10))])
            .collect();
        assert_eq!(left.current, values, "{mixed:?}");
    }
}

#[test]
fn only_a_stored_compute_whose_column_was_there_before_can_keep_its_value() {
    let manifest = |fields: serde_json::Value, model: &str| -> Manifest {
        serde_json::from_value(json!({
            "format": 1,
            "module": {"name": "till", "version": "1.0.0", "framework": "^0.1", "label": "T",
                       "summary": "T"},
            "models": [{"id": model, "stable_id": 1, "label": "B", "help": "B", "fields": fields}],
        }))
        .unwrap_or_else(|e| panic!("{e}"))
    };
    let field = |name: &str, stable_id: u32, store: Option<bool>| {
        let mut f = json!({"name": name, "stable_id": stable_id, "label": "F", "help": "F",
                           "type": {"kind": "int"}});
        if let Some(store) = store {
            f["compute"] = json!({"function": "f", "store": store, "depends": []});
        }
        f
    };
    let old = manifest(
        json!([
            field("old_name", 1, Some(true)),
            field("on_read", 2, Some(false)),
            field("typed", 3, None),
        ]),
        "till:bill",
    );
    let new = manifest(
        json!([
            field("renamed", 1, Some(true)),
            field("on_read", 2, Some(true)),
            field("typed", 3, Some(true)),
            field("added", 4, Some(true)),
        ]),
        "till:invoice",
    );
    let installed = crate::record::Installed {
        id: 1,
        version: "1.0.0".into(),
        manifest_sha256: String::new(),
        manifest: old,
        logic_sha256: None,
    };
    let before = BTreeMap::from([("till".to_owned(), installed)]);
    let target = [new];
    let names = ["renamed", "typed"].map(|f| ("till:invoice".to_owned(), f.to_owned()));
    assert_eq!(had_before(&target, &before), names.into_iter().collect());
    // A tenant new to the module had nothing.
    assert_eq!(had_before(&target, &BTreeMap::new()), mixed::Had::default());
}

#[test]
fn a_formula_total_over_two_currencies_becomes_a_hold_and_any_other_throw_does_not() {
    let registry = examples();
    let rows = NonZeroU32::new(8).unwrap_or(NonZeroU32::MIN);
    // A new formula total over two currencies holds the tenant, naming its rows; its code only in
    // front counts, and only from a formula: a module's own function may throw any text.
    let thrown = |text: &str| InstallError::Logic {
        module: "sales".into(),
        function: "total".into(),
        error: zn_runtime::LogicError::new(LogicCode::Error, text),
    };
    let (order, formula, own) = totals(&registry);
    let mixed = "ZN-H871: two currencies";
    match past_limit(thrown(mixed), &formula, order, &one_row(), rows) {
        InstallError::ComputeRefused(refused) => {
            assert_eq!(
                (refused.model.as_str(), refused.rows),
                ("sales:order", Some((7, 7)))
            );
            let text = InstallError::ComputeRefused(refused).to_string();
            assert!(text.contains("sales:order row 7: "), "{text}");
        }
        e => panic!("{e}"),
    }
    for (group, text) in [(&formula, "not ZN-H871: another refusal"), (&own, mixed)] {
        let e = past_limit(thrown(text), group, order, &one_row(), rows);
        assert_eq!(e.code(), "ZN-M081", "{group:?} {text}");
    }
}

#[test]
fn an_extension_s_total_is_found_after_its_target_is_renamed() {
    let manifest = |name: &str, more: serde_json::Value| -> Manifest {
        let mut m = json!({"format": 1, "module": {"name": name, "version": "1.0.0",
                           "framework": "^0.1", "label": "T", "summary": "T"}});
        for (key, value) in more.as_object().into_iter().flatten() {
            m[key] = value.clone();
        }
        serde_json::from_value(m).unwrap_or_else(|e| panic!("{e}"))
    };
    let owner = |model: &str| {
        let fields = json!([]);
        manifest(
            "till",
            json!({"models": [{"id": model, "stable_id": 1, "label": "B", "help": "B",
                               "fields": fields}]}),
        )
    };
    let extends = |target: &str, name: &str| {
        let fields = json!([{"name": name, "stable_id": 1, "label": "F", "help": "F",
                             "type": {"kind": "int"},
                             "compute": {"function": "f", "store": true, "depends": []}}]);
        manifest(
            "fees",
            json!({"extensions": [{"target": target, "fields": fields}]}),
        )
    };
    let installed = |m: Manifest| {
        (
            m.module.name.clone(),
            crate::record::Installed {
                id: 1,
                version: "1.0.0".into(),
                manifest_sha256: String::new(),
                manifest: m,
                logic_sha256: None,
            },
        )
    };
    let before = BTreeMap::from([
        installed(owner("till:bill")),
        installed(extends("till:bill", "fees")),
    ]);
    // The owner renames its model and the extension follows, as one release.
    let target = [owner("till:invoice"), extends("till:invoice", "charges")];
    let had = [("till:invoice".to_owned(), "charges".to_owned())];
    assert_eq!(had_before(&target, &before), had.into_iter().collect());
    // A new model of the same name as the old one is another model: nothing was there.
    let mut other = owner("till:bill");
    other.models[0].stable_id = 2;
    let target = [other, extends("till:bill", "fees")];
    let renamed = BTreeMap::from([
        installed(owner("till:old")),
        installed(extends("till:old", "fees")),
    ]);
    assert_eq!(had_before(&target, &renamed), mixed::Had::default());
}
