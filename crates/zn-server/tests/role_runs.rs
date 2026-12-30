//! Module schedules run as their role with no user (docs/decisions.md 2.3), on the shop examples and
//! their test schedules: one tenant's run never touches another's records, a role run reads what
//! every company of its own tenant listed read, binding no list, a run without a model creates records with no `created_by`,
//! a rule on `$ctx user` keeps a role run out (`=` and `!=`), the first update or delete of a page
//! record lands only on a row that still matches the page's filter (later writes of it and records
//! the page did not read go through the scope only), and a suspended or held tenant runs its sweep
//! but no module schedule.
mod common;

use std::time::Duration;

use common::jobs::{EXPIRE, add, add_in, ident, job, order_state, quotation, setup};
use common::shop::MIA;
use common::{ACME, Result, Server, someone_waits_for_a_row};
use serde_json::json;
use zn_engine::compile::{Access, Compiler, Ctx, Date, ROOT_ALIAS};
use zn_engine::filter::Filter;
use zn_engine::registry::Operation;
use zn_jobs::{NewJob, Outcome, RunAs, SWEEP_KIND};
use zn_sql::query::{CmpOp, Col, Cond, Dir, OrderBy, Select, TableRef, TenantId, Update, Value};

fn as_role(kind: &str, role: &str) -> NewJob {
    NewJob::new(kind, json!({}), RunAs::Role(role.into()))
}

/// The id of order `number` in `tenant`, read as the application role.
async fn order_id(s: &Server, tenant: TenantId, number: &str) -> Result<i64> {
    let col = |c: &str| Col {
        alias: ident("o"),
        column: ident(c),
    };
    let rows =
        s.db.db()
            .select(&Select {
                tenant,
                from: TableRef {
                    table: ident("sales_order"),
                    alias: ident("o"),
                },
                columns: vec![col("id")],
                filter: Cond::Cmp {
                    col: col("number"),
                    op: CmpOp::Eq,
                    value: Value::Text(number.to_owned()),
                },
                order: vec![],
                limit: Some(1),
                offset: None,
            })
            .await?;
    match rows.first().and_then(|r| r.first()) {
        Some(Some(Value::Int(id))) => Ok(*id),
        other => Err(format!("order {number}: {other:?}").into()),
    }
}

/// Tenant BETA's own companies, user, customer and an old quotation `B1`.
async fn beta_quotation(s: &Server) -> Result<i64> {
    let b = s.beta.0;
    s.owner(&format!(
        "INSERT INTO base_company (tenant_id, name) VALUES ({b}, 'Beta Trading'), ({b}, 'Beta Two');
         INSERT INTO base_currency (tenant_id, code) VALUES ({b}, 'EUR');
         INSERT INTO base_user (tenant_id, name, login, active) VALUES ({b}, 'Bea', 'bea@example.org', true);
         INSERT INTO contacts_contact (tenant_id, name) VALUES ({b}, 'Buyer');
         INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state, quoted_on)
           SELECT {b}, 'B1', c.id, cu.id, u.id, 'draft', current_date - 40
           FROM contacts_contact c, base_currency cu, base_user u
           WHERE c.tenant_id = {b} AND cu.tenant_id = {b} AND u.tenant_id = {b}"
    ))
    .await?;
    order_id(s, s.beta, "B1").await
}

#[test]
fn a_tenants_run_never_touches_another_tenants_records() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let acme_old = quotation(&s, "Q1", 40).await?;
        let beta_old = beta_quotation(&s).await?;
        let manager = || as_role(EXPIRE, "sales:manager");
        let first = add(&s, &manager()).await?;
        assert_eq!(
            worker.pass(s.acme).await?.outcomes,
            [(first, Outcome::Done)]
        );
        assert_eq!(order_state(&s, s.acme, acme_old).await?, "cancelled");
        assert_eq!(
            order_state(&s, s.beta, beta_old).await?,
            "draft",
            "ACME's run"
        );
        let second = add_in(&s, s.beta, &manager()).await?;
        assert_eq!(
            worker.pass(s.beta).await?.outcomes,
            [(second, Outcome::Done)]
        );
        assert_eq!(
            order_state(&s, s.beta, beta_old).await?,
            "cancelled",
            "BETA's own run"
        );
        Ok(())
    })?
}

