//! Writes per principal (docs/decisions.md section 8 "Writes per principal"; CLAUDE.md rules 18 to
//! 20): within a tenant each principal holds a write allowance, so no one user, key or portal account
//! takes its tenant's writers.
//!
//! Each `(tenant, actor, lane)` has a token bucket of `burst` tokens refilled evenly over a minute
//! ([`PERIOD`]): the interactive lane at `per_minute` (a key at its own), the job lane at
//! `job_per_minute`. [`Allowance::take`] needs `cost` whole tokens (at least one) and takes them, or
//! answers the wait and takes nothing; [`Allowance::settle`] charges what the work cost once it is
//! known, never refusing: a bucket may go down to minus one burst, and what lies past that floor is
//! answered as unbilled. A settle may also give tokens back (a job page's unspent reserve), never
//! above the burst.
//!
//! Memory is bounded, and admission never refuses for room:
//!
//! - Each tenant has two maps, staff (users and keys, at most `tenant_staff` buckets) and portal
//!   (accounts, at most `tenant_portal`), and every tenant shares the global bound `principals`
//!   (buckets and ledgers together).
//! - A bucket evicted in debt adds its debt to one of [`LEDGER_SLOTS`] slots of its tenant's and
//!   class's ledger, picked by a keyed hash of the actor and lane; a slot is floored at minus one
//!   burst and refills like a bucket, and a new bucket starts at the burst less its slot's debt, so
//!   churning new principals sheds no debt. A ledger counts as one entry and goes once every slot
//!   refilled.
//! - Room is made in order: a class at its cap evicts its own least recently used bucket; with the
//!   global bound full, a tenant above its fair share evicts its own from its larger class, and a
//!   tenant at or below it evicts from the largest holder above the share, from that holder's larger
//!   class (the largest holder from an ordered `(count, tenant)` set, in O(log tenants)). The share is
//!   the bound divided by the tenants holding entries, at least one and at most both caps together.
//! - So a principal of tenant V is refused only by its own bucket or by V's own ledger slot: another
//!   tenant evicts V's buckets only while V is above its share, and such an eviction either drops a
//!   full bucket (the principal starts full) or moves V's debt into V's own ledger.
//!
//! Buckets nobody took from for long enough to refill are dropped, a few per call, oldest first, so a
//! map empties once its traffic ends.
//!
//! ponytail: per process only, like the sign-in limiter: N instances allow N times the rate, and
//! tenant-affine routing keeps a tenant's principals on one instance in the common case
//! (docs/decisions.md section 12 "Load balancer").

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;

/// The period every allowance refills its burst over.
pub const PERIOD: Duration = Duration::from_mins(1);

/// The slots of one ledger (per tenant and class).
pub const LEDGER_SLOTS: usize = 16;

/// The fewest entries the global bound and each class cap hold.
pub const MIN_ENTRIES: usize = 4;

/// The most refilled buckets one call drops from the class it touches (more than a call adds).
const EXPIRE_PER_CALL: usize = 4;

/// Who writes: the principal an allowance belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    /// A signed-in user (every AI path and every key of the `mcp` channel bill their user).
    User(i64),
    /// An API key of the `api` channel, by its public id, at its own `per_minute` (decisions 7.9).
    Key { id: [u8; 12], per_minute: u32 },
    /// A portal account (decisions 7.23).
    Portal(i64),
}

impl Actor {
    fn who(self) -> Who {
        match self {
            Self::User(id) => Who::User(id),
            Self::Key { id, .. } => Who::Key(id),
            Self::Portal(id) => Who::Portal(id),
        }
    }

    fn class(self) -> Class {
        match self {
            Self::User(_) | Self::Key { .. } => Class::Staff,
            Self::Portal(_) => Class::Portal,
        }
    }
}

/// Which allowance of an actor work spends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    /// Requests, tool calls and proposal applies.
    Interactive,
    /// Pages of jobs the actor started.
    Job,
}

/// The two maps of a tenant: staff (users and keys) and portal (accounts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Staff,
    Portal,
}

