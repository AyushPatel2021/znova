//! Gapless numbering through the record API (docs/decisions.md 7.17, SQ1), on the spec examples with
//! the sales order's `number` numbered as the example declares it (the shared fixture makes it a
//! plain field): a confirm numbers its orders without a gap, each once, in its period; a number is
//! given only on a create and only by an account-wide administrator (`403 ZN-H810`), kept, and raises
//! its series past it; it never changes (`409 ZN-H811`); a numbered order keeps its series
//! (`409 ZN-H812`) while an unnumbered one moves freely; logic never sets one (`logic.contract`).
//! A year a two-digit format cannot tell apart is refused when the order is numbered, and a taken
//! number answers `409 ZN-H416`.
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
                taken: 0,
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

// ── What reads the date a numbering fills | docs/decisions.md 7.17 part 2, #1010 ──

/// Changes the sales order's manifest by `change` and lists `functions` as exports.
fn on_order(
    sales: &mut Json,
    functions: &[&str],
    change: impl FnOnce(&mut Json) -> Result,
) -> Result {
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend(functions.iter().map(|f| json!(f)));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    change(
        sales["models"]
            .as_array_mut()
            .and_then(|m| m.iter_mut().find(|m| m["id"] == ORDER))
            .ok_or("no sales:order")?,
    )
}

/// Adds `items` to the list `key` of the order.
fn extend(order: &mut Json, key: &str, items: Vec<Json>) -> Result {
    order[key].as_array_mut().ok_or("no list")?.extend(items);
    Ok(())
}

/// The order numbered at its confirm, with `due_on`, a required stored date 30 days after its
/// `quoted_on` when `required`.
fn due(sales: &mut Json, required: bool) -> Result {
    numbered_number(sales)?;
    on_order(sales, &["dueOn"], |order| {
        let field = json!({
            "name": "due_on", "stable_id": 60, "label": "Due on", "help": "30 days after the quote",
            "type": { "kind": "date" }, "readonly": true, "required": required, "pii": false,
            "compute": { "function": "dueOn", "depends": ["quoted_on"], "store": true },
        });
        extend(order, "fields", vec![field])
    })
}

fn dated(sales: &mut Json) -> Result {
    due(sales, false)
}

/// The order's field `name`.
fn field<'j>(order: &'j mut Json, name: &str) -> Result<&'j mut Json> {
    Ok(order["fields"]
        .as_array_mut()
        .and_then(|f| f.iter_mut().find(|f| f["name"] == name))
        .ok_or("no such field")?)
}

/// An order without a date, with `extra` values.
fn undated(extra: &Json) -> Json {
    let mut v = quote("", &json!({ "quoted_on": null }));
    if let (Some(v), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
        v.extend(extra.clone());
    }
    v
}

/// Fails unless every one of `ids` has a number, a date, and is due 30 days after it.
async fn due_after_30_days(s: &Server, ids: &[i64]) -> Result {
    for &id in ids {
        let read = record(s, id).await?;
        assert!(
            read["number"].is_string() && read["quoted_on"].is_string(),
            "{read}"
        );
    }
    let list: Vec<String> = ids.iter().map(ToString::to_string).collect();
    let stale = format!(
        "EXISTS (SELECT 1 FROM sales_order WHERE id IN ({}) \
         AND due_on IS DISTINCT FROM quoted_on + 30)",
        list.join(", ")
    );
    assert!(
        common::settle::holds(s, &format!("NOT {stale}")).await,
        "a due date does not follow its order's date"
    );
    Ok(())
}

/// Creates the order `values` as Alice; its id and the statements it sent.
async fn created(s: &Server, values: &Json) -> Result<(i64, u32)> {
    let body = json!({ "values": values });
    let (answer, sent) = zn_testkit::measure(s.post(ACME, ALICE, ORDER, "records", &body)).await;
    let (status, body) = answer?;
    assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
    Ok((
        body["record"]["id"].as_i64().ok_or("no id")?,
        sent.statements,
    ))
}

/// Confirms `ids`; the statements it sent.
async fn confirmed(s: &Server, ids: &[i64]) -> Result<u32> {
    let (answer, sent) = zn_testkit::measure(confirm(s, ids)).await;
    let (status, body) = answer?;
    assert!(status.is_success(), "{status} {body}");
    Ok(sent.statements)
}

