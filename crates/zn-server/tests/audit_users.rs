//! The audit records of writes to user records end to end (docs/decisions.md 7.7 "As built
//! (AUDIT-1, the user writers)"), on the spec examples (`common::shop`) as Mia, the account-wide
//! administrator (user 3):
//!
//! - a create writes one `user.create` with whether the user signs in and its roles;
//! - a write of the roles writes one `user.roles` with what it gave (the whole list, or what it
//!   added and removed), and none when the links did not change;
//! - turning the active marker off and on writes `user.disable` and `user.enable`, and a save
//!   sending the value it holds writes none, nor does a write of another field; each disable is
//!   followed by the `session.revoke` of the sessions it ended (7.7 "Ending sessions");
//! - an action's write comes `via` `action`; a refused write leaves no record;
//! - each record rides the commit wave: one statement more, no round trip more (the disabled
//!   users' sessions end in one statement more for all of them);
//! - the chain verifies after all of them.

mod common;

use common::shop::{ALICE, MIA, RICH, order, shop, shop_patched};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_sql::audit::{self, VerifyPage, VerifyStatement};
use zn_testkit::measure;

const USER: &str = "base:user";

/// Fails unless Acme's user records (`user.%`), in `seq` order, are `bodies` (read by the owner,
/// whom row-level security does not filter; the tenant named in the query).
async fn user_records(s: &Server, bodies: &[Json]) -> Result {
    let want = Json::Array(bodies.to_vec()).to_string().replace('\'', "''");
    s.owner(&format!(
        "DO $$ DECLARE got jsonb; BEGIN \
         SELECT COALESCE(jsonb_agg(convert_from(body, 'UTF8')::jsonb ORDER BY seq), '[]') \
         INTO got FROM zn_audit WHERE tenant_id = {} AND kind LIKE 'user.%'; \
         IF got IS DISTINCT FROM '{want}'::jsonb THEN \
         RAISE EXCEPTION 'the user records are %', got; END IF; END $$",
        s.acme.0
    ))
    .await
}

/// A record by Mia through `via` about user `id`.
fn record(kind: &str, via: &str, id: i64, detail: &Json) -> Json {
    json!({
        "actor": 3, "kind": kind, "subject": format!("{USER}/{id}"), "via": via,
        "detail": detail,
    })
}

async fn version(s: &Server, id: i64) -> Result<Json> {
    let (_, read) = s.get(ACME, MIA, USER, id).await?;
    Ok(read["record"]["version"].clone())
}

/// Patches user `id` as Mia with `values` at its current version: the answer and what it sent.
async fn patch(s: &Server, id: i64, values: Json) -> Result<((u16, Json), zn_testkit::Counts)> {
    let body = json!({ "version": version(s, id).await?, "values": values });
    let (answer, sent) = measure(s.patch(ACME, MIA, USER, id, &body)).await;
    let (status, found) = answer?;
    Ok(((status.as_u16(), found), sent))
}

/// The shop with `sales:people` (Mia) also creating users.
async fn people_create_users() -> Result<Server> {
    shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
        let grant = sales["access"]
            .as_array_mut()
            .and_then(|a| {
                a.iter_mut()
                    .find(|g| g["model"] == USER && g["role"] == "sales:people")
            })
            .ok_or("no grant of sales:people on base:user")?;
        grant["create"] = json!(true);
        Ok(())
    })
    .await
}

async fn verified(s: &Server) -> Result<u64> {
    let v = audit::verify(
        s.db.db(),
        s.acme,
        VerifyPage::DEFAULT,
        VerifyStatement::DEFAULT,
        audit::KEEP.from_vars(|_| None)?,
        None,
    )
    .await?;
    assert_eq!(v.broken, None, "{v:?}");
    Ok(v.records)
}