/// A user id no row holds: the old listed form's stand-in for "no user".
const NOBODY: i64 = i64::MAX;

/// The ids of `model`'s rows in `tenant` that `ctx` and `roles` may read and `filter` matches,
/// lowest first, read as the application role (row-level security on), with the condition the
/// compiler gives: the caller's read scope, and `filter` compiled as module `contacts` declares it
/// (a schedule's own filter, trusted).
async fn readable(
    s: &Server,
    tenant: TenantId,
    ctx: &Ctx,
    roles: &[&str],
    model: &str,
    filter: Option<&serde_json::Value>,
) -> Result<(Vec<i64>, Cond)> {
    let reg = s.state.registry();
    let m = reg.model(model).ok_or("no such model")?;
    let set = reg.role_set(roles.iter().copied());
    let mut rows = match Compiler::new(reg, ctx).scope(m.handle(), &set, Operation::Read, None) {
        Ok(Access::Allow(scope)) => scope.rows,
        other => return Err(format!("{model} for {roles:?}: {other:?}").into()),
    };
    if let Some(f) = filter {
        let parsed = Filter::from_json(f).map_err(|e| format!("{f}: {e}"))?;
        let own = Compiler::new(reg, ctx)
            .filter(m.handle(), &parsed, "contacts")
            .map_err(|e| format!("{f}: {e:?}"))?;
        rows = Cond::And(vec![rows, own]);
    }
    Ok((ids(s, tenant, &m.table, rows.clone()).await?, rows))
}

/// The ids of `table`'s rows in `tenant` matching `filter`, lowest first, as the application role.
async fn ids(
    s: &Server,
    tenant: TenantId,
    table: &zn_sql::Ident,
    filter: Cond,
) -> Result<Vec<i64>> {
    let t0 = ident(ROOT_ALIAS);
    let id = Col {
        alias: t0.clone(),
        column: ident("id"),
    };
    let found =
        s.db.db()
            .select(&Select {
                tenant,
                from: TableRef {
                    table: table.clone(),
                    alias: t0,
                },
                columns: vec![id.clone()],
                filter,
                order: vec![OrderBy {
                    col: id,
                    dir: Dir::Asc,
                    nulls_first: false,
                }],
                limit: None,
                offset: None,
            })
            .await?;
    Ok(found
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect())
}

/// Whether `cond` binds a list anywhere (an `IN` array).
fn binds_a_list(cond: &Cond) -> bool {
    match cond {
        Cond::In { .. } => true,
        Cond::And(parts) | Cond::Or(parts) => parts.iter().any(binds_a_list),
        Cond::Not(inner) => binds_a_list(inner),
        Cond::Exists(e) => binds_a_list(&e.filter),
        _ => false,
    }
}

