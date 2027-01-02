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
    parties_ruled(&json!([])).await
}

/// [`parties`] with the rules `rules` more.
async fn parties_ruled(rules: &Json) -> Result<Server> {
    parties_patched(&|sales| {
        sales["rules"]
            .as_array_mut()
            .ok_or("no rules")?
            .extend(rules.as_array().ok_or("no list")?.iter().cloned());
        Ok(())
    })
    .await
}

/// [`parties`] with the sales manifest changed by `patch`, too.
async fn parties_patched(patch: common::shop::Patch<'_>) -> Result<Server> {
    let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut Json| {
        patch(sales)?;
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

// ── outside writes meet the delete job | #833 step 4 (docs/decisions.md 2.2, part 3b) ──

/// A job of `tenant` in `state` whose check pass holds a value of each record `ids` of `table`, as
/// the check pass will write them: the rows the job relies on.
async fn rely(s: &Server, tenant: TenantId, state: &str, table: &str, ids: &[i64]) -> Result {
    let t = tenant.0;
    let values: Vec<String> = ids
        .iter()
        .map(|id| format!("({t}, (SELECT id FROM job), '{table}', {id}, '{{}}'::jsonb)"))
        .collect();
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{t}', false);
         WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges)
                      VALUES ({t}, '{table}', '{state}', '\\x{EDGES}'::bytea)
                      RETURNING id)
         INSERT INTO zn_cascade_value (tenant_id, job, model, id, vals) VALUES {};",
        values.join(", ")
    ))
    .await
}

/// [`freeze`] by a job in `state`: its records `ids` of `table` (members, roots).
async fn hide_in(s: &Server, tenant: TenantId, state: &str, table: &str, ids: &[i64]) -> Result {
    let t = tenant.0;
    let values: Vec<String> = ids
        .iter()
        .map(|id| format!("({t}, '{table}', {id}, (SELECT id FROM job))"))
        .collect();
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{t}', false);
         WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges)
                      VALUES ({t}, '{table}', '{state}', '\\x{EDGES}'::bytea)
                      RETURNING id)
         INSERT INTO zn_cascade_work (tenant_id, model, id, job) VALUES {};",
        values.join(", ")
    ))
    .await
}

/// Orders `R1` to `R4` and two lines of order 1: line 1 (`A`, 1 x 5) and line 2 (`B`, 1 x 10),
/// the order's total 15.
async fn lines(s: &Server) -> Result {
    orders(s).await?;
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
           VALUES ({a}, 1, 'A', 1, 5, 5), ({a}, 1, 'B', 1, 10, 10);
         UPDATE sales_order SET total = 15 WHERE tenant_id = {a} AND id = 1"
    ))
    .await
}

fn relied(answer: &(StatusCode, Json)) -> bool {
    err(answer).0 == StatusCode::CONFLICT && err(answer).1 == "ZN-H446"
}

/// `PATCH` of line `id` with `values` as Mia (the version she reads): the status, the headers and
/// the body.
async fn edit_line(
    s: &Server,
    id: i64,
    values: Json,
) -> Result<(StatusCode, axum::http::HeaderMap, Json)> {
    let version = version(s, MIA, "sales:order_line", id).await?;
    let body = json!({"values": values, "version": version});
    let req = axum::http::Request::builder()
        .method(axum::http::Method::PATCH)
        .uri(format!("/api/v1/models/sales:order_line/records/{id}"))
        .header(axum::http::header::HOST, ACME)
        .header("x-test-user", MIA)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))?;
    s.send(req).await
}

/// Whether the SQL condition `cond` holds, read as the owner.
async fn holds(s: &Server, cond: &str) -> bool {
    common::settle::holds(s, cond).await
}

/// Lines 1 and 2 and order 1 hold what [`lines`] wrote: nothing was written.
async fn untouched(s: &Server) -> bool {
    holds(
        s,
        "(SELECT count(*) = 2 FROM sales_order_line WHERE \"order\" = 1 AND ((id = 1 AND \
         quantity = 1 AND amount = 5 AND description = 'A') OR (id = 2 AND quantity = 1 AND \
         amount = 10))) AND (SELECT total = 15 FROM sales_order WHERE id = 1)",
    )
    .await
}

/// The recompute page's refusal (`current()`): order 1 carries no logic constraint here, so no
/// constraint page can refuse in its place.
#[test]
fn h446_refuses_a_write_changing_a_value_a_job_relies_on_in_each_state_of_the_phase() -> Result {
    zn_sql::block_on(async {
        let s = unchecked_orders().await?;
        lines(&s).await?;
        for state in ["checking", "deleting", "blocked"] {
            // The job relies on order 1's total; a line edit would change it.
            rely(&s, s.acme, state, "sales_order", &[1]).await?;
            let (status, headers, body) = edit_line(&s, 1, json!({"quantity": "2"})).await?;
            assert!(relied(&(status, body.clone())), "{state}: {status} {body}");
            assert_eq!(
                headers.get(axum::http::header::RETRY_AFTER),
                Some(&axum::http::HeaderValue::from_static("5")),
                "{state}"
            );
            // It names nothing: no pointer, no model, record or job.
            let mut named = body.clone();
            named
                .as_object_mut()
                .ok_or("not an object")?
                .remove("request");
            assert_eq!(
                named,
                json!({
                    "code": "ZN-H446",
                    "message": "this change would alter a computed value a delete job relies on",
                    "fix": "retry after the delete finishes",
                }),
                "{state}"
            );
            assert!(untouched(&s).await, "{state}: nothing written");
            // The job gone, the same edit goes through, and is undone for the next state.
            release(&s, s.acme).await?;
            let (status, _, body) = edit_line(&s, 1, json!({"quantity": "2"})).await?;
            assert_eq!(status, StatusCode::OK, "{state}: {body}");
            assert!(holds(&s, "(SELECT total = 20 FROM sales_order WHERE id = 1)").await);
            let (status, _, body) = edit_line(&s, 1, json!({"quantity": "1"})).await?;
            assert_eq!(status, StatusCode::OK, "{state}: {body}");
            assert!(untouched(&s).await, "{state}: back as it was");
        }
        Ok(())
    })?
}

#[test]
fn h446_a_job_outside_the_phase_refuses_nothing() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        lines(&s).await?;
        for (n, state) in ["walking", "fencing", "refused", "done"].iter().enumerate() {
            rely(&s, s.acme, state, "sales_order", &[1]).await?;
            let quantity = format!("{}", n + 2);
            let (status, _, body) = edit_line(&s, 1, json!({"quantity": quantity})).await?;
            assert_eq!(status, StatusCode::OK, "{state}: {body}");
            release(&s, s.acme).await?;
        }
        // Another tenant's job relying on the same ids refuses nothing here either.
        rely(&s, s.beta, "checking", "sales_order", &[1]).await?;
        rely(&s, s.beta, "checking", "sales_order_line", &[1, 2]).await?;
        let (status, _, body) = edit_line(&s, 1, json!({"quantity": "9"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(holds(&s, "(SELECT total = 55 FROM sales_order WHERE id = 1)").await);
        Ok(())
    })?
}