#[test]
fn a_create_a_role_change_and_the_active_marker_each_write_their_record() -> Result {
    zn_sql::block_on(async {
        let s = people_create_users().await?;
        let before = verified(&s).await?;
        // A create, with roles given: one record.
        let id = s
            .create(
                ACME,
                MIA,
                USER,
                &json!({ "name": "Noor", "login": "noor@example.org", "roles": [3, 1] }),
            )
            .await?;
        let mut want = vec![record(
            "user.create",
            "api",
            id,
            &json!({ "active": true, "roles": [[1, 1], [3, 3]] }),
        )];
        user_records(&s, &want).await?;
        // The whole list, then the same list again (no change, no record), then a delta.
        let ((status, found), _) = patch(&s, id, json!({ "roles": [1, 2] })).await?;
        assert_eq!(status, 200, "{found}");
        want.push(record("user.roles", "api", id, &json!({ "set": [[1, 2]] })));
        let ((status, found), _) = patch(&s, id, json!({ "roles": [2, 1] })).await?;
        assert_eq!(status, 200, "{found}");
        let ((status, found), _) =
            patch(&s, id, json!({ "roles": { "add": [3], "remove": [1] } })).await?;
        assert_eq!(status, 200, "{found}");
        want.push(record(
            "user.roles",
            "api",
            id,
            &json!({ "add": [[3, 3]], "remove": [[1, 1]] }),
        ));
        user_records(&s, &want).await?;
        // Off, off again (nothing), a write of another field (nothing), on.
        let ((status, found), _) = patch(&s, id, json!({ "active": false })).await?;
        assert_eq!(status, 200, "{found}");
        want.push(record("user.disable", "api", id, &json!({})));
        let ((status, found), _) = patch(&s, id, json!({ "active": false })).await?;
        assert_eq!(status, 200, "{found}");
        let ((status, found), _) = patch(&s, id, json!({ "tz": "Europe/Paris" })).await?;
        assert_eq!(status, 200, "{found}");
        let ((status, found), _) =
            patch(&s, id, json!({ "active": true, "name": "Noor A." })).await?;
        assert_eq!(status, 200, "{found}");
        want.push(record("user.enable", "api", id, &json!({})));
        user_records(&s, &want).await?;
        // A user created unable to sign in, without roles.
        let off = s
            .create(
                ACME,
                MIA,
                USER,
                &json!({ "name": "Ola", "login": "ola@example.org", "active": false }),
            )
            .await?;
        want.push(record(
            "user.create",
            "api",
            off,
            &json!({ "active": false, "roles": [] }),
        ));
        user_records(&s, &want).await?;
        // The disable's `session.revoke` is in the chain too.
        assert_eq!(
            verified(&s).await?,
            before + u64::try_from(want.len())? + 1,
            "every record is in the chain"
        );
        Ok(())
    })?
}

#[test]
fn an_action_writes_via_action_and_a_refused_write_writes_nothing() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let first = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &order("S1", RICH, &[("Pen", "1", "2")]),
            )
            .await?;
        // Through `run_ops` (an action of Mia's): Bob off, then his roles.
        let ops = json!([
            { "op": "update", "model": USER, "id": "2", "values": { "active": false } },
            { "op": "update", "model": USER, "id": "2", "values": { "roles": [2] } },
        ]);
        let body = json!({ "ids": [first], "args": { "ops": ops.to_string() } });
        let (status, found) = s
            .post(ACME, MIA, "sales:order", "actions/run_ops", &body)
            .await?;
        assert_eq!(status.as_u16(), 200, "{found}");
        let want = vec![
            record("user.disable", "action", 2, &json!({})),
            record("user.roles", "action", 2, &json!({ "set": [[2, 2]] })),
        ];
        user_records(&s, &want).await?;
        // Refused: a stale version, a caller without the right, an action that fails after its
        // write. None leaves a record.
        let stale = json!({ "version": 1, "values": { "active": true } });
        let (status, found) = s.patch(ACME, MIA, USER, 2, &stale).await?;
        assert_eq!(status.as_u16(), 409, "{found}");
        let current = version(&s, 1).await?;
        let refused = json!({ "version": current, "values": { "active": false } });
        let (status, found) = s.patch(ACME, ALICE, USER, 1, &refused).await?;
        assert!(status.is_client_error(), "{status} {found}");
        let failing = json!([
            { "op": "update", "model": USER, "id": "1", "values": { "active": false } },
            { "op": "update", "model": "sales:order", "id": "999999", "values": { "terms": "x" } },
        ]);
        let body = json!({ "ids": [first], "args": { "ops": failing.to_string() } });
        let (status, found) = s
            .post(ACME, MIA, "sales:order", "actions/run_ops", &body)
            .await?;
        assert!(!status.is_success(), "{status} {found}");
        let (_, alice) = s.get(ACME, MIA, USER, 1).await?;
        assert_eq!(alice["record"]["active"], json!(true), "rolled back");
        user_records(&s, &want).await?;
        verified(&s).await?;
        Ok(())
    })?
}