#[test]
fn a_confirm_that_fills_the_date_recomputes_what_reads_it() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &dated).await?;
        let (one, _) = created(&s, &undated(&json!({}))).await?;
        assert_eq!(record(&s, one).await?["due_on"], Json::Null);
        confirmed(&s, &[one]).await?;
        due_after_30_days(&s, &[one]).await?;
        // Three together, one of them dated already: one run, and the dated one keeps its date.
        let mut ids = vec![created(&s, &quote("2026-12-03", &json!({}))).await?.0];
        for _ in 0..2 {
            ids.push(created(&s, &undated(&json!({}))).await?.0);
        }
        confirmed(&s, &ids).await?;
        due_after_30_days(&s, &ids).await?;
        let kept = record(&s, ids[0]).await?;
        assert_eq!(
            (&kept["quoted_on"], &kept["due_on"]),
            (&json!("2026-12-03"), &json!("2027-01-02"))
        );
        let runs = s.state.run_meter().snapshot();
        assert_eq!((runs.together, runs.static_ops), (1, 0), "{runs:?}");
        Ok(())
    })?
}

/// The first op of a run cancels its order, the second confirms one: only the second fills a date,
/// and its due date follows although the first op numbers nothing.
#[test]
fn a_run_fills_the_date_of_the_orders_it_numbers_and_no_other() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &dated).await?;
        let (cancelled, _) = created(&s, &undated(&json!({}))).await?;
        let (numbered, _) = created(&s, &undated(&json!({}))).await?;
        let set = |id: i64, state: &str| {
            json!({ "op": "update", "model": ORDER, "id": id.to_string(),
                    "values": { "state": state } })
        };
        let ops = json!([set(cancelled, "cancelled"), set(numbered, "confirmed")]);
        let body = json!({ "ids": [cancelled], "args": { "ops": ops.to_string() } });
        let (status, answer) = s.post(ACME, MIA, ORDER, "actions/run_ops", &body).await?;
        assert!(status.is_success(), "{status} {answer}");
        due_after_30_days(&s, &[numbered]).await?;
        let read = record(&s, cancelled).await?;
        assert_eq!(
            (&read["state"], &read["quoted_on"], &read["due_on"]),
            (&json!("cancelled"), &Json::Null, &Json::Null)
        );
        let runs = s.state.run_meter().snapshot();
        assert_eq!((runs.together, runs.static_ops), (1, 0), "{runs:?}");
        Ok(())
    })?
}

/// A record API update of the state alone, and one that gives the date with it.
#[test]
fn an_update_that_fills_the_date_recomputes_what_reads_it() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &dated).await?;
        for values in [
            json!({ "state": "confirmed" }),
            json!({ "state": "confirmed", "quoted_on": null }),
            json!({ "state": "confirmed", "quoted_on": "2026-12-03" }),
        ] {
            let (id, _) = created(&s, &undated(&json!({}))).await?;
            let (status, body) = patch(&s, id, values).await?;
            assert!(status.is_success(), "{status} {body}");
            due_after_30_days(&s, &[id]).await?;
        }
        Ok(())
    })?
}

/// A create straight into the numbered state: the due date is computed from the filled date, though
/// it is required, for one statement more than with a date given, one for a whole write set, and none
/// where nothing reads the date.
#[test]
fn a_create_that_fills_the_date_computes_from_it_for_one_statement() -> Result {
    zn_sql::block_on(async {
        let state = json!({ "state": "confirmed" });
        let given = quote("2026-12-03", &state);
        let s = shop_patched(10_000, &|sales: &mut Json| due(sales, true)).await?;
        created(&s, &given).await?;
        let (dated, plain) = created(&s, &given).await?;
        let (filled, more) = created(&s, &undated(&state)).await?;
        due_after_30_days(&s, &[dated, filled]).await?;
        assert_eq!(more, plain + 1, "the tenant's day, read once");
        // Two creates of one write set read it once.
        let ops = |on: &Json| {
            let values = json!({ "customer": RICH.to_string(), "currency": CURRENCY.to_string(),
                "salesperson": "1", "state": "confirmed", "quoted_on": on });
            let op = json!({ "op": "create", "model": ORDER, "values": values });
            json!({ "ids": [dated], "args": { "ops": json!([op, op]).to_string() } })
        };
        let (mut sent, mut made) = (Vec::new(), Vec::new());
        // A write set gives a date as days: 2026-12-04 is day 20791.
        for on in [json!(20791), json!(20791), Json::Null] {
            let body = ops(&on);
            let run = s.post(ACME, MIA, ORDER, "actions/run_ops", &body);
            let (answer, counts) = zn_testkit::measure(run).await;
            let (status, answer) = answer?;
            assert!(status.is_success(), "{status} {answer}");
            sent.push(counts.statements);
            for order in answer["created"].as_array().ok_or("no created")? {
                made.push(order["id"].as_i64().ok_or("no id")?);
            }
        }
        assert_eq!(sent[2], sent[1] + 1, "{sent:?}");
        assert_eq!(made.len(), 6, "two orders a set");
        due_after_30_days(&s, &made).await?;
        // Nothing reads the date: the insert fills it, and nothing more is sent.
        let s = shop().await?;
        created(&s, &given).await?;
        let (_, plain) = created(&s, &given).await?;
        let (filled, same) = created(&s, &undated(&state)).await?;
        assert_eq!(same, plain);
        assert!(record(&s, filled).await?["quoted_on"].is_string());
        Ok(())
    })?
}