#[test]
fn h446_relied_row_unchanged_live_value_refused() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        lines(&s).await?;
        // The job relies on line 1's amount. Twice the quantity at half the price leaves the live
        // amount at 5, so nothing it computes changes; its inputs did, so the job's value may no
        // longer hold after the delete: refused all the same.
        rely(&s, s.acme, "checking", "sales_order_line", &[1]).await?;
        let (status, _, body) = edit_line(&s, 1, json!({"quantity": "2", "price": "2.5"})).await?;
        assert!(relied(&(status, body.clone())), "{status} {body}");
        assert!(untouched(&s).await, "nothing written");
        // A relied row the write does not make due is not refused: line 2's edit leaves line 1 be.
        let (status, _, body) = edit_line(&s, 2, json!({"description": "Bee"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })?
}

/// The shop with the logic constraint `lines_fit` on the orders, which reads the lines'
/// descriptions and no column of the order (`lineFits`, never broken).
async fn lines_checked() -> Result<Server> {
    lines_checked_reading(false).await
}

/// [`lines_checked`], the constraint also reading the order's own `terms` when `own`.
async fn lines_checked_reading(own: bool) -> Result<Server> {
    shop_patched(zn_sql::db::LOCK_CAP, &move |sales: &mut Json| {
        let exports = sales["logic"]["exports"]
            .as_array_mut()
            .ok_or("no exports")?;
        exports.push(json!("lineFits"));
        exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        let order = sales["models"]
            .as_array_mut()
            .ok_or("no models")?
            .iter_mut()
            .find(|m| m["id"] == "sales:order")
            .ok_or("no order")?;
        order["constraints"]
            .as_array_mut()
            .ok_or("no constraints")?
            .push(
                json!({"kind": "logic", "name": "lines_fit", "function": "lineFits",
                         "depends": if own { json!(["lines.description", "terms"]) }
                                    else { json!(["lines.description"]) },
                         "message": "The lines fit"}),
            );
        Ok(())
    })
    .await
}

#[test]
fn h446_constraint_only_row() -> Result {
    zn_sql::block_on(async {
        let s = lines_checked().await?;
        lines(&s).await?;
        let warm = edit_line(&s, 1, json!({"description": "Warm"})).await?;
        assert_eq!(warm.0, StatusCode::OK, "{}", warm.2);
        let (status, _, body) = edit_line(&s, 1, json!({"description": "A"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        // A description changes no computed value, but makes order 1's constraint due, and the job
        // relies on order 1: refused before the constraint runs.
        rely(&s, s.acme, "checking", "sales_order", &[1]).await?;
        let refused = edit_line(&s, 1, json!({"description": "Edited"})).await?;
        assert!(relied(&(refused.0, refused.2.clone())), "{refused:?}");
        assert!(untouched(&s).await, "nothing written");
        // Relying on another order refuses nothing.
        release(&s, s.acme).await?;
        rely(&s, s.acme, "checking", "sales_order", &[2]).await?;
        let (status, _, body) = edit_line(&s, 1, json!({"description": "Edited"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })?
}

#[test]
fn h446_every_channel_meets_the_job() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        lines(&s).await?;
        rely(&s, s.acme, "deleting", "sales_order", &[1]).await?;
        // A create of a line of order 1 makes its total due.
        let line =
            json!({"values": {"order": 1, "description": "C", "quantity": "1", "price": "1"}});
        let create = s
            .post(ACME, MIA, "sales:order_line", "records", &line)
            .await?;
        assert!(relied(&create), "create: {create:?}");
        // So does a delete of one of its lines.
        let delete = s.delete(ACME, MIA, "sales:order_line", 2).await?;
        assert!(relied(&delete), "delete: {delete:?}");
        // And an action's write set, through the same writer.
        let op = json!([{"op": "update", "model": "sales:order_line", "id": "1",
                         "values": {"quantity": "3"}}]);
        let action = run(&s, &op).await?;
        assert!(relied(&action), "action: {action:?}");
        assert!(untouched(&s).await, "nothing written");
        // The job gone, each goes through.
        release(&s, s.acme).await?;
        let create = s
            .post(ACME, MIA, "sales:order_line", "records", &line)
            .await?;
        assert_eq!(create.0, StatusCode::CREATED, "{create:?}");
        let delete = s.delete(ACME, MIA, "sales:order_line", 2).await?;
        assert_eq!(delete.0, StatusCode::NO_CONTENT, "{delete:?}");
        let action = run(&s, &op).await?;
        assert_eq!(action.0, StatusCode::OK, "{action:?}");
        assert!(holds(&s, "(SELECT total = 16 FROM sales_order WHERE id = 1)").await);
        Ok(())
    })?
}

#[test]
fn h446_unreadable_answers_like_missing() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        lines(&s).await?;
        // Order 1 is Alice's; Bob reads neither it nor its lines.
        rely(&s, s.acme, "checking", "sales_order", &[1]).await?;
        let body = json!({"values": {"quantity": "2"}, "version": 1});
        let srv = &s;
        let patch = |id: i64| {
            let body = body.clone();
            async move {
                srv.patch(ACME, common::shop::BOB, "sales:order_line", id, &body)
                    .await
            }
        };
        // Bob's first request loads him into the principal cache: warm it first.
        patch(999).await?;
        let (unreadable, sent_unreadable) = measure(patch(1)).await;
        let (missing, sent_missing) = measure(patch(999)).await;
        let (unreadable, missing) = (unreadable?, missing?);
        // The same answer but for the id it echoes and the request id.
        assert_eq!(err(&unreadable), err(&missing), "the same answer");
        assert_eq!(
            unreadable.1["message"]
                .as_str()
                .map(|m| m.replace(" 1 ", " 999 ")),
            missing.1["message"].as_str().map(str::to_owned),
            "the same message"
        );
        assert_eq!(err(&unreadable).1, "ZN-H406", "{unreadable:?}");
        assert_eq!(sent_unreadable, sent_missing, "the same statements");
        assert!(untouched(&s).await, "nothing written");
        Ok(())
    })?
}

#[test]
fn h446_key_replay_runs_again() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        lines(&s).await?;
        rely(&s, s.acme, "checking", "sales_order", &[1]).await?;
        let line =
            json!({"values": {"order": 1, "description": "C", "quantity": "1", "price": "1"}});
        let create = || -> Result<axum::http::Request<axum::body::Body>> {
            Ok(axum::http::Request::builder()
                .method(axum::http::Method::POST)
                .uri("/api/v1/models/sales:order_line/records")
                .header(axum::http::header::HOST, ACME)
                .header("x-test-user", MIA)
                .header("idempotency-key", "h446-replay")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(line.to_string()))?)
        };
        let (status, _, body) = s.send(create()?).await?;
        assert!(relied(&(status, body.clone())), "{status} {body}");
        // The refusal rolled back, the key's claim with it: the same key runs again, and is kept
        // once it succeeds.
        release(&s, s.acme).await?;
        let (status, _, body) = s.send(create()?).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let (again, _, replay) = s.send(create()?).await?;
        assert_eq!((again, &replay), (StatusCode::CREATED, &body), "kept");
        assert!(holds(&s, "(SELECT count(*) = 3 FROM sales_order_line)").await);
        Ok(())
    })?
}