/// The allowance's settings (`ZN_WRITES_PER_MINUTE`, `ZN_WRITE_JOB_PER_MINUTE`,
/// `ZN_WRITE_PRINCIPALS`, `ZN_WRITE_TENANT_STAFF`, `ZN_WRITE_TENANT_PORTAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllowanceSettings {
    /// The interactive lane's burst per minute (a key's own `per_minute` replaces it).
    pub per_minute: u32,
    /// The job lane's burst per minute.
    pub job_per_minute: u32,
    /// The entries (buckets and ledgers) every tenant together holds at most.
    pub principals: usize,
    /// The staff buckets one tenant holds at most.
    pub tenant_staff: usize,
    /// The portal buckets one tenant holds at most.
    pub tenant_portal: usize,
}

impl Default for AllowanceSettings {
    fn default() -> Self {
        Self {
            per_minute: 1_200,
            job_per_minute: 6_000,
            principals: 100_000,
            tenant_staff: 10_000,
            tenant_portal: 10_000,
        }
    }
}

/// What the allowance holds and did since start (rule 20; `zn_write_allowance_*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllowanceStats {
    /// Staff buckets held now.
    pub staff: u64,
    /// Portal buckets held now.
    pub portal: u64,
    /// Ledgers held now.
    pub ledgers: u64,
    /// Staff buckets evicted full or above zero, and evicted in debt.
    pub staff_evicted_clear: u64,
    pub staff_evicted_debt: u64,
    /// Portal buckets evicted full or above zero, and evicted in debt.
    pub portal_evicted_clear: u64,
    pub portal_evicted_debt: u64,
}

/// A bucket's identity inside its tenant and class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Who {
    User(i64),
    Key([u8; 12]),
    Portal(i64),
}

type Key = (Who, Lane);

/// Tokens refilled per second for `burst` a period.
fn refill(burst: u32) -> f64 {
    f64::from(burst) / PERIOD.as_secs_f64()
}

/// One bucket: its tokens at `at`, its burst, and when it was last used on its map's clock.
#[derive(Debug, Clone, Copy)]
struct Slot {
    balance: f64,
    at: Instant,
    burst: u32,
    used: u64,
}

impl Slot {
    fn level(&self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        (self.balance + elapsed * refill(self.burst)).min(f64::from(self.burst))
    }
}

/// One ledger slot: its level as a share of a burst, from minus one to zero, at `at`.
#[derive(Debug, Clone, Copy)]
struct Debt {
    level: f64,
    at: Instant,
}

impl Debt {
    /// Refills a whole burst a period, like a bucket.
    fn level(&self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        (self.level + elapsed / PERIOD.as_secs_f64()).min(0.0)
    }
}

/// The debts of a tenant's evicted buckets of one class.
#[derive(Debug)]
struct Ledger {
    slots: [Debt; LEDGER_SLOTS],
}

impl Ledger {
    fn new(now: Instant) -> Self {
        Self {
            slots: [Debt {
                level: 0.0,
                at: now,
            }; LEDGER_SLOTS],
        }
    }

    fn refilled(&self, now: Instant) -> bool {
        self.slots.iter().all(|d| d.level(now) >= 0.0)
    }
}

/// One class of one tenant: its buckets in least recently used order and its ledger.
#[derive(Debug, Default)]
struct Map {
    buckets: HashMap<Key, Slot>,
    order: BTreeMap<u64, Key>,
    ledger: Option<Box<Ledger>>,
}

impl Map {
    fn entries(&self) -> usize {
        self.buckets.len() + usize::from(self.ledger.is_some())
    }

    /// Gives back the room of a map that shrank to a quarter of what it holds room for (a tenant
    /// others evicted from), so memory follows the entries held, not the most a tenant ever held.
    /// Amortized: a map shrinks to twice its entries, so it grows or shrinks again only after as
    /// many changes as it holds.
    fn shrink(&mut self) {
        let len = self.buckets.len();
        if self.buckets.capacity() > 64 && len < self.buckets.capacity() / 4 {
            self.buckets.shrink_to(len * 2);
        }
    }
}

#[derive(Debug, Default)]
struct Tenant {
    staff: Map,
    portal: Map,
}

impl Tenant {
    fn map(&mut self, class: Class) -> &mut Map {
        match class {
            Class::Staff => &mut self.staff,
            Class::Portal => &mut self.portal,
        }
    }

