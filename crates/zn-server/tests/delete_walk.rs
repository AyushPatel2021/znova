//! A delete's walk read page by page (`ZN_CASCADE_INLINE`, docs/decisions.md 2.2 "On the write
//! path, as built"): at any page size every row the delete reaches is noted, so every stored compute
//! that reads through it is recomputed, and nothing is left out past a page. The demo's `total` is
//! ten times the weight, plus one while the item is in a group; deleting the group empties every
//! item's `group` (`set_null`), and deleting an item deletes its notes (`cascade`). A line another
//! transaction attaches below a deleted shelf while the walk's lock waits is noted, and the walk
//! runs again (#741); a walk that changes on every try answers `409 ZN-H454` and deletes nothing,
//! the lock holds to `ZN_LOCK_CAP`, and a row moved away during the walk stays. A row another
//! transaction moves to a new owner while it is deleted, by its own delete, a run or a cascade, is
//! noted where it is then, so the new owner does not keep its amount (#997).

mod common;

use axum::http::StatusCode;
use common::shop::{MIA, shop_patched};
use common::{ACME, Result, Server, USER};
use serde_json::{Value as Json, json};
use zn_testkit::{Counts, measure};

/// Items in the deleted group: with the group itself, the walk reads six rows.
const ITEMS: i64 = 5;
const ROWS: u32 = 6;

/// A server whose delete walk reads `page` rows at a time (`None`: the default).
async fn server(page: Option<u32>) -> Result<Server> {
    let s = Server::new().await?;
    if let Some(rows) = page {
        // Before the first request, as the start sets it from `ZN_CASCADE_INLINE`.
        s.state.set_cascade_inline(rows);
    }
    Ok(s)
}

async fn totals(s: &Server, ids: &[i64]) -> Result<Vec<Json>> {
    let mut out = Vec::new();
    for id in ids {
        let (status, body) = s.get(ACME, USER, "demo:item", *id).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        out.push(body["record"]["total"].clone());
    }
    Ok(out)
}

/// Deletes a group of [`ITEMS`] items (weights 1 to 5) beside a group of one that stays, and returns
/// what the delete sent; checks every item of the deleted group lost its group and was recomputed.
async fn delete_a_group(page: Option<u32>) -> Result<Counts> {
    let s = server(page).await?;
    let group = s
        .create(ACME, USER, "demo:group", &json!({"name": "Gone"}))
        .await?;
    let kept = s
        .create(ACME, USER, "demo:group", &json!({"name": "Kept"}))
        .await?;
    let mut items = Vec::new();
    for weight in 1..=ITEMS {
        let values = json!({"title": format!("Item {weight}"), "weight": weight, "group": group});
        items.push(s.create(ACME, USER, "demo:item", &values).await?);
    }
    let other = s
        .create(
            ACME,
            USER,
            "demo:item",
            &json!({"title": "Other", "weight": 9, "group": kept}),
        )
        .await?;
    assert_eq!(
        totals(&s, &items).await?,
        [json!(11), json!(21), json!(31), json!(41), json!(51)]
    );
    let (answer, sent) = measure(s.delete(ACME, USER, "demo:group", group)).await;
    let (status, body) = answer?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        totals(&s, &items).await?,
        [json!(10), json!(20), json!(30), json!(40), json!(50)],
        "page {page:?}: every item the delete reached is recomputed"
    );
    for id in &items {
        let (_, body) = s.get(ACME, USER, "demo:item", *id).await?;
        assert_eq!(body["record"]["group"], Json::Null);
    }
    assert_eq!(
        totals(&s, &[other]).await?,
        [json!(91)],
        "the other group's item stays"
    );
    Ok(sent)
}

#[test]
fn a_delete_reaching_more_than_a_page_recomputes_every_row_it_reaches() -> Result {
    zn_sql::block_on(async {
        let default = delete_a_group(None).await?;
        // The delete with its checks and recomputes; its walk is the lock (of the roots, the rows
        // something hangs from and the rows a link targets), the declare and the first page, sent
        // together: three statements of one round trip (two before the lock, #741).
        assert_eq!((default.statements, default.round_trips), (13, 10));
        // A page one row larger than the walk still holds all of it.
        let roomy = delete_a_group(Some(ROWS + 1)).await?;
        assert_eq!(
            roomy, default,
            "a walk shorter than a page sends what the default sends"
        );
        // At the limit: a page of exactly the rows reached is full, so one more fetch finds the
        // walk done (empty): one statement and round trip more. The finished walk is parked, to be
        // closed with the transaction's next walk or its end, so no close is sent.
        let exact = delete_a_group(Some(ROWS)).await?;
        assert_eq!(
            (exact.statements, exact.round_trips),
            (default.statements + 1, default.round_trips + 1),
            "a full first page reads on: {exact} against {default}"
        );
        // One row more than a page: the second page (one row), noted on its own.
        let over = delete_a_group(Some(ROWS - 1)).await?;
        assert_eq!(
            (over.statements, over.round_trips),
            (default.statements + 1, default.round_trips + 1),
            "past a page the walk is read page by page: {over} against {default}"
        );
        // Pages of two: three fetches after the first (the last one empty).
        let small = delete_a_group(Some(2)).await?;
        assert_eq!(
            (small.statements, small.round_trips),
            (default.statements + 3, default.round_trips + 3),
            "smaller pages send more: {small} against {over}"
        );
        Ok(())
    })?
}

#[test]
fn a_cascade_past_a_page_deletes_every_row_below() -> Result {
    zn_sql::block_on(async {
        let s = server(Some(2)).await?;
        let item = s
            .create(ACME, USER, "demo:item", &json!({"title": "With notes"}))
            .await?;
        let kept = s
            .create(ACME, USER, "demo:item", &json!({"title": "Kept"}))
            .await?;
        let mut notes = Vec::new();
        for n in 0..5 {
            let values = json!({"item": item, "text": format!("note {n}")});
            notes.push(s.create(ACME, USER, "demo:note", &values).await?);
        }
        let other = s
            .create(
                ACME,
                USER,
                "demo:note",
                &json!({"item": kept, "text": "stays"}),
            )
            .await?;
        let (status, body) = s.delete(ACME, USER, "demo:item", item).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        for note in notes {
            let (status, _) = s.get(ACME, USER, "demo:note", note).await?;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "note {note} went with its item"
            );
        }
        let (status, _) = s.get(ACME, USER, "demo:note", other).await?;
        assert_eq!(status, StatusCode::OK, "another item's note stays");
        Ok(())
    })?
}

// ── Rows deleted by a cascade make owners due through a relation and a link ──