#[test]
fn h446_schedule_page_waits() -> Result {
    use common::settle::{PAGE, Shape, order_with_lines, shop_settled, two_threads};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Echo, two_threads(), PAGE).await?;
        order_with_lines(&s, 1, common::shop::RICH, "old", 2, "line").await?;
        let worker = common::jobs::worker_of(&s, common::jobs::quick()).await?;
        // `job_terms` sets order 1's terms, which its lines echo: the job relies on line 1.
        let line =
            s.db.db()
                .select(&zn_sql::query::Select {
                    tenant: s.acme,
                    from: zn_sql::query::TableRef {
                        table: zn_sql::Ident::new("sales_order_line")?,
                        alias: zn_sql::Ident::new("l")?,
                    },
                    columns: vec![zn_sql::query::Col {
                        alias: zn_sql::Ident::new("l")?,
                        column: zn_sql::Ident::new("id")?,
                    }],
                    filter: zn_sql::query::Cond::True,
                    order: vec![],
                    limit: Some(1),
                    offset: None,
                })
                .await?;
        let Some(Some(zn_sql::query::Value::Int(line))) = line.first().and_then(|r| r.first())
        else {
            return Err("no line".into());
        };
        rely(&s, s.acme, "checking", "sales_order_line", &[*line]).await?;
        let job = zn_jobs::NewJob::new(
            "sales:job_terms",
            json!({}),
            zn_jobs::RunAs::Role("sales:manager".into()),
        );
        let id = common::jobs::add(&s, &job).await?;
        let outcomes = worker.pass(s.acme).await?.outcomes;
        assert_eq!(outcomes, [(id, zn_jobs::Outcome::Later)], "{outcomes:?}");
        // Ready again later, its attempt given back, never buried; nothing written.
        assert!(
            holds(
                &s,
                &format!(
                    "(SELECT state = 'ready' AND attempts = 0 AND run_at > now() + interval '10 s' \
                     FROM zn_job WHERE id = {id})"
                )
            )
            .await
        );
        assert!(common::settle::echoing(&s, 1, "old", 2).await);
        Ok(())
    })?
}

/// A product (id 1), and order 1 of customer 1 with line 1 (`A`, of the product, 5) and line 2
/// (`B`, 10), its total 15, in the shop of [`common::settle::Shape::Echo`].
async fn product_lines(s: &Server) -> Result {
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_product (tenant_id, id, name) OVERRIDING SYSTEM VALUE VALUES ({a}, 1, 'P1');
         INSERT INTO sales_order (tenant_id, id, number, customer, currency, salesperson, state,
           total, terms) OVERRIDING SYSTEM VALUE VALUES ({a}, 1, 'S1', 1, 1, 1, 'draft', 15, 'old');
         INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount,
           echo, product)
           VALUES ({a}, 1, 'A', 1, 5, 5, 'old', 1), ({a}, 1, 'B', 1, 10, 10, 'old', NULL);"
    ))
    .await
}

