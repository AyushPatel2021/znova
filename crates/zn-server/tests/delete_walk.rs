//! A delete's walk read page by page (`ZN_CASCADE_INLINE`, docs/decisions.md 2.2 "On the write
//! path, as built"): at any page size every row the delete reaches is noted, so every stored compute
//! that reads through it is recomputed, and nothing is left out past a page. The demo's `total` is
//! ten times the weight, plus one while the item is in a group; deleting the group empties every
//! item's `group` (`set_null`), and deleting an item deletes its notes (`cascade`). A line another
//! transaction attaches below a deleted shelf while the walk's lock waits is noted, and the walk
//! runs again (#741).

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
        // The delete with its checks and recomputes; its walk is the lock of every row it reaches,
        // the declare and the first page, sent together: three statements of one round trip (two
        // before the lock, #741).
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
    let s = shop_patched(zn_sql::db::LOCK_CAP, &shelves).await?;
    if let Some(rows) = page {
        s.state.set_cascade_inline(rows);
    }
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

/// Deletes shelf 1 while another transaction, which ran `attach` (shelf 1's tenant is `{a}` in it)
/// and holds its key lock, commits as soon as the delete's walk lock waits for it; answers what the
/// delete sent. Order 1 keeps lines 3 and 4 after it (a total of 4 + 1) and order 2's picks of
/// lines 1 and 2 go, whatever the attached rows were, as long as they hang below shelf 1 and add
/// to order 1.
async fn delete_while_attaching(attach: &str) -> Result<Counts> {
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
            walk_lock_waits(&watcher).await?;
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
        // A line of order 1 (amount 7) added to lot 1, whose key lock the walk's lock waits on: a
        // line is a leaf of this walk (nothing is walked below it), so the declare after the lock,
        // whose snapshot follows the commit, reads it, and one walk is enough.
        let leaf = delete_while_attaching(
            "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, \
             amount, lot) VALUES ({a}, 1, 'E', 1, 7, 7, 1)",
        )
        .await?;
        assert_eq!(
            (leaf.statements, leaf.round_trips),
            (once.statements, once.round_trips),
            "a leaf attached: {leaf} against {once}"
        );
        // A new lot on shelf 1 with a line of order 1 in it: the walk's lock waits on shelf 1,
        // then counts the walk it read before the commit, without that lot; the walk after it
        // reads one lot more than the lock counted, so the delete walks again (#741): the first
        // walk's close, the lock, the declare and the first page in one round trip more, and its
        // page noted again (the lines' walk back to their orders and to the orders picking them,
        // one statement and round trip each).
        let below = delete_while_attaching(
            "WITH l AS (INSERT INTO sales_lot (tenant_id, name, shelf) VALUES ({a}, 'L4', 1) \
             RETURNING id) INSERT INTO sales_order_line (tenant_id, \"order\", description, \
             quantity, price, amount, lot) SELECT {a}, 1, 'E', 1, 7, 7, id FROM l",
        )
        .await?;
        assert_eq!(
            (below.statements, below.round_trips),
            (once.statements + 6, once.round_trips + 3),
            "walked again: {below} against {once}"
        );
        Ok(())
    })?
}