    fn entries(&self) -> usize {
        self.staff.entries() + self.portal.entries()
    }

    /// The class with more buckets (portal on a tie), `None` when neither holds one.
    fn larger(&self) -> Option<Class> {
        match (self.staff.buckets.len(), self.portal.buckets.len()) {
            (0, 0) => None,
            (s, p) if s > p => Some(Class::Staff),
            _ => Some(Class::Portal),
        }
    }
}

/// Everything behind the one lock.
struct State {
    settings: AllowanceSettings,
    tenants: HashMap<TenantId, Tenant>,
    /// Buckets and ledgers of every tenant.
    entries: usize,
    /// Every tenant holding entries, by its count.
    holders: BTreeSet<(usize, i64)>,
    clock: u64,
    stats: AllowanceStats,
}

impl State {
    fn cap(&self, class: Class) -> usize {
        match class {
            Class::Staff => self.settings.tenant_staff,
            Class::Portal => self.settings.tenant_portal,
        }
    }

    fn count(&self, tenant: TenantId) -> usize {
        self.tenants.get(&tenant).map_or(0, Tenant::entries)
    }

    /// Runs `change` on `tenant`'s entry and keeps the global count, the holder set and the stats in
    /// step with what it changed; a tenant left with nothing is dropped.
    fn change<R>(&mut self, tenant: TenantId, change: impl FnOnce(&mut Tenant) -> R) -> R {
        let t = self.tenants.entry(tenant).or_default();
        let (before, staff, portal, ledgers) = (
            t.entries(),
            t.staff.buckets.len(),
            t.portal.buckets.len(),
            usize::from(t.staff.ledger.is_some()) + usize::from(t.portal.ledger.is_some()),
        );
        let out = change(t);
        t.staff.shrink();
        t.portal.shrink();
        let after = t.entries();
        let delta = |a: usize, b: usize, total: &mut u64| {
            let (a, b) = (u64::try_from(a).unwrap_or(0), u64::try_from(b).unwrap_or(0));
            *total = total.saturating_add(a).saturating_sub(b);
        };
        delta(t.staff.buckets.len(), staff, &mut self.stats.staff);
        delta(t.portal.buckets.len(), portal, &mut self.stats.portal);
        delta(
            usize::from(t.staff.ledger.is_some()) + usize::from(t.portal.ledger.is_some()),
            ledgers,
            &mut self.stats.ledgers,
        );
        if before != after {
            self.holders.remove(&(before, tenant.0));
            self.entries = (self.entries + after).saturating_sub(before);
            if after == 0 {
                self.tenants.remove(&tenant);
            } else {
                self.holders.insert((after, tenant.0));
            }
        } else if after == 0 {
            self.tenants.remove(&tenant);
        }
        out
    }

