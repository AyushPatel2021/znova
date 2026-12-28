//! Gapless numbering through the record API (docs/decisions.md 7.17, SQ1), on the spec examples with
//! the sales order's `number` numbered as the example declares it (the shared fixture makes it a
//! plain field): a confirm numbers its orders without a gap, each once, in its period; a number is
//! given only on a create and only by an account-wide administrator (`403 ZN-H810`), kept, and raises
//! its series past it; it never changes (`409 ZN-H811`); a numbered order keeps its series
//! (`409 ZN-H812`) while an unnumbered one moves freely; logic never sets one (`logic.contract`).
mod common;

use common::shop::{ALICE, CURRENCY, MIA, RICH, numbered_number, shop_patched};
use common::{ACME, Result, Server, err};
use serde_json::{Value as Json, json};

const ORDER: &str = "sales:order";

async fn shop() -> Result<Server> {
    shop_patched(10_000, &numbered_number).await
}

/// An order of Rich for Alice quoted on `quoted_on`, with `extra` values.
fn quote(quoted_on: &str, extra: &Json) -> Json {
    let mut v = json!({
        "customer": RICH, "currency": CURRENCY, "salesperson": 1, "quoted_on": quoted_on,
        "lines": [{ "description": "Pen", "quantity": "2", "price": "1.50" }],
    });
    if let (Some(v), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
        v.extend(extra.clone());
    }
    v
}

async fn record(s: &Server, id: i64) -> Result<Json> {
    let (status, body) = s.get(ACME, ALICE, ORDER, id).await?;
    if !status.is_success() {
        return Err(format!("read {id}: {status} {body}").into());
    }
    Ok(body["record"].clone())
}

async fn confirm(s: &Server, ids: &[i64]) -> Result<(axum::http::StatusCode, Json)> {
    s.post(
        ACME,
        ALICE,
        ORDER,
        "actions/confirm",
        &json!({ "ids": ids }),
    )
    .await
}

#[test]
fn a_confirm_numbers_its_orders_once_without_a_gap_in_their_period() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let mut ids = Vec::new();
        for day in ["2026-12-03", "2026-12-09", "2027-01-02", "2026-12-20"] {
            ids.push(
                s.create(ACME, ALICE, ORDER, &quote(day, &json!({})))
                    .await?,
            );
        }
        assert_eq!(
            record(&s, ids[0]).await?["number"],
            Json::Null,
            "a quotation has none"
        );
        let (status, body) = confirm(&s, &ids[..3]).await?;
        assert!(status.is_success(), "{status} {body}");
        let mut december = Vec::new();
        for &id in &ids[..2] {
            december.push(record(&s, id).await?["number"].clone());
        }
        december.sort_by_key(ToString::to_string);
        assert_eq!(december, [json!("ORD-2612-0001"), json!("ORD-2612-0002")]);
        assert_eq!(record(&s, ids[2]).await?["number"], "ORD-2701-0001");
        assert_eq!(record(&s, ids[3]).await?["number"], Json::Null);
        // The fourth order, confirmed later, continues December's series.
        let (status, body) = confirm(&s, &[ids[3]]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, ids[3]).await?["number"], "ORD-2612-0003");
        let (status, body) = confirm(&s, &[ids[0]]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(
            record(&s, ids[0]).await?["number"],
            december[0],
            "a number is drawn once"
        );
        Ok(())
    })?
}

