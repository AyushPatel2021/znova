//! Records a delete job is deleting refuse every write and every new reference to them
//! (docs/decisions.md 2.2 "Deletes too big for one request"): the checks ride in statements every
//! write already sends (its scope check, a delete's look-up or a run's locking read), and only the
//! refusal path sends one statement more, which tells `409 ZN-H444` from a scope miss. The job does
//! not exist yet, so each test marks records as being deleted by hand, as the job will (a job row
//! and its work rows), and a record nobody marked, or that a job let go, stays writable. An
//! unreadable record answers exactly like a missing one.

mod common;

use axum::http::StatusCode;
use common::shop::{ALICE, CURRENCY, MIA, shop_patched};
use common::{ACME, MANAGER, OTHER, Result, Server, USER, err};
use serde_json::{Value as Json, json};
use zn_sql::query::TenantId;
use zn_testkit::{Budget, measure};

/// Marks records `ids` of the model stored in `table` as being deleted by a new job of `tenant`, as
/// the delete job does (one job row, one work row per record).
async fn freeze(s: &Server, tenant: TenantId, table: &str, ids: &[i64]) -> Result {
    let t = tenant.0;
    let values: Vec<String> = ids
        .iter()
        .map(|id| format!("({t}, '{table}', {id}, (SELECT id FROM job))"))
        .collect();
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{t}', false);
         WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges)
                      VALUES ({t}, '{table}', 'fencing', '\\x{EDGES}'::bytea)
                      RETURNING id)
         INSERT INTO zn_cascade_work (tenant_id, model, id, job) VALUES {};",
        values.join(", ")
    ))
    .await
}

/// A job's `edges`: 32 zero bytes, in hex.
const EDGES: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Every job of `tenant` let go, its work rows with it (the foreign key cascades).
async fn release(s: &Server, tenant: TenantId) -> Result {
    let t = tenant.0;
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{t}', false); DELETE FROM zn_cascade WHERE tenant_id = {t};"
    ))
    .await
}

fn deleting(answer: &(StatusCode, Json)) -> bool {
    err(answer).0 == StatusCode::CONFLICT && err(answer).1 == "ZN-H444"
}

async fn version(s: &Server, user: &str, model: &str, id: i64) -> Result<i64> {
    let (status, body) = s.get(ACME, user, model, id).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["record"]["version"]
        .as_i64()
        .ok_or_else(|| format!("no version in {body}").into())
}

/// Patches `values` into record `id` with the version the caller reads, or version 1 when it reads
/// nothing (an unreadable or missing record).
async fn edit(
    s: &Server,
    user: &str,
    model: &str,
    id: i64,
    values: Json,
) -> Result<(StatusCode, Json)> {
    let (status, body) = s.get(ACME, user, model, id).await?;
    let version = if status == StatusCode::OK {
        body["record"]["version"].clone()
    } else {
        json!(1)
    };
    s.patch(
        ACME,
        user,
        model,
        id,
        &json!({"values": values, "version": version}),
    )
    .await
}

#[test]
fn a_record_being_deleted_refuses_updates_and_deletes_and_is_writable_once_let_go() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let item = s
            .create(ACME, USER, "demo:item", &json!({"title": "Frozen"}))
            .await?;
        let other = s
            .create(ACME, USER, "demo:item", &json!({"title": "Free"}))
            .await?;
        freeze(&s, s.acme, "demo_item", &[item]).await?;
        let patch = edit(&s, USER, "demo:item", item, json!({"title": "Edited"})).await?;
        assert!(deleting(&patch), "{patch:?}");
        let (status, body) = s.get(ACME, USER, "demo:item", item).await?;
        assert_eq!(
            (status, &body["record"]["title"]),
            (StatusCode::OK, &json!("Frozen"))
        );
        let delete = s.delete(ACME, USER, "demo:item", item).await?;
        assert!(deleting(&delete), "{delete:?}");
        // Another record of the model, and the same record in another tenant's numbering, are free.
        let free = edit(&s, USER, "demo:item", other, json!({"title": "Edited"})).await?;
        assert_eq!(free.0, StatusCode::OK, "{free:?}");
        // Let go: writable and deletable again.
        release(&s, s.acme).await?;
        let patch = edit(&s, USER, "demo:item", item, json!({"title": "Edited"})).await?;
        assert_eq!(patch.0, StatusCode::OK, "{patch:?}");
        let delete = s.delete(ACME, USER, "demo:item", item).await?;
        assert_eq!(delete.0, StatusCode::NO_CONTENT, "{delete:?}");
        Ok(())
    })?
}