#[test]
fn outside_write_sees_deleting_tree_as_gone() -> Result {
    use common::settle::{PAGE, Shape, shop_settled, two_threads};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Echo, two_threads(), PAGE).await?;
        product_lines(&s).await?;
        // A job deleting the product: line 1 goes with it (its `product` cascades), so order 1's
        // total, recomputed by an edit of line 2, counts line 2 alone.
        hide_in(&s, s.acme, "deleting", "sales_product", &[1]).await?;
        let (status, _, body) = edit_line(&s, 2, json!({"quantity": "2"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(holds(&s, "(SELECT total = 20 FROM sales_order WHERE id = 1)").await);
        // `blocked` is deleting, waiting: the same.
        release(&s, s.acme).await?;
        hide_in(&s, s.acme, "blocked", "sales_product", &[1]).await?;
        let (status, _, body) = edit_line(&s, 2, json!({"quantity": "3"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(holds(&s, "(SELECT total = 30 FROM sales_order WHERE id = 1)").await);
        // A job still checking has decided nothing: line 1 counts.
        release(&s, s.acme).await?;
        hide_in(&s, s.acme, "checking", "sales_product", &[1]).await?;
        let (status, _, body) = edit_line(&s, 2, json!({"quantity": "4"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(holds(&s, "(SELECT total = 45 FROM sales_order WHERE id = 1)").await);
        // A member itself is gone too: the job deletes line 1 as a root.
        release(&s, s.acme).await?;
        hide_in(&s, s.acme, "deleting", "sales_order_line", &[1]).await?;
        let (status, _, body) = edit_line(&s, 2, json!({"quantity": "5"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(holds(&s, "(SELECT total = 50 FROM sales_order WHERE id = 1)").await);
        // The contact's balance, a level up, sums what the order now holds.
        assert!(
            holds(
                &s,
                "(SELECT balance = 50 FROM contacts_contact WHERE id = 1)"
            )
            .await
        );
        Ok(())
    })?
}

#[test]
fn gates_cost_nothing_without_a_job() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        lines(&s).await?;
        // A quantity no measured write sets, so each of them changes the totals it recomputes.
        let warm = edit_line(&s, 1, json!({"quantity": "20"})).await?;
        assert_eq!(warm.0, StatusCode::OK, "{}", warm.2);
        let srv = &s;
        let writes = |n: u32| async move {
            let quantity = format!("{}", n + 2);
            let (patch, patched) = measure(edit_line(srv, 1, json!({"quantity": quantity}))).await;
            assert_eq!(patch?.0, StatusCode::OK);
            let line =
                json!({"values": {"order": 1, "description": "C", "quantity": "1", "price": "1"}});
            let (create, created) =
                measure(srv.post(ACME, MIA, "sales:order_line", "records", &line)).await;
            let create = create?;
            assert_eq!(create.0, StatusCode::CREATED, "{create:?}");
            let id = create.1["record"]["id"].as_i64().ok_or("no id")?;
            let (delete, deleted) = measure(srv.delete(ACME, MIA, "sales:order_line", id)).await;
            assert_eq!(delete?.0, StatusCode::NO_CONTENT);
            let terms = json!([op_update(2, &json!({"terms": format!("T{n}")}))]);
            let (action, acted) = measure(run(srv, &terms)).await;
            assert_eq!(action?.0, StatusCode::OK);
            Result::Ok([patched, created, deleted, acted])
        };
        let before = writes(0).await?;
        // Jobs in every state of the phase, on records these writes never reach.
        rely(&s, s.acme, "checking", "sales_order", &[3]).await?;
        hide_in(&s, s.acme, "deleting", "sales_order", &[4]).await?;
        hide_in(&s, s.acme, "blocked", "contacts_contact", &[2]).await?;
        let after = writes(1).await?;
        let sent = |c: &[zn_testkit::Counts; 4]| c.map(|c| (c.statements, c.round_trips));
        assert_eq!(
            sent(&after),
            sent(&before),
            "a live job adds no statement: update, create, delete, action: {after:?} against {before:?}"
        );
        Ok(())
    })?
}

#[test]
fn a_write_run_stays_together_while_a_job_deletes() -> Result {
    zn_sql::block_on(async {
        let together = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        let alone = shop_patched(1, &|_| Ok(())).await?;
        for s in [&together, &alone] {
            lines(s).await?;
            let warm = run(s, &json!([op_update(1, &json!({ "terms": "Warm" }))])).await?;
            assert_eq!(warm.0, StatusCode::OK, "{warm:?}");
        }
        let updates = |a: &str, b: &str| {
            json!([
                op_update(2, &json!({"terms": a})),
                op_update(3, &json!({"terms": b}))
            ])
        };
        let (answer, no_job) = measure(run(&together, &updates("A", "B"))).await;
        assert_eq!(answer?.0, StatusCode::OK);
        for s in [&together, &alone] {
            hide_in(s, s.acme, "deleting", "contacts_contact", &[2]).await?;
            rely(s, s.acme, "checking", "sales_order", &[1]).await?;
        }
        let (answer, with_job) = measure(run(&together, &updates("C", "D"))).await;
        assert_eq!(answer?.0, StatusCode::OK);
        let (answer, apart) = measure(run(&alone, &updates("C", "D"))).await;
        assert_eq!(answer?.0, StatusCode::OK);
        assert_eq!(
            (with_job.statements, with_job.round_trips),
            (no_job.statements, no_job.round_trips),
            "a run of updates sends what it sent with no job: {with_job:?} against {no_job:?}"
        );
        assert!(
            with_job.statements < apart.statements,
            "together: {with_job:?} against op by op {apart:?}"
        );
        let deletes = json!([op_delete(3), op_delete(4)]);
        let (answer, gone) = measure(run(&together, &deletes)).await;
        assert_eq!(answer?.0, StatusCode::OK);
        let (answer, deleted_apart) = measure(run(&alone, &deletes)).await;
        assert_eq!(answer?.0, StatusCode::OK);
        assert!(
            gone.statements < deleted_apart.statements,
            "a run of deletes stays together: {gone:?} against {deleted_apart:?}"
        );
        Ok(())
    })?
}

/// Opens a transaction of `s`'s tenant as `zn_app` that holds order 1 (an uncommitted change to
/// its terms) and moves `s`'s one job from `walking` into `checking`, uncommitted: a check pass
/// page that locked order 1 and has not committed yet.
async fn hold_order_1(s: &Server) -> Result<zn_sql::Tx> {
    use zn_sql::query::{Col, Cond, Select, TableRef, Update, Value};
    let id = |s: &str| zn_sql::Ident::new(s);
    let tx = s.db.db().begin(s.acme).await?;
    let jobs = tx
        .select(&Select {
            tenant: s.acme,
            from: TableRef {
                table: id("zn_cascade")?,
                alias: id("j")?,
            },
            columns: vec![Col {
                alias: id("j")?,
                column: id("id")?,
            }],
            filter: Cond::True,
            order: vec![],
            limit: None,
            offset: None,
        })
        .await?;
    let [row] = jobs.as_slice() else {
        return Err(format!("one job, not {jobs:?}").into());
    };
    let Some(Some(Value::Int(job))) = row.first() else {
        return Err("no job id".into());
    };
    let update = |table: &str, column: &str, row: i64, value: &str| -> Result<Update> {
        Ok(Update {
            tenant: s.acme,
            from: TableRef {
                table: id(table)?,
                alias: id("u")?,
            },
            columns: vec![id(column)?],
            computed: vec![],
            rows: vec![(row, vec![Some(Value::Text(value.to_owned()))])],
            filter: Cond::True,
            old: vec![],
            money: vec![],
        })
    };
    assert_eq!(
        tx.update(&update("sales_order", "terms", 1, "Held")?)
            .await?,
        1
    );
    assert_eq!(
        tx.update(&update("zn_cascade", "state", *job, "checking")?)
            .await?,
        1
    );
    Ok(tx)
}

/// Runs `write` while `held` holds order 1, commits `held` once the write waits for a row lock
/// (or the write ended first), and answers the write.
async fn behind(
    s: &Server,
    held: zn_sql::Tx,
    write: impl std::future::Future<Output = Result<(StatusCode, axum::http::HeaderMap, Json)>>,
) -> Result<(StatusCode, Json)> {
    let commit = async {
        // A count, not a clock: at most 2,000 looks 20 ms apart.
        for _ in 0..2_000 {
            if common::someone_waits_for_a_row(s).await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        held.commit().await
    };
    let (answer, committed) = tokio::join!(write, commit);
    committed?;
    let (status, _, body) = answer?;
    Ok((status, body))
}

/// Order 1 carries a stored compute (`total`) and no logic constraint ([`unchecked_orders`]), so
/// the refusal can only come from the recompute page's probe in `current()`, after `existing()`'s
/// lock waited for the job's move into the phase.
#[test]
fn a_recompute_page_locks_before_it_probes() -> Result {
    zn_sql::block_on(async {
        let s = unchecked_orders().await?;
        lines(&s).await?;
        let warm = edit_line(&s, 2, json!({"description": "Warm"})).await?;
        assert_eq!(warm.0, StatusCode::OK, "{}", warm.2);
        // The job's value of order 1 is committed while its move into the phase is not; the
        // write's lock waits for it, and its probe, a later statement, sees the job checking.
        rely(&s, s.acme, "walking", "sales_order", &[1]).await?;
        let held = hold_order_1(&s).await?;
        let answer = behind(&s, held, edit_line(&s, 1, json!({"quantity": "2"}))).await?;
        assert!(relied(&answer), "{answer:?}");
        assert!(
            holds(
                &s,
                "(SELECT quantity = 1 FROM sales_order_line WHERE id = 1)"
            )
            .await
        );
        Ok(())
    })?
}

#[test]
fn a_constraint_page_locks_before_it_probes() -> Result {
    zn_sql::block_on(async {
        let s = lines_checked().await?;
        lines(&s).await?;
        let warm = edit_line(&s, 2, json!({"description": "Warm"})).await?;
        assert_eq!(warm.0, StatusCode::OK, "{}", warm.2);
        rely(&s, s.acme, "walking", "sales_order", &[1]).await?;
        let held = hold_order_1(&s).await?;
        let answer = behind(&s, held, edit_line(&s, 1, json!({"description": "E"}))).await?;
        assert!(relied(&answer), "{answer:?}");
        assert!(
            holds(
                &s,
                "(SELECT description = 'A' FROM sales_order_line WHERE id = 1)"
            )
            .await
        );
        Ok(())
    })?
}

#[test]
fn two_writers_children_of_one_owner_total_exact() -> Result {
    use zn_sql::query::{Cond, TableRef, Update, Value};
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        lines(&s).await?;
        let warm = edit_line(&s, 2, json!({"description": "Warm"})).await?;
        assert_eq!(warm.0, StatusCode::OK, "{}", warm.2);
        // Writer 1 changed line 2 to 100 and wrote order 1's total for it, not committed yet.
        let id = |s: &str| zn_sql::Ident::new(s);
        let w1 = s.db.db().begin(s.acme).await?;
        let set = |table: &str, row: i64, columns: &[&str], values: &[&str]| -> Result<Update> {
            Ok(Update {
                tenant: s.acme,
                from: TableRef {
                    table: id(table)?,
                    alias: id("u")?,
                },
                columns: columns
                    .iter()
                    .map(|c| id(c))
                    .collect::<std::result::Result<_, _>>()?,
                computed: vec![],
                rows: vec![(
                    row,
                    values
                        .iter()
                        .map(|v| Some(Value::Decimal((*v).to_owned())))
                        .collect(),
                )],
                filter: Cond::True,
                old: vec![],
                money: vec![],
            })
        };
        let line = set(
            "sales_order_line",
            2,
            &["quantity", "amount"],
            &["10", "100"],
        )?;
        assert_eq!(w1.update(&line).await?, 1);
        assert_eq!(
            w1.update(&set("sales_order", 1, &["total"], &["105"])?)
                .await?,
            1
        );
        // Writer 2 changes line 1: its settle waits for order 1 before it loads the lines, so it
        // sums writer 1's line, and its total counts both.
        let answer = behind(&s, w1, edit_line(&s, 1, json!({"quantity": "2"}))).await?;
        assert_eq!(answer.0, StatusCode::OK, "{answer:?}");
        assert!(holds(&s, "(SELECT total = 110 FROM sales_order WHERE id = 1)").await);
        Ok(())
    })?
}

// ── review fixes for #886: counts, order of refusals, creates | #833 step 4 ──

/// The shop without the orders' logic constraint (`within_credit_limit`), so a relied order is only
/// ever refused by its recompute page (`total`), never by a constraint page.
async fn unchecked_orders() -> Result<Server> {
    shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut Json| {
        let order = sales["models"]
            .as_array_mut()
            .ok_or("no models")?
            .iter_mut()
            .find(|m| m["id"] == "sales:order")
            .ok_or("no order")?;
        let constraints = order["constraints"]
            .as_array_mut()
            .ok_or("no constraints")?;
        let before = constraints.len();
        constraints.retain(|c| c["kind"] != "logic");
        if constraints.len() + 1 != before {
            return Err("the orders carry one logic constraint".into());
        }
        Ok(())
    })
    .await
}

/// `PATCH` of line `id` with `values` as Mia, only the patch measured: its status and what it sent.
async fn patch_line_measured(
    s: &Server,
    id: i64,
    values: Json,
) -> Result<(StatusCode, zn_testkit::Counts)> {
    let version = version(s, MIA, "sales:order_line", id).await?;
    let body = json!({"values": values, "version": version});
    let (answer, sent) = measure(s.patch(ACME, MIA, "sales:order_line", id, &body)).await;
    Ok((answer?.0, sent))
}

#[test]
fn h446_constraint_page_statement_counts() -> Result {
    zn_sql::block_on(async {
        let mut sent = Vec::new();
        for own in [false, true] {
            let s = lines_checked_reading(own).await?;
            lines(&s).await?;
            let (warm, _) = patch_line_measured(&s, 1, json!({"description": "Warm"})).await?;
            assert_eq!(warm, StatusCode::OK, "own {own}");
            // A description makes order 1's constraint due and changes no computed value.
            let (status, none) = patch_line_measured(&s, 1, json!({"description": "N"})).await?;
            assert_eq!(status, StatusCode::OK, "own {own}");
            // A job relying on another order costs nothing.
            rely(&s, s.acme, "checking", "sales_order", &[2]).await?;
            let (status, other) = patch_line_measured(&s, 1, json!({"description": "O"})).await?;
            assert_eq!(status, StatusCode::OK, "own {own}");
            assert_eq!(
                (other.statements, other.round_trips),
                (none.statements, none.round_trips),
                "own {own}: a job relying on another row adds nothing"
            );
            sent.push((none.statements, none.round_trips));
        }
        // The constraint page reads its root rows under the probe (`Loader::locked`). Reading an own
        // column, that read was sent before step 4 too (+0); reading none, it is the one statement
        // step 4 adds (+1). Both shapes therefore send the same, pinned here.
        assert_eq!(sent[0], sent[1], "no own column against an own column");
        assert_eq!(sent[1], (13, 12), "{sent:?}");
        Ok(())
    })?
}

#[test]
fn h444_comes_before_h446_on_one_write() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|_| Ok(())).await?;
        lines(&s).await?;
        // One job deletes line 1 (a member); another relies on order 1, whose total an edit or a
        // delete of line 1 makes due. The write meets the member first: `ZN-H444`.
        hide_in(&s, s.acme, "deleting", "sales_order_line", &[1]).await?;
        rely(&s, s.acme, "checking", "sales_order", &[1]).await?;
        let (status, _, body) = edit_line(&s, 1, json!({"quantity": "2"})).await?;
        assert!(deleting(&(status, body.clone())), "{status} {body}");
        let delete = s.delete(ACME, MIA, "sales:order_line", 1).await?;
        assert!(deleting(&delete), "{delete:?}");
        assert!(untouched(&s).await, "nothing written");
        // The member let go, the reliance alone answers `ZN-H446`.
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{a}', false);
             DELETE FROM zn_cascade WHERE tenant_id = {a} AND state = 'deleting';",
            a = s.acme.0
        ))
        .await?;
        let (status, _, body) = edit_line(&s, 1, json!({"quantity": "2"})).await?;
        assert!(relied(&(status, body.clone())), "{status} {body}");
        assert!(untouched(&s).await, "nothing written");
        Ok(())
    })?
}

