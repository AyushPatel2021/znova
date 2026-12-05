//! Module schedules run as their role with no user (docs/decisions.md 2.3), on the shop examples and
//! their test schedules: one tenant's run never touches another's records, a role run's companies
//! are every company of its own tenant, a run without a model creates records with no `created_by`,
//! a rule on `$ctx user` keeps a role run out (`=` and `!=`), the first update or delete of a page
//! record lands only on a row that still matches the page's filter (later writes of it and records
//! the page did not read go through the scope only), and a suspended or held tenant runs its sweep
//! but no module schedule.
mod common;

use std::time::Duration;

use common::jobs::{EXPIRE, add, add_in, ident, job, order_state, quotation, setup};
use common::shop::MIA;
use common::{ACME, Result, Server};
use serde_json::json;
use zn_jobs::{NewJob, Outcome, RunAs, SWEEP_KIND};
use zn_sql::query::{CmpOp, Col, Cond, Select, TableRef, TenantId, Update, Value};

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

#[test]
fn a_role_runs_companies_are_every_company_of_its_tenant() -> Result {
    zn_sql::block_on(async {
        let (s, _) = setup().await?;
        beta_quotation(&s).await?;
        let companies = |tenant| {
            let s = &s;
            async move {
                let tx = s.db.db().begin(tenant).await?;
                let ids =
                    zn_server::principal::every_company(s.state.registry(), &tx, tenant).await?;
                tx.rollback().await?;
                Result::Ok(ids)
            }
        };
        let acme = companies(s.acme).await?;
        let beta = companies(s.beta).await?;
        assert_eq!(acme.len(), 2, "{acme:?}");
        assert_eq!(beta.len(), 2, "{beta:?}");
        for ids in [&acme, &beta] {
            assert!(ids.windows(2).all(|w| w[0] < w[1]), "ascending: {ids:?}");
        }
        assert!(
            acme.iter().all(|id| !beta.contains(id)),
            "this tenant's only"
        );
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

/// Whether some session of this test's database waits for another transaction's row lock (seen in
/// `pg_locks`; `transactionid` locks carry no database, so the waiting session's database is checked:
/// the race tests run in parallel, each in its own database).
async fn someone_waits_for_a_row(s: &Server) -> bool {
    s.owner(
        "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE NOT l.granted AND l.locktype = 'transactionid' AND a.datname = current_database()) \
         THEN RAISE EXCEPTION 'nobody waits'; END IF; END $zn$",
    )
    .await
    .is_ok()
}

/// Runs one pass of a `kind` job on order `id` while another transaction holds the order's row lock
/// and, once the pass waits for it, commits `state`: the outcome of that pass, then of the next.
async fn race(
    s: &Server,
    worker: &zn_jobs::Worker,
    kind: &str,
    id: i64,
    state: &str,
) -> Result<[Outcome; 2]> {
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
    let next = worker.pass(s.acme).await?.outcomes;
    let outcome = |list: &[(i64, Outcome)]| match list {
        [(ran, outcome)] if *ran == job => Ok(*outcome),
        other => Err(format!("job {job}: {other:?}")),
    };
    Ok([outcome(&first)?, outcome(&next)?])
}

#[test]
fn an_update_of_a_page_record_changed_meanwhile_is_retried() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let id = quotation(&s, "Q1", 40).await?;
        let outcomes = race(&s, &worker, EXPIRE, id, "confirmed").await?;
        assert_eq!(outcomes, [Outcome::Retried, Outcome::Done]);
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
        let outcomes = race(&s, &worker, "sales:purge_drafts", id, "cancelled").await?;
        assert_eq!(outcomes, [Outcome::Retried, Outcome::Done]);
        assert_eq!(order_state(&s, s.acme, id).await?, "cancelled", "kept");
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
        assert_eq!(job(&s, expire).await?.0, "ready", "module work waits");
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
