//! The write allowances' memory at their bound (docs/decisions.md 8 "Writes per principal", rule 18):
//! `ZN_WRITE_PRINCIPALS` entries (100,000) hold about 17 MiB (measured: 173 bytes an entry, the maps'
//! room by doubling included), and ten times as many principals churning through many tenants stay
//! bounded. Its own test binary, so no other test's allocations move the resident memory it samples.
//! Resident memory also keeps what the allocator was given back and holds for reuse, so the bound
//! after the churn is wider than at the fill.

use std::time::Instant;

use zn_auth::allowance::{Actor, Allowance, AllowanceSettings, Lane};
use zn_sql::query::TenantId;

/// The resident memory of this process, in bytes (`VmRSS` of `/proc/self/status`).
fn rss() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        })
        .map_or(0, |kb| kb * 1024)
}

/// 32 MiB at the fill: about twice the measured 17 MiB.
const BOUND: u64 = 32 << 20;
/// 48 MiB after the churn: the fill's bound and the allocator's freed chunks kept for reuse (measured
/// 31 MiB).
const CHURNED: u64 = 48 << 20;

#[test]
fn the_bound_holds_its_memory_under_ten_times_its_principals() {
    let settings = AllowanceSettings::default();
    let a = Allowance::new(settings);
    let now = Instant::now();
    let before = rss();
    // Ten tenants of 10,000 users each fill the bound.
    for n in 0..100_000_i64 {
        let taken = a.take(TenantId(n % 10), Actor::User(n), Lane::Interactive, 1, now);
        assert!(taken.is_ok(), "{n}");
    }
    assert_eq!(a.entries(), settings.principals);
    let full = rss().saturating_sub(before);
    // Nine times as many more churn through, staff and portal, in more tenants.
    for n in 100_000..1_000_000_i64 {
        let actor = if n % 2 == 0 {
            Actor::User(n)
        } else {
            Actor::Portal(n)
        };
        let _ = a.take(TenantId(n % 40), actor, Lane::Interactive, 1, now);
    }
    assert!(a.entries() <= settings.principals);
    let churned = rss().saturating_sub(before);
    assert!(
        full <= BOUND,
        "{full} bytes at the bound ({} an entry)",
        full / 100_000
    );
    assert!(churned <= CHURNED, "{churned} bytes after churn");
}