/// A role run works in every company of its own tenant without reading or binding one (decisions
/// 2.3 "Role runs in every company"): over seven companies in ACME and two in BETA, its scope binds
/// no company array, and it reads exactly the rows the form it replaced read (every company id of
/// the tenant bound as one array), for a role whose company rule is a `restrict` rule and for one
/// with a grant rule too, and under a caller's `in`, `not_in`, `not`, `!=` and null conditions on a
/// company reference and on another id column, never a row of BETA.
#[test]
fn a_role_run_reads_what_every_company_listed_read() -> Result {
    zn_sql::block_on(async {
        let (s, _) = setup().await?;
        beta_quotation(&s).await?;
        let (a, b) = (s.acme.0, s.beta.0);
        // Five more companies in ACME, and a contact in every company of both tenants.
        s.owner(&format!(
            "INSERT INTO base_company (tenant_id, name)
               SELECT {a}, 'Branch ' || n FROM generate_series(1, 5) n;
             INSERT INTO contacts_contact (tenant_id, name, company)
               SELECT tenant_id, 'At ' || name, id FROM base_company WHERE tenant_id IN ({a}, {b});
             UPDATE contacts_contact SET version = coalesce(company, id + 1000)
               WHERE tenant_id IN ({a}, {b});"
        ))
        .await?;
        let today = Date::new(2026, 1, 1).ok_or("a date")?;
        for tenant in [s.acme, s.beta] {
            let companies = ids(&s, tenant, &ident("base_company"), Cond::True).await?;
            let first = *companies.first().ok_or("no company")?;
            // The form replaced: no user (an id nobody has), every company id bound as one array.
            let listed = Ctx::for_user(
                tenant.0,
                NOBODY,
                first,
                companies.clone(),
                today,
                zn_engine::compile::UTC.to_owned(),
            )
            .ok_or("a listed caller")?;
            let every = Ctx::role_run(tenant.0, today);
            for roles in [&["contacts:manager"][..], &["contacts:user"][..]] {
                let (want, old) =
                    readable(&s, tenant, &listed, roles, "contacts:contact", None).await?;
                let (got, new) =
                    readable(&s, tenant, &every, roles, "contacts:contact", None).await?;
                assert!(binds_a_list(&old), "the old form bound the array: {old:?}");
                assert!(!binds_a_list(&new), "no company array: {new:?}");
                assert_eq!(got, want, "{roles:?} in {tenant:?}");
                // Every company's contact and the contacts without one, never the other tenant's.
                assert!(got.len() > companies.len(), "{got:?} over {companies:?}");
            }
            // A schedule filter's own conditions on `$ctx companies`: a reference to a company (`IS NOT NULL`
            // / `IS NULL` now), and an int column that is no reference (`version`, set above to the
            // company id where there is one and to no company's id elsewhere: the `EXISTS` /
            // `NOT EXISTS` probe now), under `not`, beside `!=` and with nulls.
            let all = json!({"$ctx": "companies"});
            let filters = [
                json!(["company", "in", all]),
                json!(["company", "not_in", all]),
                json!({"not": ["company", "in", all]}),
                json!({"and": [["company", "!=", null], ["company", "not_in", all]]}),
                json!({"or": [["company", "=", null], ["company", "in", all]]}),
                json!(["version", "in", all]),
                json!(["version", "not_in", all]),
                json!({"not": ["version", "not_in", all]}),
                json!({"and": [["version", "!=", 1], ["version", "in", all]]}),
            ];
            for filter in &filters {
                let roles = &["contacts:manager"][..];
                let (want, old) =
                    readable(&s, tenant, &listed, roles, "contacts:contact", Some(filter)).await?;
                let (got, new) =
                    readable(&s, tenant, &every, roles, "contacts:contact", Some(filter)).await?;
                assert!(binds_a_list(&old), "the old form bound the array: {old:?}");
                assert!(!binds_a_list(&new), "no company array: {new:?}");
                assert_eq!(got, want, "{filter} in {tenant:?}");
            }
            // The probe tells company ids from other values: some contacts match, not all.
            let roles = &["contacts:manager"][..];
            let (some, _) = readable(
                &s,
                tenant,
                &every,
                roles,
                "contacts:contact",
                Some(&filters[5]),
            )
            .await?;
            let (each, _) = readable(&s, tenant, &every, roles, "contacts:contact", None).await?;
            assert!(
                !some.is_empty() && some.len() < each.len(),
                "{some:?} of {each:?}"
            );
            assert_eq!(companies.len(), if tenant == s.acme { 7 } else { 2 });
        }
        Ok(())
    })?
}

