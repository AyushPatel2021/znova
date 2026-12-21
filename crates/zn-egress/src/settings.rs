//! The protection limits of one [`Egress`](crate::Egress): resolver slots, the failed-name cache,
//! requests and body bytes in flight with their fair shares, and the circuit breaker (CLAUDE.md rule
//! 18; docs/decisions.md 7.2 "Shared bounds"). Every limit is a named field with a documented
//! default and a checked range; an out-of-range value is `ZN-G819` naming it. Operator settings: the
//! first caller that builds an `Egress` exposes them as `ZN_EGRESS_*` (docs/status.md).

use std::time::Duration;

use crate::error::EgressError;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;

/// The limits of an [`Egress`](crate::Egress) shared by all its requests. Start from
/// [`Settings::default`] and change what the deployment needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Name lookups in flight at once (default 32, 1 to 1,024). A lookup holds its slot until it
    /// really ends (a system lookup's thread returns), at most [`Settings::resolve_hold`], so slow
    /// DNS never piles up uncounted blocking threads.
    pub resolver_slots: u32,
    /// Lookups one tenant may have in flight (default 8, 1 to `resolver_slots`).
    pub resolver_per_tenant: u32,
    /// The longest wait for a lookup slot before `ZN-G822` (default 100 ms, 1 ms to 10 s).
    pub resolver_wait: Duration,
    /// How long a caller waits for one lookup before the name fails (default 5 s, 1 ms to 60 s).
    /// The lookup itself goes on holding its slot until it ends or `resolve_hold` passes.
    pub resolve_timeout: Duration,
    /// The longest a lookup holds its slot, past its caller's wait (default 30 s, `resolve_timeout`
    /// to 10 min). Above the system resolver's own timeouts, so a slot is freed when the lookup's
    /// thread returns; only a lookup still running at this cap is dropped while its thread runs on.
    pub resolve_hold: Duration,
    /// How long a name that failed to resolve is answered from the failed-name cache without a lookup
    /// (default 60 s, 1 ms to 1 h). A name that starts resolving stays refused this long at most.
    pub negative_ttl: Duration,
    /// Names the failed-name cache holds (default 4,096, 1 to 1,000,000); when full the oldest goes.
    pub negative_entries: usize,
    /// Requests in flight at once (default 256, 1 to 65,536).
    pub requests: u32,
    /// Requests one tenant may have in flight (default 32, 1 to `requests`).
    pub requests_per_tenant: u32,
    /// Requests in flight to one origin from every caller (default 64, 1 to `requests`).
    pub requests_per_origin: u32,
    /// Requests one tenant (or the operator) may have in flight to one origin (default 16, 1 to
    /// `requests_per_origin`), so a few tenants cannot fill an origin's share and lock others out.
    pub requests_per_tenant_origin: u32,
    /// Slots of each origin's `requests_per_origin` kept for the operator's own calls (default 8,
    /// 0 to `requests_per_origin` minus 1): tenants together may hold at most the rest, so many
    /// tenants saturating an origin never lock the deployment's own calls out.
    pub origin_operator_reserve: u32,
    /// The longest wait for a request slot before `ZN-G824` (default 1 s, 1 ms to 60 s).
    pub request_wait: Duration,
    /// Response body bytes being read at once (default 512 MiB, 1 MiB to 64 GiB), reserved before
    /// the body is read: its `Content-Length`, or the request's body cap.
    pub body_bytes: u64,
    /// Body bytes one tenant may be reading at once (default 256 MiB, 1 MiB to `body_bytes`). A
    /// request whose body cap is above it can only read a body that declares a smaller length.
    pub body_bytes_per_tenant: u64,
    /// The longest wait for body bytes before `ZN-G823` (default 2 s, 1 ms to 60 s).
    pub body_wait: Duration,
    /// Consecutive connection failures that open a breaker (default 5, 1 to 1,000). A breaker is
    /// kept per tenant (or the operator) and origin, so one caller's failures never refuse another.
    pub breaker_failures: u32,
    /// A connect timeout counts towards a breaker only when the request allowed at least this long
    /// to connect (default 1 s, 1 ms to 60 s): a caller's own tight timeout says nothing about the
    /// origin.
    pub breaker_connect_floor: Duration,
    /// How long an open breaker refuses before one trial call (default 30 s, plus up to a fifth more
    /// at random so origins do not retry in step; 1 ms to 1 h).
    pub breaker_cooldown: Duration,
    /// Breakers tracked at once (default 4,096, 1 to 1,000,000); when full, a failing but closed
    /// entry goes first, then the open one that opened first. Under a flood of failing origins
    /// entries churn: an evicted open breaker forgets its origin and lets a call through.
    pub breaker_entries: usize,
    /// The bytes one streamed body holds at a time (default 256 KiB, 64 KiB to 16 MiB, at most half
    /// of `body_bytes_per_tenant`): a streamed response reserves this window from the body budget
    /// instead of its whole length, and a request body read from a source reserves it while it is
    /// sent; the connection's read and write buffers are capped to it. An answer that comes before
    /// its request body is sent holds both windows at once, so two must fit in a tenant's share
    /// (docs/decisions.md 7.8 "Egress streaming").
    pub stream_window: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            resolver_slots: 32,
            resolver_per_tenant: 8,
            resolver_wait: Duration::from_millis(100),
            resolve_timeout: Duration::from_secs(5),
            resolve_hold: Duration::from_secs(30),
            negative_ttl: Duration::from_secs(60),
            negative_entries: 4096,
            requests: 256,
            requests_per_tenant: 32,
            requests_per_origin: 64,
            requests_per_tenant_origin: 16,
            origin_operator_reserve: 8,
            request_wait: Duration::from_secs(1),
            body_bytes: 512 * MIB,
            body_bytes_per_tenant: 256 * MIB,
            body_wait: Duration::from_secs(2),
            breaker_failures: 5,
            breaker_connect_floor: Duration::from_secs(1),
            breaker_cooldown: Duration::from_secs(30),
            breaker_entries: 4096,
            stream_window: 256 * KIB,
        }
    }
}