#[test]
fn a_work_row_of_another_tenant_freezes_nothing_here() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let item = s
            .create(ACME, USER, "demo:item", &json!({"title": "Mine"}))
            .await?;
        freeze(&s, s.beta, "demo_item", &[item]).await?;
        let patch = edit(&s, USER, "demo:item", item, json!({"title": "Edited"})).await?;
        assert_eq!(patch.0, StatusCode::OK, "{patch:?}");
        Ok(())
    })?
}

#[test]
fn a_new_reference_is_refused_and_an_unchanged_one_stays_writable() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let group = s
            .create(ACME, USER, "demo:group", &json!({"name": "Going"}))
            .await?;
        let inside = s
            .create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": "In", "group": group}),
            )
            .await?;
        let outside = s
            .create(ACME, USER, "demo:item", &json!({"title": "Out"}))
            .await?;
        freeze(&s, s.acme, "demo_group", &[group]).await?;
        // A record pointing at it stays writable, its reference resent unchanged included.
        let v = version(&s, USER, "demo:item", inside).await?;
        let kept = s
            .patch(
                ACME,
                USER,
                "demo:item",
                inside,
                &json!({"values": {"title": "Still in", "group": group}, "version": v}),
            )
            .await?;
        assert_eq!(kept.0, StatusCode::OK, "{kept:?}");
        // Moving away from it is a change to another record: allowed.
        let away = edit(&s, USER, "demo:item", inside, json!({"group": null})).await?;
        assert_eq!(away.0, StatusCode::OK, "{away:?}");
        // A new reference to it, by an update or a create, is refused and writes nothing.
        let moved = edit(&s, USER, "demo:item", outside, json!({"group": group})).await?;
        assert!(deleting(&moved), "{moved:?}");
        let (_, body) = s.get(ACME, USER, "demo:item", outside).await?;
        assert_eq!(body["record"]["group"], Json::Null);
        let created = s
            .post(
                ACME,
                USER,
                "demo:item",
                "records",
                &json!({"values": {"title": "New", "group": group}}),
            )
            .await?;
        assert!(deleting(&created), "{created:?}");
        release(&s, s.acme).await?;
        let moved = edit(&s, USER, "demo:item", outside, json!({"group": group})).await?;
        assert_eq!(moved.0, StatusCode::OK, "{moved:?}");
        Ok(())
    })?
}

#[test]
fn a_link_added_to_a_record_being_deleted_is_refused_and_a_kept_one_is_not() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let tag = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": "going"}))
            .await?;
        let kept = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": "kept"}))
            .await?;
        let linked = s
            .create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": "Linked", "tags": [tag]}),
            )
            .await?;
        let plain = s
            .create(ACME, USER, "demo:item", &json!({"title": "Plain"}))
            .await?;
        freeze(&s, s.acme, "demo_tag", &[tag]).await?;
        // The whole list again, the frozen link kept and another added: only the new one is checked.
        let resent = edit(&s, USER, "demo:item", linked, json!({"tags": [tag, kept]})).await?;
        assert_eq!(resent.0, StatusCode::OK, "{resent:?}");
        let added = edit(&s, USER, "demo:item", plain, json!({"tags": [tag]})).await?;
        assert!(deleting(&added), "{added:?}");
        let created = s
            .post(
                ACME,
                USER,
                "demo:item",
                "records",
                &json!({"values": {"title": "New", "tags": [tag]}}),
            )
            .await?;
        assert!(deleting(&created), "{created:?}");
        Ok(())
    })?
}