/// The date is filled after the function defaults: a default of the date wins over the fill, and a
/// default of the state makes the row due for it.
#[test]
fn a_function_default_comes_before_the_filled_date() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &|sales: &mut Json| {
            due(sales, true)?;
            on_order(sales, &["bornConfirmed", "quotedInMay"], |order| {
                field(order, "quoted_on")?["default_function"] = json!("quotedInMay");
                let state = field(order, "state")?.as_object_mut().ok_or("no state")?;
                state.remove("default");
                state.insert("default_function".to_owned(), json!("bornConfirmed"));
                Ok(())
            })
        })
        .await?;
        let mut values = undated(&json!({}));
        let (filled, _) = created(&s, &values).await?;
        due_after_30_days(&s, &[filled]).await?;
        values
            .as_object_mut()
            .ok_or("no values")?
            .remove("quoted_on");
        let (default, _) = created(&s, &values).await?;
        let read = record(&s, default).await?;
        assert_eq!(
            (&read["quoted_on"], &read["due_on"], &read["number"]),
            (
                &json!("2010-05-01"),
                &json!("2010-05-31"),
                &json!("ORD-1005-0001")
            )
        );
        Ok(())
    })?
}

/// A create numbered as it is made, without a date.
#[test]
fn a_create_numbered_on_create_computes_from_the_filled_date() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &|sales: &mut Json| {
            due(sales, true)?;
            on_order(sales, &[], |order| {
                field(order, "number")?["sequence"]["assign"] = json!("create");
                Ok(())
            })
        })
        .await?;
        let (id, _) = created(&s, &undated(&json!({}))).await?;
        due_after_30_days(&s, &[id]).await
    })?
}

/// The order numbered at its confirm, with the logic constraint `function` on its date alone.
fn quoted_check(sales: &mut Json, function: &str, message: &str) -> Result {
    numbered_number(sales)?;
    on_order(sales, &[function], |order| {
        let check = json!({ "kind": "logic", "name": "quoted_check", "function": function,
            "depends": ["quoted_on"], "message": message });
        extend(order, "constraints", vec![check])
    })
}

/// A logic constraint that reads only the date judges the filled one.
#[test]
fn a_constraint_on_the_date_judges_the_filled_one() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &|sales: &mut Json| {
            quoted_check(sales, "quotedEarly", "Quoted since 2020")
        })
        .await?;
        let (early, _) = created(&s, &quote("2019-12-03", &json!({}))).await?;
        confirmed(&s, &[early]).await?;
        let mut ids = Vec::new();
        for _ in 0..2 {
            ids.push(created(&s, &undated(&json!({}))).await?.0);
        }
        // One alone, then both as a run.
        for ids in [&ids[..1], &ids[..]] {
            let refused = confirm(&s, ids).await?;
            assert_eq!(err(&refused).1, "ZN-H422", "{refused:?}");
        }
        for id in ids {
            let read = record(&s, id).await?;
            assert_eq!(
                (&read["state"], &read["quoted_on"]),
                (&json!("draft"), &Json::Null)
            );
        }
        Ok(())
    })?
}

/// The caller check `quoted_before` on the date: none yet, or before `day`, for an order of no
/// company of the caller's.
fn quoted_before(sales: &mut Json, day: &str) -> Result {
    numbered_number(sales)?;
    on_order(sales, &[], |order| {
        let check = json!({ "kind": "caller", "name": "quoted_before",
            "filter": { "or": [["quoted_on", "=", null], ["quoted_on", "<", day],
                               ["company", "in", { "$ctx": "companies" }]] },
            "message": "Quoted too late", "field": "quoted_on" });
        extend(order, "constraints", vec![check])
    })
}

