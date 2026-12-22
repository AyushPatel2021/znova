//! Password rules and Argon2id hashing (docs/decisions.md section 7).
//!
//! - Parameters never go below the floor `m = 19456 KiB, t = 2, p = 1`; [`HashParams::calibrate`] raises
//!   them until one hash takes a target time on this machine.
//! - Hashing is CPU- and memory-heavy, so it runs on the blocking pool behind a fair semaphore
//!   ([`zn_fair::Fair`], audit 3.4): at most `concurrency` hashes at once and at most `per_tenant` of
//!   them for one tenant, so a sign-in flood on one tenant (unknown logins hash a dummy) cannot take
//!   every slot. A caller that waits longer than `wait` gets `ZN-A505` when every slot was busy, or
//!   `ZN-A532` when its tenant held its share, instead of queueing without bound. The permit travels
//!   with the blocking task, so a cancelled request cannot push the count above the limit.
//! - Verifying an unknown login hashes against a dummy hash, so its timing matches a known one.
//! - New passwords follow NIST SP 800-63B: at least 15 code points when the password is the only
//!   factor, 8 with a second factor, at most 256, any characters; then the strength rules of
//!   [`crate::strength`] (context words, runs) and the breached list ([`crate::breached`]), whose
//!   lookup runs in the same hash slot as the hash ([`Slot`]).

use std::sync::Arc;
use std::time::{Duration, Instant};

use argon2::password_hash::Error as PhcError;
use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use zn_fair::{Busy, Fair, FairStats};
use zn_sql::query::TenantId;

use crate::error::{AuthError, PasswordRule};

/// Fewest code points of a password that is the only factor.
pub const MIN_CHARS: usize = 15;
/// Fewest code points of a password used with a second factor.
pub const MIN_CHARS_WITH_SECOND_FACTOR: usize = 8;
/// Most code points of any password.
pub const MAX_CHARS: usize = 256;

/// Most memory [`HashParams::calibrate`] chooses (256 MiB).
const CALIBRATE_MAX_KIB: u32 = 256 * 1024;
/// Most memory accepted at all (1 GiB), so a typo cannot take the machine down.
const MAX_KIB: u32 = 1024 * 1024;
/// Most iterations accepted.
const MAX_ITERATIONS: u32 = 64;
/// Most lanes accepted.
const MAX_PARALLELISM: u32 = 16;
/// Bytes of random salt per hash.
const SALT_BYTES: usize = 16;

/// Argon2id cost parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HashParams {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl HashParams {
    /// The lowest parameters ever used (`m = 19456 KiB, t = 2, p = 1`).
    pub const FLOOR: Self = Self {
        memory_kib: 19_456,
        iterations: 2,
        parallelism: 1,
    };

    /// # Errors
    /// `ZN-A518` below the floor, above 1 GiB or 64 iterations, or a parallelism other than 1 to 16.
    pub fn validate(self) -> Result<Self, AuthError> {
        if self.memory_kib < Self::FLOOR.memory_kib || self.memory_kib > MAX_KIB {
            return Err(AuthError::Config("hash memory_kib"));
        }
        if self.iterations < Self::FLOOR.iterations || self.iterations > MAX_ITERATIONS {
            return Err(AuthError::Config("hash iterations"));
        }
        if !(1..=MAX_PARALLELISM).contains(&self.parallelism) {
            return Err(AuthError::Config("hash parallelism"));
        }
        Ok(self)
    }

    fn argon2(self) -> Result<Argon2<'static>, AuthError> {
        let params = Params::new(self.memory_kib, self.iterations, self.parallelism, None)
            .map_err(|e| AuthError::Hash(e.to_string()))?;
        Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }

    /// The parameters whose single hash takes at least `target` here: memory doubles up to 256 MiB
    /// first, then iterations grow up to 64. Never below the floor. Run once at startup.
    ///
    /// # Errors
    /// `ZN-A513` when hashing fails, `ZN-A516` when the random source fails.
    pub fn calibrate(target: Duration) -> Result<Self, AuthError> {
        Self::calibrate_with(target, |params| {
            let started = Instant::now();
            hash_with(params, "calibration password")?;
            Ok(started.elapsed())
        })
    }

    /// [`HashParams::calibrate`] with the timing of one hash supplied by `measure`.
    fn calibrate_with(
        target: Duration,
        mut measure: impl FnMut(Self) -> Result<Duration, AuthError>,
    ) -> Result<Self, AuthError> {
        let mut params = Self::FLOOR;
        loop {
            if measure(params)? >= target {
                return Ok(params);
            }
            if params.memory_kib < CALIBRATE_MAX_KIB {
                params.memory_kib = (params.memory_kib * 2).min(CALIBRATE_MAX_KIB);
            } else if params.iterations < MAX_ITERATIONS {
                params.iterations += 1;
            } else {
                return Ok(params);
            }
        }
    }
}