#[test]
fn only_an_administrator_gives_a_number_which_is_kept_and_raises_its_series() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let given = quote("2026-12-03", &json!({ "number": "ORD-2612-0040" }));
        let refused = s
            .post(ACME, ALICE, ORDER, "records", &json!({ "values": given }))
            .await?;
        assert_eq!(
            err(&refused),
            (
                axum::http::StatusCode::FORBIDDEN,
                "ZN-H810",
                Some("/values/number")
            )
        );
        let kept = s.create(ACME, MIA, ORDER, &given).await?;
        assert_eq!(record(&s, kept).await?["number"], "ORD-2612-0040");
        let next = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-10", &json!({})))
            .await?;
        let (status, body) = confirm(&s, &[next, kept]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, next).await?["number"], "ORD-2612-0041");
        assert_eq!(record(&s, kept).await?["number"], "ORD-2612-0040");
        // A number of another period than its record's date is refused with the write.
        let other = quote("2027-01-05", &json!({ "number": "ORD-2612-0050" }));
        let refused = s
            .post(ACME, MIA, ORDER, "records", &json!({ "values": other }))
            .await?;
        assert_eq!(
            (refused.0, err(&refused).1),
            (axum::http::StatusCode::CONFLICT, "ZN-H812"),
            "{refused:?}"
        );
        Ok(())
    })?
}

#[test]
fn a_number_never_changes_and_a_numbered_order_keeps_its_series() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let numbered = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        let open = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        let (status, body) = confirm(&s, &[numbered]).await?;
        assert!(status.is_success(), "{status} {body}");
        let patch = |id: i64, values: Json| {
            let s = &s;
            async move {
                let version = record(s, id).await?["version"].clone();
                s.patch(
                    ACME,
                    ALICE,
                    ORDER,
                    id,
                    &json!({ "version": version, "values": values }),
                )
                .await
            }
        };
        let changed = patch(numbered, json!({ "number": "ORD-2612-0009" })).await?;
        assert_eq!(
            err(&changed),
            (
                axum::http::StatusCode::CONFLICT,
                "ZN-H811",
                Some("/values/number")
            )
        );
        for moved in [json!("2027-01-03"), Json::Null] {
            let answer = patch(numbered, json!({ "quoted_on": moved })).await?;
            assert_eq!(
                (answer.0, err(&answer).1),
                (axum::http::StatusCode::CONFLICT, "ZN-H812"),
                "{moved}"
            );
        }
        let inside = patch(numbered, json!({ "quoted_on": "2026-12-31" })).await?;
        assert!(inside.0.is_success(), "{inside:?}");
        assert_eq!(record(&s, numbered).await?["number"], "ORD-2612-0001");
        let free = patch(open, json!({ "quoted_on": "2027-02-01" })).await?;
        assert!(free.0.is_success(), "an unnumbered order moves: {free:?}");
        let (status, body) = confirm(&s, &[open]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, open).await?["number"], "ORD-2702-0001");
        Ok(())
    })?
}

#[test]
fn logic_never_sets_a_number() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let args = json!({ "number": "Q1", "customer": RICH, "currency": CURRENCY });
        let (status, body) = s
            .post(
                ACME,
                ALICE,
                ORDER,
                "actions/quick_order",
                &json!({ "args": args }),
            )
            .await?;
        assert!(!status.is_success(), "{status} {body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("is numbered by its sequence")),
            "{body}"
        );
        Ok(())
    })?
}

// ── The `sequence.explicit` audit record | docs/decisions.md 7.17 part 5 ──

/// Fails unless ACME's `sequence.explicit` records, in `seq` order, are `bodies` (read by the
/// owner, whom row-level security does not filter; the tenant named in the query).
async fn explicit_records(s: &Server, bodies: &[Json]) -> Result {
    let want = Json::Array(bodies.to_vec()).to_string().replace('\'', "''");
    s.owner(&format!(
        "DO $$ DECLARE got jsonb; BEGIN \
         SELECT COALESCE(jsonb_agg(convert_from(body, 'UTF8')::jsonb ORDER BY seq), '[]') \
         INTO got FROM zn_audit WHERE tenant_id = {} AND kind = 'sequence.explicit'; \
         IF got IS DISTINCT FROM '{want}'::jsonb THEN \
         RAISE EXCEPTION 'the sequence.explicit records are %', got; END IF; END $$",
        s.acme.0
    ))
    .await
}

/// The record of a create by Mia (user 3) of orders `ids` giving numbers, `kept` matching.
fn explicit_body(ids: &[[i64; 2]], kept: usize) -> Json {
    json!({
        "actor": 3, "kind": "sequence.explicit", "subject": ORDER, "via": "api",
        "detail": { "fields": [{ "field": "number", "ids": ids, "kept": kept, "model": ORDER }] },
    })
}

