//! A host cache hit (docs/decisions.md 7.1 "Host lookups"): the request's authority normalised to
//! its host and answered from the cache, as the tenant layer does for every request, over a cache
//! of 1,000 known hosts. The hit path takes one shard lock and allocates nothing.
//!
//! `host <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations and
//! divides the difference by N, so start-up cancels out.

use std::hint::black_box;
use std::time::{Duration, Instant};

use zn_server::tenant::{TenantCache, host_of};
use zn_sql::query::TenantId;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let cache = TenantCache::new(Duration::from_secs(3600));
    let now = Instant::now();
    for i in 0..1000 {
        cache.put(&format!("site{i}.example"), Some(TenantId(i)), now);
    }
    for _ in 0..n {
        let host = host_of(black_box("site500.example:443")).ok_or("malformed")?;
        let found = cache.get(&host, Instant::now());
        if found != Some(Some(TenantId(500))) {
            return Err("not a hit".into());
        }
        black_box(found);
    }
    Ok(())
}
