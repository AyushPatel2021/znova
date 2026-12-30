//! Caller checks on the write path (#783; docs/decisions.md 2.2 "Caller checks"), against Postgres
//! as `zn_app`, on the example contacts' `own_company` (the company empty or one of the caller's,
//! `field: "company"`):
//!
//! 1. the meaning vectors of `spec/vectors/checks.json`, each judged by the write path's own
//!    statement on a real row: a signed-in user with `$ctx companies` bound as an array and read
//!    through the membership `EXISTS`, and a run as a role; the portal cases wait for the portal
//!    caller (#502) and are counted, so a new one is not missed;
//! 2. the record API: an empty or own company passes, another answers `422 ZN-H950` with the
//!    check's message, a pointer at the field and the member `caller_check`, never an id, and writes
//!    nothing; a failing child points at its place; an update naming no field the check reads sends
//!    no statement more, one naming it (even with the value it holds) one more in no more round
//!    trips; a company moved out of the caller's reach answers the scope's `ZN-H403` first;
//! 3. an action's write set: the failing op's position and `tmp` label;
//! 4. a user in 5,001 companies, `$ctx companies` read as one array (`ZN_COMPANIES_INLINE` 100,000)
//!    or through the membership `EXISTS` (1,000 and 0), refused and allowed alike;
//! 5. an unreadable record answers exactly like a missing one; a held and a suspended tenant get
//!    their own answers before any check; the written values never reach the answer;
//! 6. a record the caller may update but not read is refused exactly like a readable one;
//! 7. a row a write set updates and then deletes runs its caller checks before the delete, whether
//!    its scope is checked then or, reading a stored compute, after the write; a row of the same
//!    delete run whose scope is checked then and refused answers `ZN-H403` before that `ZN-H950`.

mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use serde_json::{Value as Json, json};
use zn_engine::compile::{Ctx, Date};
use zn_engine::filter::Filter;
use zn_testkit::measure;

use common::shop::{
    ALICE, MIA, RICH, companies_readable, order, shop_patched, shop_signed_patched,
};
use common::{ACME, Result, Server, err};

const CONTACT: &str = "contacts:contact";
const VECTOR: &str = "sales:vector";
const RECORDS: &str = "/api/v1/models/contacts:contact/records";
const LOGIN: &str = "/api/v1/auth/login";
const MESSAGE: &str = "Pick one of your companies";

/// Fails unless no contact is named `name` (read as the owner): a refused write wrote nothing.
async fn none_named(s: &Server, name: &str) -> Result {
    let t = s.acme.0;
    s.owner(&format!(
        "DO $$ BEGIN IF EXISTS (SELECT 1 FROM contacts_contact WHERE tenant_id = {t} \
         AND name = '{name}') THEN RAISE EXCEPTION 'a contact named {name} was written'; \
         END IF; END $$"
    ))
    .await
}

/// The `ZN-H950` body of `own_company`, `pointer` where it points, `extra` the op and label.
fn refused(pointer: &str, extra: &[(&str, Json)]) -> Json {
    let mut member = json!({ "model": CONTACT, "check": "own_company", "field": "company" });
    for (k, v) in extra {
        member[*k] = v.clone();
    }
    json!({
        "code": "ZN-H950",
        "message": MESSAGE,
        "pointer": pointer,
        "caller_check": member,
    })
}

/// `answer`'s body without the members every error carries besides these (`fix` when absent).
fn body_of(answer: &Json) -> Json {
    let mut out = answer.clone();
    if let Some(o) = out.as_object_mut() {
        o.retain(|k, _| matches!(k.as_str(), "code" | "message" | "pointer" | "caller_check"));
    }
    out
}

/// The shop with companies readable to its callers, so a contact's company can be written.
async fn fixture() -> Result<Server> {
    shop_patched(zn_sql::db::LOCK_CAP, &companies_readable).await
}

// ── 2. the record API ──

