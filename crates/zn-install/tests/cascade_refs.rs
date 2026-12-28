//! A tenant's data step meets a record a delete job is deleting through a reference its logic sets
//! (docs/decisions.md 2.2 "Deletes too big for one request"), against Postgres 18 as `zn_app`:
//!
//! 1. a recompute page whose write would newly point a computed reference at such a record rolls
//!    back and the walk passes the tenant over; with no wait left the run ends with `ZN-M096` naming
//!    it, its page not written, while the other tenant moves; once the job goes, the next run moves
//!    it;
//! 2. a held tenant keeps the check off (its jobs cannot move until its data does): it moves, the
//!    reference written;
//! 3. a shipped record created with a reference its own logic computes (`prepare`) pointing at such
//!    a record rolls its module's load back and passes the tenant over; nothing of the load stays;
//! 4. a shipped change whose recompute (the load's settle) would point at such a record does the
//!    same;
//! 5. rule 17: the check of the references a created record's own logic sets costs one statement per
//!    target model and tenant, however many records, only when such a reference is set, and none for
//!    a held tenant;
//! 6. a contract asked for is refused (`ZN-M091`, nothing changed) while a tenant of the run has a
//!    live job in any state, a fencing one included, since such a tenant may be passed over;
//! 7. a tenant passed over is visited again inside the run's wait once the records it met are no
//!    longer being deleted, and moves.
//! 8. the install never meets a delete job's reliance (`Effects::meets_jobs`, #833 step 4): a held
//!    tenant's recompute changing a value a job in the check phase relies on moves, and the run
//!    sends what it sends when the job relies on nothing.
mod common;

use common::{Result, T1, T2, database, empty_lock, people, rows};
use serde_json::{Value as Json, json};
use zn_install::bundle::sha256_hex;
use zn_install::{CascadeWait, Executor, InstallError, Module, Options, Outcome};
use zn_sql::admin::Admin;
use zn_sql::query::{TenantId, Value};
use zn_testkit::TestDb;

/// The fixture's tenants.
const BOTH: [TenantId; 2] = [T1, T2];

/// The logic of `desk`: a card's `owner` is its `source` (`ownerOf`) or its source's `next`
/// (`ownerVia`).
const LOGIC: &str = r#"function bit(valid, i) {
  return valid === undefined || ((valid[i >> 3] >> (i & 7)) & 1) === 1;
}
function owners(batch, pick) {
  const owner = new BigInt64Array(batch.length);
  const valid = new Uint8Array((batch.length + 7) >> 3);
  for (let i = 0; i < batch.length; i += 1) {
    const id = pick(i);
    if (id !== null) {
      owner[i] = id;
      valid[i >> 3] |= 1 << (i & 7);
    }
  }
  return { cols: { owner }, valid: { owner: valid } };
}
export function ownerOf(batch) {
  const source = batch.cols["source"];
  const ok = (batch.valid || {})["source"];
  return owners(batch, (i) => (bit(ok, i) ? source[i] : null));
}
export function ownerVia(batch) {
  const source = batch.cols["source"];
  const next = source.cols["next"];
  const ok = (source.valid || {})["next"];
  return owners(batch, (i) => {
    const j = source.offsets[i];
    return j < source.offsets[i + 1] && bit(ok, j) ? next[j] : null;
  });
}
"#;

/// Which function computes a card's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// Its source.
    Of,
    /// Its source's next.
    Via,
}

fn text(name: &str, id: u32) -> Json {
    json!({"name": name, "stable_id": id, "label": "Name", "help": "Its name",
           "type": {"kind": "string", "max": 40}, "required": true, "pii": false})
}

fn reference(name: &str, id: u32) -> Json {
    json!({"name": name, "stable_id": id, "label": "Owner", "help": "An owner",
           "type": {"kind": "ref", "target": "desk:owner", "on_delete": "set_null"}})
}

