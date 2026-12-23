//! `zn audit verify` and the anchors of `zn maintain` against the dev Postgres, after `zn migrate`
//! (docs/decisions.md 7.7 "Verification", "Anchors"):
//!
//! - with no tenant there is nothing to verify; a tenant no install run went over yet has no head,
//!   which verification reports (`ZN-A561`) and exits 1 (`ZN-C722`) after every tenant;
//! - `zn migrate --all-tenants` makes every head; every chain then holds, records or none;
//! - `zn maintain` writes one anchor per tenant to stdout and counts them on stderr;
//!   `zn audit verify --anchor` passes through it, `--anchors` checks every line of that output in
//!   one process (a line that is no anchor reported by its number), `--tenant` checks one tenant by
//!   its host, a suspended one too;
//! - a tail the database owner rewrote (the last record removed and the head moved back) still
//!   holds on its own, and fails the anchor (`ZN-A574`); an edited body breaks at its `seq`
//!   (`ZN-A568`);
//! - a canary in a record's detail never reaches any output (rule 19);
//! - until part 2, `zn maintain` drops no audit partition, whatever `ZN_AUDIT_KEEP_MONTHS` says.

mod common;

use common::{Result, control, database, env, modules, role, zn};
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::audit::{self, Body, BodyLimit, Kind, Via};
use zn_sql::ddl::AppRole;
use zn_sql::partition::Month;
use zn_sql::query::TenantId;
use zn_sql::{End, Item, Wave};

/// Never printed: it sits in every record's detail.
const CANARY: &str = "canary-5d1e";

/// An admin action's wave of `tenant` with its record pushed last, committed, as the application
/// role.
async fn append(db: &zn_sql::Db, tenant: TenantId, n: i64) -> Result {
    let mut detail = serde_json::Map::new();
    detail.insert("note".to_owned(), serde_json::Value::from(CANARY));
    let body = Body::new(
        Kind::SessionRevoke,
        Some(7),
        Via::cli("ops")?,
        Some(&format!("user:{n}")),
        detail,
    )?;
    let tx = db.begin(tenant).await?;
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(audit::append(
        tenant,
        &body,
        BodyLimit::default(),
    )?));
    let answers = tx.finish(wave, End::Commit).await?;
    assert_eq!(audit::appended(answers.get(at))?, n);
    Ok(())
}

fn no_canary(texts: &[&str]) {
    for text in texts {
        assert!(!text.contains(CANARY), "{text}");
    }
}