/// What a new password is checked against besides itself: the words of its account and site
/// (docs/decisions.md 7.9 "Strength, our own code").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context<'a> {
    /// The login the password goes with.
    pub login: &'a str,
    /// The tenant's host the password is set on, when the path knows it.
    pub host: Option<&'a str>,
}

/// Checks a new password against the length rules, then the strength rules.
///
/// # Errors
/// `ZN-A509` when it is too short or too long; `ZN-A621` when it is built around a context word or
/// of repeated or sequential characters.
pub fn check_new(
    password: &str,
    second_factor: bool,
    context: &Context<'_>,
) -> Result<(), AuthError> {
    let min = if second_factor {
        MIN_CHARS_WITH_SECOND_FACTOR
    } else {
        MIN_CHARS
    };
    // Bounded count: an enormous input stops counting at the maximum.
    let chars = password.chars().take(MAX_CHARS + 1).count();
    if chars < min {
        return Err(AuthError::WeakPassword(PasswordRule::TooShort { min }));
    }
    if chars > MAX_CHARS {
        return Err(AuthError::WeakPassword(PasswordRule::TooLong {
            max: MAX_CHARS,
        }));
    }
    crate::strength::check(password, min, context)
}

/// One Argon2id hash in PHC string form, with a fresh random salt.
fn hash_with(params: HashParams, password: &str) -> Result<String, AuthError> {
    let mut salt = [0_u8; SALT_BYTES];
    getrandom::fill(&mut salt).map_err(|_| AuthError::Random)?;
    let hash = params
        .argon2()?
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map_err(|e| AuthError::Hash(e.to_string()))?;
    Ok(hash.to_string())
}

/// `Ok(true)` when `password` matches the PHC string `stored`. A stored hash whose own parameters
/// exceed the accepted maximum is refused before any work, so a tampered row cannot exhaust memory.
fn verify_with(params: HashParams, password: &str, stored: &str) -> Result<bool, AuthError> {
    let hash = PasswordHash::new(stored).map_err(|e| AuthError::Hash(e.to_string()))?;
    let own = Params::try_from(&hash).map_err(|e| AuthError::Hash(e.to_string()))?;
    if own.m_cost() > MAX_KIB || own.t_cost() > MAX_ITERATIONS || own.p_cost() > MAX_PARALLELISM {
        return Err(AuthError::Hash(
            "stored hash parameters above the accepted maximum".to_owned(),
        ));
    }
    match params.argon2()?.verify_password(password.as_bytes(), &hash) {
        Ok(()) => Ok(true),
        Err(PhcError::PasswordInvalid) => Ok(false),
        Err(e) => Err(AuthError::Hash(e.to_string())),
    }
}

/// The result of checking a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verdict {
    pub matches: bool,
    /// The password matched a hash made with weaker parameters: store a fresh hash.
    pub rehash: bool,
}

/// Hashes and verifies passwords on the blocking pool, a bounded number at a time and a bounded
/// number per tenant.
#[derive(Clone)]
pub struct Hasher {
    params: HashParams,
    permits: Fair<TenantId>,
    wait: Duration,
    dummy: Arc<str>,
}

impl std::fmt::Debug for Hasher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hasher")
            .field("params", &self.params)
            .field("wait", &self.wait)
            .finish_non_exhaustive()
    }
}

