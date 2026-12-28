//! `zn jobs requeue` against the dev Postgres with the real `modules/` (docs/decisions.md 2.3
//! "Requeue of a dead job", #660), on a tenant `zn tenant create` made:
//!
//! - refused before any page: a kind no handler runs (`ZN-J841`), a page setting out of range or a
//!   page whose largest record is over `ZN_AUDIT_BODY_BYTES` (`ZN-J844`), a module path that is not
//!   the installed release (`ZN-C708`), a held tenant (`ZN-H426`) and a suspended one;
//! - by kind, page after page with the cursor printed, a job whose principal does not fit its kind
//!   left with `ZN-J842` while the rest is taken, one `job.requeue` record per page that took
//!   something; a dry run changes nothing and writes no record; `--json` prints each page as the
//!   route's answer;
//! - by id: taken, or `ZN-J840` alike for a missing id and a job that is not dead, `ZN-J842` for a
//!   job of the wrong shape;
//! - the page setting at 1 and at 1,000 is accepted;
//! - a payload and a last error never reach stdout, stderr or a record.
//!
//! The statements each page sends are counted in `crates/zn-jobs/tests/requeue.rs`, where the page
//! runs without the command's setup.

mod common;

use std::collections::BTreeMap;

use common::{Result, database, env, modules, zn};
use zn_cli::Env;
use zn_sql::admin::Admin;
use zn_sql::audit::{Filter, Kind};
use zn_sql::query::{CmpOp, Col, Cond, Dir, Insert, OrderBy, Select, TableRef, TenantId, Value};
use zn_sql::{Db, Ident};
use zn_testkit::TestDb;

const HOST: &str = "example.test";
const EUR: &str = r#"{"currency": {"$key": "base.eur"}}"#;
/// What every dead job carries in its payload and last error: never printed or recorded.
const CANARY: &str = "canary-5d1e-secret";

/// `env` with `vars` set too.
fn with(env: &Env, vars: &[(&str, &str)]) -> Env {
    let mut all: BTreeMap<String, String> =
        env.vars().map(|(k, v)| (k.clone(), v.clone())).collect();
    for (k, v) in vars {
        all.insert((*k).to_owned(), (*v).to_owned());
    }
    Env::new(env.cwd().to_path_buf(), all)
}

/// `env` without `name`.
fn without(env: &Env, name: &str) -> Env {
    let all: BTreeMap<String, String> = env
        .vars()
        .filter(|(k, _)| k.as_str() != name)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Env::new(env.cwd().to_path_buf(), all)
}

/// Adds `n` dead jobs of `kind` to `tenant`, buried an hour ago, run as `principal` (a SQL
/// fragment: `NULL, NULL` for the framework, `NULL, 'base:admin'` for a role).
async fn dead(owner: &Admin, tenant: TenantId, kind: &str, n: u32, principal: &str) -> Result {
    owner
        .script(&format!(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_user, run_as_role, max_attempts, \
             attempts, state, finished_at, last_error) \
             SELECT {}, '{kind}', jsonb_build_object('note', '{CANARY}'), {principal}, 3, 3, \
             'dead', now() - interval '1 hour', 'ZN-J703: {CANARY}' FROM generate_series(1, {n})",
            tenant.0
        ))
        .await?;
    Ok(())
}

fn col(name: &str) -> Result<Col> {
    Ok(Col {
        alias: Ident::new("j")?,
        column: Ident::new(name)?,
    })
}

/// The ids of `tenant`'s jobs of `kind` in `state`, sorted, read as the application role.
async fn ids(db: &Db, tenant: TenantId, kind: &str, state: &str) -> Result<Vec<i64>> {
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: Ident::new("zn_job")?,
                alias: Ident::new("j")?,
            },
            columns: vec![col("id")?],
            filter: Cond::And(vec![
                Cond::Cmp {
                    col: col("kind")?,
                    op: CmpOp::Eq,
                    value: Value::Text(kind.to_owned()),
                },
                Cond::Cmp {
                    col: col("state")?,
                    op: CmpOp::Eq,
                    value: Value::Text(state.to_owned()),
                },
            ]),
            order: vec![OrderBy {
                col: col("id")?,
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(10_000),
            offset: None,
        })
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(id))) => Some(*id),
            _ => None,
        })
        .collect())
}