#[test]
fn a_given_number_leaves_one_audit_record_and_a_drawn_one_none() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        // A drawn number writes none.
        let drawn = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        let (status, body) = confirm(&s, &[drawn]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, drawn).await?["number"], "ORD-2612-0001");
        explicit_records(&s, &[]).await?;
        // A given number matching the format: kept, raising its series, one record.
        let kept = s
            .create(
                ACME,
                MIA,
                ORDER,
                &quote("2026-12-03", &json!({ "number": "ORD-2612-0040" })),
            )
            .await?;
        explicit_records(&s, &[explicit_body(&[[kept, kept]], 1)]).await?;
        // One that does not match is kept as given and moves no counter; its record says so.
        let legacy = s
            .create(
                ACME,
                MIA,
                ORDER,
                &quote("2026-12-04", &json!({ "number": "LEGACY-7" })),
            )
            .await?;
        assert_eq!(record(&s, legacy).await?["number"], "LEGACY-7");
        explicit_records(
            &s,
            &[
                explicit_body(&[[kept, kept]], 1),
                explicit_body(&[[legacy, legacy]], 0),
            ],
        )
        .await?;
        // A keyed create sent twice commits once: one record more, the replay none.
        let values =
            json!({ "values": quote("2026-12-05", &json!({ "number": "ORD-2612-0050" })) });
        let mut ids = Vec::new();
        for _ in 0..2 {
            let req = axum::http::Request::builder()
                .method(axum::http::Method::POST)
                .uri(format!("/api/v1/models/{ORDER}/records"))
                .header(axum::http::header::HOST, ACME)
                .header("x-test-user", MIA)
                .header("idempotency-key", "explicit-once")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(values.to_string()))?;
            let (status, _, body) = s.send(req).await?;
            assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
            ids.push(body["record"]["id"].as_i64().ok_or("no id")?);
        }
        assert_eq!(ids[0], ids[1], "the replay answers the same record");
        explicit_records(
            &s,
            &[
                explicit_body(&[[kept, kept]], 1),
                explicit_body(&[[legacy, legacy]], 0),
                explicit_body(&[[ids[0], ids[0]]], 1),
            ],
        )
        .await?;
        Ok(())
    })?
}

// ── Concurrency and edges | docs/decisions.md 7.17 parts 3 and 4 ──

#[test]
fn two_confirms_of_one_quotation_at_once_draw_one_number() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let id = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        let ids = [id];
        let (one, two) = tokio::join!(confirm(&s, &ids), confirm(&s, &ids));
        let answers = [one?, two?];
        assert!(
            answers.iter().any(|(status, _)| status.is_success()),
            "{answers:?}"
        );
        assert_eq!(record(&s, id).await?["number"], "ORD-2612-0001");
        // The series moved once: the next order of the month takes the second number.
        let next = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-04", &json!({})))
            .await?;
        let (status, body) = confirm(&s, &[next]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, next).await?["number"], "ORD-2612-0002");
        Ok(())
    })?
}

#[test]
fn a_counter_held_past_the_lock_wait_answers_locked() -> Result {
    zn_sql::block_on(async {
        // The 10,000 is the lock cap (`ZN_LOCK_CAP`) of the other tests; the wait that ends in
        // `ZN-H454` is the lane's `ZN_DB_LOCK_TIMEOUT_MS` (default 2,000 ms).
        let s = shop_patched(10_000, &numbered_number).await?;
        let held = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        let other = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-04", &json!({})))
            .await?;
        // Another transaction keeps a number of December's series and holds its counter row.
        let registry = s.state.registry();
        let model = registry.model(ORDER).ok_or("no order model")?;
        let (_, numbered) = model
            .numbered()?
            .into_iter()
            .next()
            .ok_or("the order is not numbered")?;
        let kept = zn_sql::sequence::kept(held, &numbered.parts, "ORD-2612-0005")
            .ok_or("the number does not match")?;
        let mut numbering = zn_sql::sequence::Numbering::default();
        numbering.add(&model.table, numbered, &[], vec![kept]);
        let tx = s.state.db().begin(s.acme).await?;
        tx.draw(&numbering.draw(s.acme)).await?;
        let answer = confirm(&s, &[other]).await?;
        tx.rollback().await?;
        assert_eq!(
            (answer.0, err(&answer).1),
            (axum::http::StatusCode::CONFLICT, "ZN-H454"),
            "{answer:?}"
        );
        assert_eq!(record(&s, other).await?["number"], Json::Null);
        // Once free, the confirm draws the first number (the held keep rolled back).
        let (status, body) = confirm(&s, &[other]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, other).await?["number"], "ORD-2612-0001");
        Ok(())
    })?
}