/// The body budget counts in KiB, so 64 GiB fits the fair semaphore's `u32` permits.
pub(crate) fn kib(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(KIB)).unwrap_or(u32::MAX)
}

impl Settings {
    /// Refuses settings out of range.
    ///
    /// # Errors
    ///
    /// `ZN-G819` naming the setting.
    pub fn check(&self) -> Result<(), EgressError> {
        let ms = Duration::from_millis(1);
        let minute = Duration::from_secs(60);
        let hour = Duration::from_secs(3600);
        let within = |v: Duration, max: Duration| (ms..=max).contains(&v);
        let checks: [(bool, &'static str); 21] = [
            (
                (1..=1024).contains(&self.resolver_slots),
                "resolver_slots must be 1 to 1024",
            ),
            (
                (1..=self.resolver_slots).contains(&self.resolver_per_tenant),
                "resolver_per_tenant must be 1 to resolver_slots",
            ),
            (
                within(self.resolver_wait, Duration::from_secs(10)),
                "resolver_wait must be 1 ms to 10 s",
            ),
            (
                within(self.resolve_timeout, minute),
                "resolve_timeout must be 1 ms to 60 s",
            ),
            (
                (self.resolve_timeout..=Duration::from_secs(600)).contains(&self.resolve_hold),
                "resolve_hold must be resolve_timeout to 10 min",
            ),
            (
                within(self.negative_ttl, hour),
                "negative_ttl must be 1 ms to 1 h",
            ),
            (
                (1..=1_000_000).contains(&self.negative_entries),
                "negative_entries must be 1 to 1000000",
            ),
            (
                (1..=65_536).contains(&self.requests),
                "requests must be 1 to 65536",
            ),
            (
                (1..=self.requests).contains(&self.requests_per_tenant),
                "requests_per_tenant must be 1 to requests",
            ),
            (
                (1..=self.requests).contains(&self.requests_per_origin),
                "requests_per_origin must be 1 to requests",
            ),
            (
                (1..=self.requests_per_origin).contains(&self.requests_per_tenant_origin),
                "requests_per_tenant_origin must be 1 to requests_per_origin",
            ),
            (
                self.origin_operator_reserve < self.requests_per_origin,
                "origin_operator_reserve must be 0 to requests_per_origin minus 1",
            ),
            (
                within(self.request_wait, minute),
                "request_wait must be 1 ms to 60 s",
            ),
            (
                (MIB..=64 * 1024 * MIB).contains(&self.body_bytes),
                "body_bytes must be 1 MiB to 64 GiB",
            ),
            (
                (MIB..=self.body_bytes).contains(&self.body_bytes_per_tenant),
                "body_bytes_per_tenant must be 1 MiB to body_bytes",
            ),
            (
                within(self.body_wait, minute),
                "body_wait must be 1 ms to 60 s",
            ),
            (
                (1..=1000).contains(&self.breaker_failures),
                "breaker_failures must be 1 to 1000",
            ),
            (
                within(self.breaker_connect_floor, minute),
                "breaker_connect_floor must be 1 ms to 60 s",
            ),
            (
                within(self.breaker_cooldown, hour),
                "breaker_cooldown must be 1 ms to 1 h",
            ),
            (
                (1..=1_000_000).contains(&self.breaker_entries),
                "breaker_entries must be 1 to 1000000",
            ),
            (
                (64 * KIB..=(16 * MIB).min(self.body_bytes_per_tenant / 2))
                    .contains(&self.stream_window),
                "stream_window must be 64 KiB to 16 MiB and at most half of body_bytes_per_tenant",
            ),
        ];
        match checks.iter().find(|(ok, _)| !ok) {
            Some((_, what)) => Err(EgressError::Limits(what)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(s: &Settings) -> &'static str {
        match s.check() {
            Err(EgressError::Limits(what)) => what,
            other => panic!("{s:?}: {other:?}"),
        }
    }

    #[test]
    fn defaults_are_valid_and_documented() {
        let s = Settings::default();
        assert!(s.check().is_ok());
        assert_eq!((s.resolver_slots, s.resolver_per_tenant), (32, 8));
        assert_eq!(s.resolver_wait, Duration::from_millis(100));
        assert_eq!(s.resolve_timeout, Duration::from_secs(5));
        assert_eq!(s.resolve_hold, Duration::from_secs(30));
        assert_eq!(s.requests_per_tenant_origin, 16);
        assert_eq!(s.origin_operator_reserve, 8);
        assert_eq!(s.breaker_connect_floor, Duration::from_secs(1));
        assert_eq!(
            (s.negative_ttl, s.negative_entries),
            (Duration::from_secs(60), 4096)
        );
        assert_eq!(
            (s.requests, s.requests_per_tenant, s.requests_per_origin),
            (256, 32, 64)
        );
        assert_eq!(s.request_wait, Duration::from_secs(1));
        assert_eq!(
            (s.body_bytes, s.body_bytes_per_tenant),
            (512 * MIB, 256 * MIB)
        );
        assert_eq!(s.body_wait, Duration::from_secs(2));
        assert_eq!(
            (s.breaker_failures, s.breaker_cooldown, s.breaker_entries),
            (5, Duration::from_secs(30), 4096)
        );
        assert_eq!(s.stream_window, 256 * KIB);
    }

    /// One range at its edge: `ok` sets the limit and passes, `bad` sets one past it and is refused
    /// naming the setting.
    fn edge(name: &str, ok: fn(&mut Settings), bad: fn(&mut Settings)) {
        let mut s = Settings::default();
        ok(&mut s);
        assert!(s.check().is_ok(), "{name}: {s:?}");
        let mut s = Settings::default();
        bad(&mut s);
        let what = refused(&s);
        assert!(what.starts_with(name), "{name}: {what}");
    }

    const MS: Duration = Duration::from_millis(1);
    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(3600);

    #[test]
    fn every_count_at_the_limit_and_one_past() {
        edge(
            "resolver_slots",
            |s| s.resolver_slots = 1024,
            |s| s.resolver_slots = 1025,
        );
        edge(
            "resolver_slots",
            |s| (s.resolver_slots, s.resolver_per_tenant) = (1, 1),
            |s| (s.resolver_slots, s.resolver_per_tenant) = (0, 0),
        );
        edge(
            "resolver_per_tenant",
            |s| s.resolver_per_tenant = 32,
            |s| s.resolver_per_tenant = 33,
        );
        edge(
            "resolver_per_tenant",
            |s| s.resolver_per_tenant = 1,
            |s| s.resolver_per_tenant = 0,
        );
        edge(
            "negative_entries",
            |s| s.negative_entries = 1_000_000,
            |s| s.negative_entries = 1_000_001,
        );
        edge(
            "negative_entries",
            |s| s.negative_entries = 1,
            |s| s.negative_entries = 0,
        );
        edge(
            "requests ",
            |s| s.requests = 65_536,
            |s| s.requests = 65_537,
        );
        edge(
            "requests_per_tenant",
            |s| s.requests_per_tenant = 256,
            |s| s.requests_per_tenant = 257,
        );
        edge(
            "requests_per_origin",
            |s| s.requests_per_origin = 256,
            |s| s.requests_per_origin = 257,
        );
        edge(
            "requests_per_origin",
            |s| {
                (s.requests_per_origin, s.requests_per_tenant_origin) = (1, 1);
                s.origin_operator_reserve = 0;
            },
            |s| (s.requests_per_origin, s.requests_per_tenant_origin) = (0, 0),
        );
        edge(
            "origin_operator_reserve",
            |s| s.origin_operator_reserve = 63,
            |s| s.origin_operator_reserve = 64,
        );
        edge(
            "origin_operator_reserve",
            |s| s.origin_operator_reserve = 0,
            |s| s.origin_operator_reserve = u32::MAX,
        );
        edge(
            "requests_per_tenant_origin",
            |s| s.requests_per_tenant_origin = 64,
            |s| s.requests_per_tenant_origin = 65,
        );
        edge(
            "requests_per_tenant_origin",
            |s| s.requests_per_tenant_origin = 1,
            |s| s.requests_per_tenant_origin = 0,
        );
        edge(
            "breaker_failures",
            |s| s.breaker_failures = 1000,
            |s| s.breaker_failures = 1001,
        );
        edge(
            "breaker_failures",
            |s| s.breaker_failures = 1,
            |s| s.breaker_failures = 0,
        );
        edge(
            "breaker_entries",
            |s| s.breaker_entries = 1_000_000,
            |s| s.breaker_entries = 1_000_001,
        );
        edge(
            "breaker_entries",
            |s| s.breaker_entries = 1,
            |s| s.breaker_entries = 0,
        );
    }

    #[test]
    fn every_size_at_the_limit_and_one_past() {
        edge(
            "body_bytes ",
            |s| s.body_bytes = 64 * 1024 * MIB,
            |s| s.body_bytes = 64 * 1024 * MIB + 1,
        );
        edge(
            "body_bytes ",
            |s| (s.body_bytes, s.body_bytes_per_tenant) = (MIB, MIB),
            |s| (s.body_bytes, s.body_bytes_per_tenant) = (MIB - 1, MIB - 1),
        );
        edge(
            "body_bytes_per_tenant",
            |s| s.body_bytes_per_tenant = 512 * MIB,
            |s| s.body_bytes_per_tenant = 512 * MIB + 1,
        );
        edge(
            "body_bytes_per_tenant",
            |s| s.body_bytes_per_tenant = MIB,
            |s| s.body_bytes_per_tenant = MIB - 1,
        );
    }

    #[test]
    fn every_duration_at_the_limit_and_one_past() {
        edge(
            "resolver_wait",
            |s| s.resolver_wait = Duration::from_secs(10),
            |s| s.resolver_wait = Duration::from_secs(10) + MS,
        );
        edge(
            "resolver_wait",
            |s| s.resolver_wait = MS,
            |s| s.resolver_wait = Duration::ZERO,
        );
        edge(
            "resolve_timeout",
            |s| (s.resolve_timeout, s.resolve_hold) = (MINUTE, MINUTE),
            |s| (s.resolve_timeout, s.resolve_hold) = (MINUTE + MS, MINUTE + MS),
        );
        edge(
            "resolve_timeout",
            |s| s.resolve_timeout = MS,
            |s| s.resolve_timeout = Duration::ZERO,
        );
        edge(
            "negative_ttl",
            |s| s.negative_ttl = HOUR,
            |s| s.negative_ttl = HOUR + MS,
        );
        edge(
            "negative_ttl",
            |s| s.negative_ttl = MS,
            |s| s.negative_ttl = Duration::ZERO,
        );
        edge(
            "request_wait",
            |s| s.request_wait = MINUTE,
            |s| s.request_wait = MINUTE + MS,
        );
        edge(
            "request_wait",
            |s| s.request_wait = MS,
            |s| s.request_wait = Duration::ZERO,
        );
        edge(
            "body_wait",
            |s| s.body_wait = MINUTE,
            |s| s.body_wait = MINUTE + MS,
        );
        edge(
            "body_wait",
            |s| s.body_wait = MS,
            |s| s.body_wait = Duration::ZERO,
        );
        edge(
            "breaker_cooldown",
            |s| s.breaker_cooldown = HOUR,
            |s| s.breaker_cooldown = HOUR + MS,
        );
        edge(
            "breaker_cooldown",
            |s| s.breaker_cooldown = MS,
            |s| s.breaker_cooldown = Duration::ZERO,
        );
    }

    #[test]
    fn the_hold_and_the_floor_at_the_limit_and_one_past() {
        edge(
            "resolve_hold",
            |s| s.resolve_hold = Duration::from_secs(600),
            |s| {
                s.resolve_hold = Duration::from_secs(600) + MS;
            },
        );
        // At least the caller's wait: equal passes, one less is refused.
        edge(
            "resolve_hold",
            |s| s.resolve_hold = s.resolve_timeout,
            |s| {
                s.resolve_hold = s.resolve_timeout.saturating_sub(MS);
            },
        );
        edge(
            "breaker_connect_floor",
            |s| s.breaker_connect_floor = MINUTE,
            |s| s.breaker_connect_floor = MINUTE + MS,
        );
        edge(
            "breaker_connect_floor",
            |s| s.breaker_connect_floor = MS,
            |s| s.breaker_connect_floor = Duration::ZERO,
        );
    }

    #[test]
    fn the_stream_window_at_the_limit_and_one_past() {
        edge(
            "stream_window",
            |s| s.stream_window = 64 * KIB,
            |s| s.stream_window = 64 * KIB - 1,
        );
        edge(
            "stream_window",
            |s| s.stream_window = 16 * MIB,
            |s| s.stream_window = 16 * MIB + 1,
        );
        // Never more than half a tenant's share of the body budget: a request body's window and its
        // answer's are held together when the answer comes early, and both must fit.
        edge(
            "stream_window",
            |s| (s.body_bytes_per_tenant, s.stream_window) = (MIB, MIB / 2),
            |s| (s.body_bytes_per_tenant, s.stream_window) = (MIB, MIB / 2 + 1),
        );
        edge(
            "stream_window",
            |s| (s.body_bytes_per_tenant, s.stream_window) = (32 * MIB, 16 * MIB),
            |s| (s.body_bytes_per_tenant, s.stream_window) = (32 * MIB - 1, 16 * MIB),
        );
    }

    #[test]
    fn kib_rounds_up_and_saturates() {
        assert_eq!(kib(0), 0);
        assert_eq!(kib(1), 1);
        assert_eq!(kib(1024), 1);
        assert_eq!(kib(1025), 2);
        assert_eq!(kib(64 * 1024 * MIB), 64 * 1024 * 1024);
        assert_eq!(kib(u64::MAX), u32::MAX);
    }
}