#[test]
fn a_run_without_a_model_creates_records_with_no_user() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let id = add(&s, &as_role("sales:note_order", "sales:manager")).await?;
        assert_eq!(worker.pass(s.acme).await?.outcomes, [(id, Outcome::Done)]);
        let (_, found) = s
            .post(
                ACME,
                MIA,
                "sales:order",
                "search",
                &json!({ "filter": ["number", "=", "N1"], "fields": ["created_by", "updated_by"] }),
            )
            .await?;
        let created = &found["records"][0];
        assert!(created["id"].is_i64(), "{found}");
        assert_eq!(
            (&created["created_by"], &created["updated_by"]),
            (&json!(null), &json!(null)),
            "a role run has no user to record"
        );
        Ok(())
    })?
}

#[test]
fn a_rule_on_the_calling_user_keeps_a_role_run_out() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let old = quotation(&s, "Q1", 40).await?;
        // `salesperson = $ctx user` (sales:user) and `salesperson != $ctx user` (sales:auditor).
        let own = add(&s, &as_role("sales:own_expire", "sales:user")).await?;
        let audit = add(&s, &as_role("sales:audit_expire", "sales:auditor")).await?;
        assert_eq!(
            worker.pass(s.acme).await?.outcomes,
            [(own, Outcome::Done), (audit, Outcome::Done)]
        );
        assert_eq!(
            order_state(&s, s.acme, old).await?,
            "draft",
            "neither run saw it"
        );
        Ok(())
    })?
}

#[test]
fn a_page_record_updated_twice_is_written_both_times() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let first = quotation(&s, "Q1", 40).await?;
        assert_eq!(first, 1, "expireAndMore writes order 1 a second time");
        let id = add(&s, &as_role("sales:expire_and_more", "sales:manager")).await?;
        // The first update moves order 1 out of the page's filter; the second is not re-checked.
        assert_eq!(worker.pass(s.acme).await?.outcomes, [(id, Outcome::Done)]);
        assert_eq!(order_state(&s, s.acme, first).await?, "cancelled");
        Ok(())
    })?
}

#[test]
fn a_record_the_page_did_not_read_goes_through_the_scope_only() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let other = quotation(&s, "Q1", 40).await?;
        assert_eq!(other, 1, "expireAndMore also writes order 1");
        s.owner("UPDATE sales_order SET state = 'confirmed' WHERE id = 1")
            .await?;
        let draft = quotation(&s, "Q2", 40).await?;
        let id = add(&s, &as_role("sales:expire_and_more", "sales:manager")).await?;
        assert_eq!(worker.pass(s.acme).await?.outcomes, [(id, Outcome::Done)]);
        assert_eq!(
            order_state(&s, s.acme, draft).await?,
            "cancelled",
            "the page"
        );
        assert_eq!(
            order_state(&s, s.acme, other).await?,
            "cancelled",
            "not on the page: the manager's scope lets it through"
        );
        Ok(())
    })?
}