#[test]
fn an_empty_or_own_company_passes_and_another_is_refused_with_the_checks_message() -> Result {
    zn_sql::block_on(async {
        let s = fixture().await?;
        s.create(
            ACME,
            ALICE,
            CONTACT,
            &json!({ "name": "Own", "company": 1 }),
        )
        .await?;
        s.create(ACME, ALICE, CONTACT, &json!({ "name": "None" }))
            .await?;
        let values = json!({ "values": { "name": "Other", "company": 2 } });
        let answer = s.post(ACME, ALICE, CONTACT, "records", &values).await?;
        assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", answer.1);
        assert_eq!(body_of(&answer.1), refused("/values/company", &[]));
        assert!(answer.1.get("id").is_none() && answer.1.get("record").is_none());
        none_named(&s, "Other").await?;
        Ok(())
    })?
}

#[test]
fn a_failing_child_points_at_its_place() -> Result {
    zn_sql::block_on(async {
        let s = fixture().await?;
        let values = json!({ "values": {
            "name": "Org", "kind": "organisation", "company": 1,
            "people": [{ "name": "Kept", "company": 1 }, { "name": "Moved", "company": 2 }],
        } });
        let answer = s.post(ACME, ALICE, CONTACT, "records", &values).await?;
        assert_eq!(
            body_of(&answer.1),
            refused("/values/people/1/company", &[]),
            "{}",
            answer.1
        );
        none_named(&s, "Org").await?;
        none_named(&s, "Kept").await?;
        // The parent fails too: the lowest position answers, the parent's own values.
        let values = json!({ "values": {
            "name": "Org", "kind": "organisation", "company": 2,
            "people": [{ "name": "Kept", "company": 1 }, { "name": "Moved", "company": 2 }],
        } });
        let answer = s.post(ACME, ALICE, CONTACT, "records", &values).await?;
        assert_eq!(
            body_of(&answer.1),
            refused("/values/company", &[]),
            "{}",
            answer.1
        );
        Ok(())
    })?
}

#[test]
fn an_update_runs_the_check_only_when_it_names_a_field_the_check_reads() -> Result {
    zn_sql::block_on(async {
        let s = fixture().await?;
        let id = s
            .create(
                ACME,
                ALICE,
                CONTACT,
                &json!({ "name": "Mine", "company": 1, "owner": 1 }),
            )
            .await?;
        let patch = |version: i64, values: Json| {
            let s = &s;
            async move {
                let body = json!({ "version": version, "values": values });
                measure(s.patch(ACME, ALICE, CONTACT, id, &body)).await
            }
        };
        // The warm-up: the same owner-only write, so every cache is filled for the two measured.
        let (answer, _) = patch(1, json!({ "owner": 1 })).await;
        assert_eq!(answer?.0, StatusCode::OK);
        // A reference the check does not read: its reference check, and nothing more.
        let (answer, plain) = patch(2, json!({ "owner": 1 })).await;
        assert_eq!(answer?.0, StatusCode::OK);
        // The company, with the value it holds: its reference check as the owner's, and the check
        // runs (no old value is read): one statement more, riding the scope check's round trip.
        let (answer, checked) = patch(3, json!({ "company": 1 })).await;
        assert_eq!(answer?.0, StatusCode::OK);
        assert_eq!(
            checked.statements,
            plain.statements + 1,
            "{plain} {checked}"
        );
        assert_eq!(checked.round_trips, plain.round_trips, "{plain} {checked}");
        // Out of the caller's reach: the update scope answers first, then nothing else is said.
        let (answer, _) = patch(4, json!({ "company": 2 })).await;
        let answer = answer?;
        assert_eq!(err(&answer).1, "ZN-H403", "{}", answer.1);
        Ok(())
    })?
}

// ── 3. an action's write set ──

#[test]
fn a_failing_op_names_its_position_and_label() -> Result {
    zn_sql::block_on(async {
        let s = fixture().await?;
        let first = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &order("A1", RICH, &[("Pen", "1", "1")]),
            )
            .await?;
        let ops = json!([
            { "op": "update", "model": "sales:order", "id": first.to_string(), "values": { "terms": "x" } },
            { "op": "create", "model": CONTACT, "tmp": "c", "values": { "name": "Op", "company": 2 } },
        ]);
        let body = json!({ "ids": [first], "args": { "ops": ops.to_string() } });
        let answer = s
            .post(ACME, MIA, "sales:order", "actions/run_ops", &body)
            .await?;
        assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", answer.1);
        assert_eq!(
            body_of(&answer.1),
            refused(
                "/ops/1/values/company",
                &[("op", json!(1)), ("label", json!("c"))]
            )
        );
        none_named(&s, "Op").await?;
        Ok(())
    })?
}