#[test]
fn a_record_being_deleted_that_the_caller_cannot_read_answers_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // User 7's item: user 8 reads only its own items.
        let item = s
            .create(ACME, USER, "demo:item", &json!({"title": "Not yours"}))
            .await?;
        let missing = item + 1000;
        freeze(&s, s.acme, "demo_item", &[item, missing]).await?;
        for (what, id) in [("frozen", item), ("missing", missing)] {
            let delete = s.delete(ACME, OTHER, "demo:item", id).await?;
            assert_eq!(delete.0, StatusCode::NOT_FOUND, "{what}: {delete:?}");
        }
        let a = s.delete(ACME, OTHER, "demo:item", item).await?;
        let b = s.delete(ACME, OTHER, "demo:item", missing).await?;
        assert_eq!(err(&a).1, err(&b).1);
        let body = |id: i64, v: &(StatusCode, Json)| -> String {
            let mut v = v.1.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("request");
            }
            v.to_string().replace(&id.to_string(), "<id>")
        };
        assert_eq!(body(item, &a), body(missing, &b), "the same answer");
        // The same number of statements: the refusal path runs whatever the record is.
        let (_, frozen) = measure(s.delete(ACME, OTHER, "demo:item", item)).await;
        let (_, gone) = measure(s.delete(ACME, OTHER, "demo:item", missing)).await;
        assert_eq!(frozen, gone);
        // Pinned: a delete missing its record sends five statements in four round trips, the
        // being-deleted read one of them (one more than before, decisions 2.2 "The answer").
        Budget {
            statements: 5,
            round_trips: 4,
        }
        .check("a delete missing its record", gone)?;
        let patch = edit(&s, OTHER, "demo:item", item, json!({"title": "x"})).await?;
        let patch_missing = edit(&s, OTHER, "demo:item", missing, json!({"title": "x"})).await?;
        assert_eq!(
            (patch.0, err(&patch).1),
            (patch_missing.0, err(&patch_missing).1)
        );
        // Its owner is told why.
        let own = s.delete(ACME, USER, "demo:item", item).await?;
        assert!(deleting(&own), "{own:?}");
        Ok(())
    })?
}

#[test]
fn a_write_not_touching_a_record_being_deleted_sends_what_it_sent_before() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let group = s
            .create(ACME, USER, "demo:group", &json!({"name": "Going"}))
            .await?;
        let item = s
            .create(ACME, USER, "demo:item", &json!({"title": "Item"}))
            .await?;
        let warm = edit(&s, USER, "demo:item", item, json!({"title": "Warm"})).await?;
        assert_eq!(warm.0, StatusCode::OK);
        let srv = &s;
        let patch = move |values: Json, version: i64| {
            let body = json!({"values": values, "version": version});
            async move { srv.patch(ACME, USER, "demo:item", item, &body).await }
        };
        let v = version(&s, USER, "demo:item", item).await?;
        let (_, before) = measure(patch(json!({"title": "Before"}), v)).await;
        freeze(&s, s.acme, "demo_group", &[group]).await?;
        let (answer, after) = measure(patch(json!({"title": "After"}), v + 1)).await;
        assert_eq!(answer?.0, StatusCode::OK);
        assert_eq!(
            after, before,
            "a live job adds no statement to another record's write"
        );
        // A new reference to it is refused (the reason costs a statement on the refusal path only).
        let refused = patch(json!({"group": group}), v + 2).await?;
        assert!(deleting(&refused), "{refused:?}");
        Ok(())
    })?
}

// ── write sets: actions, runs ──

/// Runs the write set `ops` through the test action `run_ops` as Mia.
async fn run(s: &Server, ops: &Json) -> Result<(StatusCode, Json)> {
    let body = json!({ "ids": [1], "args": { "ops": ops.to_string() } });
    s.post(ACME, MIA, "sales:order", "actions/run_ops", &body)
        .await
}

/// Orders `R1` to `R4` (ids 1 to 4) of customer 1.
async fn orders(s: &Server) -> Result {
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
           SELECT {a}, 'R' || n, 1, 1, 1, 'draft' FROM generate_series(1, 4) n"
    ))
    .await
}

fn op_update(id: i64, values: &Json) -> Json {
    json!({ "op": "update", "model": "sales:order", "id": id.to_string(), "values": values })
}

fn op_delete(id: i64) -> Json {
    json!({ "op": "delete", "model": "sales:order", "id": id.to_string() })
}

