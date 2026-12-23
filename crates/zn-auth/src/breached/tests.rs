use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::AtomicUsize;

use super::fuse::{Fuse, Params, Scratch};
use super::*;
use crate::password::{HashParams, Hasher};
use zn_sql::query::TenantId;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

/// A folder under the system's temporary folder, removed when dropped.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path =
            std::env::temp_dir().join(format!("zn-breached-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        // A leftover temporary folder changes no result.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Keys from a fixed `SplitMix64` sequence: as uniform as SHA-1 prefixes, and the same every run.
fn keys(seed: u64, n: usize) -> Vec<u64> {
    let mut state = seed;
    (0..n)
        .map(|_| {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02X}");
        out
    })
}

/// The fixture passwords `fixture-<i>` for `i` in `range`, as rising `SHA1HEX:COUNT` lines with
/// count `i + 1`.
fn lines(range: std::ops::Range<usize>) -> Vec<([u8; 20], String)> {
    let mut rows: Vec<([u8; 20], String)> = range
        .map(|i| {
            let sha = sha1(&format!("fixture-{i}"));
            (sha, format!("{}:{}", hex(&sha), i + 1))
        })
        .collect();
    rows.sort();
    rows
}

fn write_lines(path: &Path, rows: &[([u8; 20], String)], end: &str) -> Result {
    let mut f = File::create(path)?;
    for (_, line) in rows {
        write!(f, "{line}{end}")?;
    }
    Ok(())
}

fn options(shard_entries: usize) -> BuildOptions {
    BuildOptions {
        shard_entries,
        source: "fixture lines".to_owned(),
        ..BuildOptions::default()
    }
}

#[test]
fn sha1_matches_the_standard_vector() {
    assert_eq!(
        hex(&sha1("abc")),
        "A9993E364706816ABA3E25717850C26C9CD0D89D"
    );
}

#[test]
fn a_million_entries_have_no_false_negative_and_the_measured_false_positive_rate() -> Result {
    // Decisions 7.9 measured a Python model over 1,000,000 entries: 2,260,992 bytes (18.09 bits
    // an entry), no false negative, 22 false positives in 1,000,000 others (0.0022 %). The same
    // shape here, keys from fixed seeds, so the count is exact.
    let inside = keys(1, 1_000_000);
    let fuse = fuse::build(&inside, &mut Scratch::default()).ok_or("did not build")?;
    assert_eq!(fuse.fingerprints.len() * 2, 2_260_992);
    assert!(inside.iter().all(|&k| fuse.contains(k)), "a false negative");
    let others = keys(2, 1_000_000);
    let positives = others.iter().filter(|&&k| fuse.contains(k)).count();
    assert_eq!(positives, FALSE_POSITIVES, "the count for these seeds");
    // Within the measured rate's neighbourhood: 2^-16 is 15.3 in a million.
    assert!(positives <= 30, "{positives} in 1,000,000");
    Ok(())
}

/// False positives of the filter of `keys(1, 1_000_000)` among `keys(2, 1_000_000)`.
const FALSE_POSITIVES: usize = 25;

#[test]
fn small_and_odd_sizes_build_without_false_negatives() {
    let mut scratch = Scratch::default();
    for n in (1..=300).chain([1_000, 4_096, 65_537]) {
        let k = keys(n as u64, n);
        let Some(fuse) = fuse::build(&k, &mut scratch) else {
            panic!("{n} keys did not build");
        };
        assert!(k.iter().all(|&key| fuse.contains(key)), "{n}");
    }
    // Duplicates are one entry.
    let twice = [5_u64, 5, 9, 9, 9];
    let fuse = fuse::build(&twice, &mut scratch);
    assert!(fuse.is_some_and(|f: Fuse| f.contains(5) && f.contains(9)));
}

#[test]
fn shapes_are_checked() {
    let p = Params::for_keys(1_000_000);
    assert_eq!((p.segment_length, p.segment_count), (8_192, 136));
    assert_eq!(p.checked(), Some(p));
    for bad in [
        Params {
            segment_length: 3,
            segment_count: 1,
        },
        Params {
            segment_length: fuse::SEGMENT_LENGTH_MAX * 2,
            segment_count: 1,
        },
        Params {
            segment_length: 4,
            segment_count: 0,
        },
        Params {
            segment_length: fuse::SEGMENT_LENGTH_MAX,
            segment_count: u32::MAX,
        },
    ] {
        assert_eq!(bad.checked(), None, "{bad:?}");
    }
    assert_eq!(Params::for_keys(0), Params::for_keys(1));
}

#[test]
fn a_built_file_answers_every_entry_across_shards() -> Result {
    let dir = Dir::new()?;
    let rows = lines(0..1_000);
    write_lines(&dir.join("in.txt"), &rows, "\r\n")?;
    let out = dir.join("list.bin");
    let built = build(&dir.join("in.txt"), &out, &options(97))?;
    assert_eq!(
        (built.lines, built.kept, built.entries),
        (1_000, 1_000, 1_000)
    );
    assert_eq!(built.shards, 11, "1,000 entries in shards of 97");
    assert_eq!(built.bytes, std::fs::metadata(&out)?.len());
    assert!(!dir.join("list.bin.tmp").exists(), "renamed into place");
    let opened = Opened::open(&out, &Settings::default())?;
    opened.verify_body(&AtomicBool::new(false))?;
    assert_eq!(opened.header.source, "fixture lines");
    assert_eq!(opened.header.entries, 1_000);
    for (sha, _) in &rows {
        assert!(opened.contains(sha)?, "a false negative");
    }
    let positives = (1_000..21_000)
        .filter(|i| {
            opened
                .contains(&sha1(&format!("fixture-{i}")))
                .unwrap_or(true)
        })
        .count();
    assert!(positives <= 3, "{positives} in 20,000");
    // A key below the first shard is in no shard: clean, no read.
    assert_eq!(opened.header.shard_of(0).map(|s| s.start), None);
    let checked = check(&out, &Settings::default())?;
    assert_eq!((checked.entries, checked.shards), (1_000, 11));
    Ok(())
}

#[test]
fn a_folder_is_read_in_name_order_and_min_count_filters() -> Result {
    let dir = Dir::new()?;
    let input = dir.join("ranges");
    std::fs::create_dir(&input)?;
    let rows = lines(0..60);
    // Two files whose names sort in the hashes' order; the second has no final line feed.
    let (first, second) = rows.split_at(25);
    write_lines(&input.join("a"), first, "\n")?;
    let tail: Vec<String> = second.iter().map(|(_, l)| l.clone()).collect();
    std::fs::write(input.join("b"), tail.join("\n"))?;
    std::fs::create_dir(input.join("c-folder"))?;
    let out = dir.join("list.bin");
    let built = build(
        &input,
        &out,
        &BuildOptions {
            min_count: 31,
            ..options(SHARD_ENTRIES)
        },
    )?;
    // Counts are i + 1: 30 of the 60 are seen at least 31 times.
    assert_eq!((built.lines, built.kept, built.entries), (60, 30, 30));
    let opened = Opened::open(&out, &Settings::default())?;
    let fixture = |i: usize| sha1(&format!("fixture-{i}"));
    assert!((30..60).all(|i| opened.contains(&fixture(i)).unwrap_or(false)));
    Ok(())
}

#[test]
fn hashes_sharing_their_first_8_bytes_are_one_entry() -> Result {
    let dir = Dir::new()?;
    let a = format!("{}{}:1\n", "00".repeat(8), "11".repeat(12));
    let b = format!("{}{}:1\n", "00".repeat(8), "22".repeat(12));
    let c = format!("{}{}:1\n", "01".repeat(8), "00".repeat(12));
    std::fs::write(dir.join("in"), format!("{a}{b}{c}"))?;
    let built = build(&dir.join("in"), &dir.join("out"), &options(1))?;
    assert_eq!((built.kept, built.entries, built.shards), (3, 2, 2));
    Ok(())
}

#[test]
fn a_bad_line_is_refused_with_its_place_and_nothing_is_left() -> Result {
    let dir = Dir::new()?;
    let good = lines(0..3);
    let cases: [(&str, &str); 8] = [
        ("ABC:1", "shorter than a hash"),
        (&format!("{};1", "A".repeat(40)), "no colon"),
        (&format!("{}:1", "G".repeat(40)), "not a hex digit"),
        (&format!("{}:", "F".repeat(40)), "not a decimal number"),
        (&format!("{}:-1", "F".repeat(40)), "not a decimal number"),
        (
            &format!("{}:99999999999999999999", "F".repeat(40)),
            "larger than 2^64",
        ),
        (
            &format!("{}:{}", "F".repeat(40), "1".repeat(100)),
            "too long",
        ),
        (&good[0].1, "must rise"),
    ];
    for (bad, reason) in cases {
        let path = dir.join("in");
        let mut text: Vec<String> = good.iter().map(|(_, l)| l.clone()).collect();
        text.push(bad.to_owned());
        std::fs::write(&path, text.join("\n"))?;
        let out = dir.join("out");
        match build(&path, &out, &options(SHARD_ENTRIES)) {
            Err(AuthError::BreachedLine {
                file,
                line,
                reason: why,
            }) => {
                assert_eq!(line, 4, "{bad}");
                assert!(file.ends_with("in"), "{file}");
                assert!(why.contains(reason), "{why} for {bad}");
            }
            other => panic!("{bad}: {other:?}"),
        }
        assert!(!out.exists() && !dir.join("out.tmp").exists(), "{bad}");
    }
    let e = build(&dir.join("missing"), &dir.join("out"), &options(1));
    assert!(matches!(e, Err(AuthError::BreachedBuild(_))), "{e:?}");
    for bad in [
        BuildOptions {
            min_count: 0,
            ..options(1)
        },
        options(0),
        options(SHARD_ENTRIES_MAX + 1),
        BuildOptions {
            source: "s".repeat(1025),
            ..options(1)
        },
    ] {
        let e = build(&dir.join("in"), &dir.join("out"), &bad);
        assert!(matches!(e, Err(AuthError::BreachedBuild(_))), "{e:?}");
    }
    Ok(())
}

/// A built list of `fixture-0` to `fixture-199` at `path`.
fn fixture_list(path: &Path, from: usize) -> Result<u64> {
    let dir = path.parent().ok_or("no parent")?;
    let input = dir.join(format!("lines-{from}"));
    write_lines(&input, &lines(from..from + 200), "\n")?;
    build(&input, path, &options(64))?;
    Ok(std::fs::metadata(path)?.len())
}

/// What opening a list file answered.
type Opening = std::result::Result<Opened, AuthError>;

fn refused_with(r: Opening, part: &str) {
    match r {
        Err(AuthError::BreachedList(why)) => assert!(why.contains(part), "{why}"),
        other => panic!("expected a refusal naming {part:?}: {other:?}"),
    }
}

#[test]
fn a_damaged_or_oversized_file_is_refused_at_open_or_at_its_body_check() -> Result {
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    let len = fixture_list(&path, 0)?;
    let good = std::fs::read(&path)?;
    let at = |bytes: &[u8]| -> Result<Opening> {
        std::fs::write(&path, bytes)?;
        Ok(Opened::open(&path, &Settings::default()))
    };
    // A body byte flipped: the header is fine, the body check refuses it.
    let mut body = good.clone();
    body[10] ^= 0xff;
    let opened = at(&body)??;
    let e = opened.verify_body(&AtomicBool::new(false));
    assert!(
        matches!(&e, Err(AuthError::BreachedList(w)) if w.contains("body's SHA-256")),
        "{e:?}"
    );
    // A header byte flipped, the trailer's magic, a truncated file, an empty file.
    let mut header = good.clone();
    let header_at = good.len() - 100;
    header[header_at] ^= 0x01;
    refused_with(at(&header)?, "checksum");
    let mut magic = good.clone();
    let last = magic.len() - 1;
    magic[last] = b'X';
    refused_with(at(&magic)?, "magic");
    refused_with(at(good.get(..good.len() - 1).unwrap_or_default())?, "");
    refused_with(at(good.get(1..).unwrap_or_default())?, "length");
    refused_with(at(&[])?, "too short");
    // Extra bytes before the header: the length no longer matches.
    let mut longer = vec![0_u8; 2];
    longer.extend_from_slice(&good);
    refused_with(at(&longer)?, "length");
    // At the limits: exactly the file's size and shard count pass, one less refuses.
    std::fs::write(&path, &good)?;
    let shards = Opened::open(&path, &Settings::default())?
        .header
        .shards
        .len();
    assert_eq!(shards, 4, "200 entries in shards of 64");
    let fits = Settings {
        max_bytes: len,
        max_shards: shards,
    };
    assert!(Opened::open(&path, &fits).is_ok());
    refused_with(
        Opened::open(
            &path,
            &Settings {
                max_bytes: len - 1,
                ..fits
            },
        ),
        "ZN_BREACHED_MAX_BYTES",
    );
    refused_with(
        Opened::open(
            &path,
            &Settings {
                max_shards: shards - 1,
                ..fits
            },
        ),
        "ZN_BREACHED_MAX_SHARDS",
    );
    refused_with(Opened::open(&dir.join("missing"), &fits), "");
    refused_with(Opened::open(&dir.0, &fits), "");
    Ok(())
}

/// A change to a parsed header.
type Edit = fn(&mut Header);

#[test]
fn every_header_field_is_checked() -> Result {
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    fixture_list(&path, 0)?;
    let good = std::fs::read(&path)?;
    let opened = Opened::open(&path, &Settings::default())?;
    let header = opened.header.clone();
    let body_len = usize::try_from(header.body_len())?;
    let reencode = |h: &Header| {
        let mut bytes = good.get(..body_len).unwrap_or_default().to_vec();
        bytes.extend_from_slice(&h.encode());
        bytes
    };
    assert_eq!(reencode(&header), good, "encode is the inverse of parse");
    let edits: [(Edit, &str); 4] = [
        (|h| h.shards[1].start = h.shards[0].start, "rise"),
        (|h| h.shards[1].offset += 2, "where the one before it ends"),
        (|h| h.shards[0].params.segment_length = 3, "shape"),
        (
            |h| {
                if let Some(last) = h.shards.last_mut() {
                    last.params.segment_count += 1;
                }
            },
            "length",
        ),
    ];
    for (edit, part) in edits {
        let mut h = header.clone();
        edit(&mut h);
        std::fs::write(&path, reencode(&h))?;
        refused_with(Opened::open(&path, &Settings::default()), part);
    }
    // Fields before the checksum: version, source length, the zero bytes.
    let start = body_len;
    for (offset, part) in [(8, "version"), (32, "shard count"), (36, "source")] {
        let mut bytes = good.clone();
        bytes[start + offset] ^= 0x40;
        std::fs::write(&path, &bytes)?;
        refused_with(Opened::open(&path, &Settings::default()), part);
    }
    let mut first = good.clone();
    first[start] = b'X';
    std::fs::write(&path, &first)?;
    refused_with(Opened::open(&path, &Settings::default()), "magic");
    Ok(())
}

fn hasher() -> Result<Hasher> {
    Ok(Hasher::new(
        HashParams::FLOOR,
        2,
        2,
        Duration::from_secs(30),
    )?)
}

const T: TenantId = TenantId(1);

/// Only stops a hung test; nothing is bounded by it.
const HUNG: Duration = Duration::from_mins(1);

async fn until(mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < HUNG, "the condition never held");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

fn opened_list(path: &Path, timeout: Duration) -> Result<Breached> {
    Ok(Breached::open(
        &BreachedFile::Path(path.to_owned()),
        Settings::default(),
        timeout,
    )?)
}

#[tokio::test]
async fn off_finds_nothing() -> Result {
    let s = Settings::default();
    let off = Breached::open(&BreachedFile::Off, s, Duration::from_secs(1))?;
    let slot = hasher()?.slot_for(T).await?;
    assert!(!off.contains(&slot, sha1("fixture-1")).await?);
    assert!(off.verify(Duration::ZERO).await?);
    assert_eq!(off.stats(), BreachedStats::default());
    let missing = Breached::open(
        &BreachedFile::Path("/nonexistent/zn-breached.bin".into()),
        s,
        Duration::from_secs(1),
    );
    assert!(matches!(missing, Err(AuthError::BreachedList(_))));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verified_list_answers_and_a_rename_is_used_once_verified() -> Result {
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    fixture_list(&path, 0)?;
    let list = opened_list(&path, Duration::from_secs(30))?;
    let h = hasher()?;
    let slot = h.slot_for(T).await?;
    let breached = sha1("fixture-7");
    let clean = sha1("a passphrase of four words");
    // Not verified yet: refused, and the check starts the verification.
    let e = list.contains(&slot, breached).await;
    assert!(matches!(e, Err(AuthError::BreachedList(_))), "{e:?}");
    until(|| list.stats().verified == 1).await;
    assert!(list.contains(&slot, breached).await?);
    assert!(!list.contains(&slot, clean).await?);
    let stats = list.stats();
    assert_eq!((stats.breached, stats.clean, stats.error), (1, 1, 1));
    assert!(stats.on && stats.age_seconds.is_some_and(|a| a < 3_600));
    // A damaged file renamed in: refused in the background, the old one keeps answering.
    let damaged = dir.join("damaged.bin");
    fixture_list(&damaged, 1_000)?;
    let mut bytes = std::fs::read(&damaged)?;
    bytes[0] ^= 0xff;
    std::fs::write(&damaged, &bytes)?;
    std::fs::rename(&damaged, &path)?;
    assert!(
        list.contains(&slot, breached).await?,
        "the old file answers"
    );
    until(|| list.stats().rejected == 1).await;
    assert!(list.contains(&slot, breached).await?, "still the old file");
    assert_eq!(list.stats().rejected, 1, "a refused file is tried once");
    // A good one renamed in: used once verified.
    let next = dir.join("next.bin");
    fixture_list(&next, 1_000)?;
    std::fs::rename(&next, &path)?;
    assert!(list.contains(&slot, breached).await?, "until it passes");
    until(|| list.stats().verified == 2).await;
    assert!(!list.contains(&slot, breached).await?, "the new list");
    assert!(list.contains(&slot, sha1("fixture-1007")).await?);
    // The file removed: the verified one stays open and answers.
    std::fs::remove_file(&path)?;
    assert!(list.contains(&slot, sha1("fixture-1007")).await?);
    until(|| list.stats().rejected == 2).await;
    assert!(list.contains(&slot, sha1("fixture-1007")).await?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_before_serving_passes_or_refuses() -> Result {
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    fixture_list(&path, 0)?;
    let list = opened_list(&path, Duration::from_secs(30))?;
    assert!(list.verify(HUNG).await?);
    assert!(list.verify(HUNG).await?, "verified once: nothing to do");
    assert_eq!(list.stats().verified, 1);
    // A body that fails at start: the start sees the refusal.
    let bad = dir.join("bad.bin");
    fixture_list(&bad, 0)?;
    let mut bytes = std::fs::read(&bad)?;
    bytes[3] ^= 0x10;
    std::fs::write(&bad, &bytes)?;
    let refused = opened_list(&bad, Duration::from_secs(30))?;
    let e = refused.verify(HUNG).await;
    assert!(matches!(e, Err(AuthError::BreachedList(_))), "{e:?}");
    let slot = hasher()?.slot_for(T).await?;
    let e = refused.contains(&slot, sha1("fixture-7")).await;
    assert!(matches!(e, Err(AuthError::BreachedList(_))), "{e:?}");
    assert_eq!(
        refused.stats().rejected,
        1,
        "not tried again for the same file"
    );
    // A header that fails at start: refused before anything serves.
    let mut header = std::fs::read(&path)?;
    let n = header.len();
    header[n - 20] ^= 1;
    std::fs::write(&bad, &header)?;
    let at_start = Breached::open(
        &BreachedFile::Path(bad.clone()),
        Settings::default(),
        Duration::from_secs(1),
    );
    assert!(matches!(at_start, Err(AuthError::BreachedList(_))));
    Ok(())
}

#[test]
fn a_lookup_past_its_timeout_fails_closed() -> Result {
    // One blocking thread, held by another task: the lookup cannot start, so the timeout ends it.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()?;
    runtime.block_on(async {
        let dir = Dir::new()?;
        let path = dir.join("list.bin");
        fixture_list(&path, 0)?;
        let list = opened_list(&path, Duration::from_millis(100))?;
        assert!(list.verify(HUNG).await?);
        let h = hasher()?;
        let slot = h.slot_for(T).await?;
        let (release, held) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || held.recv_timeout(HUNG));
        let e = list.contains(&slot, sha1("fixture-7")).await;
        assert_eq!(e, Err(AuthError::BreachedTimeout));
        assert_eq!(list.stats().timeout, 1);
        release.send(())?;
        blocker.await??;
        // Freed, it answers again; the slot held by the timed-out task came back.
        assert!(list.contains(&slot, sha1("fixture-7")).await?);
        drop(slot);
        until(|| h.stats().in_use == 0).await;
        Ok(())
    })
}

/// A verification a check started is waited for, never read as "not verified yet" (a start that
/// raced its first sign-in once answered `false` here).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_waits_for_a_verification_already_running() -> Result {
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    fixture_list(&path, 0)?;
    let breached = opened_list(&path, Duration::from_secs(30))?;
    let Breached::List { list, .. } = &breached else {
        return Err("not a list".into());
    };
    // Some check's verification runs.
    assert!(!list.verifying.swap(true, Ordering::AcqRel));
    let mut waiting = std::pin::pin!(breached.verify(HUNG));
    // Polled once: it waits, it does not answer.
    let first = tokio::time::timeout(Duration::ZERO, &mut waiting).await;
    assert!(first.is_err(), "{first:?}");
    // That verification ends: the waiter sees its outcome.
    list.verify_now()?;
    list.verifying.store(false, Ordering::Release);
    list.ended.notify_waiters();
    assert!(waiting.await?);
    assert_eq!(breached.stats().verified, 1, "verified once, by the other");
    Ok(())
}

/// A verification that panics still ends: its guard clears the flag and wakes the waiter, which
/// then verifies the file itself (review of PR #403, S2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verification_that_panics_wakes_its_waiters() -> Result {
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    fixture_list(&path, 0)?;
    let breached = opened_list(&path, Duration::from_secs(30))?;
    let Breached::List { list, .. } = &breached else {
        return Err("not a list".into());
    };
    assert!(!list.verifying.swap(true, Ordering::AcqRel));
    let ending = Ending(Arc::clone(list));
    let mut waiting = std::pin::pin!(breached.verify(HUNG));
    let first = tokio::time::timeout(Duration::ZERO, &mut waiting).await;
    assert!(first.is_err(), "{first:?}");
    let panicked = tokio::task::spawn_blocking(move || {
        let _ending = ending;
        panic!("a verification that fails hard");
    })
    .await;
    assert!(panicked.is_err_and(|e| e.is_panic()));
    assert!(!list.verifying.load(Ordering::Acquire));
    assert!(waiting.await?);
    assert_eq!(breached.stats().verified, 1, "verified by the waiter");
    Ok(())
}

/// A body check stops at its next MiB once the service is dropped, counts no rejection and leaves
/// the file to be tried again (review of PR #403, S3).
#[tokio::test]
async fn a_stopped_check_ends_early_and_rejects_nothing() -> Result {
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    fixture_list(&path, 0)?;
    let breached = opened_list(&path, Duration::from_secs(30))?;
    let Breached::List { list, .. } = &breached else {
        return Err("not a list".into());
    };
    breached.stop();
    let e = list.verify_now();
    assert!(
        matches!(&e, Err(AuthError::BreachedList(w)) if w.contains(STOPPED)),
        "{e:?}"
    );
    let stats = breached.stats();
    assert_eq!((stats.verified, stats.rejected), (0, 0), "{stats:?}");
    assert_eq!(
        *list.tried.lock().unwrap_or_else(PoisonError::into_inner),
        None
    );
    // The flag is read per MiB: a set flag refuses a body before its first read.
    let opened = Opened::open(&path, &Settings::default())?;
    let stop = AtomicBool::new(true);
    assert!(opened.verify_body(&stop).is_err());
    assert!(opened.verify_body(&AtomicBool::new(false)).is_ok());
    Ok(())
}

/// A read error passes: the same file is tried again after 1 s, doubling to 5 minutes, while a
/// refusal for content stays until the path names another file (review of PR #403, N5).
#[test]
fn a_read_error_is_tried_again_after_a_backoff() {
    let at = Instant::now();
    let file = Seen::File(Identity {
        dev: 1,
        ino: 2,
        len: 3,
        modified_s: 4,
        modified_ns: 5,
    });
    let other = Seen::Missing;
    assert!(Tried::again(None, file, at));
    let refused = Tried {
        seen: file,
        retry: None,
    };
    assert!(!Tried::again(Some(refused), file, at + RETRY_MAX * 10));
    assert!(Tried::again(Some(refused), other, at));
    let first = Retry::after(Some(refused), file, at);
    assert_eq!(first.delay, RETRY_FIRST);
    let failed = Tried {
        seen: file,
        retry: Some(first),
    };
    assert!(!Tried::again(Some(failed), file, at));
    assert!(Tried::again(Some(failed), file, at + RETRY_FIRST));
    let mut delays = Vec::new();
    let mut before = failed;
    for _ in 0..12 {
        let next = Retry::after(Some(before), file, at);
        delays.push(next.delay.as_secs());
        before.retry = Some(next);
    }
    assert_eq!(delays, [2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300, 300]);
    // Another file starts over.
    assert_eq!(Retry::after(Some(before), other, at).delay, RETRY_FIRST);
}

/// An unreadable file is a passing error with a retry time; a damaged one is final.
#[tokio::test]
async fn an_unreadable_file_gets_a_retry_and_a_damaged_one_none() -> Result {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    fixture_list(&path, 0)?;
    let breached = opened_list(&path, Duration::from_secs(30))?;
    let Breached::List { list, .. } = &breached else {
        return Err("not a list".into());
    };
    let tried = || *list.tried.lock().unwrap_or_else(PoisonError::into_inner);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))?;
    // A process that reads past file rights (root) cannot see this error; the unit test above
    // covers the timing either way.
    if File::open(&path).is_err() {
        let e = list.verify_now();
        assert!(matches!(&e, Err(AuthError::BreachedList(_))), "{e:?}");
        let retry = tried().and_then(|t| t.retry).ok_or("no retry")?;
        assert_eq!(retry.delay, RETRY_FIRST);
        // Put right, the same file passes on its retry.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        assert!(Tried::again(tried(), tried().ok_or("none")?.seen, retry.at));
        list.verify_now()?;
        assert_eq!(tried().and_then(|t| t.retry), None);
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let mut bytes = std::fs::read(&path)?;
    bytes[10] ^= 0xff;
    std::fs::write(&path, bytes)?;
    assert!(list.verify_now().is_err());
    let t = tried().ok_or("not tried")?;
    assert_eq!(t.retry, None, "a damaged body is final");
    assert!(!Tried::again(Some(t), t.seen, Instant::now() + RETRY_MAX));
    Ok(())
}