// ── 4. a user in 5,001 companies ──

/// A same-origin request from a client socket, with the session `cookie`.
async fn call(
    s: &Server,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<&Json>,
) -> Result<(StatusCode, Option<String>, Json)> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin");
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    let mut req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))?,
        None => req.body(Body::empty())?,
    };
    let addr: SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut().insert(ConnectInfo(addr));
    let (status, headers, body) = s.send(req).await?;
    let cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|c| c.trim().to_owned());
    Ok((status, cookie, body))
}

/// Alice in companies 1 and 3 to 5,002 (5,001, past `ZN_COMPANIES_INLINE`'s default 1,000), with
/// `$ctx companies` bound as one array up to `inline` companies: a contact of company 5,002 is
/// created, one of company 2 (not hers) refused with `ZN-H950`, whichever form the check takes.
async fn five_thousand_companies(inline: usize) -> Result {
    let (s, auth) = shop_signed_patched(&companies_readable).await?;
    let auth = auth.ok_or("no auth")?;
    s.state.set_reads(zn_server::records::Reads {
        companies_inline: inline,
        ..zn_server::records::Reads::default()
    });
    let t = s.acme.0;
    s.owner(&format!(
        "INSERT INTO base_company (tenant_id, name)
           SELECT {t}, 'Company ' || g FROM generate_series(1, 5000) AS g;
         INSERT INTO base_user__companies (tenant_id, source, target)
           SELECT {t}, 1, id FROM base_company WHERE tenant_id = {t} AND id > 2"
    ))
    .await?;
    let password = ["fixture", "alice", "opaque", "value"].join("-");
    auth.set_password(
        s.acme,
        1,
        "alice@example.org",
        &password,
        false,
        &common::by()?,
    )
    .await?;
    let login = json!({ "login": "alice@example.org", "password": password });
    let (status, cookie, answer) = call(&s, Method::POST, LOGIN, None, Some(&login)).await?;
    let (StatusCode::OK, Some(alice)) = (status, cookie) else {
        return Err(format!("sign-in: {status} {answer}").into());
    };
    let create = |name: &str, company: i64| {
        let (s, alice) = (&s, alice.clone());
        let body = json!({ "values": { "name": name, "company": company } });
        async move { call(s, Method::POST, RECORDS, Some(&alice), Some(&body)).await }
    };
    let (status, _, answer) = create("Hers", 5002).await?;
    assert_eq!(status, StatusCode::CREATED, "inline {inline}: {answer}");
    let (status, _, answer) = create("Theirs", 2).await?;
    assert_eq!(
        (status, body_of(&answer)),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            refused("/values/company", &[])
        ),
        "inline {inline}"
    );
    none_named(&s, "Theirs").await
}

/// Read through the membership `EXISTS` on her company links (the default 1,000).
#[test]
fn five_thousand_companies_through_the_membership_exists() -> Result {
    zn_sql::block_on(five_thousand_companies(
        zn_engine::compile::INLINE_COMPANIES,
    ))?
}

/// Bound as one array of 5,001 (`ZN_COMPANIES_INLINE` 100,000).
#[test]
fn five_thousand_companies_bound_as_one_array() -> Result {
    zn_sql::block_on(five_thousand_companies(100_000))?
}

/// Every caller through the membership `EXISTS` (`ZN_COMPANIES_INLINE` 0).
#[test]
fn five_thousand_companies_with_nothing_inline() -> Result {
    zn_sql::block_on(five_thousand_companies(0))?
}

// ── 5. what the answer never says ──