/// Module `desk` at `version`: owners (each may name a `next`) and cards, whose stored `owner` is
/// computed by `owner`.
fn desk(version: &str, owner: Owner) -> Json {
    let (function, depends) = match owner {
        Owner::Of => ("ownerOf", "source"),
        Owner::Via => ("ownerVia", "source.next"),
    };
    let mut computed = reference("owner", 3);
    computed["readonly"] = json!(true);
    computed["compute"] = json!({"function": function, "depends": [depends], "store": true});
    json!({"format": 1,
        "module": {"name": "desk", "version": version, "framework": "^0.1", "label": "Desk",
                   "summary": "Owners and cards", "depends": ["people"]},
        "models": [
            {"id": "desk:owner", "stable_id": 1, "label": "Owner", "help": "An owner",
             "display": "name", "fields": [text("name", 1), reference("next", 2)]},
            {"id": "desk:card", "stable_id": 2, "label": "Card", "help": "A card",
             "display": "name", "fields": [text("name", 1), reference("source", 2), computed]}],
        "logic": {"file": "dist/logic.js", "sha256": sha256_hex(LOGIC.as_bytes()),
                  "exports": ["ownerOf", "ownerVia"],
                  "files": [{"path": "logic/card.ts", "line": 1}]}})
}

/// Writes `people` and `desk` at `version` with owners One, Two and Three and `cards` (key, name,
/// source key) shipped, and loads them.
fn modules(
    path: &common::ModulePath,
    version: &str,
    owner: Owner,
    cards: &[(&str, &str, &str)],
) -> Result<Vec<Module>> {
    path.write(&people(), None, Some(&empty_lock()))?;
    let dir = path.write(&desk(version, owner), Some(LOGIC), Some(&empty_lock()))?;
    std::fs::create_dir_all(dir.join("data"))?;
    let owners: Vec<Json> = [("o1", "One"), ("o2", "Two"), ("o3", "Three")]
        .iter()
        .map(|(key, name)| json!({"key": key, "values": {"name": name}}))
        .collect();
    let cards: Vec<Json> = cards
        .iter()
        .map(|(key, name, source)| {
            json!({"key": key, "values": {"name": name, "source": {"$key": format!("desk.{source}")}}})
        })
        .collect();
    for (entity, records) in [("owner", owners), ("card", cards)] {
        let body = json!({"format": 1, "model": format!("desk:{entity}"), "records": records});
        std::fs::write(dir.join(format!("data/{entity}.json")), body.to_string())?;
    }
    path.load()
}

/// No wait for delete jobs: a tenant passed over ends the run at once.
fn no_wait() -> Result<Options> {
    Ok(Options {
        cascade_wait: CascadeWait::new(0)?,
        ..Options::default()
    })
}

/// The database with `desk` installed for both tenants (owner `owner`, card c1 from One).
struct Fixture {
    t: TestDb,
    executor: Executor,
    path: common::ModulePath,
    owner: Admin,
}

async fn fixture(owner: Owner) -> Result<Fixture> {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    executor
        .run(
            &modules(&path, "1.0.0", owner, &[("c1", "First", "o1")])?,
            &BOTH,
            &Options {
                // Contracted, so a held tenant holds back no contract of the release before.
                contract: true,
                ..Options::default()
            },
        )
        .await?;
    let owner = Admin::connect(t.owner_url()).await?;
    Ok(Fixture {
        t,
        executor,
        path,
        owner,
    })
}

impl Fixture {
    /// Runs as `zn_app` would not: the owner's statements `sql` for `tenant`.
    async fn owner_sql(&self, tenant: TenantId, sql: &str) -> Result {
        self.owner
            .script(&format!(
                "SELECT set_config('zn.tenant_id', '{}', false); {sql}",
                tenant.0
            ))
            .await?;
        Ok(())
    }

    /// `tenant`'s owner `from` names owner `to` as its next.
    async fn next(&self, tenant: TenantId, from: &str, to: &str) -> Result {
        let t = tenant.0;
        self.owner_sql(
            tenant,
            &format!(
                "UPDATE desk_owner SET next = (SELECT id FROM desk_owner WHERE tenant_id = {t} \
                 AND name = '{to}') WHERE tenant_id = {t} AND name = '{from}'"
            ),
        )
        .await
    }

    /// A delete job of `tenant` in `fencing` holding its owner `name`.
    async fn freeze(&self, tenant: TenantId, name: &str) -> Result {
        let t = tenant.0;
        self.owner_sql(
            tenant,
            &format!(
                "WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges) \
                   VALUES ({t}, 'desk_owner', 'fencing', decode(repeat('ab', 32), 'hex')) \
                   RETURNING id) \
                 INSERT INTO zn_cascade_work (tenant_id, model, id, job) \
                 SELECT {t}, 'desk_owner', o.id, (SELECT id FROM job) FROM desk_owner o \
                 WHERE o.tenant_id = {t} AND o.name = '{name}'"
            ),
        )
        .await
    }

