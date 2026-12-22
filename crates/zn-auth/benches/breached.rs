//! One breached-password check, warm (docs/decisions.md 7.9 "Lookup, from disk"): the password's
//! SHA-1, a stat of the list's path (as every check does to notice a renamed file) and the three
//! positional reads of its fingerprints, over a verified list of 100,000 entries in 2 shards held
//! in the page cache. Half the checks find their password, half do not.
//!
//! `breached <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so building the list cancels out.

use std::fmt::Write as _;
use std::hint::black_box;
use std::path::PathBuf;

use zn_auth::breached::{self, BuildOptions, Settings, Verified};

/// The list's folder, removed when the bench ends.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn hex(sha1: &[u8; 20]) -> String {
    sha1.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02X}");
        s
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let dir = Dir(std::env::temp_dir().join(format!("zn-bench-breached-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0)?;
    let mut hashes: Vec<String> = (0..100_000)
        .map(|i| hex(&breached::sha1(&format!("member-{i}"))))
        .collect();
    hashes.sort();
    let text = hashes.iter().fold(String::new(), |mut s, h| {
        let _ = writeln!(s, "{h}:1");
        s
    });
    let input = dir.0.join("hashes.txt");
    std::fs::write(&input, text)?;
    let path = dir.0.join("list.bin");
    let options = BuildOptions {
        shard_entries: 65_536,
        ..BuildOptions::default()
    };
    breached::build(&input, &path, &options)?;
    let list = Verified::open(&path, &Settings::default())?;
    let asked = [String::from("member-4242"), String::from("absent-4242")];
    let mut found = 0_u64;
    for i in 0..n {
        let sha1 = breached::sha1(black_box(&asked[usize::from(i % 2 == 1)]));
        let meta = std::fs::metadata(black_box(&path))?;
        black_box(meta.len());
        if list.contains(&sha1)? {
            found += 1;
        }
    }
    if found != n.div_ceil(2) {
        return Err(format!("{found} of {n} checks found their password").into());
    }
    Ok(())
}
