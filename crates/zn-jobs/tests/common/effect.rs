//! A fake effect handler (in process, no network): units are rows of `effect_unit`, claimed with a
//! token, "performed" into a shared list with their effect key, and recorded `done` guarded by the
//! token, as a mail send would claim, send and record its deliveries.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, watch};
use zn_jobs::{
    Acting, Callers, Claiming, EffectHandler, EffectKeys, Failure, Finish, Job, Loading,
    OutcomeSink, Performing, Recording,
};
use zn_sql::admin::Admin;
use zn_sql::query::{CmpOp, Col, Cond, Dir, OrderBy, Select, TableRef, TenantId, Update, Value};
use zn_sql::{Db, Ident, Tx};

use super::Result;

/// The effect keys' keyed digest the server hands the worker: HMAC-SHA256 under the effect keys'
/// key derived from the master key. One fixed test key, as a restarted server reads the same key
/// file: a worker started after a crash hands the same keys.
pub fn keyer() -> impl zn_jobs::EffectKeyer {
    let keyed = zn_secret::Version::new(1)
        .ok_or_else(|| "version 1".to_owned())
        .and_then(|v| zn_secret::MasterKey::from_bytes([0x5a; 32], v).map_err(|e| e.to_string()))
        .and_then(|m| {
            m.keyed(zn_secret::Purpose::EffectKeys)
                .map_err(|e| e.to_string())
        })
        .unwrap_or_else(|e| panic!("{e}"));
    move |m: &[u8]| keyed.digest(m)
}

/// The units of effect jobs, as a mail send's deliveries.
pub const UNITS: &str = "CREATE TABLE effect_unit (tenant_id bigint NOT NULL, id bigint NOT NULL, \
     job bigint NOT NULL, token text, done boolean NOT NULL DEFAULT false, \
     PRIMARY KEY (tenant_id, id))";

/// Creates `effect_unit` as the owner and grants it to the application role.
pub async fn units_table(owner_url: &str) -> Result {
    let owner = Admin::connect(owner_url).await?;
    owner.script(UNITS).await?;
    owner.grant_app_access(&Ident::new("zn_app")?).await?;
    Ok(())
}