    /// Every delete job of `tenant` gone, its work rows with it.
    async fn release(&self, tenant: TenantId) -> Result {
        self.owner_sql(
            tenant,
            &format!("DELETE FROM zn_cascade WHERE tenant_id = {}", tenant.0),
        )
        .await
    }

    /// `tenant` held, as the install holds a tenant whose shipped data failed.
    async fn hold(&self, tenant: TenantId) -> Result {
        self.owner_sql(
            tenant,
            &format!(
                "INSERT INTO zn_tenant_hold (tenant_id, code, message) \
                 VALUES ({}, 'ZN-M090', 'a record broke a check')",
                tenant.0
            ),
        )
        .await
    }

    /// The upgrade to `desk` 1.1.0 computing by `owner`, shipping `cards`.
    async fn upgrade(
        &self,
        owner: Owner,
        cards: &[(&str, &str, &str)],
        options: &Options,
    ) -> std::result::Result<Outcome, InstallError> {
        let modules = modules(&self.path, "1.1.0", owner, cards)
            .map_err(|e| InstallError::Record(e.to_string()))?;
        self.executor.run(&modules, &BOTH, options).await
    }

    /// `tenant`'s cards as (name, owner's name), in id order.
    async fn cards(&self, tenant: TenantId) -> Result<Vec<(String, Option<String>)>> {
        let names: Vec<(i64, String)> = rows(self.t.db(), tenant, "desk_owner", &["id", "name"])
            .await?
            .into_iter()
            .filter_map(|r| match r.as_slice() {
                [Some(Value::Int(id)), Some(Value::Text(name))] => Some((*id, name.clone())),
                _ => None,
            })
            .collect();
        let name_of = |id: i64| names.iter().find(|(i, _)| *i == id).map(|(_, n)| n.clone());
        Ok(rows(self.t.db(), tenant, "desk_card", &["name", "owner"])
            .await?
            .into_iter()
            .filter_map(|r| match r.as_slice() {
                [Some(Value::Text(name)), owner] => {
                    let owner = match owner {
                        Some(Value::Int(id)) => name_of(*id),
                        _ => None,
                    };
                    Some((name.clone(), owner))
                }
                _ => None,
            })
            .collect())
    }
}

/// `(name, owner)` pairs as the fixture reads them.
fn cards(pairs: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    pairs
        .iter()
        .map(|(n, o)| ((*n).to_owned(), o.map(str::to_owned)))
        .collect()
}

/// `result` is `ZN-M096` naming `tenants` in the data half.
fn passed_over(result: &std::result::Result<Outcome, InstallError>, tenants: &[i64]) -> bool {
    matches!(result, Err(InstallError::DeleteJobs { tenants: t, steps, .. })
        if t == tenants && steps.is_empty())
}

#[tokio::test]
async fn a_recompute_page_meeting_a_record_being_deleted_passes_the_tenant_over() -> Result {
    let f = fixture(Owner::Of).await?;
    for tenant in BOTH {
        f.next(tenant, "One", "Three").await?;
    }
    f.freeze(T1, "Three").await?;
    // The compute changes to the source's next: card First would point at Three, which T1's job
    // holds, so T1's page rolls back and the walk passes it over; T2 moves.
    let one = [("c1", "First", "o1")];
    let result = f.upgrade(Owner::Via, &one, &no_wait()?).await;
    assert!(passed_over(&result, &[T1.0]), "{result:?}");
    assert_eq!(f.cards(T1).await?, cards(&[("First", Some("One"))]));
    assert_eq!(f.cards(T2).await?, cards(&[("First", Some("Three"))]));
    // The job goes: the next run moves T1 from where it stopped.
    f.release(T1).await?;
    let outcome = f.upgrade(Owner::Via, &one, &no_wait()?).await?;
    assert_eq!(outcome.held, vec![], "{outcome:?}");
    assert_eq!(f.cards(T1).await?, cards(&[("First", Some("Three"))]));
    Ok(())
}

