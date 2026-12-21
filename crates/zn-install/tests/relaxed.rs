//! A required field made optional (docs/decisions.md section 3 "A field made optional during a
//! rolling deploy"), against Postgres 18: the run records the column in `zn_relaxed_column`, waits
//! the relax wait from that record, and only then drops `NOT NULL`; a run after one of a framework
//! without the view is refused (`ZN-M162`) until the framework ran alone; `--contract` neither
//! waits nor refuses and forgets the columns; a database an older framework left (at
//! `install-0006`, with a release and data) upgrades, and a second run changes nothing. The wait
//! is timed on the database's clock, at least the stored G; a resumed run waits again; a run beside
//! a connected server of an older framework is refused; a later release's own contract of the one
//! before forgets its columns.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{ModulePath, Result, T1, T2, database, empty_lock, insert, listings, rows, txt};
use serde_json::{Value as Json, json};
use tokio::sync::Notify;
use zn_install::{Executor, InstallError, Module, Options, Outcome, RelaxSleep};
use zn_sql::admin::Admin;
use zn_sql::control::{Control, Migrator, RelaxedColumn, ReleasePhase};
use zn_testkit::TestDb;

/// The relax wait of these tests: long enough to see the column recorded and still required.
const WAIT: Duration = Duration::from_secs(2);

/// Module `board` at version 1 (`card.code` required), 2 (`card.code` optional) or 3 (also an
/// optional `card.note`).
fn board(version: u32) -> Json {
    json!({"format": 1,
        "module": {"name": "board", "version": format!("1.{version}.0"), "framework": "^0.1",
                   "label": "Board", "summary": "Cards on a board"},
        "models": [{"id": "board:card", "stable_id": 1, "label": "Card", "help": "A card",
                    "display": "title",
                    "fields": fields(version)}]})
}

fn fields(version: u32) -> Json {
    let field = |name: &str, id: u32, required: bool| {
        json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
               "type": {"kind": "string", "max": 200}, "required": required, "pii": false})
    };
    let mut fields = vec![field("title", 1, true), field("code", 2, version == 1)];
    if version >= 3 {
        fields.push(field("note", 3, false));
    }
    Json::Array(fields)
}

fn modules(path: &ModulePath, version: u32) -> Result<Vec<Module>> {
    path.write(&board(version), None, Some(&empty_lock()))?;
    path.load()
}

async fn run(
    executor: &Executor,
    modules: &[Module],
    options: &Options,
) -> std::result::Result<Outcome, InstallError> {
    executor.run(modules, &[T1, T2], options).await
}

fn waiting(wait: Duration) -> Options {
    Options {
        relax_wait: wait,
        ..Options::default()
    }
}

fn code() -> RelaxedColumn {
    RelaxedColumn {
        table: "board_card".to_owned(),
        column: "code".to_owned(),
    }
}

/// Whether a card of `T1` without a code is refused (`23502`): the column is still `NOT NULL`.
async fn required(t: &TestDb) -> Result<bool> {
    let row = vec![vec![Some(txt("probe")), None]];
    match insert(t.db(), T1, "board_card", &["title", "code"], row).await {
        Ok(_) => Ok(false),
        Err(e) if e.to_string().contains("23502") => Ok(true),
        Err(e) => Err(e),
    }
}

async fn relaxed(t: &TestDb) -> Result<Vec<RelaxedColumn>> {
    let c = Control::connect(t.owner_url()).await?;
    Ok(c.relaxed_columns(None, 100, 30_000, 9_000).await?.columns)
}

async fn mark(t: &TestDb) -> Result<Option<i64>> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    Ok(m.latest_releases_marked(1).await?.1.map(|k| k.release))
}