    /// The fair share of the bound for `tenant`: the bound over the tenants holding entries (with
    /// `tenant`), at least one and at most both class caps together.
    fn share(&self, tenant: TenantId) -> usize {
        let holders = self.holders.len() + usize::from(!self.tenants.contains_key(&tenant));
        let most = self.settings.tenant_staff + self.settings.tenant_portal;
        (self.settings.principals / holders.max(1)).clamp(1, most.max(1))
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Evicts the least recently used bucket of `tenant`'s `class`, its debt into the ledger.
    /// `false` when that class holds no bucket.
    fn evict(
        &mut self,
        tenant: TenantId,
        class: Class,
        hasher: &RandomState,
        now: Instant,
    ) -> bool {
        let evicted = self.change(tenant, |t| {
            let map = t.map(class);
            let (_, key) = map.order.pop_first()?;
            let slot = map.buckets.remove(&key)?;
            let level = slot.level(now);
            if level >= 0.0 {
                return Some(false);
            }
            let ledger = map.ledger.get_or_insert_with(|| Box::new(Ledger::new(now)));
            let i = slot_of(hasher, key);
            let debt = &mut ledger.slots[i];
            debt.level = (debt.level(now) + level / f64::from(slot.burst.max(1))).max(-1.0);
            debt.at = now;
            Some(true)
        });
        let Some(debt) = evicted else {
            return false;
        };
        let counter = match (class, debt) {
            (Class::Staff, false) => &mut self.stats.staff_evicted_clear,
            (Class::Staff, true) => &mut self.stats.staff_evicted_debt,
            (Class::Portal, false) => &mut self.stats.portal_evicted_clear,
            (Class::Portal, true) => &mut self.stats.portal_evicted_debt,
        };
        *counter += 1;
        true
    }

    /// Makes room for one more bucket of `tenant`'s `class` (A5's order), never refusing.
    fn make_room(&mut self, tenant: TenantId, class: Class, hasher: &RandomState, now: Instant) {
        // Each turn removes a bucket or a ledger; a ledger is made at most once per class, so this
        // ends within the entries held plus two.
        loop {
            let in_class = self.tenants.get(&tenant).map_or(0, |t| match class {
                Class::Staff => t.staff.buckets.len(),
                Class::Portal => t.portal.buckets.len(),
            });
            if in_class >= self.cap(class) {
                self.evict(tenant, class, hasher, now);
                continue;
            }
            if self.entries < self.settings.principals {
                return;
            }
            let share = self.share(tenant);
            let own = self.count(tenant);
            // The tenant itself when above its share, else the largest other holder above it: the
            // walk stops at the first holder at or below the share, so it never visits them all.
            let victim = if own > share {
                Some(tenant)
            } else {
                self.holders
                    .iter()
                    .rev()
                    .take_while(|(n, _)| *n > share)
                    .find(|(_, t)| *t != tenant.0)
                    .map(|(_, t)| TenantId(*t))
            };
            // Nobody above the share with a bucket (every holder at it exactly): the tenant's own
            // bucket first, else the largest holder's.
            let victim = victim
                .and_then(|v| Some((v, self.class_to_evict(v, tenant, class)?)))
                .or_else(|| Some((tenant, self.class_to_evict(tenant, tenant, class)?)));
            if let Some((v, from)) = victim {
                self.evict(v, from, hasher, now);
                continue;
            }
            // Another holder's bucket before any ledger, so no debt is forgiven while a bucket can
            // go. Reached only when every holder is at the share and the tenant holds no bucket;
            // holders without a bucket hold only ledgers (two entries at most), so the walk passes
            // only those.
            let other = self
                .holders
                .iter()
                .rev()
                .map(|(_, t)| TenantId(*t))
                .filter(|t| *t != tenant)
                .find_map(|t| Some((t, self.class_to_evict(t, tenant, class)?)));
            if let Some((v, from)) = other {
                self.evict(v, from, hasher, now);
                continue;
            }
            // Only ledgers are left (each refills within a period): the largest other holder's goes,
            // never the asking tenant's own, so admission still never refuses for room. With none
            // (the tenant's own ledgers are the whole bound, below `MIN_ENTRIES`) there is room.
            let Some(v) = self
                .holders
                .iter()
                .rev()
                .map(|(_, t)| TenantId(*t))
                .find(|t| *t != tenant)
            else {
                return;
            };
            self.change(v, |t| {
                if t.portal.ledger.take().is_none() {
                    t.staff.ledger = None;
                }
            });
        }
    }

    /// The class of `victim`'s to evict a bucket from for a new bucket of `tenant`'s `class`: the
    /// requested class first when the victim is the tenant itself (a portal account never evicts its
    /// tenant's staff while portal buckets are left), else the larger class; `None` without a bucket.
    fn class_to_evict(&self, victim: TenantId, tenant: TenantId, class: Class) -> Option<Class> {
        let t = self.tenants.get(&victim)?;
        let held = |c: Class| match c {
            Class::Staff => !t.staff.buckets.is_empty(),
            Class::Portal => !t.portal.buckets.is_empty(),
        };
        if victim == tenant && held(class) {
            return Some(class);
        }
        t.larger()
    }

    /// Drops up to [`EXPIRE_PER_CALL`] refilled buckets from the front of `tenant`'s `class`, and its
    /// ledger once every slot refilled.
    fn expire(&mut self, tenant: TenantId, class: Class, now: Instant) {
        if !self.tenants.contains_key(&tenant) {
            return;
        }
        self.change(tenant, |t| {
            let map = t.map(class);
            for _ in 0..EXPIRE_PER_CALL {
                let Some((&used, key)) = map.order.first_key_value() else {
                    break;
                };
                let full = map
                    .buckets
                    .get(key)
                    .is_none_or(|s| s.level(now) >= f64::from(s.burst));
                if !full {
                    break;
                }
                if let Some(key) = map.order.remove(&used) {
                    map.buckets.remove(&key);
                }
            }
            if map.ledger.as_ref().is_some_and(|l| l.refilled(now)) {
                map.ledger = None;
            }
        });
    }

    /// The level of `key`'s bucket at `now`, or where a new one starts: the burst less its ledger
    /// slot's debt.
    fn level(
        &self,
        tenant: TenantId,
        class: Class,
        key: Key,
        burst: u32,
        hasher: &RandomState,
        now: Instant,
    ) -> f64 {
        let Some(t) = self.tenants.get(&tenant) else {
            return f64::from(burst);
        };
        let map = match class {
            Class::Staff => &t.staff,
            Class::Portal => &t.portal,
        };
        if let Some(slot) = map.buckets.get(&key) {
            return slot.level(now);
        }
        let debt = map
            .ledger
            .as_ref()
            .map_or(0.0, |l| l.slots[slot_of(hasher, key)].level(now));
        f64::from(burst) * (1.0 + debt)
    }

    /// Stores `tokens` for `key` at `now`, making room first for a new key.
    #[allow(clippy::too_many_arguments)]
    fn put(
        &mut self,
        tenant: TenantId,
        class: Class,
        key: Key,
        burst: u32,
        tokens: f64,
        hasher: &RandomState,
        now: Instant,
    ) {
        let held = self
            .tenants
            .get_mut(&tenant)
            .is_some_and(|t| t.map(class).buckets.contains_key(&key));
        if !held {
            self.make_room(tenant, class, hasher, now);
        }
        let used = self.tick();
        self.change(tenant, |t| {
            let map = t.map(class);
            // `now` was read before the lock: never move a bucket's time backwards.
            let at = map.buckets.get(&key).map_or(now, |old| now.max(old.at));
            let slot = Slot {
                balance: tokens,
                at,
                burst,
                used,
            };
            if let Some(old) = map.buckets.insert(key, slot) {
                map.order.remove(&old.used);
            }
            map.order.insert(used, key);
        });
    }

    /// Marks `key` used now, if it has a bucket.
    fn touch(&mut self, tenant: TenantId, class: Class, key: Key) {
        let used = self.tick();
        if let Some(t) = self.tenants.get_mut(&tenant) {
            let map = t.map(class);
            if let Some(slot) = map.buckets.get_mut(&key) {
                map.order.remove(&slot.used);
                slot.used = used;
                map.order.insert(used, key);
            }
        }
    }
}

/// The ledger slot of `key`: a keyed hash, so nobody can choose actors that share a slot on purpose.
fn slot_of(hasher: &RandomState, key: Key) -> usize {
    // The remainder is below `LEDGER_SLOTS`, so it fits.
    #[allow(clippy::cast_possible_truncation)]
    let slot = (hasher.hash_one(key) % LEDGER_SLOTS as u64) as usize;
    slot
}

/// The write allowances of the process, shared by every request and job.
pub struct Allowance {
    state: Mutex<State>,
    /// The ledger slots' keyed hash, drawn once per allowance from the operating system.
    hasher: RandomState,
    /// Takes refused since start.
    refused: AtomicU64,
}

impl std::fmt::Debug for Allowance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Allowance").finish_non_exhaustive()
    }
}