/// Runs one pass of a `kind` job on order `id` while another transaction holds the order's row lock
/// and, once the pass waits for it, commits `state`: the outcome of that pass, then of the next, and
/// the error the first one left.
async fn race(
    s: &Server,
    worker: &zn_jobs::Worker,
    kind: &str,
    id: i64,
    state: &str,
) -> Result<([Outcome; 2], String)> {
    let job = add(s, &as_role(kind, "sales:manager")).await?;
    let owner = s.db.db().begin(s.acme).await?;
    let locked = owner
        .update(&Update {
            tenant: s.acme,
            from: TableRef {
                table: ident("sales_order"),
                alias: ident("o"),
            },
            columns: vec![ident("state")],
            computed: Vec::new(),
            rows: vec![(id, vec![Some(Value::Text(state.to_owned()))])],
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(locked, 1, "the owner holds order {id}");
    let (acme, running) = (s.acme, worker.clone());
    let pass = tokio::spawn(async move { running.pass(acme).await });
    let waited = std::time::Instant::now();
    while !someone_waits_for_a_row(s).await {
        assert!(
            waited.elapsed() < Duration::from_secs(20),
            "the page never waited for the row"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    owner.commit().await?;
    let first = pass.await??.outcomes;
    let error = common::jobs::job(s, job).await?.1.unwrap_or_default();
    let next = worker.pass(s.acme).await?.outcomes;
    let outcome = |list: &[(i64, Outcome)]| match list {
        [(ran, outcome)] if *ran == job => Ok(*outcome),
        other => Err(format!("job {job}: {other:?}")),
    };
    Ok(([outcome(&first)?, outcome(&next)?], error))
}

#[test]
fn an_update_of_a_page_record_changed_meanwhile_is_retried() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let id = quotation(&s, "Q1", 40).await?;
        let (outcomes, error) = race(&s, &worker, EXPIRE, id, "confirmed").await?;
        assert_eq!(outcomes, [Outcome::Retried, Outcome::Done]);
        assert!(error.contains("ZN-H415"), "{error}");
        assert_eq!(
            order_state(&s, s.acme, id).await?,
            "confirmed",
            "left alone"
        );
        Ok(())
    })?
}

#[test]
fn a_delete_of_a_page_record_changed_meanwhile_is_retried() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let id = quotation(&s, "Q1", 40).await?;
        // Cancelled orders may still be deleted: only the page's filter keeps it.
        let (outcomes, error) = race(&s, &worker, "sales:purge_drafts", id, "cancelled").await?;
        assert_eq!(outcomes, [Outcome::Retried, Outcome::Done]);
        assert!(error.contains("ZN-H406"), "{error}");
        assert_eq!(order_state(&s, s.acme, id).await?, "cancelled", "kept");
        Ok(())
    })?
}

/// A run with a record another transaction holds never waits for it in its locking read: it skips
/// it, writes nothing and applies its ops one at a time, which answer as before (an update that
/// waited for the row `ZN-H415`, a delete `ZN-H406`), so the page is retried and leaves the record
/// alone, and the others are written on the retry (decisions 2.3 "Writes in runs").
#[test]
fn a_run_with_a_record_held_elsewhere_answers_as_its_ops_one_at_a_time() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        for (kind, state, code) in [
            (EXPIRE, "confirmed", "ZN-H415"),
            ("sales:purge_drafts", "cancelled", "ZN-H406"),
        ] {
            let mut ids = Vec::new();
            for n in 1..=3 {
                ids.push(quotation(&s, &format!("{kind}{n}"), 40).await?);
            }
            let held = ids[1];
            let (outcomes, error) = race(&s, &worker, kind, held, state).await?;
            assert_eq!(outcomes, [Outcome::Retried, Outcome::Done], "{kind}");
            assert!(error.contains(code), "{kind}: {error}");
            assert_eq!(
                order_state(&s, s.acme, held).await?,
                state,
                "{kind}: left alone"
            );
            for id in [ids[0], ids[2]] {
                let written = match order_state(&s, s.acme, id).await {
                    Ok(state) => state,
                    Err(_) => "deleted".to_owned(),
                };
                let want = if kind == EXPIRE {
                    "cancelled"
                } else {
                    "deleted"
                };
                assert_eq!(written, want, "{kind}: order {id}");
            }
        }
        Ok(())
    })?
}

#[test]
fn a_suspended_tenant_runs_its_sweep_but_no_module_schedule() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let old = quotation(&s, "Q1", 40).await?;
        let sweep = add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        let expire = add(&s, &as_role(EXPIRE, "sales:manager")).await?;
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        // The worker reads suspension through the admission view, which one refresh brings in.
        let change = zn_server::suspended::refresh(&s.state, Duration::from_secs(10)).await?;
        assert_eq!(change.suspended, [s.acme]);
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let running = zn_server::jobs::spawn(worker, s.state.clone(), stopping);
        let mut swept = String::new();
        for _ in 0..100 {
            swept = job(&s, sweep).await?.0;
            if swept == "done" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // One more poll, so a module job would have had its chance too.
        tokio::time::sleep(Duration::from_millis(200)).await;
        stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(10), running).await??;
        assert_eq!(swept, "done", "the sweep runs for a suspended tenant");
        // Module work waits, parked until the tenant is admitted again (#753).
        assert_eq!(job(&s, expire).await?.0, "parked", "module work waits");
        assert_eq!(order_state(&s, s.acme, old).await?, "draft");
        Ok(())
    })?
}