#[tokio::test]
async fn a_held_tenant_moves_with_the_reference_unchecked() -> Result {
    let f = fixture(Owner::Of).await?;
    f.next(T1, "One", "Three").await?;
    f.freeze(T1, "Three").await?;
    f.hold(T1).await?;
    // Held, its job cannot move until its data does: the step runs and writes the reference.
    let outcome = f
        .upgrade(Owner::Via, &[("c1", "First", "o1")], &no_wait()?)
        .await?;
    assert_eq!(outcome.held, vec![], "{outcome:?}");
    assert_eq!(f.cards(T1).await?, cards(&[("First", Some("Three"))]));
    Ok(())
}

#[tokio::test]
async fn a_shipped_record_whose_logic_points_at_a_record_being_deleted_rolls_its_load_back()
-> Result {
    let f = fixture(Owner::Via).await?;
    for tenant in BOTH {
        f.next(tenant, "One", "Three").await?;
    }
    f.freeze(T1, "Three").await?;
    // A new shipped card from One: its computed owner is Three, which T1's job holds.
    let two = [("c1", "First", "o1"), ("c2", "Second", "o1")];
    let result = f.upgrade(Owner::Via, &two, &no_wait()?).await;
    assert!(passed_over(&result, &[T1.0]), "{result:?}");
    assert_eq!(f.cards(T1).await?, cards(&[("First", None)]));
    assert_eq!(
        f.cards(T2).await?,
        cards(&[("First", None), ("Second", Some("Three"))])
    );
    f.release(T1).await?;
    f.upgrade(Owner::Via, &two, &no_wait()?).await?;
    assert_eq!(
        f.cards(T1).await?,
        cards(&[("First", None), ("Second", Some("Three"))])
    );
    Ok(())
}

#[tokio::test]
async fn a_shipped_change_recomputing_a_reference_to_a_record_being_deleted_rolls_its_load_back()
-> Result {
    let f = fixture(Owner::Via).await?;
    for tenant in BOTH {
        f.next(tenant, "Two", "Three").await?;
    }
    f.freeze(T1, "Three").await?;
    // Card First now ships from Two: the load's recompute would point it at Three in T1.
    let moved = [("c1", "First", "o2")];
    let result = f.upgrade(Owner::Via, &moved, &no_wait()?).await;
    assert!(passed_over(&result, &[T1.0]), "{result:?}");
    assert_eq!(f.cards(T1).await?, cards(&[("First", None)]));
    assert_eq!(f.cards(T2).await?, cards(&[("First", Some("Three"))]));
    Ok(())
}

/// What the upgrade shipping two new cards from One sends, with One naming Three as its next in
/// both tenants (`next`, so both cards' computed owner is Three) or in none (no owner), and with T1
/// held or not. No delete job: every check passes.
async fn sent_creating(next: bool, held: bool) -> Result<zn_testkit::Counts> {
    let f = fixture(Owner::Via).await?;
    if next {
        for tenant in BOTH {
            f.next(tenant, "One", "Three").await?;
        }
    }
    if held {
        f.hold(T1).await?;
    }
    let three = [
        ("c1", "First", "o1"),
        ("c2", "Second", "o1"),
        ("c3", "Third", "o1"),
    ];
    let modules = modules(&f.path, "1.1.0", Owner::Via, &three)?;
    let (outcome, sent) =
        zn_testkit::measure(Box::pin(f.executor.run(&modules, &BOTH, &no_wait()?))).await;
    assert_eq!(outcome?.held, vec![]);
    // First was computed before One named a next (set by SQL, nothing recomputes it).
    let owner = next.then_some("Three");
    let expected = cards(&[("First", None), ("Second", owner), ("Third", owner)]);
    for tenant in BOTH {
        assert_eq!(f.cards(tenant).await?, expected, "{tenant:?}");
    }
    Ok(sent)
}

#[tokio::test]
async fn a_created_records_own_reference_costs_one_read_per_target_model_and_tenant() -> Result {
    // Two new cards per tenant, both pointing at Three: one read of `desk_owner` per tenant.
    let set = sent_creating(true, false).await?;
    let unset = sent_creating(false, false).await?;
    assert_eq!(
        (set.statements, set.round_trips),
        (unset.statements + 2, unset.round_trips + 2),
        "{set} against {unset}"
    );
    // T1 held keeps its checks off: only T2 reads.
    let held_set = sent_creating(true, true).await?;
    let held_unset = sent_creating(false, true).await?;
    assert_eq!(
        (held_set.statements, held_set.round_trips),
        (held_unset.statements + 1, held_unset.round_trips + 1),
        "{held_set} against {held_unset}"
    );
    Ok(())
}

