//! The audit log against Postgres 18 (docs/decisions.md 7.7 slice 2), written and verified as
//! `zn_app` under FORCE row-level security, with a writer owned by a fit audit role made per test:
//!
//! 1. each append is one record in its own transaction with the next `seq`, its columns from its
//!    body; a refused action writes none; a tenant without a head refuses the append (`ZN-A561`);
//!    the writer refuses a body that is not printable ASCII JSON of the record's shape (`ZA562`);
//! 2. the application role cannot insert, update or delete a record, write the head or reach a
//!    partition (`42501`); it reads only its own tenant's records;
//! 3. 100 appends of one tenant, ten at once, give `seq` 1 to 100 with no gap or fork, and
//!    verification holds while appends run beside it; no caller waits for a connection (#750);
//! 4. verification finds an edited body, an edited column, an edited `prev_hash`, a removed row, a
//!    reordered pair, a forged body whose hash was recomputed, a row past the head, an edited head
//!    and a record from the future, each at the right `seq` and with its code, also across pages;
//! 5. a rewritten tail fails the anchor `zn maintain` shipped, and an anchor of another tenant is
//!    refused; anchors are paged by tenant; a removed start of the chain breaks it (`ZN-A578`), also
//!    when every record is gone, and an anchor inside retention whose records were removed fails;
//! 6. the hash is the same under another time zone and date style;
//! 7. the migration copies every released hold into its tenant's chain, characters past ASCII
//!    escaped, and makes every tenant's head; a second head run changes nothing;
//! 8. an append rides its action's wave (one statement more, no round trip more) and a
//!    verification of one page and of three pages sends a pinned count;
//! 9. a record counts in `Db::audit_writes` once its transaction committed, never rolled back,
//!    dropped or failed (#618).
//!
//! Each test makes its own audit role, named after its database (roles are cluster-wide), and drops
//! it at the end.
mod common;

use std::error::Error;

use common::id;
use tokio_postgres::Client;
use zn_sql::admin::Admin;
use zn_sql::audit::{
    self, Anchor, AnchorCheck, Body, BodyLimit, Break, Kind, Verified, VerifyPage, VerifyStatement,
    Via,
};
use zn_sql::control::{self, ConcurrentLock, Migrator};
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::partition::{Month, StatementLimit};
use zn_sql::query::TenantId;
use zn_sql::{End, Item, Wave};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const ONE: TenantId = TenantId(1);
const TWO: TenantId = TenantId(2);

/// The hold release table as the install migrations make it (the columns the start reads), and two
/// releases of tenant 1, one with characters past ASCII, past the Basic Multilingual Plane and DEL.
const RELEASES: &str = "\
CREATE TABLE zn_tenant_hold_release (
  tenant_id int8 NOT NULL, id int8 GENERATED ALWAYS AS IDENTITY, code text NOT NULL,
  message text NOT NULL, held_at timestamptz NOT NULL, reason text NOT NULL,
  released_by text NOT NULL, released_as text NOT NULL,
  released_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY (tenant_id, id));
INSERT INTO zn_tenant_hold_release (tenant_id, code, message, held_at, reason, released_by,
  released_as, released_at) VALUES
  (1, 'ZN-M080', 'a step failed', '2026-01-02 03:04:05.678901+00', 'fixed the data', 'ops',
   'znova', '2026-01-03 00:00:00+00'),
  (1, 'ZN-M079', 'another', '2026-02-01 00:00:00+00', 'caf\u{e9} \u{1f600} \"quoted\"\u{7f}', 'ops',
   'znova', '2026-02-02 00:00:00+00');";

fn app_role() -> Result<AppRole> {
    let name = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Ok(AppRole::new(id(&name))?)
}

struct Log {
    t: TestDb,
    owner: Admin,
    audit: String,
}

impl Log {
    /// A database with the tenant tables, tenants 1 and 2, `extra` run by the owner, and the audit
    /// log's migration applied.
    async fn new(extra: &str) -> Result<Self> {
        let t = TestDb::new("sql", "SELECT 1").await?;
        let owner = Admin::connect(t.owner_url()).await?;
        let audit = format!("{}_au", t.name());
        owner
            .script(&format!(
                "CREATE ROLE \"{audit}\" NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE"
            ))
            .await?;
        let log = Self { t, owner, audit };
        if let Err(e) = log.migrate(extra).await {
            log.end().await?;
            return Err(e);
        }
        Ok(log)
    }

    async fn migrate(&self, extra: &str) -> Result {
        let m = Migrator::connect(self.t.owner_url(), 2000).await?;
        m.lock().await?;
        m.ensure_ledger().await?;
        m.apply(&FrameworkMigration {
            id: "test-0001-tenants",
            ops: control::tenant_tables(None)?,
        })
        .await?;
        self.owner
            .script(&format!(
                "INSERT INTO zn_tenant (name) VALUES ('one'), ('two'); {extra}"
            ))
            .await?;
        let audit = AppRole::new(id(&self.audit))?;
        for migration in audit::framework_migrations(&app_role()?, &audit, Month::now())? {
            m.apply(&migration).await?;
        }
        m.unlock().await?;
        Ok(())
    }

    /// Drops the audit role and what it owns (the writer) and was granted here.
    async fn end(&self) -> Result {
        let role = &self.audit;
        self.owner
            .script(&format!("DROP OWNED BY \"{role}\"; DROP ROLE \"{role}\""))
            .await?;
        Ok(())
    }

    /// One action's wave: the record pushed last, committed. Answers its `seq`.
    async fn append(&self, tenant: TenantId, body: &Body) -> Result<i64> {
        append_on(self.t.db(), tenant, body).await
    }

    async fn appends(&self, tenant: TenantId, n: u32) -> Result {
        for i in 0..n {
            self.append(tenant, &record(&format!("ops{i}"))?).await?;
        }
        Ok(())
    }

    async fn verify(&self, tenant: TenantId, anchor: Option<&Anchor>) -> Result<Verified> {
        self.verify_paged(tenant, VerifyPage::DEFAULT, anchor).await
    }

    async fn verify_paged(
        &self,
        tenant: TenantId,
        page: VerifyPage,
        anchor: Option<&Anchor>,
    ) -> Result<Verified> {
        verify_on(self.t.db(), tenant, page, anchor).await
    }

    /// The owner's own connection (a superuser: row-level security does not apply), for the
    /// tampering a database owner could do.
    async fn superuser(&self) -> Result<Client> {
        connect(self.t.owner_url()).await
    }

    async fn anchors(&self) -> Result<Vec<Anchor>> {
        let m = Migrator::connect(self.t.owner_url(), 2000).await?;
        let (anchors, next) = m.audit_anchors(0, StatementLimit::default()).await?;
        assert_eq!(next, None, "two tenants fit one page");
        Ok(anchors)
    }
}

async fn connect(url: &str) -> Result<Client> {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(client)
}

/// A session-revoke record by user 7 about user 9, through the CLI of `operator`.
fn record(operator: &str) -> Result<Body> {
    let mut detail = serde_json::Map::new();
    detail.insert("sessions".to_owned(), serde_json::Value::from(2));
    Ok(Body::new(
        Kind::SessionRevoke,
        Some(7),
        Via::cli(operator)?,
        Some("user:9"),
        detail,
    )?)
}

/// Runs `test` on a fresh log and drops the audit role whatever it answered.
async fn with_log(extra: &str, test: impl AsyncFnOnce(&Log) -> Result) -> Result {
    let log = Log::new(extra).await?;
    let outcome = Box::pin(test(&log)).await;
    let ended = log.end().await;
    outcome?;
    ended
}

fn assert_holds(v: &Verified, records: u64, head: i64) {
    assert_eq!(v.broken, None, "{v:?}");
    assert_eq!(v.records, records, "{v:?}");
    assert_eq!(v.head.seq, head, "{v:?}");
}

fn assert_broken(v: &Verified, seq: i64, why: Break) {
    let Some(broken) = &v.broken else {
        panic!("the chain held: {v:?}");
    };
    assert_eq!((broken.seq, broken.why), (seq, why), "{v:?}");
    assert!(broken.to_string().starts_with(why.code()), "{broken}");
}