#[test]
fn verify_every_tenant_one_tenant_and_through_an_anchor() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;
        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let (status, out, err) = zn(&["audit", "verify"], &env).await;
        assert_eq!(
            (status, out.as_str(), err.as_str()),
            (0, "no tenant to verify\n", "")
        );

        // Tenants no install run went over yet have no head.
        let c = control(&env).await?;
        let acme = c.create_tenant_with_host("Acme", "acme.test").await?;
        let beta = c.create_tenant_with_host("Beta", "beta.test").await?;
        let (status, out, err) = zn(&["audit", "verify"], &env).await;
        assert_eq!(status, 1, "{out}");
        assert!(
            out.starts_with(&format!("tenant {}: ZN-A561: ", acme.0)),
            "{out}"
        );
        assert!(
            out.contains(&format!("\ntenant {}: ZN-A561: ", beta.0)),
            "{out}"
        );
        assert_eq!(
            err,
            "ZN-C722: 2 of 2 tenant chain(s) did not verify, each reported above\n"
        );

        // The install run makes every head; then each chain holds.
        let (status, out, err) = zn(&["migrate", "--all-tenants"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        for n in 1..=3 {
            append(db.db(), acme, n).await?;
        }
        let (status, out, err) = zn(&["audit", "verify"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert_eq!(
            out,
            format!(
                "tenant {}: holds: 3 record(s), seq 1 to 3\ntenant {}: holds: no record yet\n",
                acme.0, beta.0
            )
        );

        // zn maintain ships every head as an anchor.
        let (status, anchors, err) = zn(&["maintain"], &env).await;
        assert_eq!(status, 0, "{err}");
        assert!(err.ends_with("anchors: 2 written\n"), "{err}");
        let lines: Vec<&str> = anchors.lines().collect();
        assert_eq!(lines.len(), 2, "{anchors}");
        let line = lines
            .iter()
            .find(|l| l.contains(&format!("\"tenant\":{}", acme.0)))
            .copied()
            .ok_or("no anchor of acme")?
            .to_owned();
        let parsed = audit::Anchor::parse(&line)?;
        assert_eq!((parsed.tenant, parsed.seq), (acme, 3));
        let (status, out, err) = zn(&["audit", "verify", "--anchor", &line], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert_eq!(
            out,
            format!(
                "tenant {}: holds: 3 record(s), seq 1 to 3; passes through the anchor\n",
                acme.0
            )
        );
        let (status, out, err) = zn(&["audit", "verify", "--tenant", "beta.test"], &env).await;
        assert_eq!(
            (status, out.as_str(), err.as_str()),
            (
                0,
                format!("tenant {}: holds: no record yet\n", beta.0).as_str(),
                ""
            )
        );
        refusals(&env, beta, &line).await?;
        anchors_file(&db, &env, (acme, beta), &anchors).await?;
        tampered(&db, &env, acme, &line, &anchors).await
    })?
}

/// The owner rewrites acme's tail, then edits a body: each is found, and no output holds the
/// canary.
async fn tampered(
    db: &zn_testkit::TestDb,
    env: &zn_cli::Env,
    acme: TenantId,
    line: &str,
    anchors: &str,
) -> Result {
    let owner = Admin::connect(db.owner_url()).await?;
    let t = acme.0;
    owner
        .script(&format!(
            "DELETE FROM zn_audit WHERE tenant_id = {t} AND seq = 3; \
             UPDATE zn_audit_head SET seq = 2, hash = (SELECT hash FROM zn_audit \
             WHERE tenant_id = {t} AND seq = 2) WHERE tenant_id = {t}"
        ))
        .await?;
    let (status, out, err) = zn(&["audit", "verify", "--tenant", "acme.test"], env).await;
    assert_eq!(
        (status, err.as_str()),
        (0, ""),
        "a rewritten tail holds on its own: {out}"
    );
    let (status, out, err) = zn(&["audit", "verify", "--anchor", line], env).await;
    assert_eq!(status, 1, "{out}");
    assert_eq!(
        out,
        format!(
            "tenant {t}: ZN-A574: broken at seq 3: the chain does not pass through the anchor\n"
        )
    );
    assert_eq!(
        err,
        "ZN-C722: 1 of 1 tenant chain(s) did not verify, each reported above\n"
    );
    no_canary(&[&out, &err, anchors]);

    owner
        .script(&format!(
            "UPDATE zn_audit SET body = convert_to(replace(convert_from(body, 'UTF8'), \
             'user:1', 'user:5'), 'UTF8') WHERE tenant_id = {t} AND seq = 1"
        ))
        .await?;
    let (status, out, err) = zn(&["audit", "verify"], env).await;
    assert_eq!(status, 1, "{out}");
    assert!(
        out.starts_with(&format!("tenant {t}: ZN-A5")) && out.contains("broken at seq 1 ("),
        "{out}"
    );
    assert!(out.contains(": holds: no record yet\n"), "{out}");
    assert_eq!(
        err,
        "ZN-C722: 1 of 2 tenant chain(s) did not verify, each reported above\n"
    );
    no_canary(&[&out, &err]);
    Ok(())
}

/// An anchor of another tenant is refused for that tenant (`ZN-A575`), and a host of no tenant
/// before any chain is read (`ZN-C707`).
async fn refusals(env: &zn_cli::Env, beta: TenantId, line: &str) -> Result {
    // The anchor of acme is not beta's.
    let (status, out, err) = zn(
        &["audit", "verify", "--tenant", "beta.test", "--anchor", line],
        env,
    )
    .await;
    assert_eq!(status, 1);
    assert!(
        out.starts_with(&format!(
            "tenant {}: ZN-A575: the anchor is not one zn maintain writes: it is the anchor \
             of another tenant",
            beta.0
        )),
        "{out}"
    );
    assert!(err.starts_with("ZN-C722: 1 of 1 "), "{err}");
    let (status, _, err) = zn(&["audit", "verify", "--tenant", "nowhere.test"], env).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-C707: no tenant has the host nowhere.test"),
        "{err}"
    );
    Ok(())
}

/// Every line of `zn maintain`'s stdout checked from a file in one process, then the same file with
/// a line that is no anchor; then beta suspended still verifies by its host.
async fn anchors_file(
    db: &zn_testkit::TestDb,
    env: &zn_cli::Env,
    (acme, beta): (TenantId, TenantId),
    anchors: &str,
) -> Result {
    let path =
        std::env::temp_dir().join(format!("zn-t-audit-anchors-{}.jsonl", std::process::id()));
    let name = path.to_string_lossy().into_owned();
    std::fs::write(&path, format!("{anchors}\n"))?;
    let (status, out, err) = zn(&["audit", "verify", "--anchors", &name], env).await;
    let whole = format!(
        "tenant {}: holds: 3 record(s), seq 1 to 3; passes through the anchor\n\
         tenant {}: holds: no record yet; passes through the anchor\n",
        acme.0, beta.0
    );
    let first = (status, out.clone(), err.clone());
    std::fs::write(&path, format!("{anchors}not an anchor\n"))?;
    let (bad_status, bad_out, bad_err) = zn(&["audit", "verify", "--anchors", &name], env).await;
    std::fs::remove_file(&path)?;
    assert_eq!(first, (0, whole.clone(), String::new()));
    assert_eq!(bad_status, 1, "{bad_out}");
    assert_eq!(
        bad_out,
        format!(
            "{whole}line 3: ZN-A575: the anchor is not one zn maintain writes: it is not JSON\n"
        )
    );
    assert_eq!(
        bad_err,
        "ZN-C722: 1 of 3 tenant chain(s) did not verify, each reported above\n"
    );

    Admin::connect(db.owner_url())
        .await?
        .script(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            beta.0
        ))
        .await?;
    let (status, out, err) = zn(&["audit", "verify", "--tenant", "beta.test"], env).await;
    assert_eq!(
        (status, out, err),
        (
            0,
            format!("tenant {}: holds: no record yet\n", beta.0),
            String::new()
        )
    );
    Ok(())
}