/// The shop with shelves holding lots (`sales:shelf`, `sales:lot`, `cascade`), each order line in at
/// most one lot (`lot`, `cascade`: two levels below a shelf), and orders picking lines through the
/// `ref_many` link `picks`, whose amounts the stored `picked` sums. Deleting a shelf deletes its
/// lots and their lines by cascade: an order keeps its `total` (the sum over its `lines`) and its
/// `picked` right only if the walk notes the lines it reaches.
fn shelves(sales: &mut Json) -> Result {
    let text = |name: &str, id: u32| {
        json!({"name": name, "stable_id": id, "label": name, "help": "A name",
               "type": {"kind": "string", "max": 40}, "required": true, "pii": false})
    };
    let to = |name: &str, target: &str, id: u32, required: bool| {
        json!({"name": name, "stable_id": id, "label": name, "help": "Where it is",
               "type": {"kind": "ref", "target": target, "on_delete": "cascade"},
               "required": required})
    };
    let models = sales["models"].as_array_mut().ok_or("no models")?;
    for m in models.iter_mut() {
        if m["id"] == "sales:order_line" {
            m["fields"]
                .as_array_mut()
                .ok_or("no fields")?
                .push(to("lot", "sales:lot", 6, false));
        }
        if m["id"] == "sales:order" {
            m["fields"].as_array_mut().ok_or("no fields")?.extend([
                json!({"name": "picks", "stable_id": 13, "label": "Picks", "help": "Lines picked",
                       "type": {"kind": "ref_many", "target": "sales:order_line"}}),
                json!({"name": "picked", "stable_id": 14, "label": "Picked", "help": "Sum picked",
                       "type": {"kind": "decimal", "precision": 16, "scale": 2}, "readonly": true,
                       "compute": {"function": "picked", "depends": ["picks.amount"], "store": true,
                                   "formula": {"op": "round", "scale": 2, "args": [
                                       {"op": "sum", "path": "picks", "of": {"field": "amount"}}]}}}),
            ]);
        }
    }
    models.extend([
        json!({"id": "sales:shelf", "stable_id": 50, "label": "Shelf", "help": "Holds lots",
               "fields": [text("name", 1)]}),
        json!({"id": "sales:lot", "stable_id": 51, "label": "Lot", "help": "Lines kept together",
               "fields": [text("name", 1), to("shelf", "sales:shelf", 2, true)]}),
    ]);
    let all = json!({"role": "sales:manager", "read": true, "create": true, "update": true,
                     "delete": true});
    for model in ["sales:shelf", "sales:lot"] {
        let mut entry = all.clone();
        entry["model"] = json!(model);
        sales["access"]
            .as_array_mut()
            .ok_or("no access")?
            .push(entry);
    }
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(json!("picked"));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

/// Shelves 1 and 2 with lots 1 and 2 on shelf 1 and lot 3 on shelf 2; order 1 with lines 1 to 4
/// (amounts 5, 10, 4 and 1; lines 1 to 3 in lots 1 to 3, line 4 in none), total 20; order 2 with no
/// line, picking lines 1, 2 and 3, picked 19. Both orders are Alice's; Mia (a manager) changes them.
async fn stocked(page: Option<u32>) -> Result<Server> {
    let s = stocked_capped(zn_sql::db::LOCK_CAP).await?;
    if let Some(rows) = page {
        s.state.set_cascade_inline(rows);
    }
    Ok(s)
}

/// Order `id`'s `total` and `picked`, as Mia reads them, without trailing zeros (`"20.00"` and
/// `"20"` are one value).
async fn sums(s: &Server, id: i64) -> Result<(String, String)> {
    let (status, body) = s.get(ACME, MIA, "sales:order", id).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let plain = |v: &Json| -> Result<String> {
        let text = v.as_str().ok_or_else(|| format!("not a decimal: {v}"))?;
        Ok(if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            text.to_owned()
        })
    };
    Ok((
        plain(&body["record"]["total"])?,
        plain(&body["record"]["picked"])?,
    ))
}

#[test]
fn rows_a_cascade_deletes_make_owners_due_through_children_and_links() -> Result {
    zn_sql::block_on(async {
        for page in [None, Some(2)] {
            let s = stocked(page).await?;
            assert_eq!(sums(&s, 1).await?.0, "20", "page {page:?}");
            assert_eq!(sums(&s, 2).await?.1, "19", "page {page:?}");
            // The shelf, its two lots and their two lines: five rows, more than a page of two.
            let (status, body) = s.delete(ACME, MIA, "sales:shelf", 1).await?;
            assert_eq!(status, StatusCode::NO_CONTENT, "page {page:?}: {body}");
            assert_eq!(
                sums(&s, 1).await?.0,
                "5",
                "page {page:?}: order 1 lost lines 1 and 2 (a relation)"
            );
            assert_eq!(
                sums(&s, 2).await?.1,
                "4",
                "page {page:?}: order 2's picks of lines 1 and 2 went (a link)"
            );
        }
        Ok(())
    })?
}

#[test]
fn a_write_set_deleting_several_roots_past_a_page_recomputes_every_owner() -> Result {
    zn_sql::block_on(async {
        let s = stocked(Some(2)).await?;
        let ops = json!([
            {"op": "delete", "model": "sales:shelf", "id": "1"},
            {"op": "delete", "model": "sales:shelf", "id": "2"},
        ]);
        let body = json!({ "ids": [1], "args": { "ops": ops.to_string() } });
        let (status, answer) = s
            .post(ACME, MIA, "sales:order", "actions/run_ops", &body)
            .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        // Every lot and lined lot went: order 1 keeps line 4 alone, order 2 picks nothing.
        assert_eq!(sums(&s, 1).await?.0, "1");
        assert_eq!(sums(&s, 2).await?.1, "0");
        Ok(())
    })?
}

#[test]
fn a_write_set_of_deletes_on_several_models_closes_each_walk_with_the_next() -> Result {
    zn_sql::block_on(async {
        // Each delete's walk is parked when it is done and closed in the round trip of the next
        // one's declare: a close of a walk that is not open would fail the write set. At the
        // default page every walk ends in its first page; at two, the shelf's reads on.
        for page in [None, Some(2)] {
            let s = stocked(page).await?;
            let ops = json!([
                {"op": "delete", "model": "sales:lot", "id": "3"},
                {"op": "delete", "model": "sales:shelf", "id": "1"},
                {"op": "delete", "model": "sales:order_line", "id": "4"},
                {"op": "delete", "model": "sales:shelf", "id": "2"},
            ]);
            let body = json!({ "ids": [1], "args": { "ops": ops.to_string() } });
            let (status, answer) = s
                .post(ACME, MIA, "sales:order", "actions/run_ops", &body)
                .await?;
            assert_eq!(status, StatusCode::OK, "page {page:?}: {answer}");
            // Every line went (lines 1 to 3 with their lots, line 4 on its own).
            assert_eq!(sums(&s, 1).await?.0, "0", "page {page:?}");
            assert_eq!(sums(&s, 2).await?.1, "0", "page {page:?}");
        }
        Ok(())
    })?
}