/// When `NOT NULL` went, measured from the start of the last look that did not see the record (or
/// of the watch, when the first look did): no later than the record's commit. Also whether the
/// column was still required once the record was seen.
async fn watch_relax(t: &TestDb) -> Result<(bool, Duration)> {
    let mut unseen = Instant::now();
    let mut seen = false;
    for _ in 0..1000 {
        let look = Instant::now();
        if relaxed(t).await?.contains(&code()) {
            seen = true;
            break;
        }
        unseen = look;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if !seen {
        return Err("the column was recorded".into());
    }
    let still = required(t).await?;
    for _ in 0..3000 {
        if !required(t).await? {
            return Ok((still, unseen.elapsed()));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("NOT NULL was never dropped".into())
}

#[tokio::test]
async fn a_relax_is_recorded_then_waited_for_before_not_null_goes() -> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    let first = run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    let v1 = first.release.ok_or("v1 recorded a release")?;
    assert_eq!(
        mark(&t).await?,
        Some(v1),
        "marked with the release it recorded"
    );
    assert!(required(&t).await?);

    let v2 = modules(&path, 2)?;
    let options = waiting(WAIT);
    let watched = watch_relax(&t);
    let (outcome, watched) = tokio::join!(run(&executor, &v2, &options), watched);
    let (still, dropped) = watched?;
    assert!(still, "recorded before NOT NULL goes");
    assert!(dropped >= WAIT, "dropped {dropped:?} after the record");
    let outcome = outcome?;
    let release = outcome.release.ok_or("v2 recorded a release")?;
    assert_eq!(mark(&t).await?, Some(release));
    assert_eq!(relaxed(&t).await?, [code()], "kept until a contract");

    // The same target again plans nothing, records nothing and does not wait.
    let same = modules(&path, 2)?;
    let hour = waiting(Duration::from_secs(3600));
    let again =
        tokio::time::timeout(Duration::from_secs(60), run(&executor, &same, &hour)).await??;
    assert_eq!((again.release, again.ran), (None, 0));
    // The next contract (the release before stopped) forgets the column.
    let contract = Options {
        contract: true,
        ..waiting(Duration::from_secs(3600))
    };
    let closed =
        tokio::time::timeout(Duration::from_secs(60), run(&executor, &same, &contract)).await??;
    assert_eq!(closed.contracted, Some(release));
    assert_eq!(relaxed(&t).await?, Vec::new());
    Ok(())
}

#[tokio::test]
async fn a_relax_after_a_framework_without_the_view_waits_for_the_framework_alone() -> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    let first = run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    let v1 = first.release.ok_or("v1 recorded a release")?;
    // As if a framework without the view recorded the newest release after this one marked.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("UPDATE zn_relaxed_mark SET release_id = 0")
        .await?;

    let refused = run(&executor, &modules(&path, 2)?, &waiting(WAIT))
        .await
        .err();
    let text = refused
        .as_ref()
        .map_or_else(String::new, ToString::to_string);
    assert_eq!(refused.map(|e| e.code()), Some("ZN-M162"), "{text}");
    assert!(
        text.contains("makes board_card.code nullable")
            && text.contains(&format!("newest release ({v1})"))
            && text.contains("deploy the framework alone first"),
        "{text}"
    );
    // Nothing ran: no release, no record, the column still required.
    assert_eq!(relaxed(&t).await?, Vec::new());
    assert!(required(&t).await?);
    assert_eq!(mark(&t).await?, Some(0));

    // The framework alone (the modules installed now): plans nothing, marks the newest release.
    let alone = run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    assert_eq!(alone.release, None);
    assert_eq!(mark(&t).await?, Some(v1));
    let relax = run(&executor, &modules(&path, 2)?, &waiting(WAIT)).await?;
    assert!(relax.release.is_some());
    assert!(!required(&t).await?);
    Ok(())
}

#[tokio::test]
async fn a_contract_run_neither_refuses_nor_waits_and_forgets_its_columns() -> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("UPDATE zn_relaxed_mark SET release_id = 0")
        .await?;
    // No older release serves: an hour's wait is never waited, the stale mark never refuses.
    let contract = Options {
        contract: true,
        ..waiting(Duration::from_secs(3600))
    };
    let v2 = modules(&path, 2)?;
    let done =
        tokio::time::timeout(Duration::from_secs(60), run(&executor, &v2, &contract)).await??;
    let release = done.release.ok_or("v2 recorded a release")?;
    assert_eq!(done.contracted, Some(release));
    assert!(!required(&t).await?);
    assert_eq!(
        relaxed(&t).await?,
        Vec::new(),
        "forgotten by its own contract"
    );
    assert_eq!(mark(&t).await?, Some(release));
    Ok(())
}