/// The output's `.tmp` is always a new file: one that exists (another build's) or a link there is
/// refused and left alone (review of PR #403, N2).
#[test]
fn a_build_never_writes_into_an_existing_tmp_or_through_a_link() -> Result {
    let dir = Dir::new()?;
    let input = dir.join("in");
    write_lines(&input, &lines(0..50), "\n")?;
    let out = dir.join("list.bin");
    std::fs::write(dir.join("list.bin.tmp"), b"another build")?;
    let e = build(&input, &out, &options(SHARD_ENTRIES));
    assert!(
        matches!(&e, Err(AuthError::BreachedBuild(w)) if w.contains("list.bin.tmp: it exists")),
        "{e:?}"
    );
    assert_eq!(std::fs::read(dir.join("list.bin.tmp"))?, b"another build");
    assert!(!out.exists());
    std::fs::remove_file(dir.join("list.bin.tmp"))?;
    let victim = dir.join("victim");
    std::fs::write(&victim, b"kept")?;
    std::os::unix::fs::symlink(&victim, dir.join("list.bin.tmp"))?;
    let e = build(&input, &out, &options(SHARD_ENTRIES));
    assert!(matches!(&e, Err(AuthError::BreachedBuild(_))), "{e:?}");
    assert_eq!(std::fs::read(&victim)?, b"kept");
    std::fs::remove_file(dir.join("list.bin.tmp"))?;
    // With the way clear it builds, and leaves no `.tmp` behind.
    build(&input, &out, &options(SHARD_ENTRIES))?;
    assert!(out.exists() && !dir.join("list.bin.tmp").exists());
    Ok(())
}