/// The details of `tenant`'s `job.requeue` records, oldest first.
async fn records(db: &Db, tenant: TenantId) -> Result<Vec<serde_json::Value>> {
    let filter = Filter {
        kind: Some(Kind::JobRequeue),
        ..Filter::default()
    };
    let page = db.audit_page(tenant, &filter, None, 100, None).await?;
    let mut all: Vec<_> = page
        .records
        .into_iter()
        .map(|r| r.detail.unwrap_or_default())
        .collect();
    all.reverse();
    Ok(all)
}

/// Neither output stream holds the canary.
fn clean(out: &str, err: &str) {
    assert!(!out.contains(CANARY) && !err.contains(CANARY), "{out}{err}");
}

/// A migrated database with the tenant of `HOST`.
async fn tenant() -> Result<(TestDb, Env, TenantId)> {
    let db = database().await?;
    let env = env(&db, &modules())?;
    let (status, _, err) = zn(&["migrate"], &env).await;
    assert_eq!((status, err.as_str()), (0, ""));
    let (status, out, err) = zn(
        &[
            "tenant",
            "create",
            "Example",
            "--host",
            HOST,
            "--admin",
            "admin@example.test",
            "--company-values",
            EUR,
        ],
        &env,
    )
    .await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    let id = out
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("tenant "))
        .and_then(|l| l.split(' ').next())
        .ok_or("no tenant line")?
        .parse()?;
    Ok((db, env, TenantId(id)))
}

#[test]
fn requeue_by_kind_and_by_id_with_its_refusals() -> Result {
    zn_sql::block_on(async {
        let (t, env, tenant) = tenant().await?;
        // Every requeue below runs with no owner URL: the release is read on the control role.
        let env = without(&with(&env, &[("USER", "ops")]), "ZN_ADMIN_DATABASE_URL");
        assert!(env.vars().all(|(k, _)| k != "ZN_ADMIN_DATABASE_URL"));
        let owner = Admin::connect(t.owner_url()).await?;
        // Five sweep jobs that fit, then one whose role does not fit a framework kind.
        dead(&owner, tenant, "zn.sweep", 5, "NULL, NULL").await?;
        dead(&owner, tenant, "zn.sweep", 1, "NULL, 'base:admin'").await?;
        dead(&owner, tenant, "nobody:runs", 1, "NULL, 'base:admin'").await?;
        let sweeps = ids(t.db(), tenant, "zn.sweep", "dead").await?;
        assert_eq!(sweeps.len(), 6);
        let wrong = sweeps[5];
        refusals_come_before_any_page(&t, &env, tenant, &sweeps).await?;
        pages_by_kind_print_their_cursor(&t, &env, tenant, &sweeps, wrong).await?;
        by_id_one_job_or_a_refusal(&env, &sweeps, wrong).await?;
        json_pages_and_the_page_bounds(&t, &env, tenant, &owner, wrong).await?;
        held_and_suspended_tenants_are_refused(&t, &env, tenant, &owner, wrong).await?;
        Ok(())
    })?
}