/// The shop with the stored `sales:order.crew` (`crewOf`: how many people its customer has), and
/// people 101 and 102 of customer 1 (Rich).
async fn crewed() -> Result<Server> {
    let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut Json| {
        let exports = sales["logic"]["exports"]
            .as_array_mut()
            .ok_or("no exports")?;
        exports.push(json!("crewOf"));
        exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        let order = sales["models"]
            .as_array_mut()
            .ok_or("no models")?
            .iter_mut()
            .find(|m| m["id"] == "sales:order")
            .ok_or("no order")?;
        order["fields"].as_array_mut().ok_or("no fields")?.push(json!({
            "name": "crew", "stable_id": 90, "label": "Crew", "help": "The customer's people",
            "type": {"kind": "int"}, "readonly": true,
            "compute": {"function": "crewOf", "depends": ["customer.people.name"], "store": true}
        }));
        Ok(())
    })
    .await?;
    let a = s.acme.0;
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{a}', false);
         INSERT INTO contacts_contact (tenant_id, id, name, owner, parent) OVERRIDING SYSTEM VALUE
           VALUES ({a}, 101, 'First', 1, 1), ({a}, 102, 'Second', 1, 1);"
    ))
    .await?;
    Ok(s)
}

/// Creates an order of customer 1 as Alice and answers its stored `crew` read as the owner.
async fn crew_of_new_order(s: &Server, number: &str) -> Result<i64> {
    let values = json!({"values": {"number": number, "customer": 1, "currency": CURRENCY}});
    let made = s
        .post(ACME, ALICE, "sales:order", "records", &values)
        .await?;
    assert_eq!(made.0, StatusCode::CREATED, "{made:?}");
    let id = made.1["record"]["id"].as_i64().ok_or("no id")?;
    for crew in 0..3 {
        if holds(
            s,
            &format!("(SELECT crew = {crew} FROM sales_order WHERE id = {id})"),
        )
        .await
        {
            return Ok(crew);
        }
    }
    Err(format!("order {id}: no crew of 0 to 2").into())
}

#[test]
fn a_creates_computes_skip_the_rows_a_delete_job_takes() -> Result {
    zn_sql::block_on(async {
        let s = crewed().await?;
        assert_eq!(crew_of_new_order(&s, "C1").await?, 2, "both people");
        // A job deleting person 102: the new order's compute (`Create::jobs`) reads Rich's people
        // with 102 gone. Nothing recomputes a new order's crew after its create, so the value
        // written is the create's own.
        hide_in(&s, s.acme, "deleting", "contacts_contact", &[102]).await?;
        assert_eq!(crew_of_new_order(&s, "C2").await?, 1, "102 read as gone");
        // Still checking, the job has decided nothing: both count.
        release(&s, s.acme).await?;
        hide_in(&s, s.acme, "checking", "contacts_contact", &[102]).await?;
        assert_eq!(crew_of_new_order(&s, "C3").await?, 2, "nothing hidden");
        Ok(())
    })?
}