/// An update of a record the caller cannot read (Hidden, contact 4, in company 2) answers exactly
/// what an update of a missing one answers, though its values fail the check: the scope is judged
/// first and the check never runs on it.
#[test]
fn an_unreadable_record_answers_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        let s = fixture().await?;
        let body = json!({ "version": 1, "values": { "company": 2 } });
        let hidden = s.patch(ACME, ALICE, CONTACT, 4, &body).await?;
        let missing = s.patch(ACME, ALICE, CONTACT, 999, &body).await?;
        assert_eq!(err(&hidden).0, StatusCode::NOT_FOUND, "{}", hidden.1);
        // The message names the id asked for, nothing more; the rest is the same to the byte.
        assert_eq!(
            hidden.1["message"],
            json!("record 4 is not found"),
            "{}",
            hidden.1
        );
        assert_eq!(
            missing.1["message"],
            json!("record 999 is not found"),
            "{}",
            missing.1
        );
        let mut h = hidden.1.clone();
        let mut m = missing.1.clone();
        for b in [&mut h, &mut m] {
            if let Some(o) = b.as_object_mut() {
                o.remove("request");
                o.remove("message");
            }
        }
        assert_eq!((hidden.0, h), (missing.0, m));
        Ok(())
    })?
}

/// A held tenant answers its hold and a suspended one an unknown host, before anything is checked.
#[test]
fn a_held_or_suspended_tenant_is_refused_before_any_check() -> Result {
    zn_sql::block_on(async {
        let s = fixture().await?;
        let values = json!({ "values": { "name": "Held", "company": 2 } });
        let hold = zn_install::Hold {
            tenant: s.acme,
            code: "ZN-M089".to_owned(),
            message: "held for the test".to_owned(),
        };
        s.state
            .replace_holds(zn_server::admission::Holds::new(vec![hold], 2));
        let on_hold = s.post(ACME, ALICE, CONTACT, "records", &values).await?;
        assert_eq!(err(&on_hold).1, "ZN-H426", "{}", on_hold.1);
        s.state.replace_holds(zn_server::admission::Holds::none());
        s.state
            .replace_suspended(zn_server::suspended::Suspended::new([s.acme]));
        let suspended = s.post(ACME, ALICE, CONTACT, "records", &values).await?;
        assert_eq!(suspended.0, StatusCode::NOT_FOUND, "{}", suspended.1);
        assert_ne!(err(&suspended).1, "ZN-H950");
        none_named(&s, "Held").await
    })?
}

/// The values of a refused write never reach its answer: the check names its model, its name and
/// its field, never a value or an id.
#[test]
fn the_written_values_never_reach_the_answer() -> Result {
    zn_sql::block_on(async {
        let s = fixture().await?;
        let canary = "canary-c4a7e19b";
        let values = json!({ "values": {
            "name": canary, "email": format!("{canary}@example.org"), "company": 2,
        } });
        let answer = s.post(ACME, ALICE, CONTACT, "records", &values).await?;
        // The refusal it is, so a broken run cannot pass for a clean one.
        assert_eq!(err(&answer).1, "ZN-H950", "{}", answer.1);
        let text = answer.1.to_string();
        assert!(!text.contains(canary), "{text}");
        assert!(!text.contains("\"id\""), "{text}");
        Ok(())
    })?
}

// ── 1. the meaning vectors ──

/// The cases of `spec/vectors/checks.json` under `key`.
fn vectors(key: &str) -> Result<Json> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/checks.json");
    let all: Json = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    Ok(all[key].clone())
}

/// The vectors' model as `sales:vector`, with the fields the meaning cases read (`company` and
/// `owner`, plain ids) and its `name`, in the sales manifest of the test's fixture.
fn vector_model(sales: &mut Json) -> Result {
    let module = vectors("module")?;
    let mut model = module["models"][0].clone();
    model["id"] = json!(VECTOR);
    model["stable_id"] = json!(900);
    if let Some(fields) = model["fields"].as_array_mut() {
        fields.retain(|f| matches!(f["name"].as_str(), Some("name" | "company" | "owner")));
    }
    sales["models"]
        .as_array_mut()
        .ok_or("no models")?
        .push(model);
    Ok(())
}