/// Refused before any page: nothing changes.
async fn refusals_come_before_any_page(
    t: &TestDb,
    env: &Env,
    tenant: TenantId,
    sweeps: &[i64],
) -> Result {
    // Refused before any page.
    let (status, out, err) = zn(&["jobs", "requeue", HOST, "--kind", "nobody:runs"], env).await;
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(err.starts_with("ZN-J841: no handler"), "{err}");
    for page in ["0", "1001", "x"] {
        let paged = with(env, &[("ZN_JOBS_REQUEUE_PAGE", page)]);
        let (status, out, err) = zn(&["jobs", "requeue", HOST, "--kind", "zn.sweep"], &paged).await;
        assert_eq!((status, out.as_str()), (1, ""), "{page}");
        assert!(err.starts_with("ZN-J844: ZN_JOBS_REQUEUE_PAGE"), "{err}");
    }
    let small = with(
        env,
        &[
            ("ZN_JOBS_REQUEUE_PAGE", "1000"),
            ("ZN_AUDIT_BODY_BYTES", "4096"),
        ],
    );
    let (status, out, err) = zn(&["jobs", "requeue", HOST, "--kind", "zn.sweep"], &small).await;
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(
        err.starts_with("ZN-J844: the largest audit record"),
        "{err}"
    );
    let empty = tempdir()?;
    let elsewhere = with(env, &[("ZN_MODULE_PATH", empty.as_str())]);
    let (status, _, err) = zn(&["jobs", "requeue", HOST, "--kind", "zn.sweep"], &elsewhere).await;
    assert_eq!(status, 1);
    assert!(err.starts_with("ZN-C708: "), "{err}");
    let (status, _, err) = zn(&["jobs", "requeue", "nowhere.test", "--id", "1"], env).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-C707: no active tenant has the host nowhere.test"),
        "{err}"
    );
    assert_eq!(ids(t.db(), tenant, "zn.sweep", "dead").await?, sweeps);
    Ok(())
}

/// A dry run changes nothing; then the pages by kind, each with its cursor and record.
async fn pages_by_kind_print_their_cursor(
    t: &TestDb,
    env: &Env,
    tenant: TenantId,
    sweeps: &[i64],
    wrong: i64,
) -> Result {
    // A dry run: the same pages, nothing changed, no record.
    let paged = with(env, &[("ZN_JOBS_REQUEUE_PAGE", "2")]);
    let (status, out, err) = zn(
        &["jobs", "requeue", HOST, "--kind", "zn.sweep", "--dry-run"],
        &paged,
    )
    .await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    clean(&out, &err);
    assert!(out.contains("page 3: would requeue 1"), "{out}");
    assert!(
        out.ends_with("would requeue 5 dead job(s) in 4 page(s), left 1\n"),
        "{out}"
    );
    assert_eq!(ids(t.db(), tenant, "zn.sweep", "dead").await?, sweeps);
    assert_eq!(records(t.db(), tenant).await?.len(), 0);

    // By kind at a page of 2: three full pages (the third leaves the wrong shape) and an empty
    // fourth, the cursor printed on each.
    let (status, out, err) = zn(&["jobs", "requeue", HOST, "--kind", "zn.sweep"], &paged).await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    clean(&out, &err);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 6, "{out}");
    assert!(
        lines[0].starts_with(&format!(
            "page 1: requeued 2 (ids {}..{}), left 0, next --after {}, audit record ",
            sweeps[0], sweeps[1], sweeps[1]
        )),
        "{out}"
    );
    assert!(
        lines[2].starts_with(&format!(
            "page 3: requeued 1 (ids {}..{}), left 1, next --after {wrong}, audit record ",
            sweeps[4], sweeps[4]
        )),
        "{out}"
    );
    assert!(
        lines[3].starts_with(&format!(
            "  job {wrong} left dead: ZN-J842: kind \"zn.sweep\""
        )),
        "{out}"
    );
    assert_eq!(
        lines[4],
        "page 4: requeued 0, left 0, last page, no audit record"
    );
    assert_eq!(
        lines[5],
        format!(
            "tenant {} ({HOST}): requeued 5 dead job(s) in 4 page(s), left 1",
            tenant.0
        )
    );
    assert_eq!(ids(t.db(), tenant, "zn.sweep", "ready").await?, sweeps[..5]);
    let recs = records(t.db(), tenant).await?;
    assert_eq!(recs.len(), 3);
    assert_eq!(
        recs[2],
        serde_json::json!({"ids": [sweeps[4]], "scope": "kind"})
    );
    assert!(!format!("{recs:?}").contains(CANARY));

    Ok(())
}