impl Hasher {
    /// A hasher with `params`, at most `concurrency` hashes at once and `per_tenant` of them for one
    /// tenant (1 to `concurrency`), and callers waiting at most `wait` for a slot. Computes the
    /// dummy hash, so it takes one hash's time.
    ///
    /// # Errors
    /// `ZN-A518` invalid parameters, zero concurrency or a share outside 1 to `concurrency`,
    /// `ZN-A513`, `ZN-A516`.
    pub fn new(
        params: HashParams,
        concurrency: usize,
        per_tenant: usize,
        wait: Duration,
    ) -> Result<Self, AuthError> {
        let params = params.validate()?;
        let total = u32::try_from(concurrency)
            .ok()
            .filter(|n| *n > 0)
            .ok_or(AuthError::Config("hash concurrency"))?;
        let share = u32::try_from(per_tenant)
            .ok()
            .filter(|n| (1..=total).contains(n))
            .ok_or(AuthError::Config("hash per tenant"))?;
        let permits = Fair::new(total, share).map_err(|_| AuthError::Config("hash per tenant"))?;
        let mut seed = [0_u8; 32];
        getrandom::fill(&mut seed).map_err(|_| AuthError::Random)?;
        let dummy_password = crate::token::hex(&seed);
        let dummy = hash_with(params, &dummy_password)?;
        Ok(Self {
            params,
            permits,
            wait,
            dummy: dummy.into(),
        })
    }

    #[must_use]
    pub fn params(&self) -> HashParams {
        self.params
    }

    /// Slots in use, waiters and refusals per bound (rule 20).
    #[must_use]
    pub fn stats(&self) -> FairStats {
        self.permits.stats()
    }

    /// Waits for a slot of `tenant`'s share and gives it back at once: the same admission and the
    /// same refusals as a hash, without the work. Sign-in runs it for a locked account, so a
    /// saturated pool answers locked and unknown logins alike.
    ///
    /// # Errors
    /// `ZN-A505` or `ZN-A532`, as [`Hasher::hash`].
    pub async fn admit(&self, tenant: TenantId) -> Result<(), AuthError> {
        self.slot(tenant).await.map(drop)
    }

    async fn slot(&self, tenant: TenantId) -> Result<zn_fair::Share<TenantId>, AuthError> {
        self.permits
            .acquire(&tenant, 1, self.wait)
            .await
            .map_err(|busy| match busy {
                Busy::Total => AuthError::Busy,
                Busy::Key => AuthError::TenantBusy,
            })
    }

    /// Runs `work` on the blocking pool once a slot of `tenant`'s share is free.
    async fn run<T: Send + 'static>(
        &self,
        tenant: TenantId,
        work: impl FnOnce() -> Result<T, AuthError> + Send + 'static,
    ) -> Result<T, AuthError> {
        let permit = self.slot(tenant).await?;
        tokio::task::spawn_blocking(move || {
            let result = work();
            drop(permit);
            result
        })
        .await
        .map_err(|_| AuthError::Hash("the hashing task did not finish".to_owned()))?
    }

    /// A PHC string for `password` with the current parameters, hashed under `tenant`'s share. Does
    /// not check the length rules ([`check_new`] does).
    ///
    /// # Errors
    /// `ZN-A505` no free slot in time, `ZN-A532` the tenant's share stayed full, `ZN-A513`,
    /// `ZN-A516`.
    pub async fn hash(&self, tenant: TenantId, password: &str) -> Result<String, AuthError> {
        let params = self.params;
        let password = password.to_owned();
        self.run(tenant, move || hash_with(params, &password)).await
    }

    /// Checks `password` against `stored`, or against the dummy hash when there is no stored hash
    /// (unknown login) or the password is longer than any accepted one; both of those never match.
    /// Runs under `tenant`'s share, the dummy too.
    ///
    /// # Errors
    /// `ZN-A505` no free slot in time, `ZN-A532` the tenant's share stayed full, `ZN-A513` when
    /// `stored` is not a hash this crate can read.
    pub async fn verify(
        &self,
        tenant: TenantId,
        password: &str,
        stored: Option<&str>,
    ) -> Result<Verdict, AuthError> {
        let too_long = password.chars().take(MAX_CHARS + 1).count() > MAX_CHARS;
        let real = stored.filter(|_| !too_long).map(str::to_owned);
        let target = real.clone().unwrap_or_else(|| self.dummy.to_string());
        let candidate = if too_long {
            String::new()
        } else {
            password.to_owned()
        };
        let params = self.params;
        let matches = self
            .run(tenant, move || verify_with(params, &candidate, &target))
            .await?;
        let matches = matches && real.is_some();
        let rehash = matches && real.as_deref().is_some_and(|s| self.needs_rehash(s));
        Ok(Verdict { matches, rehash })
    }

    /// `true` when `stored` is not Argon2id version 19 with at least the current memory and
    /// iterations and the same parallelism, or cannot be read at all.
    #[must_use]
    pub fn needs_rehash(&self, stored: &str) -> bool {
        let Ok(hash) = PasswordHash::new(stored) else {
            return true;
        };
        if hash.algorithm.as_str() != argon2::ARGON2ID_IDENT.as_str()
            || hash.version != Some(Version::V0x13.into())
        {
            return true;
        }
        let Ok(p) = Params::try_from(&hash) else {
            return true;
        };
        p.m_cost() < self.params.memory_kib
            || p.t_cost() < self.params.iterations
            || p.p_cost() != self.params.parallelism
    }

    /// Holds `n` slots of `tenant`'s share, so a test can fill the pool without hashing.
    #[cfg(test)]
    pub(crate) fn hold(&self, tenant: TenantId, n: u32) -> Option<zn_fair::Share<TenantId>> {
        self.permits.try_acquire(&tenant, n).ok()
    }
}