/// Every meaning case, on a row of `sales:vector` holding its values (company and owner), in a tenant whose companies
/// 3, 4 and 9 exist besides the fixture's: as the user its `caller` names (its company and
/// companies) with `$ctx companies` bound as an array (the default 1,000) and read through the
/// membership `EXISTS` on that user's company links (0), or as a run as a role. The portal caller comes with #502: its cases
/// are counted, never judged here.
#[test]
fn every_meaning_vector_judges_the_same_on_the_write_paths_statement() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            companies_readable(sales)?;
            vector_model(sales)
        })
        .await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO base_company (tenant_id, id, name) OVERRIDING SYSTEM VALUE VALUES
               ({t}, 3, 'Three'), ({t}, 4, 'Four'), ({t}, 9, 'Nine')"
        ))
        .await?;
        let today = Date::new(2026, 12, 27).ok_or("a date")?;
        // Each user a case names, with its companies as links for the membership `EXISTS`.
        let mut seeded: Vec<(i64, i64, Vec<i64>)> = Vec::new();
        let (mut judged, mut portal) = (0, 0);
        for (i, case) in vectors("meaning")?
            .as_array()
            .ok_or("no cases")?
            .iter()
            .enumerate()
        {
            let caller = &case["caller"];
            let ctxs = match caller["kind"].as_str().ok_or("a caller kind")? {
                "portal" => {
                    portal += 1;
                    continue;
                }
                "role_run" => vec![Ctx::role_run(t, today)],
                "user" => {
                    let user = user_of(&s, caller, &mut seeded).await?;
                    let ctx = Ctx::for_user(
                        t,
                        user.0,
                        user.1,
                        user.2,
                        today,
                        zn_engine::compile::UTC.to_owned(),
                    )
                    .ok_or("a user context")?;
                    vec![ctx.clone(), ctx.with_inline_companies(0)]
                }
                other => return Err(format!("{}: caller kind {other}", case["name"]).into()),
            };
            let id = 100 + i64::try_from(i)?;
            let value = |key: &str| {
                case["row"][key]
                    .as_i64()
                    .map_or("NULL".to_owned(), |v| v.to_string())
            };
            s.owner(&format!(
                "INSERT INTO sales_vector (tenant_id, id, name, company, owner) OVERRIDING SYSTEM VALUE \
                 VALUES ({t}, {id}, 'Vector', {}, {})",
                value("company"),
                value("owner")
            ))
            .await?;
            let filter: Filter = serde_json::from_value(case["filter"].clone())?;
            let want = case["passes"].as_bool().ok_or("passes")?;
            for ctx in &ctxs {
                let passes = zn_server::records::judge(&s.state, ctx, VECTOR, &filter, id)
                    .await
                    .map_err(|e| format!("{}: {e:?}", case["name"]))?;
                assert_eq!(passes, want, "{}", case["name"]);
                judged += 1;
            }
        }
        // 12 user cases twice (array and EXISTS) and 7 role-run cases; 6 portal cases wait for #502.
        assert_eq!((judged, portal), (31, 6));
        Ok(())
    })?
}

/// The user `caller` names (`user`, `company`, `companies`), its row and company links written the
/// first time it is met (each company too, when the fixture lacks it), so the membership `EXISTS`
/// reads what the array binds. A user named again with other companies fails the test.
async fn user_of(
    s: &Server,
    caller: &Json,
    seeded: &mut Vec<(i64, i64, Vec<i64>)>,
) -> Result<(i64, i64, Vec<i64>)> {
    let id = caller["user"].as_i64().ok_or("a caller user")?;
    let company = caller["company"].as_i64().ok_or("a caller company")?;
    let companies = caller["companies"]
        .as_array()
        .ok_or("caller companies")?
        .iter()
        .map(|c| c.as_i64().ok_or("a company id"))
        .collect::<std::result::Result<Vec<i64>, _>>()?;
    let user = (id, company, companies);
    if let Some(known) = seeded.iter().find(|u| u.0 == id) {
        assert_eq!(known, &user, "user {id} named with other companies");
        return Ok(user);
    }
    let t = s.acme.0;
    let mut ids = user.2.clone();
    ids.push(company);
    let rows = |f: &dyn Fn(i64) -> String| ids.iter().map(|&c| f(c)).collect::<Vec<_>>().join(", ");
    // A user works in at least one company (`Ctx::for_user` refuses one in none).
    if user.2.is_empty() {
        return Err(format!("user {id} works in no company").into());
    }
    let links: Vec<String> = user.2.iter().map(|c| format!("({t}, {id}, {c})")).collect();
    s.owner(&format!(
        "INSERT INTO base_company (tenant_id, id, name) OVERRIDING SYSTEM VALUE VALUES {} ON CONFLICT DO NOTHING;
         INSERT INTO base_user (tenant_id, id, name, login, active, company) OVERRIDING SYSTEM VALUE VALUES
           ({t}, {id}, 'User {id}', 'user{id}@example.org', true, {company});
         INSERT INTO base_user__companies (tenant_id, source, target) VALUES {}",
        rows(&|c| format!("({t}, {c}, 'Company {c}')")),
        links.join(", ")
    ))
    .await?;
    seeded.push(user.clone());
    Ok(user)
}