// ── a row attached below the walk while its lock waits | delete walk race (#741) ──

/// Waits until a session of `s`'s database waits for a lock while running a delete walk's lock
/// statement: one check a round trip (a `DO` block that raises while nothing waits), at most
/// 100,000 checks.
async fn walk_lock_waits(watcher: &zn_sql::admin::Admin) -> Result {
    for _ in 0..100_000 {
        let waiting = watcher
            .script(
                "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() AND pid <> pg_backend_pid() \
                 AND wait_event_type = 'Lock' AND query LIKE 'WITH \"zn$w\"%') \
                 THEN RAISE EXCEPTION 'nothing waits'; END IF; END $$",
            )
            .await;
        if waiting.is_ok() {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
    Err("the walk's lock never waited".into())
}

/// Waits until a delete's first read of a shelf, which locks it, waits: as [`walk_lock_waits`].
async fn shelf_lock_waits(watcher: &zn_sql::admin::Admin) -> Result {
    for _ in 0..100_000 {
        let waiting = watcher
            .script(
                "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() AND pid <> pg_backend_pid() \
                 AND wait_event_type = 'Lock' AND query LIKE 'SELECT %\"sales_shelf\"%FOR UPDATE%') \
                 THEN RAISE EXCEPTION 'nothing waits'; END IF; END $$",
            )
            .await;
        if waiting.is_ok() {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
    Err("the lock of the shelf never waited".into())
}

/// Deletes shelf 1 while another transaction, which ran `attach` (shelf 1's tenant is `{a}` in it)
/// and holds its key lock, commits as soon as the delete waits for it: at its walk's lock (`walk`), or
/// before it at the lock of the shelf itself; answers what the delete sent. Order 1 keeps lines 3 and 4 after it (a total of 4 + 1) and order 2's picks of
/// lines 1 and 2 go, whatever the attached rows were, as long as they hang below shelf 1 and add
/// to order 1.
async fn delete_while_attaching(attach: &str, walk: bool) -> Result<Counts> {
    let s = stocked(None).await?;
    let other = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
    other
        .script(&format!(
            "BEGIN; {}",
            attach.replace("{a}", &s.acme.0.to_string())
        ))
        .await?;
    let watcher = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
    let (deleted, committed) =
        tokio::join!(measure(s.delete(ACME, MIA, "sales:shelf", 1)), async {
            if walk {
                walk_lock_waits(&watcher).await?;
            } else {
                shelf_lock_waits(&watcher).await?;
            }
            other.script("COMMIT").await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });
    committed?;
    let (answer, counts) = deleted;
    let (status, body) = answer?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        sums(&s, 1).await?,
        ("5".to_owned(), "0".to_owned()),
        "order 1's total counts no deleted line"
    );
    assert_eq!(sums(&s, 2).await?.1, "4");
    Ok(counts)
}

#[test]
fn a_row_attached_while_the_walk_locks_is_noted_and_its_order_recomputed() -> Result {
    zn_sql::block_on(async {
        // The same delete with nothing attached: what one walk sends.
        let calm = stocked(None).await?;
        let (answer, once) = measure(calm.delete(ACME, MIA, "sales:shelf", 1)).await;
        assert_eq!(answer?.0, StatusCode::NO_CONTENT);
        // A line of order 1 (amount 7) added to lot 1, whose key lock the walk's lock waits on.
        // Nothing hangs below a line, but a link (`picks`) targets lines, so the lock takes and
        // counts them too: it counted the walk before the commit, the walk after it reads one line
        // more, and the delete walks again (#741): the first walk's close, the lock, the declare and
        // the first page in one round trip more, and its page noted again (the lines' walk back to
        // their orders and to the orders picking them, one statement and round trip each). (A true leaf needs one walk: zn-sql's
        // `a_tag_a_link_targets_is_locked_and_counted`.)
        let line = delete_while_attaching(
            "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, \
             amount, lot) VALUES ({a}, 1, 'E', 1, 7, 7, 1)",
            true,
        )
        .await?;
        assert_eq!(
            (line.statements, line.round_trips),
            (once.statements + 6, once.round_trips + 3),
            "a line attached: {line} against {once}"
        );
        // A new lot on shelf 1 with a line of order 1 in it: the delete locks the shelf before it
        // walks (#997), so it waits there, and its one walk, read after the commit, finds the lot
        // and the line. Nothing more is sent.
        let below = delete_while_attaching(
            "WITH l AS (INSERT INTO sales_lot (tenant_id, name, shelf) VALUES ({a}, 'L4', 1) \
             RETURNING id) INSERT INTO sales_order_line (tenant_id, \"order\", description, \
             quantity, price, amount, lot) SELECT {a}, 1, 'E', 1, 7, 7, id FROM l",
            false,
        )
        .await?;
        assert_eq!(
            (below.statements, below.round_trips),
            (once.statements, once.round_trips),
            "a lot attached: {below} against {once}"
        );
        Ok(())
    })?
}

// ── the lock cap, a walk that never settles, a leaf moved during the walk | delete walk race (#741) ──

/// [`stocked`]'s rows on a server whose lock cap (`ZN_LOCK_CAP`) is `cap`.
async fn stocked_capped(cap: u32) -> Result<Server> {
    let s = shop_patched(cap, &shelves).await?;
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_shelf (tenant_id, name) VALUES ({a}, 'Gone'), ({a}, 'Kept');
         INSERT INTO sales_lot (tenant_id, name, shelf) VALUES ({a}, 'L1', 1), ({a}, 'L2', 1),
           ({a}, 'L3', 2);
         INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state, total,
           picked) VALUES ({a}, 'P1', 1, 1, 1, 'draft', 20, 0), ({a}, 'P2', 1, 1, 1, 'draft', 0, 19);
         INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount, lot)
           VALUES ({a}, 1, 'A', 1, 5, 5, 1), ({a}, 1, 'B', 1, 10, 10, 2), ({a}, 1, 'C', 1, 4, 4, 3),
           ({a}, 1, 'D', 1, 1, 1, NULL);
         INSERT INTO sales_order__picks (tenant_id, source, target) VALUES ({a}, 2, 1), ({a}, 2, 2),
           ({a}, 2, 3);"
    ))
    .await?;
    Ok(s)
}