// ── Slots shared by the steps of one password set or sign-in (decisions 7.9) ──

/// A slot of a tenant's hashing share, held across the blocking steps run in it (the breached
/// lookup and the hash of a password set; the verify and the lookup of a sign-in). Each step's task
/// holds a clone, so a step its caller stopped waiting for (a timeout) keeps the slot until it ends:
/// the count of running blocking work never passes the limit.
#[derive(Clone)]
pub(crate) struct Slot {
    /// Released when the last clone drops.
    _share: Arc<zn_fair::Share<TenantId>>,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Slot")
    }
}

/// Runs `work` on the blocking pool in `slot`.
pub(crate) async fn run_in<T: Send + 'static>(
    slot: &Slot,
    work: impl FnOnce() -> Result<T, AuthError> + Send + 'static,
) -> Result<T, AuthError> {
    let held = slot.clone();
    tokio::task::spawn_blocking(move || {
        let result = work();
        drop(held);
        result
    })
    .await
    .map_err(|_| AuthError::Hash("a task in a hashing slot did not finish".to_owned()))?
}

impl Hasher {
    /// A slot of `tenant`'s share for several steps.
    ///
    /// # Errors
    /// `ZN-A505` no free slot in time, `ZN-A532` the tenant's share stayed full.
    pub(crate) async fn slot_for(&self, tenant: TenantId) -> Result<Slot, AuthError> {
        self.slot(tenant).await.map(|s| Slot {
            _share: Arc::new(s),
        })
    }

    /// [`Hasher::hash`] in a slot already held.
    ///
    /// # Errors
    /// `ZN-A513`, `ZN-A516`.
    pub(crate) async fn hash_in(&self, slot: &Slot, password: &str) -> Result<String, AuthError> {
        let params = self.params;
        let password = password.to_owned();
        run_in(slot, move || hash_with(params, &password)).await
    }

    /// [`Hasher::verify`] of a stored hash in a slot already held.
    ///
    /// # Errors
    /// `ZN-A513` when `stored` is not a hash this crate can read.
    pub(crate) async fn verify_in(
        &self,
        slot: &Slot,
        password: &str,
        stored: &str,
    ) -> Result<Verdict, AuthError> {
        if password.chars().take(MAX_CHARS + 1).count() > MAX_CHARS {
            // Never matches; the same work as a real verify.
            let (params, dummy) = (self.params, self.dummy.to_string());
            run_in(slot, move || verify_with(params, "", &dummy)).await?;
            return Ok(Verdict {
                matches: false,
                rehash: false,
            });
        }
        let (params, candidate, target) = (self.params, password.to_owned(), stored.to_owned());
        let matches = run_in(slot, move || verify_with(params, &candidate, &target)).await?;
        let rehash = matches && self.needs_rehash(stored);
        Ok(Verdict { matches, rehash })
    }
}

#[cfg(test)]
mod tests;