// ── An updatable record the caller cannot read | #817 review ──

/// A line Mia may update but not read (a read-only rule hides lines described `Secret`; the update
/// scope does not) still runs its check when she raises it to 600 units, and the refusal says
/// exactly what the same update of a readable line says: nothing of the record.
#[test]
fn an_updatable_record_the_caller_cannot_read_is_refused_like_a_readable_one() -> Result {
    zn_sql::block_on(async {
        let hide = json!({
            "name": "hide_secret", "model": "sales:order_line",
            "filter": ["description", "!=", "Secret"], "ops": { "read": true },
        });
        let (s, _, open) = lines_fixture(&[hide]).await?;
        let other = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &order("U1", RICH, &[("Ink", "1", "0.01")]),
            )
            .await?;
        let hidden = line_of(&s, other).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "UPDATE sales_order_line SET description = 'Secret' \
             WHERE tenant_id = {t} AND id = {hidden}"
        ))
        .await?;
        let (status, _) = s.get(ACME, MIA, "sales:order_line", hidden).await?;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "the Secret line is unreadable"
        );
        let body = json!({ "version": 1, "values": { "quantity": "600" } });
        let readable = s.patch(ACME, MIA, "sales:order_line", open, &body).await?;
        let unreadable = s
            .patch(ACME, MIA, "sales:order_line", hidden, &body)
            .await?;
        assert_eq!(
            readable.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            readable.1
        );
        assert_eq!(
            body_of(&readable.1),
            json!({
                "code": "ZN-H950",
                "message": "At most 499 units",
                "pointer": "/values/quantity",
                "caller_check": { "model": "sales:order_line", "check": "few_units",
                                  "field": "quantity" },
            })
        );
        assert_eq!(
            (unreadable.0, body_of(&unreadable.1)),
            (readable.0, body_of(&readable.1)),
            "{}",
            unreadable.1
        );
        Ok(())
    })?
}

// ── A row updated then deleted in one write set | #817 review ──

/// The shop with a caller check on order lines (`few_units`: under 500 units, unless the caller
/// added the line) and the rules `rules`, Mia
/// (a manager, who runs `run_ops`) and an order of Alice's with one line of 1 unit at 0.01 (600
/// of them stay within the customer's credit limit).
async fn lines_fixture(rules: &[Json]) -> Result<(Server, i64, i64)> {
    let s = shop_patched(zn_sql::db::LOCK_CAP, &move |sales| {
        let line = sales["models"]
            .as_array_mut()
            .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
            .ok_or("no order lines")?;
        let check = json!({ "kind": "caller", "name": "few_units",
            "filter": { "or": [["quantity", "<", "500"], ["created_by", "=", { "$ctx": "user" }]] },
            "message": "At most 499 units", "field": "quantity" });
        match line["constraints"].as_array_mut() {
            Some(list) => list.push(check),
            None => line["constraints"] = json!([check]),
        }
        sales["rules"]
            .as_array_mut()
            .ok_or("no rules")?
            .extend(rules.iter().cloned());
        Ok(())
    })
    .await?;
    let anchor = s
        .create(
            ACME,
            ALICE,
            "sales:order",
            &order("U0", RICH, &[("Pen", "1", "0.01")]),
        )
        .await?;
    let line = line_of(&s, anchor).await?;
    Ok((s, anchor, line))
}

/// The id of the first line of order `order`, as Mia reads it.
async fn line_of(s: &Server, order: i64) -> Result<i64> {
    let asked = json!({ "filter": ["order", "=", order] });
    let (_, lines) = s
        .post(ACME, MIA, "sales:order_line", "search", &asked)
        .await?;
    Ok(lines["records"][0]["id"].as_i64().ok_or("no line")?)
}