#[test]
fn a_record_rides_the_commit_wave_one_statement_more_no_round_trip_more() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        // Warm the caches, then the same save of another field and of the active marker.
        patch(&s, 2, json!({ "tz": "Europe/Paris" })).await?;
        let ((status, found), plain) = patch(&s, 2, json!({ "tz": "Europe/Rome" })).await?;
        assert_eq!(status, 200, "{found}");
        let ((status, found), unchanged) = patch(&s, 2, json!({ "active": true })).await?;
        assert_eq!(status, 200, "{found}");
        let ((status, found), audited) = patch(&s, 2, json!({ "active": false })).await?;
        assert_eq!(status, 200, "{found}");
        // The version read carries the old marker: an unchanged one costs nothing more.
        assert_eq!(
            (unchanged.statements, unchanged.round_trips),
            (plain.statements, plain.round_trips),
            "{unchanged:?} against {plain:?}"
        );
        // Its record, the session revoke and the bump ending the sessions.
        assert_eq!(
            (audited.statements, audited.round_trips),
            (plain.statements + 3, plain.round_trips),
            "{audited:?} against {plain:?}"
        );
        user_records(&s, &[record("user.disable", "api", 2, &json!({}))]).await?;
        Ok(())
    })?
}

#[test]
fn a_write_of_more_users_than_one_wave_holds_appends_every_record() -> Result {
    zn_sql::block_on(async {
        let s = people_create_users().await?;
        let first = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &order("S1", RICH, &[("Pen", "1", "2")]),
            )
            .await?;
        // One action making `n` users (logins from `from`): what it sent.
        let make = async |from: usize, n: usize| -> Result<zn_testkit::Counts> {
            let ops: Vec<Json> = (from..from + n)
                .map(|i| {
                    json!({ "op": "create", "model": USER, "tmp": format!("u{i}"),
                        "values": { "name": format!("User {i}"), "login": format!("u{i}@example.org") } })
                })
                .collect();
            let body = json!({ "ids": [first], "args": { "ops": Json::Array(ops).to_string() } });
            let (answer, sent) =
                measure(s.post(ACME, MIA, "sales:order", "actions/run_ops", &body)).await;
            let (status, found) = answer?;
            assert_eq!(status.as_u16(), 200, "{n} users: {found}");
            Ok(sent)
        };
        make(0, 1).await?;
        let before = verified(&s).await?;
        // What one user more costs, below the wave limit.
        let one = make(10, 1).await?;
        let two = make(20, 2).await?;
        let (each, each_trip) = (
            two.statements - one.statements,
            two.round_trips - one.round_trips,
        );
        // More user records than one wave holds (`MAX_WAVE_ITEMS`), in one action: never refused
        // for being many (rule 18), every record in the chain. Its closing statements are its `n`
        // records (no draw, no key), so it pays floor((n - 1) / 64) round trips more than the same
        // users would below the limit, one here, and not a statement more.
        let n = zn_sql::MAX_WAVE_ITEMS + 6;
        let many = make(100, n).await?;
        let more = u32::try_from(n - 1)?;
        let waves = u32::try_from((n - 1) / zn_sql::MAX_WAVE_ITEMS)?;
        assert_eq!(
            (many.statements, many.round_trips),
            (
                one.statements + more * each,
                one.round_trips + more * each_trip + waves
            ),
            "{many:?} against one {one:?} and two {two:?}"
        );
        assert_eq!(waves, 1);
        assert_eq!(verified(&s).await?, before + 3 + u64::try_from(n)?);
        Ok(())
    })?
}

#[test]
fn two_users_disabled_in_one_write_cost_their_records_one_bump_and_no_round_trip_more() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let first = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &order("S1", RICH, &[("Pen", "1", "2")]),
            )
            .await?;
        // The same action writing one field of two users: another field, then the active marker.
        let run = async |field: &str, values: [Json; 2]| -> Result<zn_testkit::Counts> {
            let ops: Vec<Json> = [1, 2]
                .iter()
                .zip(values)
                .map(|(id, v)| {
                    json!({ "op": "update", "model": USER, "id": id.to_string(),
                        "values": { field: v } })
                })
                .collect();
            let body = json!({ "ids": [first], "args": { "ops": Json::Array(ops).to_string() } });
            let (answer, sent) =
                measure(s.post(ACME, MIA, "sales:order", "actions/run_ops", &body)).await;
            let (status, found) = answer?;
            assert_eq!(status.as_u16(), 200, "{field}: {found}");
            Ok(sent)
        };
        run("tz", [json!("Europe/Paris"), json!("Europe/Paris")]).await?;
        let plain = run("tz", [json!("Europe/Rome"), json!("Europe/Rome")]).await?;
        let audited = run("active", [json!(false), json!(false)]).await?;
        // Two records each (the disable and its session revoke) and one bump for both.
        assert_eq!(
            (audited.statements, audited.round_trips),
            (plain.statements + 5, plain.round_trips),
            "{audited:?} against {plain:?}"
        );
        user_records(
            &s,
            &[
                record("user.disable", "action", 1, &json!({})),
                record("user.disable", "action", 2, &json!({})),
            ],
        )
        .await?;
        Ok(())
    })?
}