impl Allowance {
    /// The allowances of `settings`; the bound and each cap at least [`MIN_ENTRIES`], each cap at most
    /// the bound, and every burst at least one.
    #[must_use]
    pub fn new(settings: AllowanceSettings) -> Self {
        let principals = settings.principals.max(MIN_ENTRIES);
        let settings = AllowanceSettings {
            per_minute: settings.per_minute.max(1),
            job_per_minute: settings.job_per_minute.max(1),
            principals,
            tenant_staff: settings.tenant_staff.clamp(MIN_ENTRIES, principals),
            tenant_portal: settings.tenant_portal.clamp(MIN_ENTRIES, principals),
        };
        Self {
            state: Mutex::new(State {
                settings,
                tenants: HashMap::new(),
                entries: 0,
                holders: BTreeSet::new(),
                clock: 0,
                stats: AllowanceStats::default(),
            }),
            hasher: RandomState::new(),
            refused: AtomicU64::new(0),
        }
    }

    /// The settings in force (after [`Allowance::new`]'s bounds).
    #[must_use]
    pub fn settings(&self) -> AllowanceSettings {
        self.lock().settings
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The burst of `actor` on `lane`.
    fn burst(settings: &AllowanceSettings, actor: Actor, lane: Lane) -> u32 {
        match (lane, actor) {
            (Lane::Job, _) => settings.job_per_minute,
            (Lane::Interactive, Actor::Key { per_minute, .. }) => per_minute.max(1),
            (Lane::Interactive, _) => settings.per_minute,
        }
    }

    /// Takes `cost` tokens (at least one) from `actor`'s `lane` in `tenant` at `now`, when it holds
    /// that many.
    ///
    /// # Errors
    /// How long until it does; nothing is taken then, and no bucket is made for a new actor.
    pub fn take(
        &self,
        tenant: TenantId,
        actor: Actor,
        lane: Lane,
        cost: u32,
        now: Instant,
    ) -> Result<(), Duration> {
        let cost = f64::from(cost.max(1));
        let (class, key) = (actor.class(), (actor.who(), lane));
        let mut s = self.lock();
        let burst = Self::burst(&s.settings, actor, lane);
        s.expire(tenant, class, now);
        let level = s.level(tenant, class, key, burst, &self.hasher, now);
        if level < cost {
            // Kept fresh, so a full map evicts the buckets nobody uses before this one.
            s.touch(tenant, class, key);
            drop(s);
            self.refused.fetch_add(1, Ordering::Relaxed);
            let wait = (cost - level) / refill(burst);
            return Err(Duration::try_from_secs_f64(wait).unwrap_or(PERIOD));
        }
        s.put(tenant, class, key, burst, level - cost, &self.hasher, now);
        Ok(())
    }

    /// Charges `tokens` to `actor`'s `lane` in `tenant` at `now` (a negative count gives tokens back,
    /// never above the burst). Never refuses: the bucket goes down to minus one burst at most, and
    /// the tokens past that floor are answered, unbilled.
    pub fn settle(
        &self,
        tenant: TenantId,
        actor: Actor,
        lane: Lane,
        tokens: i64,
        now: Instant,
    ) -> f64 {
        if tokens == 0 {
            return 0.0;
        }
        let (class, key) = (actor.class(), (actor.who(), lane));
        let mut s = self.lock();
        let burst = Self::burst(&s.settings, actor, lane);
        let level = s.level(tenant, class, key, burst, &self.hasher, now);
        // Exact up to 2^53 tokens, far above any charge.
        #[allow(clippy::cast_precision_loss)]
        let after = level - tokens as f64;
        let floor = -f64::from(burst);
        let unbilled = (floor - after).max(0.0);
        let after = after.clamp(floor, f64::from(burst));
        s.put(tenant, class, key, burst, after, &self.hasher, now);
        unbilled
    }

    /// The tokens `actor`'s `lane` in `tenant` holds at `now` (a new actor's start when it has no
    /// bucket); reads only, changes nothing.
    #[must_use]
    pub fn tokens(&self, tenant: TenantId, actor: Actor, lane: Lane, now: Instant) -> f64 {
        let (class, key) = (actor.class(), (actor.who(), lane));
        let s = self.lock();
        let burst = Self::burst(&s.settings, actor, lane);
        s.level(tenant, class, key, burst, &self.hasher, now)
    }

    /// The takes refused since start.
    #[must_use]
    pub fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// What the allowance holds now and evicted since start.
    #[must_use]
    pub fn stats(&self) -> AllowanceStats {
        self.lock().stats
    }

    /// Entries (buckets and ledgers) held now, every tenant together.
    #[must_use]
    pub fn entries(&self) -> usize {
        self.lock().entries
    }

    /// Entries `tenant` holds now.
    #[must_use]
    pub fn entries_of(&self, tenant: TenantId) -> usize {
        self.lock().count(tenant)
    }
}

#[cfg(test)]
mod tests;