#[tokio::test]
async fn a_contract_asked_for_is_refused_while_a_tenant_has_a_fencing_job() -> Result {
    let f = fixture(Owner::Of).await?;
    for tenant in BOTH {
        f.next(tenant, "One", "Three").await?;
    }
    f.freeze(T1, "Three").await?;
    let contract = Options {
        contract: true,
        ..no_wait()?
    };
    let one = [("c1", "First", "o1")];
    let result = f.upgrade(Owner::Via, &one, &contract).await;
    assert!(
        matches!(&result, Err(InstallError::ContractJobs { release: None, tenants, new_target: false, .. }) if tenants == &[T1.0]),
        "{result:?}"
    );
    // Refused before the schema half: no tenant moved, the release before still installed.
    for tenant in BOTH {
        assert_eq!(f.cards(tenant).await?, cards(&[("First", Some("One"))]));
    }
    let (state, _) = f.executor.installed().await?;
    assert!(
        state
            .target
            .iter()
            .any(|m| m.module.name == "desk" && m.module.version == "1.0.0"),
        "{state:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_tenant_passed_over_moves_inside_the_wait_once_the_records_it_met_go() -> Result {
    let f = fixture(Owner::Of).await?;
    for tenant in BOTH {
        f.next(tenant, "One", "Three").await?;
    }
    f.freeze(T1, "Three").await?;
    let waiting = Options {
        cascade_wait: CascadeWait::new(60_000)?,
        ..Options::default()
    };
    // The job goes while the walk probes T1: its next poll finds Three free and visits it.
    let finish = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        f.release(T1).await
    };
    let one = [("c1", "First", "o1")];
    let (outcome, finished) = tokio::join!(f.upgrade(Owner::Via, &one, &waiting), finish);
    finished?;
    let outcome = outcome?;
    assert_eq!(outcome.held, vec![], "{outcome:?}");
    for tenant in BOTH {
        assert_eq!(f.cards(tenant).await?, cards(&[("First", Some("Three"))]));
    }
    Ok(())
}

/// What the upgrade to the compute by the source's next sends, One naming Three in both tenants,
/// with a delete job of T1 checking that relies on T1's card First, whose owner that recompute
/// changes (`relied`), or on nothing. T1 is held, so its live job does not pass it over (test 2)
/// and its recompute runs past the row the job relies on.
async fn sent_recomputing(relied: bool) -> Result<zn_testkit::Counts> {
    let f = fixture(Owner::Of).await?;
    for tenant in BOTH {
        f.next(tenant, "One", "Three").await?;
    }
    f.hold(T1).await?;
    let t = T1.0;
    let first = if relied { "'First'" } else { "NULL" };
    f.owner_sql(
        T1,
        &format!(
            "WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges) \
               VALUES ({t}, 'desk_card', 'checking', decode(repeat('ab', 32), 'hex')) \
               RETURNING id) \
             INSERT INTO zn_cascade_value (tenant_id, job, model, id, vals) \
             SELECT {t}, (SELECT id FROM job), 'desk_card', c.id, '{{}}'::jsonb \
             FROM desk_card c WHERE c.tenant_id = {t} AND c.name = {first}"
        ),
    )
    .await?;
    let modules = modules(&f.path, "1.1.0", Owner::Via, &[("c1", "First", "o1")])?;
    let (outcome, sent) =
        zn_testkit::measure(Box::pin(f.executor.run(&modules, &BOTH, &no_wait()?))).await;
    assert_eq!(outcome?.held, vec![]);
    for tenant in BOTH {
        assert_eq!(
            f.cards(tenant).await?,
            cards(&[("First", Some("Three"))]),
            "{tenant:?}"
        );
    }
    Ok(sent)
}

#[tokio::test]
async fn an_install_meeting_a_relied_row_never_probes() -> Result {
    let relied = sent_recomputing(true).await?;
    let free = sent_recomputing(false).await?;
    assert_eq!(
        (relied.statements, relied.round_trips),
        (free.statements, free.round_trips),
        "{relied} against {free}"
    );
    Ok(())
}