#[test]
fn a_run_of_a_write_set_is_refused_by_any_record_being_deleted() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        orders(&s).await?;
        let warm = run(&s, &json!([op_update(1, &json!({ "terms": "Warm" }))])).await?;
        assert_eq!(warm.0, StatusCode::OK, "{warm:?}");
        // A run of updates pointing at a customer being deleted: refused as a whole.
        freeze(&s, s.acme, "contacts_contact", &[2]).await?;
        let to_frozen = run(
            &s,
            &json!([
                op_update(2, &json!({ "customer": "2" })),
                op_update(3, &json!({ "customer": "2" })),
            ]),
        )
        .await?;
        assert!(deleting(&to_frozen), "{to_frozen:?}");
        // A run resending the customer an order already has is not a new reference.
        let same = run(
            &s,
            &json!([
                op_update(2, &json!({ "customer": "1", "terms": "A" })),
                op_update(3, &json!({ "customer": "1", "terms": "B" })),
            ]),
        )
        .await?;
        assert_eq!(same.0, StatusCode::OK, "{same:?}");
        release(&s, s.acme).await?;
        // A run of deletes with one order being deleted: refused, nothing deleted.
        freeze(&s, s.acme, "sales_order", &[4]).await?;
        let deletes = run(&s, &json!([op_delete(3), op_delete(4)])).await?;
        assert!(deleting(&deletes), "{deletes:?}");
        let updated = run(&s, &json!([op_update(3, &json!({ "terms": "Kept" }))])).await?;
        assert_eq!(
            updated.0,
            StatusCode::OK,
            "order 3 is still there: {updated:?}"
        );
        let update_frozen = run(&s, &json!([op_update(4, &json!({ "terms": "No" }))])).await?;
        assert!(deleting(&update_frozen), "{update_frozen:?}");
        release(&s, s.acme).await?;
        let deletes = run(&s, &json!([op_delete(3), op_delete(4)])).await?;
        assert_eq!(deletes.0, StatusCode::OK, "{deletes:?}");
        // A record pointed at a customer being deleted and then deleted in the same set: the check
        // before the delete covers the new reference, though the record leaves the last check.
        freeze(&s, s.acme, "contacts_contact", &[2]).await?;
        let gone = json!([op_update(2, &json!({ "customer": "2" })), op_delete(2)]);
        let refused = run(&s, &gone).await?;
        assert!(deleting(&refused), "{refused:?}");
        release(&s, s.acme).await?;
        let done = run(&s, &gone).await?;
        assert_eq!(done.0, StatusCode::OK, "{done:?}");
        Ok(())
    })?
}

#[test]
fn a_jobs_edges_hold_exactly_32_bytes() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let t = s.acme.0;
        let insert = |hex: String| {
            format!(
                "SELECT set_config('zn.tenant_id', '{t}', false);
                 INSERT INTO zn_cascade (tenant_id, model, state, edges)
                   VALUES ({t}, 'demo_item', 'refused', '\\x{hex}'::bytea);"
            )
        };
        for (bytes, kept) in [(31, false), (32, true), (33, false)] {
            let written = s.owner(&insert("00".repeat(bytes))).await;
            assert_eq!(written.is_ok(), kept, "{bytes} bytes: {written:?}");
        }
        Ok(())
    })?
}

/// The shop with `sales:order.customer` defaulted by the test function `function` (its export added).
async fn defaulted(function: &'static str) -> Result<Server> {
    shop_patched(zn_sql::db::LOCK_CAP, &move |sales: &mut Json| {
        sales["logic"]["exports"]
            .as_array_mut()
            .ok_or("no exports")?
            .push(json!(function));
        let exports = sales["logic"]["exports"]
            .as_array_mut()
            .ok_or("no exports")?;
        exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        let order = sales["models"]
            .as_array_mut()
            .ok_or("no models")?
            .iter_mut()
            .find(|m| m["id"] == "sales:order")
            .ok_or("no order")?;
        let customer = order["fields"]
            .as_array_mut()
            .ok_or("no fields")?
            .iter_mut()
            .find(|f| f["name"] == "customer")
            .ok_or("no customer")?;
        customer["default_function"] = json!(function);
        Ok(())
    })
    .await
}