/// A caller check that reads the date judges the filled one like a given one, for one statement; a
/// date the order had costs none.
#[test]
fn a_caller_check_on_the_date_judges_the_filled_one() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &|sales: &mut Json| {
            quoted_before(sales, "2020-01-01")
        })
        .await?;
        let (id, _) = created(&s, &undated(&json!({}))).await?;
        for values in [
            json!({ "state": "confirmed", "quoted_on": "2026-12-03" }),
            json!({ "state": "confirmed" }),
        ] {
            let refused = patch(&s, id, values).await?;
            assert_eq!(
                err(&refused),
                (
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    "ZN-H950",
                    Some("/values/quoted_on")
                ),
                "{refused:?}"
            );
        }
        let refused = confirm(&s, &[id]).await?;
        assert_eq!(err(&refused).1, "ZN-H950", "{refused:?}");
        assert_eq!(record(&s, id).await?["state"], "draft");
        // A check that passes costs the confirm its one statement.
        let mut sent = Vec::new();
        for s in [
            shop().await?,
            shop_patched(10_000, &|sales: &mut Json| {
                quoted_before(sales, "2999-01-01")
            })
            .await?,
        ] {
            let mut last = [0; 2];
            for _ in 0..2 {
                let (open, _) = created(&s, &undated(&json!({}))).await?;
                let (given, _) = created(&s, &quote("2026-12-03", &json!({}))).await?;
                last = [
                    confirmed(&s, &[open]).await?,
                    confirmed(&s, &[given]).await?,
                ];
            }
            sent.push(last);
        }
        assert_eq!(sent[1], [sent[0][0] + 1, sent[0][1]], "{sent:?}");
        Ok(())
    })?
}

/// Orders without a date, then dated `day` past the caller's checks and constraints, as an older
/// rule or a colleague with more companies left them.
async fn dated_before(s: &Server, day: &str, orders: usize) -> Result<Vec<i64>> {
    let mut ids = Vec::with_capacity(orders);
    for _ in 0..orders {
        let (id, _) = created(s, &undated(&json!({}))).await?;
        s.owner(&format!(
            "UPDATE sales_order SET quoted_on = '{day}' WHERE id = {id}"
        ))
        .await?;
        ids.push(id);
    }
    Ok(ids)
}

/// A date the order already had is not the confirm's: a caller check that refuses it for this caller
/// judges it neither at the confirm, alone or in a run, nor when `confirmed` is sent again. In a run
/// with an order whose date is filled, only that one is judged. The draw still judges its year, so
/// the date is one of the 100 years the format's two digits number.
#[test]
fn a_caller_check_leaves_a_date_the_confirm_did_not_fill() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &|sales: &mut Json| {
            quoted_before(sales, "2070-01-01")
        })
        .await?;
        let ids = dated_before(&s, "2070-12-03", 5).await?;
        let state = json!({ "state": "confirmed" });
        // Named, the date is judged.
        let refused = patch(&s, ids[0], json!({ "quoted_on": "2070-12-04" })).await?;
        assert_eq!(err(&refused).1, "ZN-H950", "{refused:?}");
        for _ in 0..2 {
            let (status, body) = patch(&s, ids[0], state.clone()).await?;
            assert!(status.is_success(), "{status} {body}");
        }
        confirmed(&s, &ids[1..2]).await?;
        confirmed(&s, &ids[2..4]).await?;
        let (open, _) = created(&s, &undated(&json!({}))).await?;
        confirmed(&s, &[ids[4], open]).await?;
        for &id in ids.iter().chain([&open]) {
            assert!(record(&s, id).await?["number"].is_string(), "{id}");
        }
        let runs = s.state.run_meter().snapshot();
        assert_eq!((runs.together, runs.static_ops), (2, 0), "{runs:?}");
        Ok(())
    })?
}