/// A list stops at the most shards a server reads: exactly that many build, one more is
/// `ZN-A627` with nothing left (review of PR #403, N3; tested at a small cap, the limit's logic is
/// the same at 1,048,576).
#[test]
fn a_build_stops_at_the_most_shards() -> Result {
    let dir = Dir::new()?;
    let input = dir.join("in");
    let out = dir.join("list.bin");
    write_lines(&input, &lines(0..3), "\n")?;
    let built = super::build::build_capped(&input, &out, &options(1), 3)?;
    assert_eq!(built.shards, 3);
    std::fs::remove_file(&out)?;
    write_lines(&input, &lines(0..4), "\n")?;
    let e = super::build::build_capped(&input, &out, &options(1), 3);
    assert!(
        matches!(&e, Err(AuthError::BreachedBuild(w)) if w.contains("more than 3 shards")),
        "{e:?}"
    );
    assert!(!out.exists() && !dir.join("list.bin.tmp").exists());
    assert_eq!(
        crate::config::BREACHED_SHARDS_MAX,
        1_048_576,
        "build() caps at what a server reads"
    );
    Ok(())
}

/// A link in the input folder is followed to its file; one that leads nowhere is refused by name
/// (review of PR #403, N4).
#[test]
fn links_in_the_input_folder_are_followed_or_refused_by_name() -> Result {
    let dir = Dir::new()?;
    let input = dir.join("ranges");
    std::fs::create_dir(&input)?;
    let rows = lines(0..60);
    let (first, second) = rows.split_at(25);
    write_lines(&input.join("a"), first, "\n")?;
    write_lines(&dir.join("elsewhere"), second, "\n")?;
    std::os::unix::fs::symlink(dir.join("elsewhere"), input.join("b"))?;
    // A link to a folder is not a file and is passed over, like a folder.
    std::os::unix::fs::symlink(&dir.0, input.join("c-folder"))?;
    let out = dir.join("list.bin");
    let built = build(&input, &out, &options(SHARD_ENTRIES))?;
    assert_eq!(built.lines, 60);
    std::os::unix::fs::symlink(dir.join("gone"), input.join("d"))?;
    let e = build(&input, &out, &options(SHARD_ENTRIES));
    assert!(
        matches!(&e, Err(AuthError::BreachedBuild(w)) if w.contains("d: a link to")),
        "{e:?}"
    );
    Ok(())
}