#[test]
fn a_numbered_order_never_changes_company_and_a_confirm_dates_an_undated_one_today() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let numbered = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        // Sold by company 1 (set by the owner: Alice reads no company record).
        s.owner(&format!(
            "UPDATE sales_order SET company = 1 WHERE id = {numbered}"
        ))
        .await?;
        let (status, body) = confirm(&s, &[numbered]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, numbered).await?["number"], "ORD-2612-0001");
        let version = record(&s, numbered).await?["version"].clone();
        let moved = s
            .patch(
                ACME,
                ALICE,
                ORDER,
                numbered,
                &json!({ "version": version, "values": { "company": null } }),
            )
            .await?;
        assert_eq!(
            (moved.0, err(&moved).1),
            (axum::http::StatusCode::CONFLICT, "ZN-H812"),
            "a company is the order's scope: {moved:?}"
        );
        // An order without a date is dated the tenant's today when its confirm numbers it.
        let undated = s
            .create(
                ACME,
                ALICE,
                ORDER,
                &quote("", &json!({ "quoted_on": null })),
            )
            .await?;
        assert_eq!(record(&s, undated).await?["quoted_on"], Json::Null);
        let (status, body) = confirm(&s, &[undated]).await?;
        assert!(status.is_success(), "{status} {body}");
        let read = record(&s, undated).await?;
        let day = read["quoted_on"].as_str().ok_or("no date written")?;
        let (yy, month) = (day.get(2..4).ok_or("short")?, day.get(5..7).ok_or("short")?);
        // Without a company, its own series: the first of its month.
        assert_eq!(
            read["number"],
            json!(format!("ORD-{yy}{month}-0001")),
            "{read}"
        );
        Ok(())
    })?
}

/// The order numbered when it is cancelled, so the example's nightly expiry numbers what it cancels.
fn numbered_on_cancel(sales: &mut Json) -> Result {
    numbered_number(sales)?;
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == ORDER))
        .ok_or("no sales:order")?;
    for f in order["fields"].as_array_mut().ok_or("no fields")? {
        if f["name"] == "number" {
            f["sequence"]["assign"] = json!({ "when": { "state": ["cancelled"] } });
        }
    }
    Ok(())
}

#[test]
fn a_schedule_page_draws_before_its_job_commits() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &numbered_on_cancel).await?;
        let across =
            zn_sql::ddl::AppRole::new(zn_sql::Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
        zn_server::migrate::run(
            s.db.owner_url(),
            &[
                zn_jobs::framework_migrations(&common::app_role()?)?,
                zn_sql::across::framework_migrations(&common::app_role()?, &across)?,
            ],
        )
        .await?;
        // The job bounds of `common::jobs::setup`: a share of two writers per tenant.
        let mut pool = zn_sql::DbConfig::jobs(s.db.app_url(), 3);
        pool.waits.per_tenant = 2;
        let db = zn_sql::Db::connect(&pool).await?;
        let worker = zn_server::jobs::worker(
            &s.state,
            db,
            zn_auth::AuthConfig::default(),
            common::jobs::quick(),
        )?;
        let mut ids = Vec::new();
        for day in ["2025-03-10", "2025-03-20"] {
            ids.push(
                s.create(ACME, ALICE, ORDER, &quote(day, &json!({})))
                    .await?,
            );
        }
        let job = common::jobs::add(
            &s,
            &zn_jobs::NewJob::new(
                common::jobs::EXPIRE,
                json!({}),
                zn_jobs::RunAs::Role("sales:manager".into()),
            ),
        )
        .await?;
        let pass = worker.pass(s.acme).await?;
        assert_eq!(pass.outcomes, [(job, zn_jobs::Outcome::Done)]);
        let mut numbers = Vec::new();
        for &id in &ids {
            let read = record(&s, id).await?;
            assert_eq!(read["state"], "cancelled", "{read}");
            numbers.push(read["number"].clone());
        }
        numbers.sort_by_key(ToString::to_string);
        assert_eq!(numbers, [json!("ORD-2503-0001"), json!("ORD-2503-0002")]);
        // Counted once the page's draw answered (#557).
        assert_eq!(s.state.sequence_meter().snapshot().gapless, 2);
        Ok(())
    })?
}