// ── a delete whose rule reads a stored value settles it first | docs/decisions.md 2.3 ──

/// Such a settle meets the delete jobs as the one at the end of the set does: a computed reference
/// newly pointing at a record being deleted answers `409 ZN-H444`, a row a job relies on
/// `409 ZN-H446`, also when a later op of the set deletes that row, and nothing is written.
#[test]
fn a_settle_before_a_delete_meets_the_delete_jobs_like_the_one_at_the_end() -> Result {
    zn_sql::block_on(async {
        let s = parties_ruled(&json!([{
            "name": "with_party", "model": "sales:order_line",
            "filter": ["party", "!=", null], "ops": { "delete": true },
        }]))
        .await?;
        let line =
            |id: i64| json!({ "op": "delete", "model": "sales:order_line", "id": id.to_string() });
        let set = json!([op_update(1, &json!({ "terms": "2" })), line(1), line(2)]);
        let kept = "(SELECT count(*) = 2 FROM sales_order_line WHERE \"order\" = 1) AND \
                    (SELECT terms IS NULL FROM sales_order WHERE id = 1)";
        freeze(&s, s.acme, "contacts_contact", &[2]).await?;
        let refused = run(&s, &set).await?;
        assert!(deleting(&refused), "{refused:?}");
        assert!(holds(&s, kept).await, "nothing written");
        release(&s, s.acme).await?;
        rely(&s, s.acme, "checking", "sales_order_line", &[2]).await?;
        let refused = run(&s, &set).await?;
        assert!(relied(&refused), "{refused:?}");
        assert!(holds(&s, kept).await, "nothing written");
        release(&s, s.acme).await?;
        // No job left: the lines get their party before the rule reads it, and both go.
        let (status, body) = run(&s, &set).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            holds(
                &s,
                "(SELECT count(*) = 0 FROM sales_order_line WHERE \"order\" = 1)"
            )
            .await
        );
        Ok(())
    })?
}

/// A run of deletes is judged on settled values too: two lines may go only while they have no
/// party, and the set gives them one first, so neither goes; judged on the old values both would,
/// in one statement.
#[test]
fn a_run_of_deletes_settles_what_its_rule_reads_before_it_locks() -> Result {
    zn_sql::block_on(async {
        let s = parties_ruled(&json!([{
            "name": "without_party", "model": "sales:order_line",
            "filter": ["party", "=", null], "ops": { "delete": true },
        }]))
        .await?;
        let line =
            |id: i64| json!({ "op": "delete", "model": "sales:order_line", "id": id.to_string() });
        let set = json!([op_update(1, &json!({ "terms": "2" })), line(1), line(2)]);
        let refused = run(&s, &set).await?;
        assert_eq!(
            err(&refused),
            (StatusCode::NOT_FOUND, "ZN-H406", None),
            "{refused:?}"
        );
        assert!(
            holds(
                &s,
                "(SELECT count(*) = 2 FROM sales_order_line WHERE \"order\" = 1 AND party IS NULL) \
                 AND (SELECT terms IS NULL FROM sales_order WHERE id = 1)"
            )
            .await,
            "nothing written"
        );
        // Without the update both go together, and nothing is settled.
        let before = s.state.run_meter().snapshot();
        let (status, body) = run(&s, &json!([line(1), line(2)])).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let after = s.state.run_meter().snapshot();
        assert_eq!(after.together, before.together + 1);
        assert_eq!(after.settles_named, before.settles_named);
        Ok(())
    })?
}

/// Logic that never returns stops such a settle at the logic deadline, with the answer of the one
/// at the end of the set.
#[test]
fn a_settle_before_a_delete_stops_at_the_logic_deadline_like_the_one_at_the_end() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut Json| {
            let exports = sales["logic"]["exports"]
                .as_array_mut()
                .ok_or("no exports")?;
            exports.push(json!("spinSchedule"));
            exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            sales["models"]
                .as_array_mut()
                .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
                .and_then(|m| m["fields"].as_array_mut())
                .ok_or("no fields of sales:order_line")?
                .push(json!({
                    "name": "spin", "stable_id": 9, "label": "Spin", "help": "Never computed",
                    "type": { "kind": "text" }, "readonly": true, "pii": false,
                    "compute": { "function": "spinSchedule", "depends": ["order.terms"], "store": true },
                }));
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "unspun", "model": "sales:order_line", "filter": ["spin", "=", null],
                    "ops": { "delete": true },
                }));
            Ok(())
        })
        .await?;
        orders(&s).await?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
               VALUES ({a}, 1, 'A', 1, 5, 5)"
        ))
        .await?;
        let terms = op_update(1, &json!({ "terms": "x" }));
        let line = json!({ "op": "delete", "model": "sales:order_line", "id": "1" });
        let end = run(&s, &json!([terms])).await?;
        let before = run(&s, &json!([terms, line])).await?;
        assert_eq!(
            err(&end),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H423", None),
            "{end:?}"
        );
        assert!(end.1.to_string().contains("ZN-L601"), "{}", end.1);
        assert_eq!(err(&before), err(&end), "{before:?}");
        assert_eq!(before.1["message"], end.1["message"]);
        Ok(())
    })?
}

/// Computes that never settle stop such a settle at the round limit, with the answer of the one at
/// the end of the set.
#[test]
fn a_settle_before_a_delete_stops_at_the_round_limit_like_the_one_at_the_end() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut Json| {
            let exports = sales["logic"]["exports"]
                .as_array_mut()
                .ok_or("no exports")?;
            exports.push(json!("turns"));
            exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            sales["models"]
                .as_array_mut()
                .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
                .and_then(|m| m["fields"].as_array_mut())
                .ok_or("no fields of sales:order_line")?
                .push(json!({
                    "name": "turn", "stable_id": 9, "label": "Turn", "help": "Always one more",
                    "type": { "kind": "int" }, "readonly": true,
                    "compute": { "function": "turns", "depends": ["order.terms", "order.lines.turn"],
                                 "store": true },
                }));
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "unturned", "model": "sales:order_line", "filter": ["turn", "=", null],
                    "ops": { "delete": true },
                }));
            Ok(())
        })
        .await?;
        orders(&s).await?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
               VALUES ({a}, 1, 'A', 1, 5, 5)"
        ))
        .await?;
        let terms = op_update(1, &json!({ "terms": "x" }));
        let line = json!({ "op": "delete", "model": "sales:order_line", "id": "1" });
        let end = run(&s, &json!([terms])).await?;
        assert!(!end.0.is_success(), "{end:?}");
        assert!(
            end.1.to_string().contains("keep changing each other"),
            "{}",
            end.1
        );
        let before = run(&s, &json!([terms, line])).await?;
        assert_eq!(err(&before), err(&end), "{before:?}");
        assert_eq!(before.1["message"], end.1["message"]);
        assert!(
            holds(
                &s,
                "(SELECT turn IS NULL FROM sales_order_line WHERE id = 1) AND \
                 (SELECT terms IS NULL FROM sales_order WHERE id = 1)"
            )
            .await,
            "nothing written"
        );
        Ok(())
    })?
}