/// Polls job `id` of ACME until it is `state` (at most 5 s); its last state otherwise.
async fn until(s: &Server, id: i64, state: &str) -> Result<String> {
    let mut now = String::new();
    for _ in 0..100 {
        now = job(s, id).await?.0;
        if now == state {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(now)
}

#[test]
fn a_held_tenant_runs_its_sweep_but_no_module_schedule_until_admitted() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let old = quotation(&s, "Q1", 40).await?;
        let sweep = add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        let expire = add(&s, &as_role(EXPIRE, "sales:manager")).await?;
        let hold = zn_install::Hold {
            tenant: s.acme,
            code: "ZN-M089".into(),
            message: "m".into(),
        };
        s.state
            .replace_holds(zn_server::admission::Holds::new(vec![hold], 1));
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let running = zn_server::jobs::spawn(worker, s.state.clone(), stopping);
        let swept = until(&s, sweep, "done").await?;
        // One more poll, so a module job would have had its chance too.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let while_held = job(&s, expire).await?.0;
        let held_order = order_state(&s, s.acme, old).await?;
        // Released by a refresh: the same worker runs the module job on its next pass.
        s.state.replace_holds(zn_server::admission::Holds::none());
        let admitted = until(&s, expire, "done").await?;
        stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(10), running).await??;
        assert_eq!(swept, "done", "the sweep runs for a held tenant");
        assert_eq!(
            while_held, "ready",
            "module work waits while the tenant is held"
        );
        assert_eq!(held_order, "draft");
        assert_eq!(
            admitted, "done",
            "module work runs once the tenant is admitted"
        );
        assert_eq!(order_state(&s, s.acme, old).await?, "cancelled");
        Ok(())
    })?
}

/// `count` quotations `<prefix>1..` for Alice in ACME, quoted 40 days ago, in one statement.
async fn quotations(s: &Server, prefix: &str, count: u32) -> Result {
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state, quoted_on)
           SELECT {a}, '{prefix}' || n, 1, 1, 1, 'draft', current_date - 40
           FROM generate_series(1, {count}) n"
    ))
    .await
}

/// Rule 17: a schedule page of one record (claim, page read, the function's write, the job's end)
/// sends this, and its companies cost no statement (decisions 2.3 "Role runs in every company"; 19
/// statements and 14 round trips when every company id was read for the page; 13 round trips before
/// the visit's tick took two, #664).
const SCHEDULE_PAGE: zn_testkit::Budget = zn_testkit::Budget {
    statements: 18,
    round_trips: 11,
};

/// [`SCHEDULE_PAGE`] for a page of 100 records: its writes are one run, a savepoint sent with a
/// locking read and one update, so one statement more and no round trip (decisions 2.3 "Writes in
/// runs"; 216 statements and 211 round trips before, two of each per record).
const SCHEDULE_RUN: zn_testkit::Budget = zn_testkit::Budget {
    statements: 19,
    round_trips: 11,
};

/// [`SCHEDULE_PAGE`] for a page that deletes its one record (`purge_drafts`). Its walk of what the
/// delete reaches is a cursor declared with its first page behind the walk's lock, three statements
/// in one round trip (two before the lock, #741, and one fewer before that, a capped read;
/// docs/decisions.md 2.2 "On the write path, as built" and "Rows attached during a walk").
const DELETE_PAGE: zn_testkit::Budget = zn_testkit::Budget {
    statements: 20,
    round_trips: 11,
};

/// [`DELETE_PAGE`] for 100 records: a savepoint sent with one locking read, one walk of what the
/// deletes reach and one delete (315 statements and 310 round trips before, three of each per
/// record), the walk three statements of one round trip as in [`DELETE_PAGE`].
const DELETE_RUN: zn_testkit::Budget = zn_testkit::Budget {
    statements: 21,
    round_trips: 11,
};