fn ident(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn col(name: &str) -> Col {
    Col {
        alias: ident("u"),
        column: ident(name),
    }
}

fn units() -> TableRef {
    TableRef {
        table: ident("effect_unit"),
        alias: ident("u"),
    }
}

/// Adds `n` units to job `job` of `tenant`, ids from `first`, as the owner (test setup: the query
/// model writes no `id`).
pub async fn add_units(owner_url: &str, tenant: TenantId, job: i64, first: i64, n: i64) -> Result {
    let owner = Admin::connect(owner_url).await?;
    owner
        .script(&format!(
            "INSERT INTO effect_unit (tenant_id, id, job) SELECT {}, g, {job} \
             FROM generate_series({first}::int8, {}::int8) AS g",
            tenant.0,
            first + n - 1
        ))
        .await?;
    Ok(())
}

/// The ids of the units of `tenant` marked done, sorted.
pub async fn done_units(db: &Db, tenant: TenantId) -> Result<Vec<i64>> {
    let rows = db
        .select(&Select {
            tenant,
            from: units(),
            columns: vec![col("id")],
            filter: Cond::Cmp {
                col: col("done"),
                op: CmpOp::Eq,
                value: Value::Bool(true),
            },
            order: vec![],
            limit: Some(10_000),
            offset: None,
        })
        .await?;
    let mut ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

/// The ids of the units of `tenant` held under claim token `token` and not done, sorted.
pub async fn claimed_units(db: &Db, tenant: TenantId, token: &str) -> Result<Vec<i64>> {
    let rows = db
        .select(&Select {
            tenant,
            from: units(),
            columns: vec![col("id")],
            filter: Cond::And(vec![
                Cond::Cmp {
                    col: col("token"),
                    op: CmpOp::Eq,
                    value: Value::Text(token.to_owned()),
                },
                Cond::Cmp {
                    col: col("done"),
                    op: CmpOp::Eq,
                    value: Value::Bool(false),
                },
            ]),
            order: vec![],
            limit: Some(10_000),
            offset: None,
        })
        .await?;
    let mut ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

/// Where a run of the fake handler is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// Inside the claim transaction, after its statements (held there for `claim_hold`).
    Claiming,
    /// Inside the perform, after its first unit.
    Performing,
    /// Every unit performed, the perform not yet returned (held there when `hang` is set).
    Performed,
    /// Inside the record transaction, before its statements.
    Recording,
}

/// When each perform started and ended, by job.
pub type Spans = Arc<Mutex<Vec<(i64, Instant, Option<Instant>)>>>;

/// What the claim took.
#[derive(Debug, Clone)]
pub struct Claimed {
    pub token: String,
    pub units: Vec<i64>,
}

/// One performed unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub unit: i64,
    pub key: String,
    /// What the receiver answered: test text that must never reach a log.
    pub reply: String,
}

/// How the fake behaves; every field has a neutral default (claim and record at once, perform each
/// unit at once, finish `Done` when every claimed unit was performed, else `Later(0)`).
#[derive(Clone, Default)]
pub struct Plan {
    /// How long the claim transaction stays open after its statements.
    pub claim_hold: Duration,
    /// How long each unit takes.
    pub per_unit: Duration,
    /// Starts units after the soft deadline too (a misbehaving perform the hard stop must end).
    pub ignore_soft: bool,
    /// After the last unit, the perform waits forever (until dropped).
    pub hang: bool,
    /// Every perform waits for this before its first unit (concurrency tests).
    pub gate: Option<Arc<Notify>>,
    /// The record of attempt 1 waits for this before writing.
    pub record_gate: Option<Arc<Notify>>,
    /// The first this many records answer `Later(0)` whatever was performed.
    pub laters: usize,
    /// Records of this attempt fail with `Retry`.
    pub failing_record: Option<i64>,
    /// The reply text each unit gets.
    pub reply: String,
    /// `Later` with this wait instead of `Done`.
    pub wait: Option<Duration>,
    /// The first this many record calls panic.
    pub panicking_records: usize,
    /// The claim takes its units, then asks to wait this long (`Failure::Later`, #703).
    pub claim_later: Option<Duration>,
    /// Every record asks to wait (`Failure::Later`), which counts as a retry after a perform.
    pub record_later: bool,
}

/// The fake effect handler.
#[derive(Clone)]
pub struct Units {
    pub plan: Plan,
    /// Every unit performed, in order, with its key.
    pub sent: Arc<Mutex<Vec<Sent>>>,
    /// Rows each record matched under its token, per record.
    pub recorded: Arc<Mutex<Vec<u64>>>,
    /// Performs under way now, and the most at once.
    pub performing: Arc<AtomicUsize>,
    pub most: Arc<AtomicUsize>,
    /// Records so far.
    pub records: Arc<AtomicUsize>,
    /// Record calls so far, panicked ones included.
    pub record_calls: Arc<AtomicUsize>,
    pub phase: Arc<watch::Sender<Phase>>,
    /// When each perform started and ended, by job.
    pub spans: Spans,
    /// The principal each caller-carrying job carried (the fake `Callers` loads user ids).
    pub callers: Arc<Mutex<Vec<Option<i64>>>>,
}

impl Units {
    pub fn new(plan: Plan) -> Self {
        Self {
            plan,
            sent: Arc::default(),
            recorded: Arc::default(),
            performing: Arc::default(),
            most: Arc::default(),
            records: Arc::default(),
            record_calls: Arc::default(),
            phase: Arc::new(watch::Sender::new(Phase::Idle)),
            spans: Arc::default(),
            callers: Arc::default(),
        }
    }

    pub fn sent(&self) -> Vec<Sent> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn recorded(&self) -> Vec<u64> {
        self.recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn spans(&self) -> Vec<(i64, Instant, Option<Instant>)> {
        self.spans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn callers(&self) -> Vec<Option<i64>> {
        self.callers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Waits until the handler reaches `phase`.
    pub async fn reached(&self, phase: Phase) -> Result {
        let mut rx = self.phase.subscribe();
        tokio::time::timeout(Duration::from_secs(10), rx.wait_for(|p| *p == phase))
            .await
            .map_err(|_| format!("{phase:?} not reached"))??;
        Ok(())
    }

    async fn claim_units(&self, job: &Job, tx: &Tx) -> std::result::Result<Claimed, Failure> {
        let rows = tx
            .select_for_update(&Select {
                tenant: job.tenant,
                from: units(),
                columns: vec![col("id")],
                filter: Cond::And(vec![
                    Cond::Cmp {
                        col: col("job"),
                        op: CmpOp::Eq,
                        value: Value::Int(job.id),
                    },
                    Cond::Cmp {
                        col: col("done"),
                        op: CmpOp::Eq,
                        value: Value::Bool(false),
                    },
                ]),
                order: vec![OrderBy {
                    col: col("id"),
                    dir: Dir::Asc,
                    nulls_first: false,
                }],
                limit: Some(1000),
                offset: None,
            })
            .await?;
        let ids: Vec<i64> = rows
            .iter()
            .filter_map(|r| match r.first() {
                Some(Some(Value::Int(i))) => Some(*i),
                _ => None,
            })
            .collect();
        let token = format!("{}-{}", job.id, job.attempt);
        if !ids.is_empty() {
            tx.update(&Update {
                tenant: job.tenant,
                from: units(),
                columns: vec![ident("token")],
                computed: Vec::new(),
                rows: ids
                    .iter()
                    .map(|&id| (id, vec![Some(Value::Text(token.clone()))]))
                    .collect(),
                filter: Cond::True,
                old: Vec::new(),
                money: Vec::new(),
            })
            .await?;
        }
        Ok(Claimed { token, units: ids })
    }
}

/// Counts a perform down when it ends, also when it is dropped mid-way.
struct PerformGuard(Arc<AtomicUsize>, Spans, i64);

impl Drop for PerformGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
        let mut spans = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(span) = spans
            .iter_mut()
            .rev()
            .find(|s| s.0 == self.2 && s.2.is_none())
        {
            span.2 = Some(Instant::now());
        }
    }
}

impl EffectHandler for Units {
    type Claim = Claimed;
    type Outcome = Sent;

    fn claim<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Claiming<'a, Claimed> {
        Box::pin(async move {
            self.callers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(job.caller::<i64>().copied());
            let claimed = self.claim_units(job, tx).await?;
            if let Some(wait) = self.plan.claim_later {
                return Err(Failure::Later(wait));
            }
            self.phase.send_replace(Phase::Claiming);
            tokio::time::sleep(self.plan.claim_hold).await;
            Ok(claimed)
        })
    }

    fn perform<'a>(
        &'a self,
        job: &'a Job,
        claim: &'a Claimed,
        keys: EffectKeys,
        soft_deadline: Instant,
        sink: &'a OutcomeSink<Sent>,
    ) -> Performing<'a> {
        Box::pin(async move {
            if let Some(gate) = &self.plan.gate {
                gate.notified().await;
            }
            let now = self.performing.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            self.spans
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((job.id, Instant::now(), None));
            let _guard = PerformGuard(self.performing.clone(), self.spans.clone(), job.id);
            for &unit in &claim.units {
                if !self.plan.ignore_soft && Instant::now() >= soft_deadline {
                    break;
                }
                tokio::time::sleep(self.plan.per_unit).await;
                // The unit's own id: the same key on every run, whatever the claim took first.
                let sent = Sent {
                    unit,
                    key: keys.key(unit),
                    reply: self.plan.reply.clone(),
                };
                self.sent
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(sent.clone());
                sink.push(sent);
                self.phase.send_replace(Phase::Performing);
            }
            self.phase.send_replace(Phase::Performed);
            if self.plan.hang {
                std::future::pending::<()>().await;
            }
        })
    }

    fn record<'a>(
        &'a self,
        job: &'a Job,
        claim: &'a Claimed,
        outcomes: &'a [Sent],
        tx: &'a Tx,
    ) -> Recording<'a> {
        Box::pin(async move {
            self.phase.send_replace(Phase::Recording);
            let call = self.record_calls.fetch_add(1, Ordering::SeqCst);
            assert!(
                call >= self.plan.panicking_records,
                "record call {call} panicked"
            );
            if job.attempt == 1
                && let Some(gate) = &self.plan.record_gate
            {
                gate.notified().await;
            }
            if self.plan.record_later {
                return Err(Failure::Later(Duration::ZERO));
            }
            if self.plan.failing_record == Some(job.attempt) {
                return Err(Failure::Retry(format!(
                    "the record failed: {}",
                    self.plan.reply
                )));
            }
            let matched = if outcomes.is_empty() {
                0
            } else {
                tx.update(&Update {
                    tenant: job.tenant,
                    from: units(),
                    columns: vec![ident("done")],
                    computed: Vec::new(),
                    rows: outcomes
                        .iter()
                        .map(|o| (o.unit, vec![Some(Value::Bool(true))]))
                        .collect(),
                    filter: Cond::Cmp {
                        col: col("token"),
                        op: CmpOp::Eq,
                        value: Value::Text(claim.token.clone()),
                    },
                    old: Vec::new(),
                    money: Vec::new(),
                })
                .await?
            };
            self.recorded
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(matched);
            let n = self.records.fetch_add(1, Ordering::SeqCst);
            let finish = if n < self.plan.laters || outcomes.len() < claim.units.len() {
                Finish::Later(Duration::ZERO)
            } else if let Some(wait) = self.plan.wait {
                Finish::Later(wait)
            } else {
                Finish::Done
            };
            Ok(finish)
        })
    }
}

/// A fake principal reader: the users in `active` act, as their own id.
#[derive(Clone, Default)]
pub struct Active(pub Arc<Mutex<HashSet<i64>>>);

impl Callers for Active {
    fn load<'a>(&'a self, _db: &'a Db, _tenant: TenantId, user: i64) -> Loading<'a> {
        let acts = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&user);
        Box::pin(async move { Ok(acts.then(|| Acting::new(user))) })
    }
}