/// What the set `ops` answers, without the id its message names and the request's, the statements it
/// sends and the settles it counts.
async fn seen(s: &Server, ops: &Json, id: i64) -> Result<(StatusCode, Json, u32, u64)> {
    let before = s.state.run_meter().snapshot().settles_named;
    let (answer, counts) = measure(run(s, ops)).await;
    let (status, mut body) = answer?;
    if let Some(text) = body["message"].as_str() {
        body["message"] = json!(text.replace(&format!("record {id} "), "record ? "));
    }
    body["request"] = Json::Null;
    let settles = s.state.run_meter().snapshot().settles_named - before;
    Ok((status, body, counts.statements, settles))
}

/// A line nobody has.
const NO_LINE: i64 = 999_999;

/// Line 2 is hidden from the caller, and the set itself makes the stored value its delete rule reads
/// due: a delete of it answers as one of a line that is not there, with the same statements and
/// settles, alone and in a run of deletes, also when the settle fails (the party is being deleted):
/// the value is settled for whatever row it is due, whichever line is named.
#[test]
fn a_hidden_record_whose_value_is_due_answers_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        let s = parties_ruled(&json!([
            {
                "name": "not_b", "model": "sales:order_line",
                "filter": ["description", "!=", "B"], "ops": { "read": true },
            },
            {
                "name": "with_party", "model": "sales:order_line",
                "filter": { "and": [["party", "!=", null], ["description", "!=", "B"]] },
                "ops": { "delete": true },
            },
        ]))
        .await?;
        let (status, body) = s.get(ACME, MIA, "sales:order_line", 2).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let line =
            |id: i64| json!({ "op": "delete", "model": "sales:order_line", "id": id.to_string() });
        let terms = op_update(1, &json!({ "terms": "2" }));
        // Warm the caches and the runtime.
        run(&s, &json!([terms, line(NO_LINE)])).await?;
        for failing in [false, true] {
            if failing {
                freeze(&s, s.acme, "contacts_contact", &[2]).await?;
            }
            let hidden = seen(&s, &json!([terms, line(2)]), 2).await?;
            let missing = seen(&s, &json!([terms, line(NO_LINE)]), NO_LINE).await?;
            assert_eq!(hidden, missing, "alone, failing: {failing}");
            let code = if failing { "ZN-H444" } else { "ZN-H406" };
            assert_eq!(
                (&hidden.1["code"], hidden.3),
                (&json!(code), 1),
                "{hidden:?}"
            );
            let hidden = seen(&s, &json!([terms, line(1), line(2)]), 2).await?;
            let missing = seen(&s, &json!([terms, line(1), line(NO_LINE)]), NO_LINE).await?;
            assert_eq!(hidden, missing, "in a run, failing: {failing}");
            assert_eq!(
                (&hidden.1["code"], hidden.3),
                (&json!(code), 1),
                "{hidden:?}"
            );
            let own = run(&s, &json!([terms, line(1)])).await?;
            if failing {
                assert!(deleting(&own), "{own:?}");
            } else {
                assert_eq!(own.0, StatusCode::OK, "{own:?}");
                s.owner(&format!(
                    "INSERT INTO sales_order_line (id, tenant_id, \"order\", description, quantity,
                       price, amount) OVERRIDING SYSTEM VALUE VALUES (1, {}, 1, 'A', 1, 5, 5);
                     UPDATE sales_order SET terms = NULL WHERE id = 1;
                     UPDATE sales_order_line SET party = NULL WHERE id = 2",
                    s.acme.0
                ))
                .await?;
            }
        }
        assert!(
            holds(
                &s,
                "(SELECT count(*) = 2 FROM sales_order_line WHERE \"order\" = 1)"
            )
            .await,
            "nothing else written"
        );
        Ok(())
    })?
}

/// The read rule itself reads the due value: line 1 is readable until the set gives it a party, so
/// the value is settled whatever the id before anyone asks whether the caller reads it, and a line
/// that leaves the caller's sight answers like one that is not there, also when that settle fails.
#[test]
fn a_read_rule_on_a_due_value_is_settled_whatever_the_id() -> Result {
    zn_sql::block_on(async {
        let s = parties_ruled(&json!([
            {
                "name": "no_party_yet", "model": "sales:order_line",
                "filter": ["party", "=", null], "ops": { "read": true },
            },
            {
                "name": "with_party", "model": "sales:order_line",
                "filter": ["party", "=", 1], "ops": { "delete": true },
            },
        ]))
        .await?;
        let (status, body) = s.get(ACME, MIA, "sales:order_line", 1).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let line =
            |id: i64| json!({ "op": "delete", "model": "sales:order_line", "id": id.to_string() });
        let terms = op_update(1, &json!({ "terms": "2" }));
        run(&s, &json!([terms, line(NO_LINE)])).await?;
        for failing in [false, true] {
            if failing {
                freeze(&s, s.acme, "contacts_contact", &[2]).await?;
            }
            let hidden = seen(&s, &json!([terms, line(1)]), 1).await?;
            let missing = seen(&s, &json!([terms, line(NO_LINE)]), NO_LINE).await?;
            assert_eq!(hidden, missing, "failing: {failing}");
            let code = if failing { "ZN-H444" } else { "ZN-H406" };
            assert_eq!(hidden.1["code"], json!(code), "{hidden:?}");
            assert_eq!(hidden.3, 1, "one settle");
        }
        let kept =
            "(SELECT count(*) = 2 FROM sales_order_line WHERE \"order\" = 1 AND party IS NULL)";
        assert!(holds(&s, kept).await, "nothing written");
        Ok(())
    })?
}

/// The read rule reads the due `party`, the delete rule another due value of another order's line:
/// what the read rule reads is settled first, so line 1, which the set takes out of the caller's
/// sight, settles the delete rule's value as a line that is not there does.
#[test]
fn a_read_rule_on_a_due_value_is_settled_before_the_read_is_asked() -> Result {
    zn_sql::block_on(async {
        let s = parties_ruled(&json!([
            {
                "name": "no_party_yet", "model": "sales:order_line",
                "filter": ["party", "=", null], "ops": { "read": true },
            },
            {
                "name": "large", "model": "sales:order_line",
                "filter": ["amount", ">", "100"], "ops": { "delete": true },
            },
        ]))
        .await?;
        s.owner(&format!(
            "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
               VALUES ({}, 2, 'A', 1, 5, 5)",
            s.acme.0
        ))
        .await?;
        let set = |id: i64| {
            json!([
                op_update(1, &json!({ "terms": "2" })),
                { "op": "update", "model": "sales:order_line", "id": "3", "values": { "quantity": "2" } },
                { "op": "delete", "model": "sales:order_line", "id": id.to_string() },
            ])
        };
        run(&s, &set(NO_LINE)).await?;
        let hidden = seen(&s, &set(1), 1).await?;
        let missing = seen(&s, &set(NO_LINE), NO_LINE).await?;
        assert_eq!(hidden, missing);
        assert_eq!(
            (&hidden.1["code"], hidden.3),
            (&json!("ZN-H406"), 2),
            "{hidden:?}"
        );
        Ok(())
    })?
}