#[tokio::test]
async fn a_database_an_older_framework_left_upgrades_and_relaxes_after_the_framework_alone()
-> Result {
    // A database as a framework without the view leaves it: v1 installed with data, the ledger at
    // install-0006, neither relaxed table.
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    insert(
        t.db(),
        T1,
        "board_card",
        &["title", "code"],
        vec![
            vec![Some(txt("one")), Some(txt("a"))],
            vec![Some(txt("two")), Some(txt("b"))],
        ],
    )
    .await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(&format!(
            "DROP TABLE zn_relaxed_column; DROP TABLE zn_relaxed_mark; \
             DELETE FROM zn_migration WHERE id = '{}'",
            zn_install::schema::RELAXED_MIGRATION
        ))
        .await?;

    // The new framework's migrations: install-0007 alone, then nothing.
    let every = zn_install::framework_migrations(&common::app_role()?)?;
    assert_eq!(
        migrate(t.owner_url(), &every).await?,
        [zn_install::schema::RELAXED_MIGRATION]
    );
    assert_eq!(migrate(t.owner_url(), &every).await?, Vec::<&str>::new());
    assert_eq!(
        migrate(t.owner_url(), &listings()?).await?,
        Vec::<&str>::new()
    );
    assert_eq!(mark(&t).await?, None);

    // Its first run with the release that relaxes is refused; the framework alone, then it runs.
    let refused = run(&executor, &modules(&path, 2)?, &waiting(WAIT))
        .await
        .err();
    assert_eq!(refused.map(|e| e.code()), Some("ZN-M162"));
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    let relax = run(&executor, &modules(&path, 2)?, &waiting(WAIT)).await?;
    assert!(relax.release.is_some());
    // The data is intact and a card without a code now saves.
    insert(
        t.db(),
        T1,
        "board_card",
        &["title", "code"],
        vec![vec![Some(txt("three")), None]],
    )
    .await?;
    assert_eq!(
        rows(t.db(), T1, "board_card", &["title", "code"]).await?,
        [
            vec![Some(txt("one")), Some(txt("a"))],
            vec![Some(txt("two")), Some(txt("b"))],
            vec![Some(txt("three")), None],
        ]
    );
    // A second run changes nothing.
    let again = run(&executor, &modules(&path, 2)?, &waiting(WAIT)).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    Ok(())
}

#[tokio::test]
async fn a_run_waits_the_stored_wait_when_it_is_longer_than_its_own() -> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    // A run before used 4 s: servers may trust a view that long, so this 2 s run waits 4 s.
    let stored = Duration::from_secs(4);
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "UPDATE zn_relaxed_mark SET wait_ms = {}",
            stored.as_millis()
        ))
        .await?;
    let v2 = modules(&path, 2)?;
    let options = waiting(WAIT);
    let (outcome, watched) = tokio::join!(run(&executor, &v2, &options), watch_relax(&t));
    outcome?;
    let (still, dropped) = watched?;
    assert!(still, "recorded before NOT NULL goes");
    assert!(dropped >= stored, "dropped {dropped:?} after the record");
    // The run stored its own G: the next runs wait the larger one only while it is the floor.
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let marked = m.latest_releases_marked(1).await?.1.ok_or("a mark")?;
    assert_eq!((marked.wait_ms, marked.floor_ms), (2_000, 4_000));
    Ok(())
}