#[tokio::test]
async fn each_append_is_one_record_in_its_own_transaction() -> Result {
    with_log("", async |log| {
        assert_eq!(log.append(ONE, &record("ops")?).await?, 1);
        assert_eq!(log.append(ONE, &record("ops")?).await?, 2);
        assert_eq!(log.append(TWO, &record("ops")?).await?, 1);
        // A refused action writes none: the record rolls back with it.
        let tx = log.t.db().begin(ONE).await?;
        let mut wave = Wave::new();
        wave.push(Item::Fixed(audit::append(
            ONE,
            &record("ops")?,
            BodyLimit::default(),
        )?));
        tx.send(wave).await?;
        tx.rollback().await?;
        assert_eq!(log.append(ONE, &record("ops")?).await?, 3);

        let su = log.superuser().await?;
        let rows = su
            .query(
                "SELECT kind, actor, via, subject, convert_from(body, 'UTF8') FROM zn_audit \
                 WHERE tenant_id = 1 ORDER BY seq",
                &[],
            )
            .await?;
        assert_eq!(rows.len(), 3);
        let row = &rows[0];
        assert_eq!(row.get::<_, String>(0), "session.revoke");
        assert_eq!(row.get::<_, Option<i64>>(1), Some(7));
        assert_eq!(row.get::<_, String>(2), "cli:ops");
        assert_eq!(row.get::<_, Option<String>>(3).as_deref(), Some("user:9"));
        assert_eq!(
            row.get::<_, String>(4),
            "{\"actor\":7,\"detail\":{\"sessions\":2},\"kind\":\"session.revoke\",\
             \"subject\":\"user:9\",\"via\":\"cli:ops\"}"
        );
        assert_holds(&log.verify(ONE, None).await?, 3, 3);
        assert_holds(&log.verify(TWO, None).await?, 1, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_tenant_without_a_head_refuses_the_action() -> Result {
    with_log("", async |log| {
        let su = log.superuser().await?;
        su.execute("DELETE FROM zn_audit_head WHERE tenant_id = 2", &[])
            .await?;
        let tx = log.t.db().begin(TWO).await?;
        let mut wave = Wave::new();
        wave.push(Item::Fixed(audit::append(
            TWO,
            &record("ops")?,
            BodyLimit::default(),
        )?));
        let Err(e) = tx.finish(wave, End::Commit).await else {
            return Err("an action without a head committed".into());
        };
        let refused = audit::body_error(&e.error).ok_or("not an audit refusal")?;
        assert_eq!(refused.code(), "ZN-A561", "{refused}");
        let n: i64 = su
            .query_one("SELECT count(*) FROM zn_audit WHERE tenant_id = 2", &[])
            .await?
            .get(0);
        assert_eq!(n, 0);
        let Err(e) = log.verify(TWO, None).await else {
            return Err("a tenant without a head verified".into());
        };
        assert!(e.to_string().starts_with("ZN-A561"), "{e}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_writer_refuses_a_body_of_another_shape() -> Result {
    with_log("", async |log| {
        let app = connect(log.t.app_url()).await?;
        app.batch_execute("SELECT set_config('zn.tenant_id', '1', false)")
            .await?;
        let shapes: [&[u8]; 12] = [
            b"{\"actor\":null,\"kind\":\"a.b\",\"subject\":null,\"via\":\"x\"}\0",
            "{\"actor\":null,\"kind\":\"a.b\",\"subject\":\"\u{e9}\",\"via\":\"x\"}".as_bytes(),
            b"{\"actor\":null,\"kind\":\"a.b\",\"subject\":null,\"via\":\"x\"\n}",
            b"not json",
            b"[1, 2]",
            b"{\"actor\":null,\"kind\":\"nodot\",\"subject\":null,\"via\":\"x\"}",
            b"{\"actor\":null,\"kind\":7,\"subject\":null,\"via\":\"x\"}",
            b"{\"actor\":null,\"kind\":\"a.b\",\"subject\":null,\"via\":\"\"}",
            b"{\"actor\":0,\"kind\":\"a.b\",\"subject\":null,\"via\":\"x\"}",
            b"{\"actor\":\"7\",\"kind\":\"a.b\",\"subject\":null,\"via\":\"x\"}",
            b"{\"kind\":\"a.b\",\"subject\":null,\"via\":\"x\"}",
            b"{\"actor\":null,\"kind\":\"a.b\",\"subject\":1,\"via\":\"x\"}",
        ];
        for body in shapes {
            let e = app
                .query_one("SELECT zn_audit_append($1)", &[&body])
                .await
                .err()
                .ok_or("a body of another shape was appended")?;
            let state = e.code().map(tokio_postgres::error::SqlState::code);
            assert_eq!(state, Some("ZA562"), "{body:?}: {e}");
        }
        let fit = b"{\"actor\":null,\"kind\":\"a.b\",\"subject\":null,\"via\":\"x\"}".as_slice();
        let seq: i64 = app
            .query_one("SELECT zn_audit_append($1)", &[&fit])
            .await?
            .get(0);
        assert_eq!(seq, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_application_role_cannot_write_the_log_or_reach_a_partition() -> Result {
    with_log("", async |log| {
        log.appends(ONE, 1).await?;
        log.appends(TWO, 2).await?;
        let partition = format!("zn_audit{}", Month::now().suffix());
        let app = connect(log.t.app_url()).await?;
        app.batch_execute("SELECT set_config('zn.tenant_id', '1', false)")
            .await?;
        let zero = "decode(repeat('00', 32), 'hex')";
        let refused = [
            format!(
                "INSERT INTO zn_audit (tenant_id, at, seq, kind, via, body, prev_hash, hash) \
                 VALUES (1, now(), 2, 'a.b', 'x', '\\x7b7d', {zero}, {zero})"
            ),
            "UPDATE zn_audit SET kind = 'a.c'".to_owned(),
            "DELETE FROM zn_audit".to_owned(),
            "UPDATE zn_audit_head SET seq = 0".to_owned(),
            "DELETE FROM zn_audit_head".to_owned(),
            format!("INSERT INTO zn_audit_head (tenant_id, seq, hash) VALUES (3, 0, {zero})"),
            format!("SELECT count(*) FROM {partition}"),
            format!("DELETE FROM {partition}"),
        ];
        for sql in &refused {
            let e = app
                .batch_execute(sql)
                .await
                .err()
                .ok_or_else(|| format!("the application role ran {sql}"))?;
            let state = e.code().map(tokio_postgres::error::SqlState::code);
            assert_eq!(state, Some("42501"), "{sql}: {e}");
        }
        let mine: i64 = app
            .query_one("SELECT count(*) FROM zn_audit", &[])
            .await?
            .get(0);
        assert_eq!(mine, 1, "only tenant 1's record is readable");
        let heads: i64 = app
            .query_one("SELECT count(*) FROM zn_audit_head", &[])
            .await?
            .get(0);
        assert_eq!(heads, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_hundred_appends_at_once_number_without_a_gap() -> Result {
    with_log("", async |log| {
        // A pool of its own whose tenant share holds every caller at once: a round of `AT_ONCE`
        // appends and the verification beside them. No caller waits for a connection, so the
        // outcome never depends on the pool's wait (1 s) and a slow runner (#750); the lane's
        // counters prove it below. The wait is not gone: it moved onto the row lock, the appends of
        // a round queueing on the tenant's `zn_audit_head` row (`FOR UPDATE`), each bounded by the
        // writers' `lock_timeout` (`WRITE_LOCK`, 2 s); four at once keep that queue short.
        const AT_ONCE: usize = 4;
        let mut config = zn_sql::DbConfig::requests(log.t.app_url());
        config.readers = 1;
        config.scanners = 0;
        config.writers = AT_ONCE + 2;
        config.waits.per_tenant = AT_ONCE + 1;
        let db = zn_sql::Db::connect(&config).await?;
        let body = record("ops")?;
        let appends = async {
            let mut seqs = Vec::with_capacity(100);
            for _ in 0..100 / AT_ONCE {
                seqs.extend(join_all((0..AT_ONCE).map(|_| append_on(&db, ONE, &body))).await?);
            }
            Ok::<Vec<i64>, Box<dyn Error>>(seqs)
        };
        let verify = async {
            // Verifications beside the appends see a consistent snapshot: never a false break.
            for _ in 0..5 {
                let v = verify_on(&db, ONE, VerifyPage::new(100)?, None).await?;
                assert_eq!(v.broken, None, "{v:?}");
                tokio::task::yield_now().await;
            }
            Ok::<(), Box<dyn Error>>(())
        };
        let (seqs, verified) = tokio::join!(appends, verify);
        verified?;
        let mut seqs = seqs?;
        seqs.sort_unstable();
        assert_eq!(seqs, (1..=100).collect::<Vec<i64>>());
        assert_holds(&log.verify(ONE, None).await?, 100, 100);
        // Every lease found a connection of its tenant's share at once: none waited, none was
        // refused.
        let write = db.lanes().write;
        assert_eq!((write.waits, write.busy), (0, 0), "{write:?}");
        Ok(())
    })
    .await
}

/// Every future, run together; the answers in order.
async fn join_all<T>(
    futures: impl Iterator<Item = impl Future<Output = Result<T>>>,
) -> Result<Vec<T>> {
    let mut set = Vec::new();
    for f in futures {
        set.push(Box::pin(f));
    }
    let mut out = Vec::with_capacity(set.len());
    let mut pending: Vec<_> = set.into_iter().map(Some).collect();
    let mut answers: Vec<Option<Result<T>>> = (0..pending.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut busy = false;
        for (slot, answer) in pending.iter_mut().zip(answers.iter_mut()) {
            if let Some(f) = slot {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(a) => {
                        *answer = Some(a);
                        *slot = None;
                    }
                    std::task::Poll::Pending => busy = true,
                }
            }
        }
        if busy {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    for answer in answers {
        out.push(answer.ok_or("a future gave no answer")??);
    }
    Ok(out)
}

/// Five records of tenant 1 and one of tenant 2, then `tamper` run by the superuser; the first
/// break of tenant 1, and tenant 2 still whole.
async fn tampered(tamper: &str, seq: i64, why: Break) -> Result {
    let tamper = tamper.to_owned();
    with_log("", async |log| {
        log.appends(ONE, 5).await?;
        log.appends(TWO, 1).await?;
        assert_holds(&log.verify(ONE, None).await?, 5, 5);
        log.superuser().await?.batch_execute(&tamper).await?;
        assert_broken(&log.verify(ONE, None).await?, seq, why);
        assert_holds(&log.verify(TWO, None).await?, 1, 1);
        Ok(())
    })
    .await
}

const T1: &str = "WHERE tenant_id = 1";

#[tokio::test]
async fn an_edited_body_breaks_the_hash() -> Result {
    tampered(
        &format!(
            "UPDATE zn_audit SET body = convert_to(replace(convert_from(body, 'UTF8'), \
                  '\"sessions\":2', '\"sessions\":3'), 'UTF8') {T1} AND seq = 3"
        ),
        3,
        Break::Hash,
    )
    .await
}

#[tokio::test]
async fn an_edited_column_disagrees_with_the_body() -> Result {
    tampered(
        &format!("UPDATE zn_audit SET kind = 'password.set' {T1} AND seq = 2"),
        2,
        Break::Column,
    )
    .await?;
    tampered(
        &format!("UPDATE zn_audit SET actor = 8 {T1} AND seq = 4"),
        4,
        Break::Column,
    )
    .await?;
    tampered(
        &format!("UPDATE zn_audit SET actor = NULL {T1} AND seq = 4"),
        4,
        Break::Column,
    )
    .await?;
    tampered(
        &format!("UPDATE zn_audit SET via = 'cli:x' {T1} AND seq = 1"),
        1,
        Break::Column,
    )
    .await?;
    tampered(
        &format!("UPDATE zn_audit SET subject = NULL {T1} AND seq = 5"),
        5,
        Break::Column,
    )
    .await
}

#[tokio::test]
async fn an_edited_prev_hash_breaks_the_link() -> Result {
    tampered(
        &format!("UPDATE zn_audit SET prev_hash = hash {T1} AND seq = 3"),
        3,
        Break::Link,
    )
    .await?;
    tampered(
        &format!("UPDATE zn_audit SET prev_hash = hash {T1} AND seq = 1"),
        1,
        Break::Link,
    )
    .await
}

#[tokio::test]
async fn a_removed_or_reordered_row_breaks_the_chain() -> Result {
    tampered(
        &format!("DELETE FROM zn_audit {T1} AND seq = 3"),
        4,
        Break::Gap,
    )
    .await?;
    // The pair 2 and 3 swapped in time: 3 comes right after 1.
    tampered(
        "UPDATE zn_audit AS a SET at = b.at FROM zn_audit AS b \
             WHERE a.tenant_id = 1 AND b.tenant_id = 1 AND a.seq + b.seq = 5 \
             AND a.seq IN (2, 3)",
        3,
        Break::Gap,
    )
    .await
}

#[tokio::test]
async fn a_forged_body_with_its_hash_recomputed_still_breaks() -> Result {
    // A NUL byte, a character past ASCII and a body that is no object, each with its hash and the
    // next record's link made good: the body checks after the hash find them.
    for body in [
        "convert_to('{\"actor\":7}', 'UTF8') || decode('00', 'hex')",
        "convert_to('{\"actor\":7,\"kind\":\"session.revoke\",\"subject\":\"\u{e9}\"}', 'UTF8')",
        "convert_to('[1]', 'UTF8')",
    ] {
        tampered(
            &format!(
                "UPDATE zn_audit SET body = {body} {T1} AND seq = 5; \
                 UPDATE zn_audit SET hash = zn_audit_hash(tenant_id, seq, at, body, prev_hash) \
                 {T1} AND seq = 5; \
                 UPDATE zn_audit_head AS h SET hash = a.hash FROM zn_audit AS a \
                 WHERE h.tenant_id = 1 AND a.tenant_id = 1 AND a.seq = 5"
            ),
            5,
            Break::Column,
        )
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_row_past_the_head_or_an_edited_head_breaks_at_the_end() -> Result {
    // Removed at the end: the last record is not the head.
    tampered(
        &format!("DELETE FROM zn_audit {T1} AND seq = 5"),
        4,
        Break::Head,
    )
    .await?;
    // A chain-valid record added past the head.
    tampered(
        "INSERT INTO zn_audit (tenant_id, at, seq, kind, actor, via, subject, body, prev_hash, hash) \
         SELECT 1, a.at + interval '1 microsecond', 6, a.kind, a.actor, a.via, a.subject, a.body, \
         a.hash, zn_audit_hash(1, 6, a.at + interval '1 microsecond', a.body, a.hash) \
         FROM zn_audit AS a WHERE a.tenant_id = 1 AND a.seq = 5",
        6,
        Break::Head,
    )
    .await?;
    tampered(
        "UPDATE zn_audit_head SET seq = 4 WHERE tenant_id = 1",
        5,
        Break::Head,
    )
    .await?;
    tampered(
        "UPDATE zn_audit_head SET hash = decode(repeat('ab', 32), 'hex') WHERE tenant_id = 1",
        5,
        Break::Head,
    )
    .await
}

#[tokio::test]
async fn a_record_from_the_future_is_reported() -> Result {
    tampered(
        &format!(
            "UPDATE zn_audit SET at = clock_timestamp() + interval '1 hour' {T1} AND seq = 5; \
             UPDATE zn_audit SET hash = zn_audit_hash(tenant_id, seq, at, body, prev_hash) \
             {T1} AND seq = 5; \
             UPDATE zn_audit_head AS h SET hash = a.hash, last_at = a.at FROM zn_audit AS a \
             WHERE h.tenant_id = 1 AND a.tenant_id = 1 AND a.seq = 5"
        ),
        5,
        Break::Future,
    )
    .await
}

#[tokio::test]
async fn verification_pages_through_the_chain_and_carries_the_link_across_pages() -> Result {
    with_log("", async |log| {
        // 250 records in five waves of 50: each record is its own statement in its action's wave.
        for _ in 0..5 {
            let tx = log.t.db().begin(ONE).await?;
            let mut wave = Wave::new();
            for _ in 0..50 {
                wave.push(Item::Fixed(audit::append(
                    ONE,
                    &record("ops")?,
                    BodyLimit::default(),
                )?));
            }
            tx.finish(wave, End::Commit).await?;
        }
        let page = VerifyPage::new(100)?;
        let (v, sent) = measure(log.verify_paged(ONE, page, None)).await;
        let v = v?;
        assert_holds(&v, 250, 250);
        assert_eq!(v.first, Some(1));
        // The snapshot's opening (BEGIN and the tenant setting), three pages, the rollback: one
        // round trip each.
        Budget {
            statements: 6,
            round_trips: 5,
        }
        .check("verify, three pages", sent)?;
        let (one_page, sent) = measure(log.verify(ONE, None)).await;
        assert_holds(&one_page?, 250, 250);
        Budget {
            statements: 4,
            round_trips: 3,
        }
        .check("verify, one page", sent)?;

        // The first record of the second page links to the last of the first.
        let su = log.superuser().await?;
        su.batch_execute(&format!(
            "UPDATE zn_audit SET prev_hash = hash {T1} AND seq = 101"
        ))
        .await?;
        assert_broken(&log.verify_paged(ONE, page, None).await?, 101, Break::Link);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_rewritten_tail_fails_the_anchor() -> Result {
    with_log("", async |log| {
        log.appends(ONE, 5).await?;
        let anchors = log.anchors().await?;
        assert_eq!(
            anchors
                .iter()
                .map(|a| (a.tenant, a.seq))
                .collect::<Vec<_>>(),
            [(ONE, 5), (TWO, 0)]
        );
        let one = anchors[0].clone();
        let line = one.line();
        assert_eq!(Anchor::parse(&line)?, one);
        let v = log.verify(ONE, Some(&one)).await?;
        assert_eq!(v.anchor, Some(AnchorCheck::Passed), "{v:?}");
        let v = log.verify(TWO, Some(&anchors[1])).await?;
        assert_eq!(v.anchor, Some(AnchorCheck::Passed), "{v:?}");
        let Err(e) = log.verify(TWO, Some(&one)).await else {
            return Err("an anchor of another tenant was taken".into());
        };
        assert!(e.to_string().starts_with("ZN-A575"), "{e}");

        // An owner rewrites the tail from seq 4 and makes the chain whole again.
        log.superuser()
            .await?
            .batch_execute(&format!(
                "DELETE FROM zn_audit {T1} AND seq > 3; \
                 UPDATE zn_audit_head AS h SET seq = 3, hash = a.hash, last_at = a.at \
                 FROM zn_audit AS a WHERE h.tenant_id = 1 AND a.tenant_id = 1 AND a.seq = 3"
            ))
            .await?;
        log.append(ONE, &record("someone")?).await?;
        log.append(ONE, &record("else")?).await?;
        assert_holds(&log.verify(ONE, None).await?, 5, 5);
        assert_broken(&log.verify(ONE, Some(&one)).await?, 5, Break::Anchor);
        // An anchor ahead of the head breaks too.
        let ahead = Anchor { seq: 9, ..one };
        assert_broken(&log.verify(ONE, Some(&ahead)).await?, 9, Break::Anchor);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_hash_is_the_same_under_any_time_zone_and_date_style() -> Result {
    with_log("", async |log| {
        let su = log.superuser().await?;
        let hash = "SELECT encode(zn_audit_hash(1, 2, '2026-03-04 05:06:07.891234+00', \
                    '\\x7b7d', decode(repeat('00', 32), 'hex')), 'hex')";
        let utc: String = su.query_one(hash, &[]).await?.get(0);
        su.batch_execute(
            "SET TimeZone = 'Pacific/Chatham'; SET DateStyle = 'SQL, DMY'; \
             SET IntervalStyle = 'iso_8601'; SET extra_float_digits = -15",
        )
        .await?;
        let other: String = su.query_one(hash, &[]).await?.get(0);
        assert_eq!(utc, other);
        // Appended in that session and verified in the pool's: the chain holds.
        su.batch_execute(&format!(
            "SELECT set_config('zn.tenant_id', '1', false); SELECT zn_audit_append('\\x{}')",
            hex(&record("ops")?.bytes())
        ))
        .await?;
        log.appends(ONE, 1).await?;
        assert_holds(&log.verify(ONE, None).await?, 2, 2);
        Ok(())
    })
    .await
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[tokio::test]
async fn the_migration_copies_every_released_hold_and_makes_every_head() -> Result {
    with_log(RELEASES, async |log| {
        let v = log.verify(ONE, None).await?;
        assert_holds(&v, 2, 2);
        assert_holds(&log.verify(TWO, None).await?, 0, 0);
        let su = log.superuser().await?;
        let rows = su
            .query(
                "SELECT kind, actor, via, subject, convert_from(body, 'UTF8') FROM zn_audit \
                 WHERE tenant_id = 1 ORDER BY seq",
                &[],
            )
            .await?;
        let bodies: Vec<String> = rows.iter().map(|r| r.get(4)).collect();
        assert_eq!(
            bodies,
            [
                "{\"actor\":null,\"detail\":{\"code\":\"ZN-M080\",\
                 \"held_at\":\"2026-01-02T03:04:05.678901Z\",\"reason\":\"fixed the data\",\
                 \"released_as\":\"znova\",\"released_at\":\"2026-01-03T00:00:00.000000Z\"},\
                 \"kind\":\"tenant.hold_release\",\"subject\":\"tenant\",\"via\":\"cli:ops\"}",
                "{\"actor\":null,\"detail\":{\"code\":\"ZN-M079\",\
                 \"held_at\":\"2026-02-01T00:00:00.000000Z\",\
                 \"reason\":\"caf\\u00e9 \\ud83d\\ude00 \\\"quoted\\\"\\u007f\",\
                 \"released_as\":\"znova\",\"released_at\":\"2026-02-02T00:00:00.000000Z\"},\
                 \"kind\":\"tenant.hold_release\",\"subject\":\"tenant\",\"via\":\"cli:ops\"}",
            ]
        );
        let row = &rows[1];
        assert_eq!(row.get::<_, String>(0), "tenant.hold_release");
        assert_eq!(row.get::<_, Option<i64>>(1), None);
        assert_eq!(row.get::<_, String>(2), "cli:ops");
        // The reason reads back as written once the escapes are parsed.
        let doc: serde_json::Value = serde_json::from_str(&bodies[1])?;
        assert_eq!(
            doc["detail"]["reason"],
            "caf\u{e9} \u{1f600} \"quoted\"\u{7f}"
        );
        // New records follow the copied ones; a head run again changes nothing.
        assert_eq!(log.append(ONE, &record("ops")?).await?, 3);
        let m = Migrator::connect(log.t.owner_url(), 2000).await?;
        m.audit_heads(&[ONE, TWO]).await?;
        assert_holds(&log.verify(ONE, None).await?, 3, 3);
        let heads: i64 = su
            .query_one("SELECT count(*) FROM zn_audit_head", &[])
            .await?
            .get(0);
        assert_eq!(heads, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_append_rides_its_action_wave() -> Result {
    with_log("", async |log| {
        let body = record("ops")?;
        let (done, sent) = measure(log.append(ONE, &body)).await;
        assert_eq!(done?, 1);
        // The opening (BEGIN and the tenant setting, one round trip), then the append pipelined with
        // COMMIT: the record costs its action one statement and no round trip.
        Budget {
            statements: 4,
            round_trips: 2,
        }
        .check("an action with its record", sent)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_new_tenant_gets_its_head_from_the_install_run() -> Result {
    with_log("", async |log| {
        log.owner
            .script("INSERT INTO zn_tenant (name) VALUES ('three')")
            .await?;
        let three = TenantId(3);
        assert!(log.append(three, &record("ops")?).await.is_err());
        let m = Migrator::connect(log.t.owner_url(), 2000).await?;
        let (_, sent) = measure(m.audit_heads(&[three])).await;
        Budget {
            statements: 1,
            round_trips: 1,
        }
        .check("audit heads, one page", sent)?;
        assert_eq!(log.append(three, &record("ops")?).await?, 1);
        let (anchors, sent) = measure(m.audit_anchors(0, StatementLimit::default())).await;
        let (anchors, next) = anchors?;
        assert_eq!(next, None);
        assert_eq!(anchors.len(), 3);
        // The tenant page between its timeout's two settings, then four statements a tenant and the
        // timeout put back.
        Budget {
            statements: 2 + 3 * 4 + 1,
            round_trips: 2,
        }
        .check("audit anchors, one page", sent)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_removed_start_of_the_chain_breaks_it() -> Result {
    tampered(
        &format!("DELETE FROM zn_audit {T1} AND seq = 1"),
        1,
        Break::Start,
    )
    .await?;
    tampered(&format!("DELETE FROM zn_audit {T1}"), 1, Break::Start).await?;
    with_log("", async |log| {
        // An anchor at seq 2, inside retention; then records 1 to 3 are removed.
        log.appends(ONE, 2).await?;
        let anchor = log.anchors().await?.swap_remove(0);
        assert_eq!((anchor.tenant, anchor.seq), (ONE, 2));
        log.appends(ONE, 3).await?;
        log.superuser()
            .await?
            .batch_execute(&format!("DELETE FROM zn_audit {T1} AND seq <= 3"))
            .await?;
        let v = log.verify(ONE, Some(&anchor)).await?;
        assert_broken(&v, 2, Break::Anchor);
        assert_eq!(v.anchor, None, "{v:?}");
        assert_broken(&log.verify(ONE, None).await?, 1, Break::Start);
        Ok(())
    })
    .await
}

/// Moves the records of `tenant` up to `through` into the first days of `month` and makes the chain
/// whole again (every hash and the head, its time too): what an old chain looks like.
async fn backdate(log: &Log, tenant: TenantId, through: i64, month: Month) -> Result {
    let t = tenant.0;
    let start = format!("{:04}-{:02}-01 00:00:00+00", month.year(), month.month());
    log.superuser()
        .await?
        .batch_execute(&format!(
            "UPDATE zn_audit SET at = '{start}'::timestamptz + seq * interval '1 second' \
             WHERE tenant_id = {t} AND seq <= {through}; \
             DO $$DECLARE r record; prev bytea := decode(repeat('00', 32), 'hex'); \
             last timestamptz; BEGIN \
             FOR r IN SELECT at, seq, body FROM zn_audit WHERE tenant_id = {t} ORDER BY seq LOOP \
             UPDATE zn_audit SET prev_hash = prev, hash = zn_audit_hash({t}, r.seq, r.at, r.body, prev) \
             WHERE tenant_id = {t} AND seq = r.seq; \
             prev := zn_audit_hash({t}, r.seq, r.at, r.body, prev); last := r.at; END LOOP; \
             UPDATE zn_audit_head SET hash = prev, last_at = last WHERE tenant_id = {t}; END$$"
        ))
        .await?;
    Ok(())
}

/// `zn maintain`'s partition run over the log with a retention of one month, as the owner.
async fn retention(log: &Log, now: Month) -> Result<zn_sql::control::migrator::Report> {
    retention_waiting(log, now, ConcurrentLock::DEFAULT).await
}

/// [`retention`] with the concurrent steps' lock wait `concurrent` (a detach is one).
async fn retention_waiting(
    log: &Log,
    now: Month,
    concurrent: ConcurrentLock,
) -> Result<zn_sql::control::migrator::Report> {
    use zn_sql::control::migrator::Work;
    use zn_sql::partition::Ahead;
    let m = Migrator::connect(log.t.owner_url(), 2000)
        .await?
        .with_concurrent_lock(concurrent);
    m.lock().await?;
    let app = app_role()?;
    let keep = audit::KEEP.months(1)?;
    let tables = [audit::TABLE];
    let kept = [(audit::LOG_TABLE, keep)];
    let work = Work {
        tables: &tables,
        app_role: &app,
        ahead: Ahead::new(1)?,
        now,
        keep: &kept,
        parent_lock: std::time::Duration::from_millis(100),
        statement: StatementLimit::default(),
    };
    let mut report = zn_sql::control::migrator::Report::default();
    m.partitions(&work, &mut report).await?;
    m.unlock().await?;
    Ok(report)
}

/// Retention writes a drop record in each chain with records in the month it drops, before the
/// month goes; the first kept record binds to it, so the chain holds, and an anchor whose records
/// went is retired with a pass. A first kept record that binds to no drop record still breaks
/// (decisions 7.7 "Drop records").
#[tokio::test]
async fn retention_records_each_drop_and_the_chain_still_holds() -> Result {
    with_log("", async |log| {
        let now = Month::now();
        let old = now.minus(2);
        log.owner
            .script(&audit::TABLE.partition(old, &app_role()?)?.unit())
            .await?;
        log.appends(ONE, 2).await?;
        log.appends(TWO, 1).await?;
        backdate(log, ONE, 2, old).await?;
        backdate(log, TWO, 1, old).await?;
        let anchor = log.anchors().await?.swap_remove(0);
        assert_eq!((anchor.tenant, anchor.seq), (ONE, 2));
        log.appends(ONE, 1).await?;
        assert_holds(&log.verify(ONE, None).await?, 3, 3);

        let report = retention(log, now).await?;
        let name = audit::TABLE.partition_name(old);
        assert_eq!(report.recorded, vec![(name.clone(), 2)], "{report:?}");
        assert_eq!(report.dropped, vec![name.clone()], "{report:?}");

        // ONE kept seq 3 and got its drop record (seq 4); TWO kept only its drop record (seq 2).
        let one = log.verify(ONE, None).await?;
        assert_holds(&one, 2, 4);
        assert_eq!(one.first, Some(3));
        // The anchor's records went: inside the default 84 months that is a break, past a
        // retention of one month the anchor is retired and the chain passes.
        assert_broken(&log.verify(ONE, Some(&anchor)).await?, 2, Break::Anchor);
        let one = audit::verify(
            log.t.db(),
            ONE,
            VerifyPage::DEFAULT,
            VerifyStatement::default(),
            audit::KEEP.months(1)?,
            Some(&anchor),
        )
        .await?;
        assert_holds(&one, 2, 4);
        assert_eq!(one.anchor, Some(AnchorCheck::Retired), "{one:?}");
        let two = log.verify(TWO, None).await?;
        assert_holds(&two, 1, 2);
        assert_eq!(two.first, Some(2));
        let su = log.superuser().await?;
        let rows = su
            .query(
                "SELECT convert_from(body, 'UTF8') FROM zn_audit WHERE tenant_id = 1 AND seq = 4",
                &[],
            )
            .await?;
        let body: String = rows.first().ok_or("no drop record")?.get(0);
        let doc: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(doc["kind"], "audit.drop");
        assert_eq!(doc["subject"], name.as_str());
        assert_eq!(doc["via"], "maintain");
        assert_eq!(doc["actor"], serde_json::Value::Null);
        assert_eq!(doc["detail"]["through_seq"], 2);
        assert_eq!(doc["detail"]["through_hash"], hex(&anchor.hash));

        // A kept record removed at the start: the drop record names seq 2, not 3.
        su.batch_execute(&format!("DELETE FROM zn_audit {T1} AND seq = 3"))
            .await?;
        assert_broken(&log.verify(ONE, None).await?, 1, Break::Start);
        Ok(())
    })
    .await
}

/// How many drop records the chain of `tenant` holds, read past row-level security.
async fn drop_records(log: &Log, tenant: TenantId) -> Result<i64> {
    let su = log.superuser().await?;
    let row = su
        .query_one(
            "SELECT count(*) FROM zn_audit WHERE tenant_id = $1 AND kind = 'audit.drop'",
            &[&tenant.0],
        )
        .await?;
    Ok(row.get(0))
}

/// Whether the partition `name` still exists, attached or not.
async fn exists(log: &Log, name: &str) -> Result<bool> {
    let su = log.superuser().await?;
    let row = su
        .query_one("SELECT to_regclass($1::text) IS NOT NULL", &[&name])
        .await?;
    Ok(row.get(0))
}

/// The drop records of a month send a pinned count (rule 17): per page of tenants the ids and their
/// last records, two round trips with four statements a tenant, and the appends, a third with four
/// a tenant, only when a tenant of the page has records there. The last-record read is prepared
/// once per run, in the first page's round trip, whatever the pages and tenants. Paged by 2 over
/// three tenants, the second page holding one without records; a second run finds every record
/// written and sends no append (docs/decisions.md 7.7 "Drop records").
#[tokio::test]
async fn drop_records_send_a_pinned_count_per_page() -> Result {
    with_log("", async |log| {
        let now = Month::now();
        let old = now.minus(2);
        log.owner
            .script(&audit::TABLE.partition(old, &app_role()?)?.unit())
            .await?;
        log.owner
            .script("INSERT INTO zn_tenant (name) VALUES ('three')")
            .await?;
        let m = Migrator::connect(log.t.owner_url(), 2000).await?;
        m.audit_heads(&[TenantId(3)]).await?;
        log.appends(ONE, 2).await?;
        log.appends(TWO, 1).await?;
        log.appends(TenantId(3), 1).await?;
        backdate(log, ONE, 2, old).await?;
        backdate(log, TWO, 1, old).await?;
        let partition = zn_sql::Ident::new(&audit::TABLE.partition_name(old))?;

        let (written, sent) = measure(m.audit_drop_records(&partition, old.plus(1), 2)).await;
        assert_eq!(written?, 2);
        // Page one (tenants 1 and 2, both with records): ids, reads, appends. Page two (tenant 3,
        // none there): ids, reads; shorter than the page, so the last.
        Budget {
            statements: (1 + 2 * 4 + 2 * 4) + (1 + 4),
            round_trips: 3 + 2,
        }
        .check("drop records, two pages of 2", sent)?;
        assert_eq!(sent.prepares, 1, "one prepare for two pages of tenants");
        assert_eq!(
            (drop_records(log, ONE).await?, drop_records(log, TWO).await?),
            (1, 1)
        );
        assert_eq!(drop_records(log, TenantId(3)).await?, 0);

        // Run again: every tenant with records already holds its drop record, so no append.
        let (written, sent) = measure(m.audit_drop_records(&partition, old.plus(1), 2)).await;
        assert_eq!(written?, 0);
        Budget {
            statements: (1 + 2 * 4) + (1 + 4),
            round_trips: 2 + 2,
        }
        .check("drop records again, two pages of 2", sent)?;
        assert_eq!(sent.prepares, 1, "one prepare for two pages of tenants");
        // A full last page is followed by an empty one that ends the walk.
        let (written, sent) = measure(m.audit_drop_records(&partition, old.plus(1), 3)).await;
        assert_eq!(written?, 0);
        Budget {
            statements: (1 + 3 * 4) + 1,
            round_trips: 2 + 1,
        }
        .check("drop records again, one full page of 3", sent)?;
        assert_eq!(
            sent.prepares, 1,
            "one prepare for one page and the empty one"
        );
        // The month is still there: the chains hold with their drop records at the end.
        assert_holds(&log.verify(ONE, None).await?, 3, 3);
        assert_holds(&log.verify(TWO, None).await?, 2, 2);
        Ok(())
    })
    .await
}

/// A tenant whose drop record cannot be written (its head held by another session past the run's
/// lock wait) fails the step: the month stays, nothing is dropped, the tenants before it keep their
/// committed records. Once the head is free, a clean run writes only the missing record, drops the
/// month and both chains verify.
#[tokio::test]
async fn a_failed_drop_record_keeps_the_month_and_a_rerun_finishes_it() -> Result {
    with_log("", async |log| {
        let now = Month::now();
        let old = now.minus(2);
        log.owner
            .script(&audit::TABLE.partition(old, &app_role()?)?.unit())
            .await?;
        log.appends(ONE, 2).await?;
        log.appends(TWO, 1).await?;
        backdate(log, ONE, 2, old).await?;
        backdate(log, TWO, 1, old).await?;
        let name = audit::TABLE.partition_name(old);

        let holder = log.superuser().await?;
        holder
            .batch_execute("BEGIN; SELECT 1 FROM zn_audit_head WHERE tenant_id = 2 FOR UPDATE")
            .await?;
        let report = retention(log, now).await?;
        assert_eq!(report.failed.len(), 1, "{report:?}");
        let failure = report.failed[0].to_string();
        assert!(
            failure.contains("recording the drop in each tenant's audit chain"),
            "{failure}"
        );
        assert!(report.recorded.is_empty(), "{report:?}");
        assert!(report.detached.is_empty(), "{report:?}");
        assert!(report.dropped.is_empty(), "{report:?}");
        assert!(exists(log, &name).await?, "the month stays");
        // Tenant 1 came first and committed; tenant 2 wrote nothing.
        assert_eq!(
            (drop_records(log, ONE).await?, drop_records(log, TWO).await?),
            (1, 0)
        );
        holder.batch_execute("ROLLBACK").await?;

        let report = retention(log, now).await?;
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(report.recorded, vec![(name.clone(), 1)], "{report:?}");
        assert_eq!(report.dropped, vec![name.clone()], "{report:?}");
        assert!(!exists(log, &name).await?);
        assert_eq!(
            (drop_records(log, ONE).await?, drop_records(log, TWO).await?),
            (1, 1)
        );
        let one = log.verify(ONE, None).await?;
        assert_holds(&one, 1, 3);
        assert_eq!(one.first, Some(3));
        let two = log.verify(TWO, None).await?;
        assert_holds(&two, 1, 2);
        assert_eq!(two.first, Some(2));
        Ok(())
    })
    .await
}

/// A run whose detach fails after its drop records committed leaves the month attached; the next
/// run writes no record twice (0 recorded) and drops the month, the chain verifying.
#[tokio::test]
async fn a_rerun_after_a_failed_detach_writes_no_record_twice() -> Result {
    with_log("", async |log| {
        let now = Month::now();
        let old = now.minus(2);
        log.owner
            .script(&audit::TABLE.partition(old, &app_role()?)?.unit())
            .await?;
        log.appends(ONE, 2).await?;
        backdate(log, ONE, 2, old).await?;
        let name = audit::TABLE.partition_name(old);

        // A lock the concurrent detach waits for, held past its wait.
        let holder = log.superuser().await?;
        holder
            .batch_execute(&format!(
                "BEGIN; LOCK TABLE \"{name}\" IN SHARE UPDATE EXCLUSIVE MODE"
            ))
            .await?;
        let report = retention_waiting(log, now, ConcurrentLock::new(1000)?).await?;
        assert_eq!(report.recorded, vec![(name.clone(), 1)], "{report:?}");
        assert_eq!(report.failed.len(), 1, "{report:?}");
        assert!(
            report.failed[0]
                .to_string()
                .contains("detaching an expired partition"),
            "{report:?}"
        );
        assert!(report.dropped.is_empty(), "{report:?}");
        assert!(exists(log, &name).await?);
        holder.batch_execute("ROLLBACK").await?;

        let report = retention(log, now).await?;
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(report.recorded, vec![(name.clone(), 0)], "{report:?}");
        assert_eq!(report.dropped, vec![name.clone()], "{report:?}");
        assert_eq!(drop_records(log, ONE).await?, 1);
        let one = log.verify(ONE, None).await?;
        assert_holds(&one, 1, 3);
        assert_eq!(one.first, Some(3));
        Ok(())
    })
    .await
}

/// The application role cannot write a drop record (`ZN-A562`): only the database owner, which
/// runs retention, may state that records left a chain. And a drop record binds the first kept
/// record only when that record is not older than the record's `before`: a record naming the right
/// `seq` and hash but a later `before` leaves the start a break.
#[tokio::test]
async fn only_the_owner_writes_a_drop_record_and_its_before_binds() -> Result {
    with_log("", async |log| {
        let body = Body::audit_drop("zn_audit_p202601", 1, &[7; 32], "2026-02-01T00:00:00Z")?;
        let tx = log.t.db().begin(ONE).await?;
        let mut wave = Wave::new();
        wave.push(Item::Fixed(audit::append(
            ONE,
            &body,
            BodyLimit::default(),
        )?));
        let e = tx
            .finish(wave, End::Commit)
            .await
            .err()
            .ok_or("the application role wrote a drop record")?;
        let refused = audit::body_error(&e.error).ok_or("not an audit refusal")?;
        assert_eq!(refused.code(), "ZN-A562");
        assert_eq!(drop_records(log, ONE).await?, 0);
        assert_eq!(
            log.verify(ONE, None).await?.head.seq,
            0,
            "nothing was written"
        );

        // The start of two chains removed by hand, each then given a drop record by the owner
        // naming the removed seq 2 and its hash: one with a `before` after the first kept record,
        // one with the start of this month.
        let su = log.superuser().await?;
        let this_month = {
            let m = Month::now();
            format!("{:04}-{:02}-01T00:00:00Z", m.year(), m.month())
        };
        for (tenant, before) in [(ONE, "2999-01-01T00:00:00Z"), (TWO, this_month.as_str())] {
            log.appends(tenant, 3).await?;
            let row = su
                .query_one(
                    "SELECT hash FROM zn_audit WHERE tenant_id = $1 AND seq = 2",
                    &[&tenant.0],
                )
                .await?;
            let hash: Vec<u8> = row.get(0);
            let hash: [u8; 32] = hash.try_into().map_err(|_| "a hash of 32 bytes")?;
            su.execute(
                "DELETE FROM zn_audit WHERE tenant_id = $1 AND seq <= 2",
                &[&tenant.0],
            )
            .await?;
            let drop = Body::audit_drop("zn_audit_p202601", 2, &hash, before)?;
            su.batch_execute(&format!(
                "SELECT set_config('zn.tenant_id', '{}', false)",
                tenant.0
            ))
            .await?;
            su.query_one("SELECT zn_audit_append($1)", &[&drop.bytes()])
                .await?;
        }
        assert_broken(&log.verify(ONE, None).await?, 1, Break::Start);
        let two = log.verify(TWO, None).await?;
        assert_holds(&two, 2, 4);
        assert_eq!(two.first, Some(3));
        Ok(())
    })
    .await
}

// ── A failed last-record read | #538 review ──

/// A last-record read that fails (another session holds another month of the log, which the read's
/// check for an earlier drop record must also read, past the run's lock wait) fails the drop after
/// the read was prepared: it answers an error, writes no drop record, and leaves the migrator's
/// connection idle, outside any transaction, so the tenant setting each read set locally to its
/// transaction is gone with it. Once the month is free, a rerun on the same connection writes every
/// tenant's record.
#[tokio::test]
async fn a_failed_last_record_read_writes_nothing_and_leaves_the_session_clean() -> Result {
    with_log("", async |log| {
        let now = Month::now();
        let old = now.minus(2);
        log.owner
            .script(&audit::TABLE.partition(old, &app_role()?)?.unit())
            .await?;
        log.owner
            .script("INSERT INTO zn_tenant (name) VALUES ('three')")
            .await?;
        let app = "zn_t_drop_read_fails";
        // The test database's connection string is key=value pairs.
        let url = format!("{} application_name={app}", log.t.owner_url());
        // The run's lock wait, 300 ms, set by `lock`.
        let m = Migrator::connect(&url, 300).await?;
        m.lock().await?;
        m.audit_heads(&[TenantId(3)]).await?;
        for tenant in [ONE, TWO, TenantId(3)] {
            log.appends(tenant, 1).await?;
            backdate(log, tenant, 1, old).await?;
        }
        let name = audit::TABLE.partition_name(old);
        let partition = zn_sql::Ident::new(&name)?;
        let current = audit::TABLE.partition_name(now);
        assert!(exists(log, &current).await?, "{current}");
        let holder = log.superuser().await?;
        holder
            .batch_execute(&format!(
                "BEGIN; LOCK TABLE {current} IN ACCESS EXCLUSIVE MODE"
            ))
            .await?;

        let (failed, sent) = measure(m.audit_drop_records(&partition, old.plus(1), 3)).await;
        assert!(failed.is_err(), "{failed:?}");
        // The ids with the prepare, every tenant's four statements (the reads were sent, so the
        // prepare was not what failed), then the `ROLLBACK` that ends whatever the failure left.
        Budget {
            statements: 1 + 3 * 4 + 1,
            round_trips: 3,
        }
        .check("a failed page of reads", sent)?;
        assert_eq!(sent.prepares, 1);
        holder.batch_execute("ROLLBACK").await?;
        for tenant in [ONE, TWO, TenantId(3)] {
            assert_eq!(drop_records(log, tenant).await?, 0, "{tenant:?}");
        }
        let su = log.superuser().await?;
        let session = su
            .query_one(
                "SELECT state, backend_xid IS NULL FROM pg_stat_activity \
                 WHERE application_name = $1",
                &[&app],
            )
            .await?;
        let (state, no_xid): (String, bool) = (session.get(0), session.get(1));
        assert_eq!(
            state, "idle",
            "the migrator is left outside any transaction"
        );
        assert!(no_xid, "and holds no transaction id");

        assert_eq!(m.audit_drop_records(&partition, old.plus(1), 3).await?, 3);
        for tenant in [ONE, TWO, TenantId(3)] {
            assert_eq!(drop_records(log, tenant).await?, 1, "{tenant:?}");
        }
        m.unlock().await?;
        Ok(())
    })
    .await
}

// ── The read model (docs/decisions.md 7.7 "Reading") ──

/// A record of `kind` by `actor` about `subject`, with `detail` `{"n": n}`, through `api`.
fn made(kind: Kind, actor: Option<i64>, subject: Option<&str>, n: i64) -> Result<Body> {
    let mut detail = serde_json::Map::new();
    detail.insert("n".to_owned(), serde_json::Value::from(n));
    Ok(Body::new(kind, actor, Via::named("api")?, subject, detail)?)
}

/// Tenant 1: twelve records, every third a `user.roles` by user 3 about `users:user/9`, the rest
/// `user.disable` by user 4 with no subject (`n` is the `seq`); tenant 2: two records.
async fn seeded(log: &Log) -> Result {
    for n in 1..=12 {
        let body = if n % 3 == 0 {
            made(Kind::UserRoles, Some(3), Some("users:user/9"), n)?
        } else {
            made(Kind::UserDisable, Some(4), None, n)?
        };
        log.append(ONE, &body).await?;
    }
    for n in 1..=2 {
        log.append(
            TWO,
            &made(Kind::UserRoles, Some(3), Some("users:user/9"), n)?,
        )
        .await?;
    }
    Ok(())
}

/// Every record `filter` matches, paged by `limit`: their `seq`s in the order read, and the pages.
async fn walk_pages(
    db: &zn_sql::Db,
    tenant: TenantId,
    filter: &audit::Filter,
    limit: u32,
) -> Result<(Vec<i64>, usize)> {
    let mut seqs = Vec::new();
    let mut after = None;
    let mut pages = 0;
    loop {
        let page = db.audit_page(tenant, filter, after, limit, None).await?;
        pages += 1;
        seqs.extend(page.records.iter().map(|r| r.seq));
        if !page.more {
            return Ok((seqs, pages));
        }
        after = Some(page.records.last().ok_or("more without a record")?.after);
        if pages > 100 {
            return Err("the pages did not end".into());
        }
    }
}

#[tokio::test]
async fn a_read_pages_newest_first_through_every_record_of_its_tenant_only() -> Result {
    with_log("", async |log| {
        seeded(log).await?;
        let db = log.t.db();
        let all = audit::Filter::default();
        let (seqs, pages) = walk_pages(db, ONE, &all, 5).await?;
        assert_eq!(seqs, (1..=12).rev().collect::<Vec<_>>());
        assert_eq!(pages, 3);
        // An exact page has nothing after it.
        let (seqs, pages) = walk_pages(db, ONE, &all, 12).await?;
        assert_eq!((seqs.len(), pages), (12, 1));
        let (seqs, _) = walk_pages(db, TWO, &all, 5).await?;
        assert_eq!(seqs, vec![2, 1]);
        // A record's columns and detail.
        let page = db.audit_page(ONE, &all, None, 1, None).await?;
        let r = page.records.first().ok_or("no record")?;
        assert_eq!(
            (
                r.seq,
                r.kind.as_str(),
                r.actor,
                r.via.as_str(),
                r.subject.as_deref()
            ),
            (12, "user.roles", Some(3), "api", Some("users:user/9"))
        );
        assert_eq!(r.detail, Some(serde_json::json!({"n": 12})));
        assert!(r.at.ends_with('Z'), "{}", r.at);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn each_filter_narrows_the_read_and_its_count() -> Result {
    with_log("", async |log| {
        seeded(log).await?;
        let db = log.t.db();
        let roles = audit::Filter {
            kind: Some(Kind::UserRoles),
            ..audit::Filter::default()
        };
        let (seqs, _) = walk_pages(db, ONE, &roles, 2).await?;
        assert_eq!(seqs, vec![12, 9, 6, 3]);
        let by4 = audit::Filter {
            actor: Some(4),
            ..audit::Filter::default()
        };
        assert_eq!(walk_pages(db, ONE, &by4, 100).await?.0.len(), 8);
        let about = audit::Filter {
            subject: Some("users:user/9".to_owned()),
            actor: Some(3),
            ..audit::Filter::default()
        };
        assert_eq!(walk_pages(db, ONE, &about, 3).await?.0, vec![12, 9, 6, 3]);
        let nobody = audit::Filter {
            actor: Some(99),
            ..audit::Filter::default()
        };
        let empty = db.audit_page(ONE, &nobody, None, 5, Some(10)).await?;
        assert!(empty.records.is_empty() && !empty.more);
        assert_eq!(empty.count.map(|c| (c.n, c.capped)), Some((0, false)));
        // The time range: from the sixth record's time on, before the tenth's.
        let page = db
            .audit_page(ONE, &audit::Filter::default(), None, 12, None)
            .await?;
        let at = |seq: i64| {
            page.records
                .iter()
                .find(|r| r.seq == seq)
                .map(|r| r.at.clone())
                .ok_or("no such record")
        };
        let range = audit::Filter {
            from: Some(at(6)?),
            to: Some(at(10)?),
            ..audit::Filter::default()
        };
        assert_eq!(walk_pages(db, ONE, &range, 2).await?.0, vec![9, 8, 7, 6]);
        // Counts: capped one past the cap, or exact.
        let counted = db.audit_page(ONE, &roles, None, 1, Some(3)).await?;
        assert_eq!(counted.count.map(|c| (c.n, c.capped)), Some((3, true)));
        let c = db.audit_count(ONE, &roles, Some(4)).await?;
        assert_eq!((c.n, c.capped), (4, false));
        let c = db.audit_count(ONE, &audit::Filter::default(), None).await?;
        assert_eq!((c.n, c.capped), (12, false));
        let c = db
            .audit_count(TWO, &audit::Filter::default(), Some(1))
            .await?;
        assert_eq!((c.n, c.capped), (1, true));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_page_and_a_count_are_one_statement_each() -> Result {
    with_log("", async |log| {
        seeded(log).await?;
        let db = log.t.db();
        let filter = audit::Filter {
            kind: Some(Kind::UserDisable),
            actor: Some(4),
            ..audit::Filter::default()
        };
        let first = db.audit_page(ONE, &filter, None, 3, Some(100)).await?;
        let after = first.records.last().map(|r| r.after);
        let (page, sent) = measure(db.audit_page(ONE, &filter, after, 3, Some(100))).await;
        assert_eq!(page?.records.len(), 3);
        Budget {
            statements: 1,
            round_trips: 1,
        }
        .check("an audit page after a cursor, with its count", sent)?;
        let (count, sent) = measure(db.audit_count(ONE, &filter, None)).await;
        assert_eq!(count?.n, 8);
        Budget {
            statements: 1,
            round_trips: 1,
        }
        .check("an exact audit count", sent)?;
        // A bound out of range sends nothing.
        let (refused, sent) = measure(db.audit_page(ONE, &filter, None, 0, None)).await;
        assert_eq!(refused.err().map(|e| e.code()), Some("ZN-S390"));
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a refused audit page", sent)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_page_ends_where_its_bytes_pass_the_answer_budget() -> Result {
    with_log("", async |log| {
        // Ten records of about 10 KB each against the smallest answer budget (64 KiB).
        for n in 1..=10 {
            let mut detail = serde_json::Map::new();
            detail.insert(
                "pad".to_owned(),
                serde_json::Value::from("p".repeat(10_000)),
            );
            detail.insert("n".to_owned(), serde_json::Value::from(n));
            let body = Body::new(Kind::UserCreate, Some(2), Via::named("api")?, None, detail)?;
            log.append(ONE, &body).await?;
        }
        let mut config = zn_sql::DbConfig::new(log.t.app_url().to_owned());
        config.readers = 1;
        config.writers = 1;
        config.answer_bytes = zn_sql::db::MIN_ANSWER_BYTES;
        let small = zn_sql::Db::connect(&config).await?;
        let page = small
            .audit_page(ONE, &audit::Filter::default(), None, 10, None)
            .await?;
        assert!(page.more, "ten records of 10 KB do not fit 64 KiB");
        assert!(
            (1..10).contains(&page.records.len()),
            "{} records",
            page.records.len()
        );
        let (seqs, pages) = walk_pages(&small, ONE, &audit::Filter::default(), 10).await?;
        assert_eq!(seqs, (1..=10).rev().collect::<Vec<_>>());
        assert!(pages > 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_damaged_body_reads_as_no_detail_and_the_page_still_answers() -> Result {
    with_log("", async |log| {
        seeded(log).await?;
        let su = log.superuser().await?;
        su.batch_execute(
            "UPDATE zn_audit SET body = convert_to('{\"broken', 'UTF8') WHERE tenant_id = 1 \
             AND seq = 12; UPDATE zn_audit SET body = decode('7b00', 'hex') WHERE tenant_id = 1 \
             AND seq = 11; UPDATE zn_audit SET body = decode('7be9', 'hex') WHERE tenant_id = 1 \
             AND seq = 10",
        )
        .await?;
        let page = log
            .t
            .db()
            .audit_page(ONE, &audit::Filter::default(), None, 4, None)
            .await?;
        let details: Vec<_> = page.records.iter().map(|r| r.detail.clone()).collect();
        assert_eq!(
            details,
            vec![None, None, None, Some(serde_json::json!({"n": 9}))]
        );
        Ok(())
    })
    .await
}

/// Polls `f` once: a read has then taken its lease and sent its statement, and waits for the answer
/// (the driver's connection task has not run yet).
async fn poll_once<F: std::future::Future + Unpin>(f: &mut F) -> std::task::Poll<F::Output> {
    std::future::poll_fn(|cx| std::task::Poll::Ready(std::pin::Pin::new(&mut *f).poll(cx))).await
}

#[tokio::test]
async fn a_page_and_a_count_run_on_the_scanners_and_a_page_holds_answer_memory() -> Result {
    with_log("", async |log| {
        seeded(log).await?;
        let db = log.t.db();
        let all = audit::Filter::default();
        let nobody = audit::Filter {
            actor: Some(99),
            ..audit::Filter::default()
        };
        // In flight, a page and an exact count each hold a scanner under the tenant's share and
        // nothing on the point readers, which other tenants' form reads share.
        let mut page = Box::pin(db.audit_page(ONE, &all, None, 5, Some(100)));
        assert_eq!(until_leased(&mut page, db).await, (1, 0));
        let page = page.await?;
        let mut count = Box::pin(db.audit_count(ONE, &nobody, None));
        assert_eq!(until_leased(&mut count, db).await, (1, 0));
        assert_eq!(count.await?.n, 0);
        // Dropped in flight (a request past its deadline), the read gives its scanner back.
        let mut dropped = Box::pin(db.audit_count(ONE, &all, None));
        assert_eq!(until_leased(&mut dropped, db).await, (1, 0));
        drop(dropped);
        assert_eq!(db.lanes().range.in_use, 0);
        // The page holds answer memory until it is dropped, and counted its JSON.
        assert_eq!(page.records.len(), 5);
        assert!(page.memory.bytes() > 0);
        assert!(db.answers().in_use > 0);
        assert!(page.bytes > 128 + 5 * 64, "{}", page.bytes);
        drop(page);
        assert_eq!(db.answers().in_use, 0);
        Ok(())
    })
    .await
}

/// Polls `f`, pending each time, until a scanner is leased to it or 500 polls a millisecond apart
/// have passed, and gives the range and point lanes in use then: a cold scanner may still be
/// connecting after the first poll.
async fn until_leased<F: std::future::Future + Unpin>(
    f: &mut F,
    db: &zn_sql::Db,
) -> (usize, usize) {
    for _ in 0..500 {
        assert!(poll_once(f).await.is_pending());
        if db.lanes().range.in_use == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    let lanes = db.lanes();
    (lanes.range.in_use, lanes.point.in_use)
}

// ── The plans of the audit read | #594 ──

/// A page with its capped count counts once, never once per row of the page: the count's
/// aggregate runs one loop (measured on a million records: a count run per row took 379 ms, the
/// count run once 6.4 ms).
#[tokio::test]
async fn a_page_with_its_count_counts_once_not_once_per_row() -> Result {
    with_log("", async |log| {
        seeded(log).await?;
        let st =
            audit::page_statement(ONE, &audit::Filter::default(), None, 11, 1 << 20, Some(100));
        let plan = common::executed_plan(log.t.app_url(), None, &st).await?;
        let shown = plan.join("\n");
        let loops: Vec<u64> = plan
            .iter()
            .filter(|l| {
                l.trim_start()
                    .trim_start_matches("->")
                    .trim_start()
                    .starts_with("Aggregate")
            })
            .filter_map(|l| l.split("loops=").nth(1))
            .filter_map(|l| l.trim_end_matches(')').parse().ok())
            .collect();
        assert!(!loops.is_empty(), "no count in the plan:\n{shown}");
        assert!(loops.iter().all(|n| *n == 1), "{loops:?}\n{shown}");
        // The answer is the same: twelve records, the count beside each row.
        let page = log
            .t
            .db()
            .audit_page(ONE, &audit::Filter::default(), None, 10, Some(100))
            .await?;
        assert_eq!(page.count.map(|c| (c.n, c.capped)), Some((12, false)));
        Ok(())
    })
    .await
}

// ── Records counted once committed | #618 ──

/// `Db::audit_writes` (`zn_audit_writes_total{kind}`) counts a record once its transaction
/// committed: in one wave with its `COMMIT`, or sent with `Tx::send` and committed by
/// `Tx::commit` or `Tx::finish`. A record rolled back (`Tx::rollback`, `End::Rollback`, a dropped
/// transaction), in a failed wave, or in a transaction a later wave failed never counts.
#[tokio::test]
async fn a_record_counts_once_its_transaction_commits() -> Result {
    with_log("", async |log| {
        let db = log.t.db();
        let body = record("ops")?;
        let one = |tenant: TenantId| -> Result<Wave<'static>> {
            let mut wave = Wave::new();
            wave.push(Item::Fixed(audit::append(
                tenant,
                &body,
                BodyLimit::default(),
            )?));
            Ok(wave)
        };
        let count = || db.audit_writes().get(Kind::SessionRevoke);
        let opening = zn_sql::Opening::default;
        assert_eq!(count(), 0);

        db.write(ONE, opening(), one(ONE)?, End::Commit).await?;
        assert_eq!(count(), 1, "one wave with its COMMIT");
        let (tx, _) = db.open(ONE, opening(), one(ONE)?).await?;
        tx.send(one(ONE)?).await?;
        assert_eq!(count(), 1, "nothing before the COMMIT");
        tx.commit().await?;
        assert_eq!(count(), 3, "sent, then Tx::commit");
        let (tx, _) = db.open(ONE, opening(), one(ONE)?).await?;
        tx.finish(one(ONE)?, End::Commit).await?;
        assert_eq!(count(), 5, "sent, then Tx::finish with one more");

        let (tx, _) = db.open(ONE, opening(), one(ONE)?).await?;
        tx.rollback().await?;
        db.write(ONE, opening(), one(ONE)?, End::Rollback).await?;
        let (tx, _) = db.open(ONE, opening(), one(ONE)?).await?;
        tx.finish(Wave::new(), End::Rollback).await?;
        let (tx, _) = db.open(ONE, opening(), one(ONE)?).await?;
        drop(tx);
        assert_eq!(count(), 5, "rolled back or dropped");

        // A later wave fails (a table that does not exist): the transaction is aborted and its
        // kept record never counts, whichever way it ends.
        let missing = || -> Result<Wave<'static>> {
            let t = id("zn_no_such_table");
            let mut wave = Wave::new();
            wave.push(Item::Select(zn_sql::query::Select {
                tenant: ONE,
                from: zn_sql::query::TableRef {
                    table: t.clone(),
                    alias: t.clone(),
                },
                columns: vec![zn_sql::query::Col {
                    alias: t,
                    column: id("seq"),
                }],
                filter: zn_sql::query::Cond::True,
                order: Vec::new(),
                limit: Some(1),
                offset: None,
            }));
            Ok(wave)
        };
        let (tx, _) = db.open(ONE, opening(), one(ONE)?).await?;
        assert!(tx.send(missing()?).await.is_err());
        assert!(tx.commit().await.is_err());
        let (tx, _) = db.open(ONE, opening(), one(ONE)?).await?;
        assert!(tx.finish(missing()?, End::Commit).await.is_err());
        // A failed wave of its own: tenant 2 without its head refuses the append.
        log.superuser()
            .await?
            .execute("DELETE FROM zn_audit_head WHERE tenant_id = 2", &[])
            .await?;
        assert!(
            db.write(TWO, opening(), one(TWO)?, End::Commit)
                .await
                .is_err()
        );
        assert_eq!(count(), 5, "failed");
        assert_eq!(
            db.audit_writes().iter().map(|(_, n)| n).sum::<u64>(),
            5,
            "no other kind"
        );
        let n: i64 = log
            .superuser()
            .await?
            .query_one("SELECT count(*) FROM zn_audit", &[])
            .await?
            .get(0);
        assert_eq!(n, 5, "the counts are the committed rows");
        Ok(())
    })
    .await
}

/// One action's wave on `db`, the record pushed last, committed. Answers its
/// `seq`.
async fn append_on(db: &zn_sql::Db, tenant: TenantId, body: &Body) -> Result<i64> {
    let tx = db.begin(tenant).await?;
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(audit::append(
        tenant,
        body,
        BodyLimit::default(),
    )?));
    let answers = tx.finish(wave, End::Commit).await?;
    Ok(audit::appended(answers.get(at))?)
}

/// The chains of `tenant` verified on `db` in pages of `page`, through `anchor` when given.
async fn verify_on(
    db: &zn_sql::Db,
    tenant: TenantId,
    page: VerifyPage,
    anchor: Option<&Anchor>,
) -> Result<Verified> {
    Ok(audit::verify(
        db,
        tenant,
        page,
        VerifyStatement::default(),
        audit::KEEP.from_vars(|_| None)?,
        anchor,
    )
    .await?)
}

// ── the aggregate share | docs/decisions.md 8 "Aggregate share" (#606) ──

#[tokio::test]
async fn an_exact_audit_count_takes_an_aggregate_slot_and_a_capped_one_does_not() -> Result {
    with_log("", async |log| {
        seeded(log).await?;
        let db = log.t.db();
        let scope = || zn_obs::Begin::new(zn_obs::Channel::Local);
        let all = audit::Filter::default();
        let (exact, done) = zn_obs::scope(scope(), db.audit_count(ONE, &all, None)).await;
        assert_eq!(exact?.n, 12);
        assert_eq!(
            done.aggregates.admitted, 1,
            "an exact count reads every record"
        );
        let (capped, done) = zn_obs::scope(scope(), db.audit_count(ONE, &all, Some(4))).await;
        assert!(capped?.capped);
        let (page, paged) =
            zn_obs::scope(scope(), db.audit_page(ONE, &all, None, 3, Some(4))).await;
        assert_eq!(page?.records.len(), 3);
        assert!(
            !done.aggregates.any() && !paged.aggregates.any(),
            "a capped count and a page with its capped count"
        );
        Ok(())
    })
    .await
}