/// [`SCHEDULE_RUN`] with one record more than the pool's lock cap (`ZN_LOCK_CAP`): a run of the cap
/// and the last record alone, which sends its version read and its update (two statements and two
/// round trips more).
const OVER_THE_CAP: zn_testkit::Budget = zn_testkit::Budget {
    statements: 21,
    round_trips: 13,
};

/// What one pass of `worker` sends for a page of `count` new quotations `<prefix>1..` run by
/// schedule `kind`.
async fn page_sends(
    s: &Server,
    worker: &zn_jobs::Worker,
    kind: &str,
    prefix: &str,
    count: u32,
) -> Result<zn_testkit::Counts> {
    quotations(s, prefix, count).await?;
    let id = add(s, &as_role(kind, "sales:manager")).await?;
    let (pass, sent) = zn_testkit::measure(worker.pass(s.acme)).await;
    assert_eq!(pass?.outcomes, [(id, Outcome::Done)], "{kind} {prefix}");
    Ok(sent)
}

#[test]
fn a_schedule_page_keeps_its_statement_budget() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let expire =
            async |prefix: &str, count: u32| page_sends(&s, &worker, EXPIRE, prefix, count).await;
        // Warm the statement caches first, with a run too.
        expire("W", 2).await?;
        let one = expire("O", 1).await?;
        let hundred = expire("H", 100).await?;
        SCHEDULE_PAGE.check("a schedule page of one record", one)?;
        SCHEDULE_RUN.check("a schedule page of 100 records", hundred)?;
        let purge = async |prefix: &str, count: u32| {
            page_sends(&s, &worker, "sales:purge_drafts", prefix, count).await
        };
        purge("PW", 2).await?;
        let one = purge("PO", 1).await?;
        let hundred = purge("PH", 100).await?;
        DELETE_PAGE.check("a page deleting one record", one)?;
        DELETE_RUN.check("a page deleting 100 records", hundred)?;
        Ok(())
    })?
}

/// A page one record over the pool's lock cap writes two runs, each locking at most the cap.
#[test]
fn a_page_over_the_lock_cap_writes_two_runs() -> Result {
    zn_sql::block_on(async {
        let (s, _) = setup().await?;
        let mut pool = zn_sql::DbConfig::jobs(s.db.app_url(), 3);
        pool.lock_cap = 4;
        let db = zn_sql::Db::connect(&pool).await?;
        let worker = zn_server::jobs::worker(
            &s.state,
            db,
            zn_auth::AuthConfig::default(),
            common::jobs::quick(),
        )?;
        page_sends(&s, &worker, EXPIRE, "W", 2).await?;
        let at = page_sends(&s, &worker, EXPIRE, "C", 4).await?;
        let over = page_sends(&s, &worker, EXPIRE, "D", 5).await?;
        SCHEDULE_RUN.check("a page of the lock cap", at)?;
        OVER_THE_CAP.check("a page one over the lock cap", over)?;
        for prefix in ["C", "D"] {
            let id = order_id(&s, s.acme, &format!("{prefix}4")).await?;
            assert_eq!(order_state(&s, s.acme, id).await?, "cancelled", "{prefix}");
        }
        let fifth = order_id(&s, s.acme, "D5").await?;
        assert_eq!(order_state(&s, s.acme, fifth).await?, "cancelled");
        Ok(())
    })?
}

/// A schedule run answers no one: a write set that opens a screen fails `ZN-L631` for good, before
/// its first op (docs/decisions.md 2.2, #919).
#[test]
fn a_run_whose_set_opens_a_screen_fails_for_good() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let id = add(&s, &as_role("sales:open_page", "sales:manager")).await?;
        assert_eq!(worker.pass(s.acme).await?.outcomes, [(id, Outcome::Buried)]);
        let (state, error) = job(&s, id).await?;
        assert_eq!(state, "dead");
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("ZN-H423") && e.contains("ZN-L631")),
            "{error:?}"
        );
        Ok(())
    })?
}