#[tokio::test]
async fn a_run_stopped_after_its_record_records_and_waits_again() -> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    let v2 = modules(&path, 2)?;
    let options = waiting(WAIT);
    // Stopped inside its wait: the record is in, NOT NULL still there, the release expanding.
    let stopped = async {
        tokio::select! {
            r = run(&executor, &v2, &options) => Err(format!("the run ended: {:?}", r.err())),
            () = async {
                while !relaxed(&t).await.is_ok_and(|r| r.contains(&code())) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => Ok(()),
        }
    };
    stopped.await?;
    assert!(required(&t).await?, "stopped before the drop");
    // Resumed: it records again and waits the whole wait again before the drop.
    let (outcome, watched) = tokio::join!(run(&executor, &v2, &options), watch_relax(&t));
    let resumed = outcome?;
    assert!(resumed.release.is_some());
    let (_, dropped) = watched?;
    assert!(
        dropped >= WAIT,
        "dropped {dropped:?} after the record seen again"
    );
    assert!(!required(&t).await?);
    Ok(())
}

#[tokio::test]
async fn a_later_release_contracts_the_one_before_and_forgets_its_columns() -> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    let relaxing = run(&executor, &modules(&path, 2)?, &waiting(WAIT)).await?;
    let v2 = relaxing.release.ok_or("v2 recorded a release")?;
    assert_eq!(relaxed(&t).await?, [code()]);
    // The next release first contracts v2 (no tenant held), which forgets its columns.
    let next = run(&executor, &modules(&path, 3)?, &waiting(WAIT)).await?;
    assert_eq!(next.contracted, Some(v2));
    assert_eq!(relaxed(&t).await?, Vec::new());
    assert_eq!(mark(&t).await?, next.release);
    Ok(())
}

#[tokio::test]
async fn a_relax_beside_a_connected_server_of_an_older_framework_is_refused() -> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    // A server of a framework without the view names its connections as it always did.
    let older = Admin::connect(&format!(
        "{} application_name={}",
        t.app_url(),
        zn_sql::control::OLDER_SERVER_APPLICATION
    ))
    .await?;
    let refused = run(&executor, &modules(&path, 2)?, &waiting(WAIT))
        .await
        .err();
    let text = refused
        .as_ref()
        .map_or_else(String::new, ToString::to_string);
    assert_eq!(refused.map(|e| e.code()), Some("ZN-M162"), "{text}");
    assert!(
        text.contains("1 connection(s) of servers without the relaxed-column view"),
        "{text}"
    );
    assert!(required(&t).await?);
    // A server of this framework is no reason to refuse; with the older one gone the run goes.
    let current = Admin::connect(&format!(
        "{} application_name={}",
        t.app_url(),
        zn_sql::control::SERVER_APPLICATION
    ))
    .await?;
    drop(older);
    let mut ran = None;
    for _ in 0..100 {
        match run(&executor, &modules(&path, 2)?, &waiting(WAIT)).await {
            Ok(outcome) => {
                ran = Some(outcome);
                break;
            }
            // The closed backend may still be listed for a moment.
            Err(e) if e.code() == "ZN-M162" => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
    assert!(ran.and_then(|o| o.release).is_some());
    drop(current);
    Ok(())
}

/// Applies the entries of `list` not yet in the ledger; returns their ids.
async fn migrate(
    owner: &str,
    list: &[zn_sql::ddl::FrameworkMigration],
) -> Result<Vec<&'static str>> {
    let m = Migrator::connect(owner, 2000).await?;
    m.lock().await?;
    let applied = m.applied().await?;
    let mut done = Vec::new();
    for entry in list {
        if !applied.iter().any(|a| a == entry.id) {
            m.apply(entry).await?;
            done.push(entry.id);
        }
    }
    m.unlock().await?;
    Ok(done)
}