/// An order created by Alice without a customer, so its default sets it.
async fn order_by_default(s: &Server, number: &str) -> Result<(StatusCode, Json)> {
    let values = json!({"values": {"number": number, "currency": CURRENCY}});
    s.post(ACME, ALICE, "sales:order", "records", &values).await
}

#[test]
fn a_default_pointing_at_a_record_being_deleted_answers_like_one_pointing_at_nothing() -> Result {
    zn_sql::block_on(async {
        let hidden = defaulted("hiddenCustomer").await?;
        // Contact 4, which nobody reads: the default sets it while no job holds it.
        let made = order_by_default(&hidden, "D1").await?;
        assert_eq!(made.0, StatusCode::CREATED, "{made:?}");
        freeze(&hidden, hidden.acme, "contacts_contact", &[4]).await?;
        let missing = defaulted("missingCustomer").await?;
        // Each refused once first, so both measure warm connections.
        for s in [&hidden, &missing] {
            assert_eq!(
                order_by_default(s, "D2").await?.0,
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
        let (frozen, frozen_sent) = measure(order_by_default(&hidden, "D2")).await;
        let frozen = frozen?;
        let (gone, gone_sent) = measure(order_by_default(&missing, "D2")).await;
        let gone = gone?;
        assert_eq!(err(&gone).1, "ZN-H411", "{gone:?}");
        let body = |v: &(StatusCode, Json)| -> Json {
            let mut v = v.1.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("request");
            }
            v
        };
        assert_eq!((frozen.0, body(&frozen)), (gone.0, body(&gone)));
        assert_eq!(frozen_sent, gone_sent, "the same statements");
        // Nothing written: D2 is not there.
        let (_, found) = hidden
            .post(
                ACME,
                MIA,
                "sales:order",
                "search",
                &json!({"fields": ["number"]}),
            )
            .await?;
        let numbers: Vec<&str> = found["records"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["number"].as_str())
            .collect();
        assert!(
            numbers.contains(&"D1") && !numbers.contains(&"D2"),
            "{found}"
        );
        Ok(())
    })?
}

// ── computed references ──

/// The shop with the stored computed reference `sales:order_line.party` (`partyOf`: the contact its
/// order's terms name), orders `R1` to `R4` and two lines of order 1 (ids 1 and 2).
async fn parties() -> Result<Server> {
    let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut Json| {
        let exports = sales["logic"]["exports"]
            .as_array_mut()
            .ok_or("no exports")?;
        exports.push(json!("partyOf"));
        exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        let line = sales["models"]
            .as_array_mut()
            .ok_or("no models")?
            .iter_mut()
            .find(|m| m["id"] == "sales:order_line")
            .ok_or("no line")?;
        line["fields"].as_array_mut().ok_or("no fields")?.push(json!({
            "name": "party", "stable_id": 9, "label": "Party", "help": "The contact the terms name",
            "type": {"kind": "ref", "target": "contacts:contact", "on_delete": "set_null"},
            "readonly": true,
            "compute": {"function": "partyOf", "depends": ["order.terms"], "store": true}
        }));
        Ok(())
    })
    .await?;
    orders(&s).await?;
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
           VALUES ({a}, 1, 'A', 1, 5, 5), ({a}, 1, 'B', 1, 10, 10)"
    ))
    .await?;
    Ok(s)
}

/// The `party` of lines 1 and 2, as Mia reads them.
async fn line_parties(s: &Server) -> Result<Vec<Json>> {
    let mut out = Vec::new();
    for id in [1, 2] {
        let (status, body) = s.get(ACME, MIA, "sales:order_line", id).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        out.push(body["record"]["party"].clone());
    }
    Ok(out)
}

#[test]
fn a_computed_reference_to_a_record_being_deleted_is_refused_and_writes_nothing() -> Result {
    zn_sql::block_on(async {
        let s = parties().await?;
        let set = run(&s, &json!([op_update(1, &json!({ "terms": "1" }))])).await?;
        assert_eq!(set.0, StatusCode::OK, "{set:?}");
        assert_eq!(line_parties(&s).await?, [json!(1), json!(1)]);
        freeze(&s, s.acme, "contacts_contact", &[2]).await?;
        let refused = run(&s, &json!([op_update(1, &json!({ "terms": "2" }))])).await?;
        assert!(deleting(&refused), "{refused:?}");
        // Nothing written: the order keeps its terms, the lines their party.
        let (_, order) = s.get(ACME, MIA, "sales:order", 1).await?;
        assert_eq!(order["record"]["terms"], json!("1"));
        assert_eq!(line_parties(&s).await?, [json!(1), json!(1)]);
        // Unchanged references are not checked: other terms keep writing.
        release(&s, s.acme).await?;
        let moved = run(&s, &json!([op_update(1, &json!({ "terms": "2" }))])).await?;
        assert_eq!(moved.0, StatusCode::OK, "{moved:?}");
        assert_eq!(line_parties(&s).await?, [json!(2), json!(2)]);
        Ok(())
    })?
}