/// An order that holds a number outside the format and no date is not numbered at its confirm, so its
/// date is not filled: a caller check that refuses a null date of an order of no company judges it
/// neither alone nor in a run with an order whose date is filled.
#[test]
fn a_caller_check_leaves_the_empty_date_of_an_order_with_a_number() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &|sales: &mut Json| {
            numbered_number(sales)?;
            on_order(sales, &[], |order| {
                let check = json!({ "kind": "caller", "name": "quoted",
                    "filter": { "or": [["quoted_on", "<", "2999-01-01"],
                                       ["company", "in", { "$ctx": "companies" }]] },
                    "message": "Not quoted", "field": "quoted_on" });
                extend(order, "constraints", vec![check])
            })
        })
        .await?;
        let mut ids = Vec::new();
        for extra in [
            json!({ "number": "LEGACY-7" }),
            json!({ "number": "LEGACY-8" }),
            json!({}),
        ] {
            let values = quote("2026-12-03", &extra);
            let id = s.create(ACME, MIA, ORDER, &values).await?;
            // Left without a date, as from before the check.
            s.owner(&format!(
                "UPDATE sales_order SET quoted_on = NULL WHERE id = {id}"
            ))
            .await?;
            ids.push(id);
        }
        // Named, an empty date is judged.
        let refused = patch(&s, ids[2], json!({ "quoted_on": null })).await?;
        assert_eq!(err(&refused).1, "ZN-H950", "{refused:?}");
        let (status, body) = patch(&s, ids[0], json!({ "state": "confirmed" })).await?;
        assert!(status.is_success(), "{status} {body}");
        confirmed(&s, &ids[1..]).await?;
        for (&id, number) in ids.iter().zip(["LEGACY-7", "LEGACY-8"]) {
            let read = record(&s, id).await?;
            assert_eq!(
                (&read["state"], &read["number"], &read["quoted_on"]),
                (&json!("confirmed"), &json!(number), &Json::Null)
            );
        }
        let filled = record(&s, ids[2]).await?;
        assert!(
            filled["number"].is_string() && filled["quoted_on"].is_string(),
            "{filled}"
        );
        let runs = s.state.run_meter().snapshot();
        assert_eq!((runs.together, runs.static_ops), (1, 0), "{runs:?}");
        Ok(())
    })?
}

/// The same for a logic constraint on the date.
#[test]
fn a_constraint_leaves_a_date_the_confirm_did_not_fill() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &|sales: &mut Json| {
            quoted_check(sales, "quotedLate", "Quoted before 2020")
        })
        .await?;
        let ids = dated_before(&s, "2019-12-03", 3).await?;
        let state = json!({ "state": "confirmed" });
        let refused = patch(&s, ids[0], json!({ "quoted_on": "2019-12-04" })).await?;
        assert_eq!(err(&refused).1, "ZN-H422", "{refused:?}");
        for _ in 0..2 {
            let (status, body) = patch(&s, ids[0], state.clone()).await?;
            assert!(status.is_success(), "{status} {body}");
        }
        confirmed(&s, &ids[1..2]).await?;
        let (open, _) = created(&s, &undated(&json!({}))).await?;
        confirmed(&s, &[ids[2], open]).await?;
        for &id in ids.iter().chain([&open]) {
            assert!(record(&s, id).await?["number"].is_string(), "{id}");
        }
        let runs = s.state.run_meter().snapshot();
        assert_eq!((runs.together, runs.static_ops), (1, 0), "{runs:?}");
        Ok(())
    })?
}

/// A date read through the order's own model: the records of a bulk confirm go one by one, since the
/// ones one of them makes due could depend on the order of the ops, and each child follows its parent.
#[test]
fn a_date_read_through_the_model_itself_confirms_record_by_record() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(10_000, &|sales: &mut Json| {
            dated(sales)?;
            on_order(sales, &["parentDay"], |order| {
                let parent = json!({ "name": "parent", "stable_id": 61, "label": "Parent",
                    "help": "The order it follows", "type": { "kind": "ref", "target": ORDER } });
                let day = json!({ "name": "parent_day", "stable_id": 62, "label": "Parent day",
                    "help": "When the parent was quoted", "type": { "kind": "date" },
                    "readonly": true, "pii": false,
                    "compute": { "function": "parentDay", "depends": ["parent.quoted_on"],
                                 "store": true } });
                extend(order, "fields", vec![parent, day])
            })
        })
        .await?;
        let (parent, _) = created(&s, &undated(&json!({}))).await?;
        let (child, _) = created(&s, &undated(&json!({ "parent": parent }))).await?;
        confirmed(&s, &[parent, child]).await?;
        due_after_30_days(&s, &[parent, child]).await?;
        let (up, down) = (record(&s, parent).await?, record(&s, child).await?);
        assert_eq!(down["parent_day"], up["quoted_on"], "{down}");
        let runs = s.state.run_meter().snapshot();
        assert_eq!((runs.together, runs.static_ops), (0, 2), "{runs:?}");
        Ok(())
    })?
}