/// A run until it ends, again while it is refused with `ZN-M162` (a closed backend may still be
/// listed for a moment), at most 100 times.
async fn run_once_older_gone(
    executor: &Executor,
    modules: &[Module],
    options: &Options,
) -> Result<Outcome> {
    for _ in 0..100 {
        match run(executor, modules, options).await {
            Ok(outcome) => return Ok(outcome),
            Err(e) if e.code() == "ZN-M162" => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err("still refused after 100 tries".into())
}

#[tokio::test]
async fn an_older_server_that_connects_during_the_wait_is_refused_before_not_null_goes() -> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    let v2 = modules(&path, 2)?;
    // The wait's sleep is a gate: the run tells `asleep` once its record committed and it read the
    // clock, and makes its first look at the clock only once `wake` is told. The older server
    // connects in between, so the order holds however slow the machine is.
    let (asleep, wake) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let gated = Options {
        relax_sleep: RelaxSleep::Gated {
            asleep: Arc::clone(&asleep),
            wake: Arc::clone(&wake),
        },
        ..waiting(WAIT)
    };
    let running = run(&executor, &v2, &gated);
    tokio::pin!(running);
    tokio::select! {
        biased;
        ended = &mut running => return Err(format!("the run ended before its wait: {ended:?}").into()),
        () = asleep.notified() => {}
    }
    assert_eq!(relaxed(&t).await?, [code()], "recorded before the wait");
    let older = format!(
        "{} application_name={}",
        t.app_url(),
        zn_sql::control::OLDER_SERVER_APPLICATION
    );
    let older = Admin::connect(&older).await?;
    wake.notify_one();
    let refused = running.await.err();
    let text = refused
        .as_ref()
        .map_or_else(String::new, ToString::to_string);
    assert_eq!(refused.map(|e| e.code()), Some("ZN-M162"), "{text}");
    assert!(
        text.contains("1 connection(s) of servers without the relaxed-column view"),
        "{text}"
    );
    assert!(required(&t).await?, "nothing dropped");
    assert_eq!(relaxed(&t).await?, [code()], "the record stays");
    // With the older server gone the run resumes: it records again, waits and drops.
    drop(older);
    let resumed = run_once_older_gone(&executor, &v2, &waiting(WAIT)).await?;
    assert!(resumed.release.is_some());
    assert!(!required(&t).await?);
    Ok(())
}

#[tokio::test]
async fn a_run_stopped_after_forgetting_its_columns_contracts_again_and_then_changes_nothing()
-> Result {
    let (t, executor) = database().await?;
    let path = ModulePath::new()?;
    run(&executor, &modules(&path, 1)?, &waiting(WAIT)).await?;
    let relaxing = run(&executor, &modules(&path, 2)?, &waiting(WAIT)).await?;
    let v2 = relaxing.release.ok_or("v2 recorded a release")?;
    let same = modules(&path, 2)?;
    let contract = Options {
        contract: true,
        ..waiting(WAIT)
    };
    let closed = run(&executor, &same, &contract).await?;
    assert_eq!(closed.contracted, Some(v2));
    // What a stop between the forget and the phase write leaves: the contract steps in, the
    // columns forgotten, the release still expanded.
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.set_release_phase(v2, ReleasePhase::Expanded).await?;
    assert_eq!(relaxed(&t).await?, Vec::new());
    assert_eq!(phase(&m).await?, Some((v2, ReleasePhase::Expanded)));
    // The run again contracts it again: its steps are in place, the forget finds nothing.
    let again = run(&executor, &same, &contract).await?;
    assert_eq!(again.contracted, Some(v2));
    assert_eq!(phase(&m).await?, Some((v2, ReleasePhase::Contracted)));
    assert_eq!(relaxed(&t).await?, Vec::new());
    assert!(!required(&t).await?, "still nullable");
    // And once more: nothing left to do.
    let third = run(&executor, &same, &contract).await?;
    assert_eq!(
        (third.contracted, third.release, third.ran),
        (None, None, 0)
    );
    assert_eq!(mark(&t).await?, Some(v2));
    Ok(())
}

/// The newest release and its phase.
async fn phase(m: &Migrator) -> Result<Option<(i64, ReleasePhase)>> {
    let (latest, _) = m.latest_releases_marked(1).await?;
    Ok(latest.first().map(|r| (r.id, r.phase)))
}
