//! Waves against Postgres 18, as `zn_app` with FORCE row-level security (docs/decisions.md 8
//! "Waves"): one round trip per write, the commit rule, verdicts in SQL, locks in id order, the
//! `zn_guard` function's grants, two tenants with identical ids, and a dropped write.
mod common;

use std::error::Error;
use std::time::{Duration, Instant};

use common::{col, id, items, table, text};
use tokio_postgres::Client;
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::{
    Check, CmpOp, Cond, Delete, DeleteLinks, Expr, Guard, Insert, Lock, Probe, Read, Recompute,
    TenantId, Update, Value, Verdict,
};
use zn_sql::{
    Answer, Answers, Db, DbConfig, DbError, End, Item, Opening, Outcome, Wave, WaveError,
};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Beside the common tables: a link table, a table of a type the decoder does not know, and one
/// record with the same id (900) in both tenants, with two links each.
const EXTRA: &str = r"
CREATE TABLE demo_tag_link (
  tenant_id bigint NOT NULL,
  source bigint NOT NULL,
  target bigint NOT NULL,
  PRIMARY KEY (tenant_id, source, target)
);
ALTER TABLE demo_tag_link ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_tag_link FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_tag_link USING ({policy}) WITH CHECK ({policy});
CREATE TABLE demo_odd (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  spot point,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE demo_odd ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_odd FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_odd USING ({policy}) WITH CHECK ({policy});
INSERT INTO demo_odd (tenant_id, spot) VALUES (1, point(1, 2));
INSERT INTO demo_item (tenant_id, id, email, name, small) OVERRIDING SYSTEM VALUE
  VALUES (1, 900, 'same@1', 'one', 1), (2, 900, 'same@2', 'two', 1);
INSERT INTO demo_tag_link VALUES (1, 900, 1), (1, 900, 2), (2, 900, 1), (2, 900, 2);
CREATE FUNCTION demo_slow() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.name = 'slow' THEN PERFORM pg_sleep(3); END IF;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER demo_slow AFTER UPDATE ON demo_item DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION demo_slow();
";

fn app_role() -> Result<AppRole> {
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Ok(AppRole::new(id(&app))?)
}

/// A database with the demo tables and `sql-0002-guard` applied by the migrator, as the server's
/// start applies it.
async fn migrated() -> Result<TestDb> {
    let setup = format!(
        "{}{}",
        common::setup(),
        EXTRA.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)
    );
    let t = TestDb::new("sql", &setup).await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for entry in zn_sql::wave::framework_migrations(&app_role()?)? {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    Ok(t)
}

async fn owner(t: &TestDb) -> Result<Client> {
    let (client, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(client)
}

async fn pool(t: &TestDb, application: &str, f: impl FnOnce(&mut DbConfig)) -> Result<Db> {
    let mut c = DbConfig::requests(format!("{} application_name={application}", t.app_url()));
    c.readers = 1;
    c.scanners = 0;
    c.writers = 2;
    c.waits.per_tenant = 1;
    f(&mut c);
    Ok(Db::connect(&c).await?)
}

fn item_insert(tenant: i64, emails: &[&str], returning: bool) -> Item {
    Item::Insert(Insert {
        tenant: TenantId(tenant),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("email"), id("name")],
        computed: Vec::new(),
        rows: emails.iter().map(|e| vec![text(e), text("new")]).collect(),
        returning: if returning {
            vec![id("id"), id("email")]
        } else {
            vec![]
        },
        money: Vec::new(),
    })
}

fn by_id(ids: &[i64]) -> Cond {
    Cond::In {
        col: col("l", "id"),
        values: ids.iter().map(|i| Value::Int(*i)).collect(),
        negated: false,
    }
}

fn select(tenant: i64, columns: &[&str], filter: Cond) -> Item {
    Item::Select(items(tenant, columns, filter))
}

fn rename(tenant: i64, rows: &[i64], name: &str) -> Item {
    Item::Update(Update {
        tenant: TenantId(tenant),
        from: table("demo_item", "l"),
        columns: vec![id("name")],
        computed: Vec::new(),
        rows: rows.iter().map(|i| (*i, vec![text(name)])).collect(),
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
}

fn lock(tenant: i64, ids: &[i64], cap: u32) -> Item {
    Item::Lock(Lock {
        tenant: TenantId(tenant),
        from: table("demo_item", "l"),
        rows: by_id(ids),
        cap,
    })
}

fn guard(tenant: i64, verdict: Verdict, op: u32, rows: Probe) -> Item {
    Item::Guard(Guard {
        tenant: TenantId(tenant),
        checks: vec![Check { verdict, op, rows }],
    })
}

fn failing(ids: Vec<i64>, fail: Cond) -> Probe {
    Probe::Rows {
        from: table("demo_item", "l"),
        ids,
        fail,
    }
}

fn wave(items: Vec<Item>) -> Wave<'static> {
    let mut w = Wave::new();
    for i in items {
        w.push(i);
    }
    w
}

async fn write(db: &Db, tenant: i64, items: Vec<Item>) -> std::result::Result<Answers, WaveError> {
    db.write(
        TenantId(tenant),
        Opening::default(),
        wave(items),
        End::Commit,
    )
    .await
}

fn ids(answer: Option<&Answer>) -> Vec<i64> {
    match answer {
        Some(Answer::Ids(ids)) => ids.clone(),
        Some(Answer::Rows(rows)) => rows
            .iter()
            .filter_map(|r| match r.first() {
                Some(Some(Value::Int(i))) => Some(*i),
                _ => None,
            })
            .collect(),
        other => panic!("not ids: {other:?}"),
    }
}

async fn emails(db: &Db, tenant: i64) -> Result<Vec<Option<Value>>> {
    Ok(common::firsts(
        db.select(&items(tenant, &["email"], Cond::True)).await?,
    ))
}

#[tokio::test]
async fn a_twelve_statement_wave_is_one_round_trip_and_commits() -> Result {
    let t = migrated().await?;
    let mut list = vec![item_insert(1, &["w0@a", "w1@a"], true)];
    for n in 2..13 {
        list.push(item_insert(1, &[&format!("w{n}@a")], false));
    }
    let (answers, sent) = measure(write(t.db(), 1, list)).await;
    let answers = answers?;
    Budget {
        statements: 15,
        round_trips: 1,
    }
    .check("a write of 12 statements", sent)?;
    assert_eq!(answers.len(), 12);
    let Some(Answer::Rows(rows)) = answers.get(0) else {
        panic!("{answers:?}");
    };
    assert_eq!(
        rows.iter().map(|r| r[1].clone()).collect::<Vec<_>>(),
        [text("w0@a"), text("w1@a")]
    );
    assert_eq!(answers.get(11), Some(&Answer::Count(1)));
    assert_eq!(emails(t.db(), 1).await?.len(), 3 + 1 + 13);
    let stats = t.db().waves();
    assert_eq!((stats.waves, stats.statements, stats.committed), (1, 14, 1));
    Ok(())
}

#[tokio::test]
async fn open_send_and_finish_are_a_round_trip_each() -> Result {
    let t = migrated().await?;
    let (done, sent) = measure(async {
        let (tx, first) = t
            .db()
            .open(
                TenantId(1),
                Opening::default(),
                wave(vec![lock(1, &[900], 5)]),
            )
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(ids(first.get(0)), [900]);
        let second = tx
            .send(wave(vec![rename(1, &[900], "sent")]))
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(second.get(0), Some(&Answer::Count(1)));
        let last = tx
            .finish(wave(vec![select(1, &["name"], by_id(&[900]))]), End::Commit)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(last.get(0), Some(&Answer::Rows(vec![vec![text("sent")]])));
        Ok::<(), String>(())
    })
    .await;
    done?;
    Budget {
        statements: 2 + 1 + 1 + 2,
        round_trips: 3,
    }
    .check("open, send, finish", sent)?;
    // An empty finish only ends the transaction.
    let (tx, _) = t
        .db()
        .open(
            TenantId(1),
            Opening::default(),
            wave(vec![rename(1, &[900], "kept")]),
        )
        .await?;
    assert_eq!(
        tx.finish(Wave::new(), End::Commit).await?,
        Answers::default()
    );
    let rows = t.db().select(&items(1, &["name"], by_id(&[900]))).await?;
    assert_eq!(rows, [vec![text("kept")]]);
    Ok(())
}

#[tokio::test]
async fn a_failing_statement_in_the_middle_rolls_everything_back() -> Result {
    let t = migrated().await?;
    let before = emails(t.db(), 1).await?;
    let e = write(
        t.db(),
        1,
        vec![
            item_insert(1, &["first@a"], false),
            // ada@a exists: a unique violation in the middle.
            item_insert(1, &["ada@a"], false),
            item_insert(1, &["last@a"], false),
        ],
    )
    .await
    .err()
    .ok_or("committed")?;
    assert_eq!(e.at, Some(1), "{e}");
    assert_eq!(e.outcome, Outcome::RolledBack);
    assert_eq!(e.error.sqlstate(), Some("23505"));
    assert_eq!(emails(t.db(), 1).await?, before);
    // The connection is clean and went back to the lane: the next write runs on it.
    let open = t.db().lanes().write.open;
    write(t.db(), 1, vec![item_insert(1, &["after@a"], false)]).await?;
    assert_eq!(t.db().lanes().write.open, open);
    assert_eq!(t.db().lanes().write.reopens, 0);
    let stats = t.db().waves();
    assert_eq!((stats.failed, stats.committed, stats.verdicts), (1, 1, 0));
    // A dry run answers the would-be state and keeps nothing.
    let answers = t
        .db()
        .write(
            TenantId(1),
            Opening::default(),
            wave(vec![
                rename(1, &[900], "dry"),
                select(1, &["name"], by_id(&[900])),
            ]),
            End::Rollback,
        )
        .await?;
    assert_eq!(answers.get(1), Some(&Answer::Rows(vec![vec![text("dry")]])));
    let rows = t.db().select(&items(1, &["name"], by_id(&[900]))).await?;
    assert_eq!(rows, [vec![text("one")]]);
    Ok(())
}

#[tokio::test]
async fn each_verdict_raises_its_sqlstate_and_decodes_with_op_and_ids() -> Result {
    let t = migrated().await?;
    // Twelve rows that fail: at most ten ids come back, the smallest, in order.
    let mut twelve = Vec::new();
    for n in 0..12 {
        twelve.push(format!("v{n}@a"));
    }
    let made = write(
        t.db(),
        1,
        vec![item_insert(
            1,
            &twelve.iter().map(String::as_str).collect::<Vec<_>>(),
            true,
        )],
    )
    .await?;
    let made = ids(made.get(0));
    for (n, verdict) in [
        Verdict::Missing,
        Verdict::Version,
        Verdict::OutOfScope,
        Verdict::Reference,
        Verdict::Check(4),
    ]
    .into_iter()
    .enumerate()
    {
        let op = u32::try_from(n)? + 7;
        let e = write(
            t.db(),
            1,
            vec![
                rename(1, &made, "never"),
                guard(1, verdict, op, failing(made.clone(), Cond::True)),
            ],
        )
        .await
        .err()
        .ok_or("committed")?;
        assert_eq!((e.at, e.outcome), (Some(1), Outcome::RolledBack));
        assert_eq!(e.code(), "ZN-S330");
        assert_eq!(e.error.sqlstate(), Some(verdict.sqlstate()));
        assert_eq!(
            e.error,
            DbError::Verdict {
                verdict,
                op,
                ids: made[..10].to_vec(),
            }
        );
    }
    let names = t.db().select(&items(1, &["name"], by_id(&made))).await?;
    assert!(names.iter().all(|r| r == &vec![text("new")]), "{names:?}");
    assert_eq!(t.db().waves().verdicts, 5);
    Ok(())
}

#[tokio::test]
async fn an_absent_reference_names_the_missing_ids_and_passing_checks_answer_done() -> Result {
    let t = migrated().await?;
    // An absent reference: the id of another tenant's record is missing for this one.
    let e = write(
        t.db(),
        1,
        vec![guard(
            1,
            Verdict::Reference,
            2,
            Probe::Absent {
                from: table("demo_item", "l"),
                ids: vec![1, 900, 4, 5],
                ok: Cond::True,
            },
        )],
    )
    .await
    .err()
    .ok_or("committed")?;
    // Ids 4 and 5 are tenant 2's (the common setup's last rows).
    assert_eq!(
        e.error,
        DbError::Verdict {
            verdict: Verdict::Reference,
            op: 2,
            ids: vec![4, 5],
        }
    );
    // Passing checks answer done.
    let mine = vec![1, 2, 3, 900];
    let answers = write(
        t.db(),
        1,
        vec![
            guard(
                1,
                Verdict::OutOfScope,
                0,
                failing(mine.clone(), Cond::False),
            ),
            guard(
                1,
                Verdict::Missing,
                0,
                Probe::Absent {
                    from: table("demo_item", "l"),
                    ids: mine,
                    ok: Cond::True,
                },
            ),
        ],
    )
    .await?;
    assert_eq!(answers.into_vec(), [Answer::Done, Answer::Done]);
    assert_eq!(t.db().waves().verdicts, 1);
    Ok(())
}

#[tokio::test]
async fn zn_guard_refuses_a_verdict_not_ours_and_public_cannot_run_it() -> Result {
    let t = migrated().await?;
    let watch = owner(&t).await?;
    let public: bool = watch
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_proc AS p, aclexplode(p.proacl) AS a \
             WHERE p.proname = 'zn_guard' AND a.grantee = 0) OR (SELECT proacl IS NULL FROM pg_proc \
             WHERE proname = 'zn_guard')",
            &[],
        )
        .await?
        .try_get(0)?;
    assert!(!public, "PUBLIC holds EXECUTE on zn_guard");
    let (app, invoker): (bool, bool) = {
        let r = watch
            .query_one(
                "SELECT has_function_privilege($1, 'zn_guard(int8[], text, int4, int4)', 'EXECUTE'), \
                 NOT prosecdef FROM pg_proc WHERE proname = 'zn_guard'",
                &[&app_role()?.ident().as_str()],
            )
            .await?;
        (r.try_get(0)?, r.try_get(1)?)
    };
    assert!(app && invoker);
    // A serialization failure cannot be faked through it, even with nothing to report.
    let (c, conn) = tokio_postgres::connect(t.app_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    for verdict in ["40001", "57P01", "ZNV08", "ZNV0"] {
        let e = c
            .query_one("SELECT zn_guard('{}'::int8[], $1, 0, 0)", &[&verdict])
            .await
            .err()
            .ok_or("accepted")?;
        let state = e.code().map(|s| s.code().to_owned());
        assert_eq!(state.as_deref(), Some("P0001"), "{verdict}: {e:?}");
    }
    let ok: i32 = c
        .query_one("SELECT zn_guard('{}'::int8[], 'ZNV01', 0, 0)", &[])
        .await?
        .try_get(0)?;
    assert_eq!(ok, 0);
    Ok(())
}

#[tokio::test]
async fn a_lock_at_its_cap_passes_and_one_row_more_rolls_the_wave_back() -> Result {
    let t = migrated().await?;
    // Tenant 1 holds ids 1, 2, 3 and 900.
    let all = [1, 2, 3, 900];
    let answers = write(t.db(), 1, vec![lock(1, &all, 4)]).await?;
    assert_eq!(ids(answers.get(0)), all);
    let e = write(
        t.db(),
        1,
        vec![item_insert(1, &["capped@a"], false), lock(1, &all, 3)],
    )
    .await
    .err()
    .ok_or("committed")?;
    assert_eq!((e.at, e.code()), (Some(1), "ZN-S334"));
    assert_eq!(e.error, DbError::LockCap { cap: 3 });
    assert!(!emails(t.db(), 1).await?.contains(&text("capped@a")));
    // The pool's setting at its limit and one above: refused before sending.
    let db = pool(&t, "lockcap", |c| c.lock_cap = 4).await?;
    write(&db, 1, vec![lock(1, &all, 4)]).await?;
    let e = write(&db, 1, vec![lock(1, &all, 5)])
        .await
        .err()
        .ok_or("sent")?;
    assert_eq!(e.error, DbError::LockCapSetting { asked: 5, max: 4 });
    assert_eq!(db.waves().waves, 1, "the refused wave sent nothing");
    Ok(())
}

#[tokio::test]
async fn the_version_race_gives_znv02() -> Result {
    let t = migrated().await?;
    let watch = owner(&t).await?;
    let db = pool(&t, "race", |c| c.waits.per_tenant = 1).await?;
    let other = pool(&t, "racer", |_| {}).await?;
    // The other writer moves the version (`small`) of record 900 and holds its row lock.
    let tx = other.begin(TenantId(1)).await?;
    tx.update(&zn_sql::query::Update {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        columns: vec![id("small")],
        computed: Vec::new(),
        rows: vec![(900, vec![Some(Value::Int(2))])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    // This write read version 1: it locks, checks the version and updates.
    let racing = tokio::spawn({
        let db = db.clone();
        async move {
            write(
                &db,
                1,
                vec![
                    lock(1, &[900], 1),
                    guard(
                        1,
                        Verdict::Version,
                        0,
                        failing(
                            vec![900],
                            Cond::Cmp {
                                col: col("l", "small"),
                                op: CmpOp::Ne,
                                value: Value::Int(1),
                            },
                        ),
                    ),
                    rename(1, &[900], "lost update"),
                ],
            )
            .await
        }
    });
    // It waits for the row lock: its snapshot was taken before the other commits.
    let started = Instant::now();
    loop {
        let waiting: i64 = watch
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'race' \
                 AND wait_event_type = 'Lock'",
                &[],
            )
            .await?
            .try_get(0)?;
        if waiting == 1 {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "never waited");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tx.commit().await?;
    let e = racing.await?.err().ok_or("committed")?;
    assert_eq!(e.error.sqlstate(), Some("ZNV02"), "{e}");
    assert_eq!(e.at, Some(1));
    let rows = t
        .db()
        .select(&items(1, &["name", "small"], by_id(&[900])))
        .await?;
    assert_eq!(rows, [vec![text("one"), Some(Value::Int(2))]]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crossing_writers_lock_in_id_order_and_never_deadlock() -> Result {
    let t = migrated().await?;
    let db = pool(&t, "crossing", |c| {
        c.writers = 3;
        c.waits.per_tenant = 2;
    })
    .await?;
    for round in 0..200 {
        // One names the rows low to high, the other high to low; both update both.
        let a = write(
            &db,
            1,
            vec![
                lock(1, &[1, 2], 2),
                rename(1, &[1, 2], &format!("a{round}")),
            ],
        );
        let b = write(
            &db,
            1,
            vec![
                lock(1, &[2, 1], 2),
                rename(1, &[2, 1], &format!("b{round}")),
            ],
        );
        let (a, b) = tokio::join!(a, b);
        for r in [a, b] {
            let answers = r.map_err(|e| format!("round {round}: {e}"))?;
            assert_eq!(ids(answers.get(0)), [1, 2]);
        }
    }
    assert_eq!(db.waves().failed, 0);
    Ok(())
}

#[tokio::test]
async fn two_tenants_with_identical_ids_touch_only_their_own_rows() -> Result {
    let t = migrated().await?;
    let link = Item::DeleteLinks(DeleteLinks {
        tenant: TenantId(1),
        table: id("demo_tag_link"),
        source: id("source"),
        target: id("target"),
        source_id: 900,
        target_ids: vec![1],
    });
    let read = Item::Read(Read {
        root: items(1, &["id", "name"], by_id(&[900])),
        refs: vec![],
        files: Vec::new(),
        nested: vec![],
        count: Some(10),
        names: zn_sql::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
    });
    let recompute = Item::Recompute(Recompute {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        set: vec![(id("big"), Expr::Lit("5".into()))],
        rows: by_id(&[900]),
    });
    let answers = write(
        t.db(),
        1,
        vec![
            lock(1, &[900], 1),
            guard(1, Verdict::Missing, 0, failing(vec![900], Cond::False)),
            rename(1, &[900], "mine"),
            recompute,
            link,
            read,
            select(1, &["name"], by_id(&[900])),
            Item::Delete(Delete {
                tenant: TenantId(1),
                from: table("demo_item", "l"),
                ids: vec![900],
                filter: Cond::True,
            }),
        ],
    )
    .await?;
    assert_eq!(ids(answers.get(0)), [900]);
    assert_eq!(answers.get(1), Some(&Answer::Done));
    assert_eq!(answers.get(2), Some(&Answer::Count(1)));
    assert_eq!(answers.get(3), Some(&Answer::Ids(vec![900])));
    assert_eq!(answers.get(4), Some(&Answer::Count(1)));
    let Some(Answer::Read(read)) = answers.get(5) else {
        panic!("{answers:?}");
    };
    assert_eq!(read.rows.len(), 1);
    assert_eq!(read.rows[0].columns, [Some(Value::Int(900)), text("mine")]);
    assert_eq!(
        answers.get(6),
        Some(&Answer::Rows(vec![vec![text("mine")]]))
    );
    assert_eq!(answers.get(7), Some(&Answer::Count(1)));
    // Tenant 2's record 900 and its links are untouched.
    let rows = t
        .db()
        .select(&items(2, &["name", "big"], by_id(&[900])))
        .await?;
    assert_eq!(rows, [vec![text("two"), None]]);
    let watch = owner(&t).await?;
    let links: i64 = watch
        .query_one(
            "SELECT count(*) FROM demo_tag_link WHERE tenant_id = 2 AND source = 900",
            &[],
        )
        .await?
        .try_get(0)?;
    assert_eq!(links, 2);
    // A statement for the other tenant is refused before anything is sent.
    let e = write(t.db(), 1, vec![select(2, &["name"], Cond::True)])
        .await
        .err()
        .ok_or("sent")?;
    assert_eq!((e.code(), e.at), ("ZN-S323", Some(0)));
    Ok(())
}

#[tokio::test]
async fn an_answer_that_cannot_be_decoded_after_commit_says_committed() -> Result {
    let t = migrated().await?;
    let odd = Item::Select(zn_sql::query::Select {
        tenant: TenantId(1),
        from: table("demo_odd", "o"),
        columns: vec![col("o", "spot")],
        filter: Cond::True,
        order: vec![],
        limit: None,
        offset: None,
    });
    let e = write(t.db(), 1, vec![item_insert(1, &["saved@a"], false), odd])
        .await
        .err()
        .ok_or("decoded")?;
    assert_eq!(
        (e.at, e.code(), e.outcome),
        (Some(1), "ZN-S322", Outcome::Committed)
    );
    assert!(emails(t.db(), 1).await?.contains(&text("saved@a")));
    Ok(())
}

#[tokio::test]
async fn a_lost_commit_is_unknown_and_a_dead_idle_writer_is_replaced() -> Result {
    let t = migrated().await?;
    let db = pool(&t, "lostwave", |c| c.writers = 1).await?;
    let watch = owner(&t).await?;
    let kill =
        "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity WHERE application_name = $1";
    // The session ends while the transaction sits open, and the pool has seen the connection
    // close: nothing is sent, nothing ran, with or without statements before the end.
    for rest in [vec![], vec![rename(1, &[900], "z")]] {
        let (tx, _) = db
            .open(
                TenantId(1),
                Opening::default(),
                wave(vec![rename(1, &[900], "y")]),
            )
            .await?;
        watch.execute(kill, &[&"lostwave"]).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let e = tx
            .finish(wave(rest), End::Commit)
            .await
            .err()
            .ok_or("committed")?;
        assert_eq!(
            (e.code(), e.outcome, e.at),
            ("ZN-S320", Outcome::RolledBack, None)
        );
    }
    // The session ends while the COMMIT runs (a deferred trigger sleeps in it): unknown.
    let slow = tokio::spawn({
        let db = db.clone();
        async move { write(&db, 1, vec![rename(1, &[900], "slow")]).await }
    });
    let started = Instant::now();
    loop {
        let sleeping: i64 = watch
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'lostwave' \
                 AND wait_event = 'PgSleep'",
                &[],
            )
            .await?
            .try_get(0)?;
        if sleeping == 1 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "never reached the commit"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    watch.execute(kill, &[&"lostwave"]).await?;
    let e = slow.await?.err().ok_or("committed")?;
    assert_eq!(
        (e.code(), e.outcome, e.at),
        ("ZN-S329", Outcome::Unknown, None)
    );
    assert_eq!(db.waves().unknown, 1);
    // An idle writer killed unseen: BEGIN meets the dead session, the wave runs on a new one.
    write(&db, 1, vec![rename(1, &[900], "idle")]).await?;
    terminate_unseen(t.owner_url().to_owned(), "lostwave")?;
    write(&db, 1, vec![rename(1, &[900], "again")]).await?;
    let rows = t.db().select(&items(1, &["name"], by_id(&[900]))).await?;
    assert_eq!(rows, [vec![text("again")]]);
    Ok(())
}

/// Ends every session of `application` from another thread while this runtime does not run, so
/// the pool does not see it before the next statement.
fn terminate_unseen(owner_url: String, application: &'static str) -> Result {
    let killed = std::thread::spawn(move || {
        zn_sql::block_on(async move {
            let (c, conn) = tokio_postgres::connect(&owner_url, tokio_postgres::NoTls).await?;
            tokio::spawn(conn);
            c.execute(
                "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity \
                 WHERE application_name = $1",
                &[&application],
            )
            .await
        })
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    })
    .join()
    .map_err(|_| "the terminating thread panicked")?;
    Ok(killed.map(drop)?)
}

#[tokio::test]
async fn a_dropped_write_leaves_no_backend_behind() -> Result {
    let t = migrated().await?;
    let db = pool(&t, "dropwave", |_| {}).await?;
    let watch = owner(&t).await?;
    let holder = owner(&t).await?;
    // The owner holds record 900, so the wave waits on its lock until it is dropped. (Watched from
    // another session: one inside a transaction sees pg_stat_activity as it was when it began.)
    holder
        .batch_execute("BEGIN; SELECT 1 FROM demo_item WHERE id = 900 AND tenant_id = 1 FOR UPDATE")
        .await?;
    let dropped = tokio::time::timeout(
        Duration::from_millis(300),
        write(
            &db,
            1,
            vec![lock(1, &[900], 1), rename(1, &[900], "dropped")],
        ),
    )
    .await;
    assert!(dropped.is_err(), "the write was not waiting");
    let started = Instant::now();
    loop {
        let busy: i64 = watch
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'dropwave' \
                 AND state <> 'idle'",
                &[],
            )
            .await?
            .try_get(0)?;
        if busy == 0 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "a backend is still busy after 1.5 s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    holder.batch_execute("ROLLBACK").await?;
    let rows = t.db().select(&items(1, &["name"], by_id(&[900]))).await?;
    assert_eq!(rows, [vec![text("one")]]);
    Ok(())
}

#[tokio::test]
async fn a_failed_wave_aborts_the_transaction_for_every_later_wave() -> Result {
    let t = migrated().await?;
    let db = pool(&t, "crosswave", |c| c.writers = 1).await?;
    let (tx, _) = db
        .open(
            TenantId(1),
            Opening::default(),
            wave(vec![rename(1, &[900], "first")]),
        )
        .await?;
    // ada@a exists: the second wave fails at its first statement.
    let e = tx
        .send(wave(vec![item_insert(1, &["ada@a"], false)]))
        .await
        .err()
        .ok_or("inserted")?;
    assert_eq!((e.at, e.error.sqlstate()), (Some(0), Some("23505")));
    // A later wave is refused with nothing sent.
    let (later, sent) = measure(tx.send(wave(vec![rename(1, &[900], "later")]))).await;
    let e = later.err().ok_or("sent")?;
    assert_eq!((e.at, e.error.sqlstate()), (None, Some("25P02")));
    assert_eq!(sent.statements, 0);
    // The end is refused too: only the ROLLBACK goes out, and nothing of any wave is kept.
    let (end, sent) = measure(tx.finish(wave(vec![rename(1, &[900], "end")]), End::Commit)).await;
    let e = end.err().ok_or("committed")?;
    assert_eq!(
        (e.at, e.error.sqlstate(), e.outcome),
        (None, Some("25P02"), Outcome::RolledBack)
    );
    assert_eq!((sent.statements, sent.round_trips), (1, 1));
    let rows = t.db().select(&items(1, &["name"], by_id(&[900]))).await?;
    assert_eq!(rows, [vec![text("one")]]);
    // A failing open is rolled back on its own connection, which the next write reuses.
    let e = db
        .open(
            TenantId(1),
            Opening::default(),
            wave(vec![
                rename(1, &[900], "opened"),
                item_insert(1, &["ada@a"], false),
            ]),
        )
        .await
        .err()
        .ok_or("opened")?;
    assert_eq!((e.at, e.outcome), (Some(1), Outcome::RolledBack));
    write(&db, 1, vec![rename(1, &[900], "after")]).await?;
    let write_lane = db.lanes().write;
    assert_eq!(
        (write_lane.open, write_lane.reopens),
        (1, 0),
        "{write_lane:?}"
    );
    let rows = t.db().select(&items(1, &["name"], by_id(&[900]))).await?;
    assert_eq!(rows, [vec![text("after")]]);
    Ok(())
}

// ── A guard inside a transaction | filestore step 3b ──

/// `Tx::guard` sent together with another statement of the transaction: one round trip; a passing
/// guard lets the transaction commit, a failing one raises its verdict first and fails the
/// transaction, so the statement beside it never lands.
#[tokio::test]
async fn a_guard_in_a_transaction_rides_the_round_trip_of_the_statement_beside_it() -> Result {
    let t = migrated().await?;
    let absent = |ids: Vec<i64>| Guard {
        tenant: TenantId(1),
        checks: vec![Check {
            verdict: Verdict::Reference,
            op: 3,
            rows: Probe::Absent {
                from: table("demo_item", "l"),
                ids,
                ok: Cond::True,
            },
        }],
    };
    let rename = |name: &str| Update {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        columns: vec![id("name")],
        computed: vec![],
        rows: vec![(1, vec![text(name)])],
        filter: Cond::True,
        old: vec![],
        money: Vec::new(),
    };
    // Passing: both statements in one round trip, and the update commits.
    let (pass, kept) = (absent(vec![1, 2, 900]), rename("kept"));
    let tx = t.db().begin(TenantId(1)).await?;
    let ((checked, renamed), sent) =
        measure(async { tokio::join!(tx.guard(&pass), tx.update(&kept)) }).await;
    Budget {
        statements: 2,
        round_trips: 1,
    }
    .check("a guard beside an update", sent)?;
    checked?;
    assert_eq!(renamed?, 1);
    tx.commit().await?;
    let names = t.db().select(&items(1, &["name"], by_id(&[1]))).await?;
    assert_eq!(names, [vec![text("kept")]]);
    // Failing: tenant 2's ids are missing here; the verdict names them, the update beside it fails
    // with the transaction and nothing commits.
    let (fail, lost) = (absent(vec![1, 4, 5]), rename("lost"));
    let tx = t.db().begin(TenantId(1)).await?;
    let (checked, renamed) = tokio::join!(tx.guard(&fail), tx.update(&lost));
    assert_eq!(
        checked.err(),
        Some(DbError::Verdict {
            verdict: Verdict::Reference,
            op: 3,
            ids: vec![4, 5],
        })
    );
    assert!(renamed.is_err(), "the update beside a failed guard landed");
    assert!(tx.commit().await.is_err(), "a failed transaction committed");
    let names = t.db().select(&items(1, &["name"], by_id(&[1]))).await?;
    assert_eq!(names, [vec![text("kept")]]);
    // A guard without checks is refused before anything is sent.
    let tx = t.db().begin(TenantId(1)).await?;
    let empty = Guard {
        tenant: TenantId(1),
        checks: vec![],
    };
    assert_eq!(
        tx.guard(&empty).await.err().map(|e| e.code()),
        Some("ZN-S317")
    );
    tx.rollback().await?;
    Ok(())
}

// ── counter bumps (docs/decisions.md 7.7 "Ending sessions") ──

#[tokio::test]
async fn a_bump_raises_the_counter_above_the_stored_value_or_to_the_floor_in_its_tenant_only()
-> Result {
    let t = migrated().await?;
    let owner = owner(&t).await?;
    owner
        .batch_execute(
            "ALTER TABLE demo_item ADD COLUMN counter bigint; \
             UPDATE demo_item SET counter = 10 WHERE id = 900",
        )
        .await?;
    let db = pool(&t, "bump", |_| {}).await?;
    let bump = |floor: i64| -> std::result::Result<Item, zn_sql::RenderError> {
        Ok(Item::Fixed(zn_sql::Fixed::bump(&zn_sql::query::Bump {
            tenant: TenantId(1),
            from: table("demo_item", "b"),
            column: id("counter"),
            floor,
            set: vec![(id("name"), Value::Text("bumped".to_owned()))],
            key: id("id"),
            keys: vec![900, 900, 901_000],
        })?))
    };
    let groups = || async {
        let rows = owner
            .query(
                "SELECT tenant_id, counter, name FROM demo_item WHERE id = 900 ORDER BY tenant_id",
                &[],
            )
            .await?;
        Ok::<_, Box<dyn Error>>(
            rows.iter()
                .map(|r| {
                    (
                        r.get::<_, i64>(0),
                        r.get::<_, i64>(1),
                        r.get::<_, String>(2),
                    )
                })
                .collect::<Vec<_>>(),
        )
    };
    // Above a floor in the past: the stored value plus one; a key that matches nothing is no error.
    let answers = write(&db, 1, vec![bump(5)?]).await?;
    assert_eq!(answers.get(0), Some(&Answer::Count(1)));
    assert_eq!(
        groups().await?,
        [(1, 11, "bumped".to_owned()), (2, 10, "two".to_owned())]
    );
    // A floor above it: the floor.
    write(&db, 1, vec![bump(1_000)?]).await?;
    assert_eq!(groups().await?[0].1, 1_000);
    Ok(())
}