/// A line the caller may delete and not read, by a read rule or without any read right on lines: a
/// value its delete rule reads is due for a line of another order only, and the delete goes through
/// as it does alone, one by one and in a run. When the set gives the line itself a party it no
/// longer may be deleted, and answers like one that is not there.
#[test]
fn a_deletable_record_the_caller_cannot_read_stays_deletable_while_its_value_is_due() -> Result {
    zn_sql::block_on(async {
        for no_right in [false, true] {
            let s = parties_patched(&|sales| {
                let rules = sales["rules"].as_array_mut().ok_or("no rules")?;
                rules.push(json!({
                    "name": "no_party", "model": "sales:order_line",
                    "filter": ["party", "=", null], "ops": { "delete": true },
                }));
                if !no_right {
                    rules.push(json!({
                        "name": "not_b", "model": "sales:order_line",
                        "filter": ["description", "!=", "B"], "ops": { "read": true },
                    }));
                    return Ok(());
                }
                for grant in sales["access"].as_array_mut().ok_or("no access")? {
                    if grant["model"] == "sales:order_line" {
                        grant["read"] = json!(false);
                    }
                }
                Ok(())
            })
            .await?;
            let a = s.acme.0;
            s.owner(&format!(
                "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price,
                   amount) VALUES ({a}, 2, 'A', 1, 5, 5), ({a}, 1, 'B', 1, 5, 5),
                   ({a}, 1, 'B', 1, 5, 5), ({a}, 1, 'B', 1, 5, 5)"
            ))
            .await?;
            let (status, body) = s.get(ACME, MIA, "sales:order_line", 2).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{no_right}: {body}");
            let line = |id: i64| json!({ "op": "delete", "model": "sales:order_line", "id": id.to_string() });
            let own = op_update(1, &json!({ "terms": "1" }));
            run(&s, &json!([own, line(NO_LINE)])).await?;
            let hidden = seen(&s, &json!([own, line(2)]), 2).await?;
            let missing = seen(&s, &json!([own, line(NO_LINE)]), NO_LINE).await?;
            assert_eq!(hidden, missing, "{no_right}");
            assert_eq!(
                (&hidden.1["code"], hidden.3),
                (&json!("ZN-H406"), 1),
                "{hidden:?}"
            );
            // Nothing due: the delete goes through and settles nothing.
            let before = s.state.run_meter().snapshot().settles_named;
            let done = run(&s, &json!([line(6)])).await?;
            assert_eq!(done.0, StatusCode::OK, "{no_right}: {done:?}");
            assert_eq!(s.state.run_meter().snapshot().settles_named, before);
            let gone = "(SELECT count(*) = 0 FROM sales_order_line WHERE id = 6)";
            assert!(holds(&s, gone).await, "{no_right}");
            // Due for another row: one delete, then a run of two, one of them readable under the rule.
            for (terms, ids) in [("1", vec![2]), ("2", vec![1, 4]), ("3", vec![5])] {
                let mut ops = vec![op_update(2, &json!({ "terms": terms }))];
                ops.extend(ids.iter().map(|&id| line(id)));
                let before = s.state.run_meter().snapshot();
                let done = run(&s, &json!(ops)).await?;
                assert_eq!(done.0, StatusCode::OK, "{no_right} {ids:?}: {done:?}");
                let after = s.state.run_meter().snapshot();
                assert_eq!(after.settles_named - before.settles_named, 1, "{ids:?}");
                assert_eq!(after.together - before.together, u64::from(ids.len() > 1));
                let gone = format!(
                    "(SELECT count(*) = 0 FROM sales_order_line WHERE id IN ({})) AND \
                     (SELECT party = {terms} FROM sales_order_line WHERE id = 3)",
                    ids.iter()
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                assert!(holds(&s, &gone).await, "{no_right} {ids:?}");
            }
        }
        Ok(())
    })?
}

// ── A computed reference that moves its row to another owner | #999 ──

/// [`parties`] whose contacts sum the lines they are the `party` of (`party_total`) and those of their
/// people (`group_total`). Contact 1 is one of contact 3's people, contact 2 one of contact 4's.
async fn party_sums() -> Result<Server> {
    let s = parties_patched(&|sales| {
        let sum = |name: &str, id: u32, function: &str, path: &str| {
            json!({"name": name, "stable_id": id, "label": name, "help": "A sum of lines",
                   "type": {"kind": "decimal", "precision": 16, "scale": 2}, "readonly": true,
                   "compute": {"function": function, "depends": [path], "store": true}})
        };
        sales["extensions"]
            .as_array_mut()
            .and_then(|e| e.iter_mut().find(|e| e["target"] == "contacts:contact"))
            .and_then(|e| e["fields"].as_array_mut())
            .ok_or("no contact extension")?
            .extend([
                json!({"name": "party_lines", "stable_id": 90, "label": "Lines",
                       "help": "The lines naming it",
                       "type": {"kind": "children", "target": "sales:order_line",
                                "inverse": "party"}}),
                sum("party_total", 91, "partyTotal", "party_lines.amount"),
                sum("group_total", 92, "groupTotal", "people.party_lines.amount"),
            ]);
        sales["logic"]["exports"]
            .as_array_mut()
            .ok_or("no exports")?
            .extend([json!("partyTotal"), json!("groupTotal")]);
        Ok(())
    })
    .await?;
    s.owner(
        "UPDATE contacts_contact SET parent = 3 WHERE id = 1; \
         UPDATE contacts_contact SET parent = 4 WHERE id = 2",
    )
    .await?;
    Ok(s)
}

/// Lines 1 and 2 (15 together) name the contact their order's terms do. When the terms change, the lines
/// move by a recompute, not by the write itself: the contact they leave is recomputed too, and so is the
/// one it is a person of.
#[test]
fn a_computed_reference_that_moves_leaves_the_old_parent_right() -> Result {
    zn_sql::block_on(async {
        let s = party_sums().await?;
        let recomputed =
            async |terms: &str, parties: &str, groups: &str| -> Result<zn_testkit::Counts> {
                let set = json!([op_update(1, &json!({ "terms": terms }))]);
                let (answer, sent) = measure(run(&s, &set)).await;
                let (status, body) = answer?;
                assert_eq!(status, StatusCode::OK, "terms {terms}: {body}");
                for (field, sums) in [("party_total", parties), ("group_total", groups)] {
                    let cond = format!(
                        "(SELECT array_agg(coalesce({field}, 0) ORDER BY id) = '{sums}' \
                     FROM contacts_contact)"
                    );
                    assert!(holds(&s, &cond).await, "terms {terms}: {cond}");
                }
                Ok(sent)
            };
        // No party: the runtime and the caches warm.
        recomputed("none", "{0,0,0,0}", "{0,0,0,0}").await?;
        let named = recomputed("1", "{15,0,0,0}", "{0,0,15,0}").await?;
        let left = recomputed("2", "{0,15,0,0}", "{0,0,0,15}").await?;
        recomputed("none", "{0,0,0,0}", "{0,0,0,0}").await?;
        // Rule 17: the recompute just read which contact the lines leave, so `party_total` costs no
        // statement more and `group_total` one, the step from that contact to the one it is a person
        // of. The contacts left run in the pages of the contacts reached.
        assert_eq!(
            (left.statements, left.round_trips),
            (named.statements + 1, named.round_trips + 1),
            "{left} against {named}"
        );
        Ok(())
    })?
}