// ── draw metrics | #557 ──

/// Patches `version` and `values` of order `id` as Alice.
async fn patch(s: &Server, id: i64, values: Json) -> Result<(axum::http::StatusCode, Json)> {
    let version = record(s, id).await?["version"].clone();
    s.patch(
        ACME,
        ALICE,
        ORDER,
        id,
        &json!({ "version": version, "values": values }),
    )
    .await
}

#[test]
fn draws_are_counted_per_kind_and_refusals_per_reason() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let stat = || s.state.sequence_meter().snapshot();
        assert_eq!(stat(), zn_server::records::SequenceStat::default());
        let mut ids = Vec::new();
        for day in ["2026-12-03", "2026-12-04"] {
            ids.push(
                s.create(ACME, ALICE, ORDER, &quote(day, &json!({})))
                    .await?,
            );
        }
        assert_eq!(stat().gapless, 0, "a quotation draws nothing");
        let (status, body) = confirm(&s, &ids).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(stat().gapless, 2);
        // Refused: a number given by a non-administrator, a number written, a series moved.
        let given = quote("2026-12-03", &json!({ "number": "ORD-2612-0040" }));
        let refused = s
            .post(ACME, ALICE, ORDER, "records", &json!({ "values": given }))
            .await?;
        assert_eq!(err(&refused).1, "ZN-H810");
        let written = patch(&s, ids[0], json!({ "number": "ORD-2612-0009" })).await?;
        assert_eq!(err(&written).1, "ZN-H811");
        let moved = patch(&s, ids[0], json!({ "quoted_on": "2027-01-03" })).await?;
        assert_eq!(err(&moved).1, "ZN-H812");
        // December's counter at its maximum: the next draw would pass it.
        s.owner(&format!(
            "UPDATE zn_sequence_counter SET next = {} WHERE tenant_id = {}",
            zn_sql::sequence::COUNTER_MAX,
            s.acme.0
        ))
        .await?;
        let last = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-05", &json!({})))
            .await?;
        let exhausted = confirm(&s, &[last]).await?;
        assert_eq!(err(&exhausted).1, "ZN-S351", "{exhausted:?}");
        assert_eq!(
            stat(),
            zn_server::records::SequenceStat {
                gapless: 2,
                fast: 0,
                explicit: 1,
                immutable: 1,
                series: 1,
                held: 0,
                exhausted: 1,
            }
        );
        Ok(())
    })?
}

#[test]
fn a_commit_that_fails_after_its_draw_counts_no_number() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        // Checked at COMMIT, after the draw answered: a numbered order fails the transaction.
        s.owner(
            "CREATE FUNCTION zt_refuse_numbered() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN IF NEW.number IS NOT NULL THEN RAISE EXCEPTION 'refused at commit'; END IF; \
             RETURN NEW; END $$; \
             CREATE CONSTRAINT TRIGGER zt_refuse_numbered AFTER UPDATE ON sales_order \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION zt_refuse_numbered();",
        )
        .await?;
        let id = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        let (status, body) = confirm(&s, &[id]).await?;
        assert!(!status.is_success(), "{status} {body}");
        assert_eq!(record(&s, id).await?["number"], Json::Null, "rolled back");
        assert_eq!(
            s.state.sequence_meter().snapshot(),
            zn_server::records::SequenceStat::default(),
            "a rolled-back draw counts no number and no refusal"
        );
        Ok(())
    })?
}

