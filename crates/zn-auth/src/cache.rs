//! Principals cached per session (docs/decisions.md 7.1 "Principal cache", CLAUDE.md rule 17), so a
//! signed-in request that hits the cache sends nothing to the database before its handler runs.
//!
//! An entry is the session row and the principal read together for one token; it is served until the
//! earlier of `ttl` after that read and the session's own expiry, never longer. In this process the
//! entries go at once when the session ends (logout), its user's credential changes (password set,
//! sessions revoked) or the record API writes the principal or role model ([`Cache::forget_tenant`]).
//! Another process changing the same rows is bounded by `ttl`.
//!
//! A read racing a forget cannot store what it read: every forget of a live session (logout, a
//! credential change, a write to the principal or role model) moves a generation, and [`Cache::put`]
//! stores only when the generation is still the one [`Cache::generation`] gave before the read. A
//! token the database does not know, or whose principal is inactive, only drops its own key
//! ([`Cache::drop_token`]), whether it is presented or signed out: one map removal, no generation move, so a flood of unknown tokens can
//! neither hold the lock for long nor stop the cache storing for everyone else.
//!
//! The map holds at most `capacity` entries; when it is full, expired entries are pruned (at most
//! once per [`PRUNE_EVERY`]), and if it is still full the new entry is not stored (the request is
//! answered from the database as usual).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use zn_sql::query::TenantId;

use crate::Principal;
use crate::store::Session;
use crate::time::Micros;

/// Shortest time between two prunes of a full map, in microseconds (one second).
pub(crate) const PRUNE_EVERY: Micros = 1_000_000;

struct Entry {
    principal: Principal,
    session: Session,
    /// Served while `now` is before this.
    until: Micros,
}

pub(crate) struct Cache {
    ttl: Micros,
    capacity: usize,
    map: Mutex<Map>,
}

#[derive(Default)]
struct Map {
    /// By tenant and token hash.
    entries: HashMap<(i64, String), Entry>,
    /// Moves on every forget of a live session.
    generation: u64,
    /// When a full map was last pruned.
    pruned_at: Option<Micros>,
}

impl Cache {
    /// `ttl` zero stores nothing.
    pub(crate) fn new(ttl: Micros, capacity: usize) -> Self {
        Self {
            ttl,
            capacity,
            map: Mutex::new(Map::default()),
        }
    }

    fn map(&self) -> MutexGuard<'_, Map> {
        // A panic while holding the lock leaves a plain map, still valid.
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cached session and principal of `token_sha256`, while still served at `now`.
    pub(crate) fn get(
        &self,
        tenant: TenantId,
        token_sha256: &str,
        now: Micros,
    ) -> Option<(Session, Principal)> {
        let mut map = self.map();
        let key = (tenant.0, token_sha256.to_owned());
        match map.entries.get(&key) {
            Some(e) if now < e.until => Some((e.session, e.principal.clone())),
            Some(_) => {
                map.entries.remove(&key);
                None
            }
            None => None,
        }
    }

    /// The generation to hand to [`Cache::put`]; take it before reading the database.
    pub(crate) fn generation(&self) -> u64 {
        self.map().generation
    }

    /// Stores what was read from the database at `now`, unless something was forgotten since
    /// `generation` was taken.
    pub(crate) fn put(
        &self,
        tenant: TenantId,
        token_sha256: &str,
        (session, principal): (Session, Principal),
        generation: u64,
        now: Micros,
    ) {
        if self.ttl <= 0 {
            return;
        }
        let until = now.saturating_add(self.ttl).min(session.expires_at);
        let mut map = self.map();
        if map.generation != generation {
            return;
        }
        let key = (tenant.0, token_sha256.to_owned());
        if map.entries.len() >= self.capacity && !map.entries.contains_key(&key) {
            let due = map
                .pruned_at
                .is_none_or(|at| now.saturating_sub(at) >= PRUNE_EVERY);
            if due {
                map.entries.retain(|_, e| now < e.until);
                map.pruned_at = Some(now);
            }
            if map.entries.len() >= self.capacity {
                return;
            }
        }
        map.entries.insert(
            key,
            Entry {
                principal,
                session,
                until,
            },
        );
    }