#[test]
fn the_walk_locks_up_to_the_lock_cap_and_reads_unlocked_past_it() -> Result {
    zn_sql::block_on(async {
        let calm = stocked(None).await?;
        let (answer, once) = measure(calm.delete(ACME, MIA, "sales:shelf", 1)).await;
        assert_eq!(answer?.0, StatusCode::NO_CONTENT);
        // Deleting shelf 1, the lock's tags hold five rows (the shelf, lots 1 and 2, and lines 1 and
        // 2, which a link targets): at a cap of five they are locked and checked, at four the walk
        // is read as it is, and only the lines of its page, whose `order` names an owner, are locked
        // before they are noted (#997): one statement and round trip more. Either way every owner is
        // recomputed.
        for (cap, more) in [(5, 0), (4, 1), (1, 1)] {
            let s = stocked_capped(cap).await?;
            let (answer, sent) = measure(s.delete(ACME, MIA, "sales:shelf", 1)).await;
            let (status, body) = answer?;
            assert_eq!(status, StatusCode::NO_CONTENT, "cap {cap}: {body}");
            assert_eq!(
                (sent.statements, sent.round_trips),
                (once.statements + more, once.round_trips + more),
                "cap {cap}: {sent} against {once}"
            );
            assert_eq!(sums(&s, 1).await?.0, "5", "cap {cap}");
            assert_eq!(sums(&s, 2).await?.1, "4", "cap {cap}");
        }
        Ok(())
    })?
}

/// [`shelves`] with bins (`sales:bin`) that hold bins (`parent`, `cascade`): a walk below a bin
/// follows the bins to any depth (the recursive form).
fn bins(sales: &mut Json) -> Result {
    shelves(sales)?;
    sales["models"].as_array_mut().ok_or("no models")?.push(
        json!({"id": "sales:bin", "stable_id": 52, "label": "Bin", "help": "Holds bins",
                     "fields": [
            {"name": "name", "stable_id": 1, "label": "Name", "help": "A name",
             "type": {"kind": "string", "max": 40}, "required": true, "pii": false},
            {"name": "parent", "stable_id": 2, "label": "Parent", "help": "The bin it is in",
             "type": {"kind": "ref", "target": "sales:bin", "on_delete": "cascade"},
             "required": false}]}),
    );
    sales["access"].as_array_mut().ok_or("no access")?.push(
        json!({"role": "sales:manager", "model": "sales:bin", "read": true,
                     "create": true, "update": true, "delete": true}),
    );
    Ok(())
}

/// Waits until the session running a delete walk's lock statement is blocked by the session named
/// `name` (its `application_name`): one check a round trip, at most 100,000 checks.
async fn walk_lock_blocked_by(watcher: &zn_sql::admin::Admin, name: &str) -> Result {
    let check = format!(
        "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stat_activity w \
         JOIN pg_stat_activity b ON b.pid = ANY (pg_blocking_pids(w.pid)) \
         WHERE w.datname = current_database() AND w.query LIKE 'WITH \"zn$w\"%' \
         AND b.application_name = '{name}') THEN RAISE EXCEPTION 'not blocked'; END IF; END $$"
    );
    for _ in 0..100_000 {
        if watcher.script(&check).await.is_ok() {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
    Err(format!("the walk's lock was never blocked by {name}").into())
}

#[test]
fn a_walk_that_changes_on_every_try_answers_409_and_deletes_nothing() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &bins).await?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_bin (tenant_id, name) VALUES ({a}, 'P');
             INSERT INTO sales_bin (tenant_id, name, parent) VALUES ({a}, 'O', 1)"
        ))
        .await?;
        // Five other sessions, each attaching one bin in its own transaction: `t1` and `t2` below
        // O, `t3` and `t4` below A (`t1`'s bin), `t5` below C (`t3`'s bin). None below P itself: the
        // delete locks the bin it names before it walks (#997), so it would wait there instead.
        let mut t = Vec::new();
        for n in 1..=5 {
            let session = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
            session
                .script(&format!("SET application_name = 'zn_attach_{n}'"))
                .await?;
            t.push(session);
        }
        let [t1, t2, t3, t4, t5] = &t[..] else {
            return Err("five sessions".into());
        };
        let attach = |name: &str, below: &str| {
            format!(
                "BEGIN; INSERT INTO sales_bin (tenant_id, name, parent) SELECT {a}, '{name}', id \
                 FROM sales_bin WHERE tenant_id = {a} AND name = '{below}'"
            )
        };
        t1.script(&attach("A", "O")).await?;
        let watcher = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
        let request = axum::http::Request::builder()
            .method(axum::http::Method::DELETE)
            .uri("/api/v1/models/sales:bin/records/1")
            .header(axum::http::header::HOST, ACME)
            .header("x-test-user", MIA)
            .body(axum::body::Body::empty())?;
        // Each walk's lock waits on a key lock below it, and the bin under that lock is committed
        // while it waits, so the lock counts the walk without it and the walk after it reads it:
        // walk 1 waits on O (`t1`, then `t2`, which joined), so `t3` can take A before walk 2
        // locks it; walk 2 waits on A (`t3`, then `t4`), so `t5` can take C; walk 3 waits on C.
        let (deleted, raced) = tokio::join!(measure(s.send(request)), async {
            walk_lock_blocked_by(&watcher, "zn_attach_1").await?;
            t2.script(&attach("B", "O")).await?;
            t1.script("COMMIT").await?;
            walk_lock_blocked_by(&watcher, "zn_attach_2").await?;
            t3.script(&attach("C", "A")).await?;
            t2.script("COMMIT").await?;
            walk_lock_blocked_by(&watcher, "zn_attach_3").await?;
            t4.script(&attach("D", "A")).await?;
            t3.script("COMMIT").await?;
            walk_lock_blocked_by(&watcher, "zn_attach_4").await?;
            t5.script(&attach("E", "C")).await?;
            t4.script("COMMIT").await?;
            walk_lock_blocked_by(&watcher, "zn_attach_5").await?;
            t5.script("COMMIT").await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });
        raced?;
        let (answer, sent) = deleted;
        let (status, headers, body) = answer?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "ZN-H454", "{body}");
        assert_eq!(
            headers
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
        // Three walks, each its lock, declare and first page in one round trip, the second and the
        // third with the close of the walk before: eleven statements in three round trips (no
        // bin's change makes anything due, so no notes); the rest of the request in four.
        assert_eq!((sent.statements, sent.round_trips), (16, 7), "{sent}");
        // Rolled back: P, O and every bin attached below it are there.
        let (status, body) = s.get(ACME, MIA, "sales:bin", 1).await?;
        assert_eq!(status, StatusCode::OK, "the root is kept: {body}");
        let (status, body) = s
            .post(
                ACME,
                MIA,
                "sales:bin",
                "search",
                &json!({"fields": ["name"]}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mut names: Vec<String> = body["records"]
            .as_array()
            .ok_or("no records")?
            .iter()
            .filter_map(|r| r["name"].as_str().map(str::to_owned))
            .collect();
        names.sort();
        assert_eq!(names, ["A", "B", "C", "D", "E", "O", "P"]);
        // Nothing of the delete holds a lock now: a bin attaches below P at once.
        s.owner(&format!(
            "SET lock_timeout = '1s'; INSERT INTO sales_bin (tenant_id, name, parent) VALUES ({a}, 'F', 1)"
        ))
        .await?;
        Ok(())
    })?
}