/// The order numbered as it is created, as a `fast` sequence.
fn numbered_fast_on_create(sales: &mut Json) -> Result {
    numbered_number(sales)?;
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == ORDER))
        .ok_or("no sales:order")?;
    for f in order["fields"].as_array_mut().ok_or("no fields")? {
        if f["name"] == "number" {
            f["sequence"]["assign"] = json!("create");
            f["sequence"]["kind"] = json!("fast");
        }
    }
    Ok(())
}

#[test]
fn a_create_numbered_as_it_is_made_counts_its_kind() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &numbered_fast_on_create).await?;
        for day in ["2026-12-03", "2026-12-04", "2026-12-05"] {
            let id = s
                .create(ACME, ALICE, ORDER, &quote(day, &json!({})))
                .await?;
            assert!(record(&s, id).await?["number"].is_string());
        }
        let stat = s.state.sequence_meter().snapshot();
        assert_eq!((stat.fast, stat.gapless), (3, 0));
        Ok(())
    })?
}

#[test]
fn a_schedule_page_refused_by_its_counter_counts_the_refusal_and_no_number() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &numbered_on_cancel).await?;
        let across =
            zn_sql::ddl::AppRole::new(zn_sql::Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
        zn_server::migrate::run(
            s.db.owner_url(),
            &[
                zn_jobs::framework_migrations(&common::app_role()?)?,
                zn_sql::across::framework_migrations(&common::app_role()?, &across)?,
            ],
        )
        .await?;
        let mut pool = zn_sql::DbConfig::jobs(s.db.app_url(), 3);
        pool.waits.per_tenant = 2;
        let db = zn_sql::Db::connect(&pool).await?;
        let worker = zn_server::jobs::worker(
            &s.state,
            db,
            zn_auth::AuthConfig::default(),
            common::jobs::quick(),
        )?;
        let id = s
            .create(ACME, ALICE, ORDER, &quote("2025-03-10", &json!({})))
            .await?;
        // March 2025's counter, made by a kept number drawn outside the record API (so nothing
        // is counted), then put at its maximum.
        let registry = s.state.registry();
        let model = registry.model(ORDER).ok_or("no order model")?;
        let (_, numbered) = model
            .numbered()?
            .into_iter()
            .next()
            .ok_or("the order is not numbered")?;
        let kept = zn_sql::sequence::kept(id, &numbered.parts, "ORD-2503-0005")
            .ok_or("the number does not match")?;
        let mut numbering = zn_sql::sequence::Numbering::default();
        numbering.add(&model.table, numbered, &[], vec![kept]);
        let tx = s.state.db().begin(s.acme).await?;
        tx.draw(&numbering.draw(s.acme)).await?;
        tx.commit().await?;
        s.owner(&format!(
            "UPDATE zn_sequence_counter SET next = {} WHERE tenant_id = {}",
            zn_sql::sequence::COUNTER_MAX,
            s.acme.0
        ))
        .await?;
        // The nightly expiry cancels the order, and its page's draw would pass the maximum.
        let job = common::jobs::add(
            &s,
            &zn_jobs::NewJob::new(
                common::jobs::EXPIRE,
                json!({}),
                zn_jobs::RunAs::Role("sales:manager".into()),
            ),
        )
        .await?;
        let pass = worker.pass(s.acme).await?;
        assert_eq!(pass.outcomes.len(), 1);
        assert_ne!(pass.outcomes[0], (job, zn_jobs::Outcome::Done), "refused");
        assert_eq!(record(&s, id).await?["number"], Json::Null);
        let stat = s.state.sequence_meter().snapshot();
        assert_eq!((stat.exhausted, stat.gapless), (1, 0), "{stat:?}");
        Ok(())
    })?
}