    /// Drops the entries `keep` refuses and moves the generation.
    fn forget(&self, keep: impl Fn(&(i64, String), &Entry) -> bool) {
        let mut map = self.map();
        map.entries.retain(|k, e| keep(k, e));
        map.generation = map.generation.wrapping_add(1);
    }

    /// Drops the entry of one session that ends (logout) and moves the generation, so a read racing
    /// the end cannot store the session again.
    pub(crate) fn forget_token(&self, tenant: TenantId, token_sha256: &str) {
        let mut map = self.map();
        map.entries.remove(&(tenant.0, token_sha256.to_owned()));
        map.generation = map.generation.wrapping_add(1);
    }

    /// Drops the entry of a token the database refused (unknown, expired, an inactive principal),
    /// leaving every other entry and the generation alone.
    pub(crate) fn drop_token(&self, tenant: TenantId, token_sha256: &str) {
        self.map()
            .entries
            .remove(&(tenant.0, token_sha256.to_owned()));
    }

    /// Drops every entry of `user` in `tenant`.
    pub(crate) fn forget_user(&self, tenant: TenantId, user: i64) {
        self.forget(|(t, _), e| *t != tenant.0 || e.session.user != user);
    }

    /// Drops every entry of `tenant`.
    pub(crate) fn forget_tenant(&self, tenant: TenantId) {
        self.forget(|(t, _), _| *t != tenant.0);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map().entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(user: i64, expires_at: Micros) -> Session {
        Session {
            id: user,
            user,
            created_at: 0,
            last_seen: 0,
            expires_at,
        }
    }

    fn principal(tenant: i64, user: i64) -> Principal {
        Principal {
            tenant: TenantId(tenant),
            user,
            roles: vec![],
            company: 1,
            companies: vec![1],
            tz: crate::UTC.to_owned(),
        }
    }

    fn hit(c: &Cache, tenant: i64, sha: &str, now: Micros) -> Option<i64> {
        c.get(TenantId(tenant), sha, now).map(|(_, p)| p.user)
    }

    #[test]
    fn an_entry_lives_until_the_ttl_or_the_session_expiry() {
        let c = Cache::new(10, 8);
        c.put(
            TenantId(1),
            "a",
            (session(7, 1_000), principal(1, 7)),
            c.generation(),
            100,
        );
        assert_eq!(hit(&c, 1, "a", 100), Some(7));
        assert_eq!(hit(&c, 1, "a", 109), Some(7));
        assert_eq!(hit(&c, 1, "a", 110), None, "the ttl ended");
        assert_eq!(c.len(), 0, "an expired entry is dropped when found");
        // The session's own expiry comes first.
        c.put(
            TenantId(1),
            "b",
            (session(7, 105), principal(1, 7)),
            c.generation(),
            100,
        );
        assert_eq!(hit(&c, 1, "b", 104), Some(7));
        assert_eq!(hit(&c, 1, "b", 105), None);
        // Another tenant's token is another entry.
        c.put(
            TenantId(1),
            "a",
            (session(7, 1_000), principal(1, 7)),
            c.generation(),
            100,
        );
        assert_eq!(hit(&c, 2, "a", 100), None);
    }

    #[test]
    fn a_zero_ttl_stores_nothing() {
        let c = Cache::new(0, 8);
        c.put(
            TenantId(1),
            "a",
            (session(7, 1_000), principal(1, 7)),
            c.generation(),
            100,
        );
        assert_eq!(hit(&c, 1, "a", 100), None);
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn forgetting_drops_by_token_user_or_tenant() {
        let c = Cache::new(10, 8);
        let put = |t: i64, sha: &str, user: i64| {
            c.put(
                TenantId(t),
                sha,
                (session(user, 1_000), principal(t, user)),
                c.generation(),
                0,
            );
        };
        put(1, "a", 7);
        put(1, "b", 7);
        put(1, "c", 8);
        put(2, "d", 7);
        c.forget_token(TenantId(1), "a");
        assert_eq!((hit(&c, 1, "a", 0), hit(&c, 1, "b", 0)), (None, Some(7)));
        c.forget_user(TenantId(1), 7);
        assert_eq!(
            (hit(&c, 1, "b", 0), hit(&c, 1, "c", 0), hit(&c, 2, "d", 0)),
            (None, Some(8), Some(7))
        );
        c.forget_tenant(TenantId(1));
        assert_eq!((hit(&c, 1, "c", 0), hit(&c, 2, "d", 0)), (None, Some(7)));
    }

    #[test]
    fn a_read_racing_a_forget_is_not_stored() {
        let c = Cache::new(10, 8);
        let seen = c.generation();
        c.forget_user(TenantId(1), 7);
        c.put(
            TenantId(1),
            "a",
            (session(7, 1_000), principal(1, 7)),
            seen,
            0,
        );
        assert_eq!(hit(&c, 1, "a", 0), None);
        c.put(
            TenantId(1),
            "a",
            (session(7, 1_000), principal(1, 7)),
            c.generation(),
            0,
        );
        assert_eq!(hit(&c, 1, "a", 0), Some(7));
    }

    #[test]
    fn a_full_cache_prunes_then_refuses() {
        const P: Micros = PRUNE_EVERY;
        let c = Cache::new(2 * P, 2);
        let entry = |user| (session(user, 10 * P), principal(1, user));
        c.put(TenantId(1), "a", entry(1), c.generation(), 0);
        c.put(TenantId(1), "b", entry(2), c.generation(), 0);
        // Full of live entries: the third is not stored, an existing key is replaced.
        c.put(TenantId(1), "c", entry(3), c.generation(), 5);
        assert_eq!(hit(&c, 1, "c", 5), None);
        c.put(TenantId(1), "a", entry(1), c.generation(), P);
        assert_eq!(c.len(), 2);
        // Once "b" expired, and a second after the last prune, it makes room.
        c.put(TenantId(1), "c", entry(3), c.generation(), 2 * P + 1);
        assert_eq!(
            (hit(&c, 1, "c", 2 * P + 1), hit(&c, 1, "a", 2 * P + 1)),
            (Some(3), Some(1))
        );
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn refused_tokens_leave_the_cache_working_for_everyone_else() {
        let c = Cache::new(10, 8);
        let entry = (session(7, 1_000), principal(1, 7));
        c.put(TenantId(1), "a", entry.clone(), c.generation(), 0);
        let before = c.generation();
        for n in 0..10_000 {
            c.drop_token(TenantId(1), &format!("unknown{n}"));
        }
        assert_eq!(
            c.generation(),
            before,
            "no generation move per refused token"
        );
        assert_eq!(hit(&c, 1, "a", 0), Some(7));
        // A read that started before the flood still stores.
        c.put(TenantId(1), "b", entry.clone(), before, 0);
        assert_eq!(hit(&c, 1, "b", 0), Some(7));
        // The refused token's own entry goes.
        c.drop_token(TenantId(1), "b");
        assert_eq!((hit(&c, 1, "b", 0), c.len()), (None, 1));
        // Ending a session moves the generation.
        c.forget_token(TenantId(1), "a");
        assert_ne!(c.generation(), before);
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn a_full_cache_prunes_at_most_once_a_second() {
        let c = Cache::new(10, 1);
        let entry = |user| (session(user, 10 * PRUNE_EVERY), principal(1, user));
        c.put(TenantId(1), "a", entry(1), c.generation(), 0);
        // Full and live: pruned at 5, nothing to drop, refused.
        c.put(TenantId(1), "b", entry(2), c.generation(), 5);
        assert_eq!(hit(&c, 1, "b", 5), None);
        // "a" has expired by 20, but the last prune was under a second ago: still refused.
        c.put(TenantId(1), "b", entry(2), c.generation(), 20);
        assert_eq!(c.len(), 1);
        assert_eq!(hit(&c, 1, "b", 20), None);
        // A second later the prune runs again and makes room.
        c.put(TenantId(1), "c", entry(3), c.generation(), 5 + PRUNE_EVERY);
        assert_eq!(hit(&c, 1, "c", 5 + PRUNE_EVERY), Some(3));
    }
}