#[test]
fn a_leaf_moved_to_another_parent_during_the_walk_stays_and_its_owners_are_recomputed() -> Result {
    zn_sql::block_on(async {
        // Line 1 (amount 5, in lot 1 on shelf 1) has nothing below it, but the walk's lock takes it:
        // a link targets lines, and its order is an owner the walk did not reach it by. Another
        // transaction moves it to lot 3 (shelf 2) and holds it while the delete runs: the lock waits
        // on it, the move commits, and the walk read after it no longer finds it below lot 1, so it
        // tallies one row less than the lock did and the delete walks again. Line 1 stays, in
        // lot 3, and both orders are recomputed from what is there.
        let s = stocked(None).await?;
        let mover = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
        mover
            .script(
                "SET application_name = 'zn_mover'; BEGIN; \
                 UPDATE sales_order_line SET lot = 3 WHERE id = 1",
            )
            .await?;
        let watcher = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
        let waits = "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stat_activity w \
                     JOIN pg_stat_activity b ON b.pid = ANY (pg_blocking_pids(w.pid)) \
                     WHERE w.datname = current_database() AND b.application_name = 'zn_mover') \
                     THEN RAISE EXCEPTION 'not blocked'; END IF; END $$";
        let (deleted, committed) = tokio::join!(s.delete(ACME, MIA, "sales:shelf", 1), async {
            let mut blocked = false;
            for _ in 0..100_000 {
                if watcher.script(waits).await.is_ok() {
                    blocked = true;
                    break;
                }
                tokio::task::yield_now().await;
            }
            mover.script("COMMIT").await?;
            if blocked {
                Ok::<(), Box<dyn std::error::Error>>(())
            } else {
                Err("the delete never waited on the moved line".into())
            }
        });
        committed?;
        let (status, body) = deleted?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (status, body) = s.get(ACME, MIA, "sales:order_line", 1).await?;
        assert_eq!(status, StatusCode::OK, "line 1 stays: {body}");
        assert_eq!(body["record"]["lot"], 3, "{body}");
        // Order 1 keeps lines 1, 3 and 4 (5 + 4 + 1); order 2 picks lines 1 and 3 (5 + 4).
        assert_eq!(sums(&s, 1).await?.0, "10");
        assert_eq!(sums(&s, 2).await?.1, "9");
        Ok(())
    })?
}

// ── a link row added during the delete | link rows attached during a walk (#741) ──

/// Deletes `model` record `id` while another session, which added order 1's pick of line `line`
/// and raised order 1's `picked` by `amount` (as the record API's write of that pick would), holds
/// its key lock on the line; commits as soon as the delete waits on it. The pick goes with the line
/// by the database's cascade: the delete must note it, so order 1's `picked` is recomputed to what
/// is left.
async fn delete_while_picking(model: &str, id: i64, line: i64, amount: i64) -> Result<Server> {
    let s = stocked(None).await?;
    let a = s.acme.0;
    let picker = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
    picker
        .script(&format!(
            "SET application_name = 'zn_picker'; BEGIN; \
             UPDATE sales_order SET picked = picked + {amount} WHERE tenant_id = {a} AND id = 1; \
             INSERT INTO sales_order__picks (tenant_id, source, target) VALUES ({a}, 1, {line})"
        ))
        .await?;
    let watcher = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
    let waits = "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stat_activity w \
                 JOIN pg_stat_activity b ON b.pid = ANY (pg_blocking_pids(w.pid)) \
                 WHERE w.datname = current_database() AND b.application_name = 'zn_picker') \
                 THEN RAISE EXCEPTION 'not blocked'; END IF; END $$";
    let (deleted, committed) = tokio::join!(s.delete(ACME, MIA, model, id), async {
        let mut blocked = false;
        for _ in 0..100_000 {
            if watcher.script(waits).await.is_ok() {
                blocked = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        picker.script("COMMIT").await?;
        if blocked {
            Ok::<(), Box<dyn std::error::Error>>(())
        } else {
            Err("the delete never waited on the pick".into())
        }
    });
    committed?;
    let (status, body) = deleted?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    Ok(s)
}

#[test]
fn a_link_added_to_a_deleted_row_during_the_delete_is_noted() -> Result {
    zn_sql::block_on(async {
        // Rule 17: line 4 deleted with nothing attached. Nothing hangs below a line, so no walk is
        // sent, and nothing more for the link that targets lines: the read that finds the record
        // locks it, so no pick is added to it after that (#997).
        let calm = stocked(None).await?;
        let (answer, alone) = measure(calm.delete(ACME, MIA, "sales:order_line", 4)).await;
        assert_eq!(answer?.0, StatusCode::NO_CONTENT);
        assert_eq!((alone.statements, alone.round_trips), (16, 15), "{alone}");
        // Line 2 (amount 10) is a leaf of shelf 1's walk; a link targets lines, so the walk's lock
        // takes it and the pick waits for it, then the walk's notes find the pick. Before, the pick
        // committed while the cascade waited on it and went unnoted: order 1 kept a `picked` of 10.
        let s = delete_while_picking("sales:shelf", 1, 2, 10).await?;
        assert_eq!(
            sums(&s, 1).await?,
            ("5".to_owned(), "0".to_owned()),
            "order 1 picks nothing that is left"
        );
        // Line 4 (amount 1) deleted on its own: the read that finds it locks it, so it waits for the
        // pick, and its note, a later statement, finds the pick.
        let s = delete_while_picking("sales:order_line", 4, 4, 1).await?;
        assert_eq!(sums(&s, 1).await?, ("19".to_owned(), "0".to_owned()));
        Ok(())
    })?
}

/// A delete below a bin that holds bins is charged for each bin its walk reaches once (#743): the
/// recursive walk lists the descendants under the root's own tag, and the root once.
#[test]
fn a_self_referencing_walk_charges_each_descendant_once() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &bins).await?;
        let a = s.acme.0;
        // P (1) holds A (2) and B (3), A holds C (4); Q (5) is apart.
        s.owner(&format!(
            "INSERT INTO sales_bin (tenant_id, name) VALUES ({a}, 'P');
             INSERT INTO sales_bin (tenant_id, name, parent) VALUES ({a}, 'A', 1), ({a}, 'B', 1);
             INSERT INTO sales_bin (tenant_id, name, parent) VALUES ({a}, 'C', 2);
             INSERT INTO sales_bin (tenant_id, name) VALUES ({a}, 'Q')"
        ))
        .await?;
        let before = s.state.writes().stats().rows;
        let (status, body) = s.delete(ACME, MIA, "sales:bin", 1).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            s.state.writes().stats().rows - before,
            4,
            "P and its three bins"
        );
        let (status, _) = s.get(ACME, MIA, "sales:bin", 5).await?;
        assert_eq!(status, StatusCode::OK, "Q stays");
        Ok(())
    })?
}