/// Mia raises the line to 600 units, then deletes it, in one write set: `422 ZN-H950` names the
/// update, and nothing is written.
async fn raised_then_deleted(rule: Option<Json>) -> Result {
    let rules: Vec<Json> = rule.into_iter().collect();
    let (s, anchor, line) = lines_fixture(&rules).await?;
    let ops = json!([
        { "op": "update", "model": "sales:order_line", "id": line.to_string(),
          "values": { "quantity": "600" } },
        { "op": "delete", "model": "sales:order_line", "id": line.to_string() },
    ]);
    let body = json!({ "ids": [anchor], "args": { "ops": ops.to_string() } });
    let answer = s
        .post(ACME, MIA, "sales:order", "actions/run_ops", &body)
        .await?;
    assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", answer.1);
    assert_eq!(
        body_of(&answer.1),
        json!({
            "code": "ZN-H950",
            "message": "At most 499 units",
            "pointer": "/ops/0/values/quantity",
            "caller_check": { "model": "sales:order_line", "check": "few_units",
                              "field": "quantity", "op": 0 },
        })
    );
    let (status, read) = s.get(ACME, MIA, "sales:order_line", line).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["record"]["quantity"], json!("1.0000"), "{read}");
    Ok(())
}

/// A plain scope is checked before the delete, with the caller checks in the same round trip.
#[test]
fn a_row_updated_then_deleted_is_judged_before_the_delete() -> Result {
    zn_sql::block_on(raised_then_deleted(None))?
}

/// An update scope reading a stored compute (`amount`) waits for after the write; the caller check
/// of the row it deletes runs before the delete all the same.
#[test]
fn a_row_whose_scope_reads_a_stored_compute_is_judged_before_the_delete() -> Result {
    zn_sql::block_on(raised_then_deleted(Some(json!({
        "name": "priced_lines", "model": "sales:order_line",
        "filter": ["amount", "<", "100000"], "ops": { "update": true },
    }))))?
}

/// A delete whose own scope reads a stored compute keeps every check of the run for after the
/// write; the caller checks still run before the delete.
#[test]
fn a_delete_scope_reading_a_stored_compute_judges_the_callers_before_the_delete() -> Result {
    zn_sql::block_on(raised_then_deleted(Some(json!({
        "name": "priced_deletes", "model": "sales:order_line",
        "filter": { "and": [["amount", "<", "100000"], ["quantity", ">=", "1"]] },
        "ops": { "delete": true },
    }))))?
}

/// In one delete run, a line Mia created outside her create scope (checked before the delete) and
/// a line she raised past the caller check (its update scope reads a stored compute, so judged
/// after the write): the scope refusal answers, not the later row's `ZN-H950`, and nothing is
/// written.
#[test]
fn a_scope_refusal_before_the_delete_answers_before_a_later_rows_caller_check() -> Result {
    zn_sql::block_on(async {
        let rules = [
            json!({ "name": "no_out_lines", "model": "sales:order_line",
                    "filter": ["description", "!=", "Out"], "ops": { "create": true } }),
            json!({ "name": "priced_lines", "model": "sales:order_line",
                    "filter": ["amount", "<", "100000"], "ops": { "update": true } }),
        ];
        let (s, anchor, line) = lines_fixture(&rules).await?;
        let ops = json!([
            { "op": "create", "model": "sales:order_line", "tmp": "n",
              "values": { "order": anchor, "description": "Out", "quantity": "1", "price": "0.01" } },
            { "op": "update", "model": "sales:order_line", "id": line.to_string(),
              "values": { "quantity": "600" } },
            { "op": "delete", "model": "sales:order_line", "id": { "tmp": "n" } },
            { "op": "delete", "model": "sales:order_line", "id": line.to_string() },
        ]);
        let body = json!({ "ids": [anchor], "args": { "ops": ops.to_string() } });
        let answer = s
            .post(ACME, MIA, "sales:order", "actions/run_ops", &body)
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::FORBIDDEN, "ZN-H403", None),
            "{}",
            answer.1
        );
        let (status, read) = s.get(ACME, MIA, "sales:order_line", line).await?;
        assert_eq!(status, StatusCode::OK, "{read}");
        assert_eq!(read["record"]["quantity"], json!("1.0000"), "{read}");
        Ok(())
    })?
}