// ── The two-digit year | #1011 ──

/// An order dated 3 December of year 26 by mistake is saved and edited, and refused only when it
/// would be numbered, whichever write confirms it. With its date corrected it gets December's
/// first number: the refusal left no counter behind.
#[test]
fn a_mistyped_year_is_refused_at_the_number_and_blocks_no_series() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let conflict = axum::http::StatusCode::CONFLICT;
        let id = s
            .create(ACME, ALICE, ORDER, &quote("0026-12-03", &json!({})))
            .await?;
        let edited = patch(&s, id, json!({ "terms": "Pay in May" })).await?;
        assert!(edited.0.is_success(), "a quotation saves: {edited:?}");
        let by_action = confirm(&s, &[id]).await?;
        let by_update = patch(&s, id, json!({ "state": "confirmed" })).await?;
        for refused in [by_action, by_update] {
            assert_eq!((refused.0, err(&refused).1), (conflict, "ZN-H812"));
            assert_eq!(refused.1["id"], json!(id), "{refused:?}");
            let message = refused.1["message"].as_str().unwrap_or_default();
            assert!(message.contains("two digits of the year"), "{refused:?}");
        }
        let read = record(&s, id).await?;
        assert_eq!(
            (&read["state"], &read["number"]),
            (&json!("draft"), &Json::Null)
        );
        assert_eq!(s.state.sequence_meter().snapshot().series, 2);
        // Date and state in one write are judged on the date it leaves.
        let mended = patch(
            &s,
            id,
            json!({ "state": "confirmed", "quoted_on": "2026-12-03" }),
        )
        .await?;
        assert!(mended.0.is_success(), "{mended:?}");
        assert_eq!(record(&s, id).await?["number"], "ORD-2612-0001");
        Ok(())
    })?
}

/// A series a stray number blocks (an order of year 26 numbered before the draw judged years):
/// the next draw answers the clash, `409 ZN-H416`, counted as `taken`, until an administrator
/// gives the next free number, which moves the series on. The stray order still saves, and its
/// date stays in its own period.
#[test]
fn a_taken_number_answers_a_conflict_until_the_series_is_moved_past_it() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let conflict = axum::http::StatusCode::CONFLICT;
        let mut ids = Vec::new();
        for _ in 0..2 {
            ids.push(
                s.create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
                    .await?,
            );
        }
        let (stray, next) = (ids[0], ids[1]);
        s.owner(&format!(
            "UPDATE sales_order SET number = 'ORD-2612-0001', state = 'confirmed', quoted_on = \
             '0026-12-03' WHERE tenant_id = {} AND id = {stray}",
            s.acme.0
        ))
        .await?;
        let taken = confirm(&s, &[next]).await?;
        assert_eq!((taken.0, err(&taken).1), (conflict, "ZN-H416"), "{taken:?}");
        let fix = taken.1["fix"].as_str().unwrap_or_default();
        assert!(fix.contains("next free number"), "{taken:?}");
        assert_eq!(s.state.sequence_meter().snapshot().taken, 1);
        assert_eq!(record(&s, next).await?["number"], Json::Null);
        for (values, fine) in [
            (json!({ "terms": "Pay in May" }), true),
            (json!({ "quoted_on": "0026-12-20" }), true),
            (json!({ "quoted_on": "2026-12-03" }), false),
        ] {
            let answer = patch(&s, stray, values.clone()).await?;
            if fine {
                assert!(answer.0.is_success(), "{values}: {answer:?}");
            } else {
                assert_eq!(
                    (answer.0, err(&answer).1),
                    (conflict, "ZN-H812"),
                    "{values}"
                );
            }
        }
        let given = quote("2026-12-04", &json!({ "number": "ORD-2612-0002" }));
        s.create(ACME, MIA, ORDER, &given).await?;
        // A given number another record holds is the write's own clash, not the draw's.
        let twice = s
            .post(ACME, MIA, ORDER, "records", &json!({ "values": given }))
            .await?;
        assert_eq!((twice.0, err(&twice).1), (conflict, "ZN-H416"), "{twice:?}");
        assert_eq!(s.state.sequence_meter().snapshot().taken, 1);
        let (status, body) = confirm(&s, &[next]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, next).await?["number"], "ORD-2612-0003");
        Ok(())
    })?
}