/// The rows a delete's walk empties by `set_null` are charged with the root (#743): deleting a group
/// of five items charges the group and the five items whose `group` it empties.
#[test]
fn a_deletes_set_null_rows_are_charged_with_it() -> Result {
    zn_sql::block_on(async {
        let s = server(None).await?;
        let group = s
            .create(ACME, USER, "demo:group", &json!({"name": "Gone"}))
            .await?;
        for weight in 1..=ITEMS {
            let values =
                json!({"title": format!("Item {weight}"), "weight": weight, "group": group});
            s.create(ACME, USER, "demo:item", &values).await?;
        }
        let before = s.state.writes().stats().rows;
        let (status, body) = s.delete(ACME, USER, "demo:group", group).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            s.state.writes().stats().rows - before,
            u64::from(ROWS),
            "the group and the five items it empties"
        );
        Ok(())
    })?
}

// ── A row another transaction moves while it is deleted | docs/decisions.md 2.2, #997 ──

/// Products (`sales:product`) with a stored `sold`, the sum of the amounts of the order lines naming
/// them (`product`, `set_null`): a line has two owners, its order and its product.
fn products(sales: &mut Json) -> Result {
    let models = sales["models"].as_array_mut().ok_or("no models")?;
    models
        .iter_mut()
        .find(|m| m["id"] == "sales:order_line")
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no line")?
        .push(
            json!({"name": "product", "stable_id": 7, "label": "Product", "help": "What is sold",
                   "type": {"kind": "ref", "target": "sales:product", "on_delete": "set_null"}}),
        );
    models.push(
        json!({"id": "sales:product", "stable_id": 53, "label": "Product", "help": "Something sold",
               "fields": [
            {"name": "name", "stable_id": 1, "label": "Name", "help": "Its name",
             "type": {"kind": "string", "max": 40}, "required": true, "pii": false},
            {"name": "lines", "stable_id": 2, "label": "Lines", "help": "The lines selling it",
             "type": {"kind": "children", "target": "sales:order_line", "inverse": "product"}},
            {"name": "sold", "stable_id": 3, "label": "Sold", "help": "The sum of its lines",
             "type": {"kind": "decimal", "precision": 16, "scale": 2}, "readonly": true,
             "compute": {"function": "sold", "depends": ["lines.amount"], "store": true,
                         "formula": {"op": "round", "scale": 2, "args": [
                             {"op": "sum", "path": "lines", "of": {"field": "amount"}}]}}}]}),
    );
    sales["access"].as_array_mut().ok_or("no access")?.push(
        json!({"role": "sales:manager", "model": "sales:product", "read": true,
                     "create": true, "update": true, "delete": true}),
    );
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(json!("sold"));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

/// The shop with [`products`], a delete rule on the lines when `rule` names its filter, and a lock cap
/// of `cap`. Orders 1 to 3 are Mia's: order 1 with lines 1 (5) and 2 (10), both of product 1, order 2
/// with line 3 (4) of product 2, order 3 with none. Their totals are 15, 4 and 0, the products' sums
/// 15 and 4.
async fn selling(cap: u32, rule: Option<&Json>) -> Result<Server> {
    let s = shop_patched(cap, &|sales| {
        products(sales)?;
        if let Some(filter) = rule {
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "lines_deleted", "model": "sales:order_line", "filter": filter,
                    "ops": { "delete": true },
                }));
        }
        Ok(())
    })
    .await?;
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_product (tenant_id, name, sold) VALUES ({a}, 'First', 15), ({a}, 'Second', 4);
         INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state, total)
           VALUES ({a}, 'P1', 1, 1, 3, 'draft', 15), ({a}, 'P2', 1, 1, 3, 'draft', 4),
           ({a}, 'P3', 1, 1, 3, 'draft', 0);
         INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount, product)
           VALUES ({a}, 1, 'A', 1, 5, 5, 1), ({a}, 1, 'B', 1, 10, 10, 1), ({a}, 2, 'C', 1, 4, 4, 2);"
    ))
    .await?;
    Ok(s)
}

/// Line 1 moved from order 1 to order 2, with both totals, as the record API's write of it stores them.
const TO_ORDER_2: &str = "UPDATE sales_order_line SET \"order\" = 2 WHERE id = 1; \
    UPDATE sales_order SET total = total - 5 WHERE id = 1; \
    UPDATE sales_order SET total = total + 5 WHERE id = 2";

/// Line 1 moved from product 1 to product 2, with both sums.
const TO_PRODUCT_2: &str = "UPDATE sales_order_line SET product = 2 WHERE id = 1; \
    UPDATE sales_product SET sold = sold - 5 WHERE id = 1; \
    UPDATE sales_product SET sold = sold + 5 WHERE id = 2";