/// A check that panics while the file is marked as tried puts the earlier state back: the next
/// check sees the file as new and verifies it, instead of skipping it until its identity changes.
#[test]
fn a_check_that_panics_leaves_the_file_to_be_tried_again() -> Result {
    let dir = Dir::new()?;
    let path = dir.join("list.bin");
    fixture_list(&path, 0)?;
    let breached = opened_list(&path, Duration::from_secs(30))?;
    let Breached::List { list, .. } = &breached else {
        return Err("not a list".into());
    };
    let seen = Seen::File(Identity::of(&std::fs::metadata(&path)?));
    let probe = sha1("fixture-1");
    assert!(list.lookup(&probe).1, "a file not tried yet is new");
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _trying = Trying::start(&list.tried, Tried { seen, retry: None });
        // While its check runs, the file counts as tried.
        assert!(!list.lookup(&probe).1, "marked while the check runs");
        panic!("a check that fails hard");
    }));
    assert!(panicked.is_err());
    assert_eq!(
        *list.tried.lock().unwrap_or_else(PoisonError::into_inner),
        None
    );
    assert!(list.lookup(&probe).1, "tried again after the panic");
    list.verify_now()?;
    assert_eq!(breached.stats().verified, 1);
    // On the normal paths the mark stays: a disarmed guard keeps it and returns the state before.
    let earlier = Tried { seen, retry: None };
    assert_eq!(Trying::start(&list.tried, earlier).disarm(), Some(earlier));
    assert_eq!(
        *list.tried.lock().unwrap_or_else(PoisonError::into_inner),
        Some(earlier)
    );
    Ok(())
}