/// Until part 2 writes drop records, `zn maintain` drops no audit partition, whatever
/// `ZN_AUDIT_KEEP_MONTHS` says: an old month stays, the run says the retention is held, and the
/// chain still holds.
#[test]
fn maintain_with_a_short_keep_drops_no_audit_partition() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;
        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let owner = Admin::connect(db.owner_url()).await?;
        let app = AppRole::new(Ident::new(&role("ZN_TEST_PG_APP", "zn_app"))?)?;
        let old = Month::now().minus(3);
        owner
            .script(&audit::TABLE.partition(old, &app)?.unit())
            .await?;

        let mut vars: std::collections::BTreeMap<String, String> =
            env.vars().map(|(k, v)| (k.clone(), v.clone())).collect();
        vars.insert("ZN_AUDIT_KEEP_MONTHS".to_owned(), "1".to_owned());
        let short = zn_cli::Env::new(env.cwd().to_path_buf(), vars);
        for _ in 0..2 {
            let (status, _, err) = zn(&["maintain"], &short).await;
            assert_eq!(status, 0, "{err}");
            assert!(!err.contains("detached"), "{err}");
            assert!(!err.contains("dropped"), "{err}");
            assert!(
                err.contains(
                    "retention held: zn_audit drops no partition past ZN_AUDIT_KEEP_MONTHS yet; \
                     the audit log's retention arrives with its drop records (part 2)\n"
                ),
                "{err}"
            );
        }
        // The old month is still there.
        let name = audit::TABLE.partition_name(old);
        owner
            .script(&format!(
                "DO $$ BEGIN IF to_regclass('{name}') IS NULL THEN RAISE EXCEPTION 'gone'; \
                 END IF; END $$"
            ))
            .await?;
        Ok(())
    })?
}