#[test]
fn a_recompute_missing_a_row_another_transaction_deleted_skips_it_silently() -> Result {
    zn_sql::block_on(async {
        let s = parties().await?;
        // Another transaction deletes line 2 and holds it while the write recomputes the lines.
        let other = s.db.db().begin(s.acme).await?;
        let gone = other
            .delete(&zn_sql::query::Delete {
                tenant: s.acme,
                from: zn_sql::query::TableRef {
                    table: zn_sql::Ident::new("sales_order_line")?,
                    alias: zn_sql::Ident::new("l")?,
                },
                ids: vec![2],
                filter: zn_sql::query::Cond::True,
            })
            .await?;
        assert_eq!(gone, 1);
        let ops = json!([op_update(1, &json!({ "terms": "3" }))]);
        let write = run(&s, &ops);
        let commit = async {
            // A count, not a clock: at most 2,000 looks 20 ms apart.
            for _ in 0..2_000 {
                if common::someone_waits_for_a_row(&s).await {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            other.commit().await
        };
        let (answer, committed) = tokio::join!(write, commit);
        committed?;
        let answer = answer?;
        // Line 2 went meanwhile: the recompute wrote line 1 and skipped 2, no refusal.
        assert_eq!(answer.0, StatusCode::OK, "{answer:?}");
        let (_, line) = s.get(ACME, MIA, "sales:order_line", 1).await?;
        assert_eq!(line["record"]["party"], json!(3));
        Ok(())
    })?
}

// ── schedules ──

#[test]
fn a_schedule_writing_a_reference_to_a_record_being_deleted_writes_nothing() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = common::jobs::setup().await?;
        let note = || {
            zn_jobs::NewJob::new(
                "sales:note_order",
                json!({}),
                zn_jobs::RunAs::Role("sales:manager".into()),
            )
        };
        // `noteOrder` creates order N1 for customer 1, which a delete job holds.
        freeze(&s, s.acme, "contacts_contact", &[1]).await?;
        let id = common::jobs::add(&s, &note()).await?;
        let outcomes = worker.pass(s.acme).await?.outcomes;
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        assert_eq!(outcomes[0].0, id);
        assert_ne!(outcomes[0].1, zn_jobs::Outcome::Done, "{outcomes:?}");
        // It failed for the record being deleted, nothing else.
        let (_, error) = common::jobs::job(&s, id).await?;
        assert!(
            error.as_deref().is_some_and(|e| e.contains(": ZN-H444: ")),
            "{error:?}"
        );
        let numbers = |found: &Json| -> Vec<String> {
            found["records"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["number"].as_str().map(str::to_owned))
                .collect()
        };
        let (_, found) = s
            .post(
                ACME,
                MIA,
                "sales:order",
                "search",
                &json!({"fields": ["number"]}),
            )
            .await?;
        assert!(!numbers(&found).contains(&"N1".to_owned()), "{found}");
        // Let go: a new run creates it.
        release(&s, s.acme).await?;
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{}', false); DELETE FROM zn_job WHERE id = {id};",
            s.acme.0
        ))
        .await?;
        let again = common::jobs::add(&s, &note()).await?;
        assert_eq!(
            worker.pass(s.acme).await?.outcomes,
            [(again, zn_jobs::Outcome::Done)]
        );
        let (_, found) = s
            .post(
                ACME,
                MIA,
                "sales:order",
                "search",
                &json!({"fields": ["number"]}),
            )
            .await?;
        assert!(numbers(&found).contains(&"N1".to_owned()), "{found}");
        Ok(())
    })?
}