/// Runs `write` while another session holds what `change` changed, and commits that session once the
/// write waits for a row: a count of looks, not a clock.
async fn while_moving<T>(
    s: &Server,
    change: &str,
    write: impl std::future::Future<Output = T>,
) -> Result<T> {
    let mover = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
    mover.script(&format!("BEGIN; {change}")).await?;
    let (answer, waited) = tokio::join!(write, async {
        let mut waited = false;
        for _ in 0..2_000 {
            if common::someone_waits_for_a_row(s).await {
                waited = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        mover.script("COMMIT").await?;
        Ok::<bool, Box<dyn std::error::Error>>(waited)
    });
    if waited? {
        Ok(answer)
    } else {
        Err("the delete never waited on the moved row".into())
    }
}

/// Checks the orders' totals and the products' sums, each in id order, as Postgres arrays.
async fn holding(s: &Server, totals: &str, sold: &str, what: &str) {
    let cond = format!(
        "(SELECT array_agg(total ORDER BY id) = '{totals}' FROM sales_order) AND \
         (SELECT array_agg(sold ORDER BY id) = '{sold}' FROM sales_product)"
    );
    assert!(common::settle::holds(s, &cond).await, "{what}: {cond}");
}

#[test]
fn a_line_moved_while_it_is_deleted_leaves_the_new_order_right() -> Result {
    zn_sql::block_on(async {
        let s = selling(zn_sql::db::LOCK_CAP, None).await?;
        let delete = s.delete(ACME, MIA, "sales:order_line", 1);
        let (status, body) = while_moving(&s, TO_ORDER_2, delete).await??;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        // Order 2 got the line's 5 from the move and gives them back with the line.
        holding(&s, "{10,4,0}", "{10,4}", "one delete").await;
        Ok(())
    })?
}

/// A run of deletes skips the held line, gives its locks back and goes op by op, so each delete waits
/// for its own line as above.
#[test]
fn a_line_moved_while_a_run_deletes_it_leaves_the_new_order_right() -> Result {
    zn_sql::block_on(async {
        let s = selling(zn_sql::db::LOCK_CAP, None).await?;
        let line =
            |id: i64| json!({"op": "delete", "model": "sales:order_line", "id": id.to_string()});
        let ops = json!([line(1), line(2)]);
        // Run on order 3, which the move does not touch.
        let body = json!({ "ids": [3], "args": { "ops": ops.to_string() } });
        let set = s.post(ACME, MIA, "sales:order", "actions/run_ops", &body);
        let (status, body) = while_moving(&s, TO_ORDER_2, set).await??;
        assert_eq!(status, StatusCode::OK, "{body}");
        holding(&s, "{0,4,0}", "{0,4}", "a run").await;
        Ok(())
    })?
}

/// The line goes with its order by cascade, and its product changes meanwhile: the walk's lock takes
/// it, past the lock cap page by page, and its note then finds the product it has now.
#[test]
fn a_line_that_changes_its_product_while_its_order_is_deleted_leaves_the_new_product_right()
-> Result {
    zn_sql::block_on(async {
        // The order, then its two lines beside it: three rows, so a cap of three holds them in the
        // lock statement, and two or one leaves the lines to their pages.
        for (cap, page) in [
            (zn_sql::db::LOCK_CAP, None),
            (3, None),
            (2, None),
            (2, Some(1)),
            (1, None),
        ] {
            let s = selling(cap, None).await?;
            if let Some(rows) = page {
                s.state.set_cascade_inline(rows);
            }
            let delete = s.delete(ACME, MIA, "sales:order", 1);
            let (status, body) = while_moving(&s, TO_PRODUCT_2, delete).await??;
            assert_eq!(status, StatusCode::NO_CONTENT, "cap {cap}: {body}");
            let what = format!("cap {cap}, page {page:?}");
            holding(&s, "{4,0}", "{0,4}", &what).await;
        }
        Ok(())
    })?
}

/// The same for a line whose order changes while the shelf it is on goes, two levels above it. Here
/// even the rows the walk always locks are past a cap of four (the shelf, two lots and two lines).
#[test]
fn a_line_that_changes_its_order_while_its_shelf_is_deleted_leaves_the_new_order_right() -> Result {
    zn_sql::block_on(async {
        for cap in [zn_sql::db::LOCK_CAP, 5, 4, 1] {
            let s = stocked_capped(cap).await?;
            let delete = s.delete(ACME, MIA, "sales:shelf", 1);
            let (status, body) = while_moving(&s, TO_ORDER_2, delete).await??;
            assert_eq!(status, StatusCode::NO_CONTENT, "cap {cap}: {body}");
            assert_eq!(sums(&s, 1).await?.0, "5", "cap {cap}");
            assert_eq!(
                sums(&s, 2).await?,
                ("0".to_owned(), "4".to_owned()),
                "cap {cap}"
            );
        }
        Ok(())
    })?
}

/// Rule 17: nothing more while the lines fit the cap beside the order; past it one statement and round
/// trip for each page holding lines.
#[test]
fn past_the_cap_each_page_locks_its_lines_before_it_notes_them() -> Result {
    zn_sql::block_on(async {
        let deleted = async |cap: u32, page: Option<u32>| -> Result<Counts> {
            let s = selling(cap, None).await?;
            if let Some(rows) = page {
                s.state.set_cascade_inline(rows);
            }
            let (answer, sent) = measure(s.delete(ACME, MIA, "sales:order", 1)).await;
            let (status, body) = answer?;
            assert_eq!(status, StatusCode::NO_CONTENT, "cap {cap}: {body}");
            holding(&s, "{4,0}", "{0,4}", &format!("cap {cap}")).await;
            Ok(sent)
        };
        let whole = deleted(zn_sql::db::LOCK_CAP, None).await?;
        assert_eq!(deleted(3, None).await?, whole, "at the cap");
        // One page of three rows: both lines in one statement. Pages of one row: a statement a line.
        for (page, pages) in [(None, 1), (Some(1), 2)] {
            let fits = deleted(3, page).await?;
            let past = deleted(2, page).await?;
            assert_eq!(
                (past.statements, past.round_trips),
                (fits.statements + pages, fits.round_trips + pages),
                "page {page:?}: {past} against {fits}"
            );
        }
        Ok(())
    })?
}

/// A rule on the line's order is judged on the order the line has after the wait. Postgres rechecks the
/// waiting read against the order it joined before the wait, which the line has left, so that read
/// misses and a second one, a new statement, decides.
#[test]
fn a_moved_line_is_judged_by_a_rule_on_its_new_order() -> Result {
    zn_sql::block_on(async {
        let mine = json!(["order.salesperson", "=", { "$ctx": "user" }]);
        let s = selling(zn_sql::db::LOCK_CAP, Some(&mine)).await?;
        let delete = s.delete(ACME, MIA, "sales:order_line", 1);
        let (status, body) = while_moving(&s, TO_ORDER_2, delete).await??;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "both orders are Mia's: {body}"
        );
        holding(&s, "{10,4,0}", "{10,4}", "under a rule").await;
        Ok(())
    })?
}

/// Moved to an order the rule does not allow, the line answers as one that is not there: the same answer
/// after the same statements. The second read is sent for every id that misses under a rule reading
/// another table, and only then.
#[test]
fn a_record_moved_out_of_scope_while_deleted_reads_missing() -> Result {
    zn_sql::block_on(async {
        let of =
            async |s: &Server, model: &str, id: i64| -> Result<((StatusCode, Json), (u32, u32))> {
                let (answer, sent) = measure(s.delete(ACME, MIA, model, id)).await;
                let (status, mut body) = answer?;
                if let Some(text) = body["message"].as_str() {
                    body["message"] = json!(text.replace(&format!("record {id} "), "record ? "));
                }
                body["request"] = Json::Null;
                Ok(((status, body), (sent.statements, sent.round_trips)))
            };
        let gone = async |s: &Server, id: i64| of(s, "sales:order_line", id).await;
        let missing = 999_999;
        let mine = json!(["order.salesperson", "=", { "$ctx": "user" }]);
        let s = selling(zn_sql::db::LOCK_CAP, Some(&mine)).await?;
        s.owner("UPDATE sales_order SET salesperson = 1 WHERE id = 2")
            .await?;
        // The caches warm.
        gone(&s, missing).await?;
        let (answer, sent) = gone(&s, missing).await?;
        assert_eq!(answer.0, StatusCode::NOT_FOUND, "{}", answer.1);
        let moved = while_moving(&s, TO_ORDER_2, gone(&s, 1)).await??;
        assert_eq!(moved, (answer.clone(), sent), "moved out of scope");
        assert_eq!(gone(&s, 3).await?, (answer, sent), "never in it");
        holding(&s, "{10,9,0}", "{15,4}", "nothing deleted").await;

        // An order follows nothing and its delete rule (not a confirmed one) reads the order alone: it is
        // judged on the row the lock waited for, in one read.
        let order = async |id: i64| of(&s, "sales:order", id).await;
        order(missing).await?;
        let (answer, once) = order(missing).await?;
        assert_eq!(
            sent,
            (once.0 + 1, once.1 + 1),
            "one read more under the rule on the order"
        );
        let confirmed = "UPDATE sales_order SET state = 'confirmed' WHERE id = 1";
        let left = while_moving(&s, confirmed, order(1)).await??;
        assert_eq!(left, (answer, once), "confirmed out of scope");
        Ok(())
    })?
}

/// Accepted (decisions 2.2): a set that changes one line and deletes another of the same order, under a
/// rule on the order's total, settles the order before it locks the second line. A session that holds
/// that line and then wants the order waits for the set and the set for it: the set answers
/// `409 ZN-H454` with `Retry-After` and writes nothing.
#[test]
fn a_delete_that_deadlocks_with_a_move_answers_409_and_writes_nothing() -> Result {
    zn_sql::block_on(async {
        let over = json!(["order.total", ">", "2"]);
        let s = selling(zn_sql::db::LOCK_CAP, Some(&over)).await?;
        let mover = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
        // The mover never gives way: its own look for a deadlock comes long after the set's.
        mover
            .script(
                "SET deadlock_timeout = '60s'; BEGIN; \
                 UPDATE sales_order_line SET \"order\" = 2 WHERE id = 2",
            )
            .await?;
        let ops = json!([
            {"op": "update", "model": "sales:order_line", "id": "1", "values": {"quantity": "2"}},
            {"op": "delete", "model": "sales:order_line", "id": "2"},
        ]);
        let body = json!({ "ids": [3], "args": { "ops": ops.to_string() } });
        let request = axum::http::Request::builder()
            .method(axum::http::Method::POST)
            .uri("/api/v1/models/sales:order/actions/run_ops")
            .header(axum::http::header::HOST, ACME)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header("x-test-user", MIA)
            .body(axum::body::Body::from(body.to_string()))?;
        let (answer, waited) = tokio::join!(s.send(request), async {
            let mut waits = false;
            for _ in 0..2_000 {
                if common::someone_waits_for_a_row(&s).await {
                    waits = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            // Order 1 is the set's until it ends: this waits for it, and closes the circle.
            mover
                .script("UPDATE sales_order SET total = total - 10 WHERE id = 1; COMMIT")
                .await?;
            Ok::<bool, Box<dyn std::error::Error>>(waits)
        });
        assert!(waited?, "the set waits for line 2");
        let (status, headers, body) = answer?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "ZN-H454", "{body}");
        assert_eq!(
            headers
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
        let kept = "(SELECT count(*) = 3 FROM sales_order_line) AND \
                    (SELECT quantity = 1 FROM sales_order_line WHERE id = 1)";
        assert!(common::settle::holds(&s, kept).await, "nothing written");
        Ok(())
    })?
}

fn zz_psql(s: &Server, sql: &str) -> Result<String> {
    let out = std::process::Command::new("psql")
        .args([s.db.owner_url(), "-AtX", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

#[test]
fn zz_measure_a_large_delete() -> Result {
    let number = |name: &str, or: u32| -> u32 {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(or)
    };
    let (cap, lines) = (number("ZZ_CAP", 10_000), number("ZZ_LINES", 100_000));
    zn_sql::block_on(async {
        let s = stocked_capped(cap).await?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_lot (tenant_id, name, shelf) SELECT {a}, 'M' || n, 1 FROM generate_series(1, 100) n;
             INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state, total, picked)
               SELECT {a}, 'M' || n, 1, 1, 1, 'draft', 0, 0 FROM generate_series(1, 1000) n;
             INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount, lot)
               SELECT {a}, 3 + n % 1000, 'M', 1, 1, 1, 4 + n % 100 FROM generate_series(1, {lines}) n"
        ))
        .await?;
        zz_psql(&s, "VACUUM ANALYZE")?;
        zz_psql(&s, "CHECKPOINT")?;
        // The first delete of a server warms its caches: a shelf of its own.
        let (status, body) = s.delete(ACME, MIA, "sales:shelf", 2).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let from = zz_psql(&s, "SELECT pg_current_wal_insert_lsn()")?;
        let start = std::time::Instant::now();
        let (answer, sent) = measure(s.delete(ACME, MIA, "sales:shelf", 1)).await;
        let ms = start.elapsed().as_millis();
        let wal = zz_psql(
            &s,
            &format!("SELECT pg_current_wal_insert_lsn() - '{from}'::pg_lsn"),
        )?;
        let (status, body) = answer?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(zz_psql(&s, "SELECT count(*) FROM sales_order_line")?, "1");
        println!("ZZ cap {cap} lines {lines}: {ms} ms, {wal} WAL bytes, {sent}");
        Ok(())
    })?
}
