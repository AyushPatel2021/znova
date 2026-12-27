//! A host cache hit (docs/decisions.md 7.1 "Host lookups"): the request's authority normalised to
//! its host and answered from the cache, as the tenant layer does for every request, over a cache
//! of 1,000 known hosts. The hit path takes one shard lock and allocates nothing.
//!
//! Each iteration looks up the next of the 1,000 hosts in turn, so a measured run averages over all
//! of them. The cache keys its shard choice and each shard's index with a hasher seeded per process
//! (so nobody can aim hosts at one shard); one fixed host would land in a shard and a probe sequence
//! picked by that seed, and its count varied by over 4 % from run to run (#406). Averaged over every
//! host and every shard, the seed barely moves the lookups' count (0.13 % over three runs). The
//! authorities are written before the loop, so the loop allocates nothing of its own.
//!
//! `host <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations and
//! divides the difference by N, so start-up cancels out; N is a multiple of [`HOSTS`]
//! (`tools/bench-baselines.json`), so every host is looked up equally often. The two runs are two
//! processes with two seeds, so the cost of filling the cache (each shard's size and growth follow
//! the seed) does not cancel exactly: N is 100,000, which divides that remainder by ten against
//! the 10,000 of a cheap bench (three runs of one commit at 10,000 spread by 2.3 %).

use std::hint::black_box;
use std::time::{Duration, Instant};

use zn_server::tenant::{TenantCache, host_of};
use zn_sql::query::TenantId;

/// The known hosts in the cache, each looked up in turn.
const HOSTS: i64 = 1000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let cache = TenantCache::new(Duration::from_secs(3600));
    let now = Instant::now();
    let mut authorities = Vec::new();
    for i in 0..HOSTS {
        cache.put(&format!("site{i}.example"), Some(TenantId(i)), now);
        authorities.push((format!("site{i}.example:443"), TenantId(i)));
    }
    for (authority, tenant) in authorities.iter().cycle().take(usize::try_from(n)?) {
        let host = host_of(black_box(authority)).ok_or("malformed")?;
        let found = cache.get(&host, Instant::now());
        if found != Some(Some(*tenant)) {
            return Err("not a hit".into());
        }
        black_box(found);
    }
    Ok(())
}