/// By id: the wrong shape refused, a ready job and a missing one alike.
async fn by_id_one_job_or_a_refusal(env: &Env, sweeps: &[i64], wrong: i64) -> Result {
    // By id: the wrong shape refused, a ready job and a missing one alike.
    let (status, out, err) = zn(&["jobs", "requeue", HOST, "--id", &wrong.to_string()], env).await;
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(
        err.starts_with(&format!("ZN-J842: job {wrong} stays dead: ")),
        "{err}"
    );
    for id in [sweeps[0], 9_999_999] {
        let (status, out, err) = zn(&["jobs", "requeue", HOST, "--id", &id.to_string()], env).await;
        assert_eq!((status, out.as_str()), (1, ""));
        assert_eq!(
            err,
            format!(
                "ZN-J840: no dead job {id} inside the keep period (ZN_JOBS_KEEP_DEAD_H) for \
                 this tenant\n"
            )
        );
    }

    Ok(())
}

/// `--json` at a page of 1,000, and a page of 1.
async fn json_pages_and_the_page_bounds(
    t: &TestDb,
    env: &Env,
    tenant: TenantId,
    owner: &Admin,
    wrong: i64,
) -> Result {
    // --json at a page of 1,000, and a page of 1 accepted.
    dead(owner, tenant, "zn.sweep", 2, "NULL, NULL").await?;
    let fresh = ids(t.db(), tenant, "zn.sweep", "dead").await?;
    let one = fresh
        .iter()
        .copied()
        .find(|&i| i != wrong)
        .ok_or("a fresh job")?;
    let most = with(env, &[("ZN_JOBS_REQUEUE_PAGE", "1000")]);
    let (status, out, err) = zn(
        &["jobs", "requeue", HOST, "--id", &one.to_string(), "--json"],
        &most,
    )
    .await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    let lines: Vec<serde_json::Value> = out
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    assert_eq!(lines.len(), 2, "{out}");
    assert_eq!(lines[0]["taken"], serde_json::json!([one]));
    assert_eq!(lines[0]["kind"], "zn.sweep");
    assert!(lines[0]["record"].is_i64(), "{out}");
    assert_eq!(lines[1]["taken"], 1);
    let least = with(env, &[("ZN_JOBS_REQUEUE_PAGE", "1")]);
    let (status, out, err) = zn(&["jobs", "requeue", HOST, "--kind", "zn.sweep"], &least).await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    assert!(
        out.ends_with("requeued 1 dead job(s) in 3 page(s), left 1\n"),
        "{out}"
    );

    Ok(())
}

/// A held tenant, then a suspended one: refused before any page.
async fn held_and_suspended_tenants_are_refused(
    t: &TestDb,
    env: &Env,
    tenant: TenantId,
    owner: &Admin,
    wrong: i64,
) -> Result {
    // A held tenant, then a suspended one: refused before any page.
    let tx = t.db().begin(tenant).await?;
    tx.insert(&Insert {
        tenant,
        table: Ident::new("zn_tenant_hold")?,
        alias: Ident::new("zn_tenant_hold")?,
        columns: vec![Ident::new("code")?, Ident::new("message")?],
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Text("ZN-M090".into())),
            Some(Value::Text("refused".into())),
        ]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    let (status, out, err) = zn(&["jobs", "requeue", HOST, "--id", &wrong.to_string()], env).await;
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(
        err.starts_with(&format!("ZN-H426: tenant {} is held", tenant.0)),
        "{err}"
    );
    owner.script("DELETE FROM zn_tenant_hold").await?;
    owner
        .script(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            tenant.0
        ))
        .await?;
    let (status, out, err) = zn(&["jobs", "requeue", HOST, "--id", &wrong.to_string()], env).await;
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(
        err.starts_with("ZN-C707: no active tenant has the host"),
        "{err}"
    );
    Ok(())
}

/// An empty folder under the system's temporary folder, removed by the caller's drop.
fn tempdir() -> Result<Temp> {
    let path = std::env::temp_dir().join(format!("zn-requeue-{}", std::process::id()));
    std::fs::create_dir_all(&path)?;
    Ok(Temp(path))
}

struct Temp(std::path::PathBuf);

impl Temp {
    fn as_str(&self) -> &str {
        self.0.to_str().unwrap_or_default()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
