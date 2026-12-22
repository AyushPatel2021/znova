//! `zn passwords build|check` (docs/decisions.md 7.9, item 3), through the full dispatch: a list
//! built from `SHA1HEX:COUNT` lines checks out and reports its count and age; a bad line is
//! `ZN-A624` with its file and line and leaves no file behind; a damaged list, or one over
//! `ZN_BREACHED_MAX_BYTES`, is `ZN-A622`; a bad limit is `ZN-H430`; usage errors are `ZN-C701` with
//! exit status 2. No database is needed.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use zn_cli::{Env, Io};

/// A scratch folder removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("zn-cli-passwords-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        assert!(std::fs::create_dir_all(&path).is_ok());
        Self(path)
    }

    fn env(&self, vars: &[(&str, &str)]) -> Env {
        let vars: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Env::new(self.0.clone(), vars)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `zn args` in `env`: the status, stdout and stderr.
async fn zn(args: &[&str], env: &Env) -> (u8, String, String) {
    let args: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = {
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        zn_cli::run(&args, env, &mut io).await
    };
    (
        status,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// `n` lines of `SHA1HEX:COUNT` over distinct generated texts, rising by hash.
fn lines(n: usize) -> String {
    let mut hashes: Vec<String> = (0..n)
        .map(|i| {
            zn_auth::breached::sha1(&format!("entry-{i}"))
                .iter()
                .fold(String::new(), |mut s, b| {
                    let _ = write!(s, "{b:02X}");
                    s
                })
        })
        .collect();
    hashes.sort();
    hashes
        .iter()
        .enumerate()
        .fold(String::new(), |mut s, (i, h)| {
            let _ = writeln!(s, "{h}:{}", i % 7 + 1);
            s
        })
}

fn write(path: &Path, text: &str) {
    assert!(std::fs::write(path, text).is_ok(), "{}", path.display());
}

#[tokio::test]
async fn a_built_list_checks_out_with_its_count() {
    let dir = Dir::new("good");
    write(&dir.0.join("hashes.txt"), &lines(5_000));
    let env = dir.env(&[]);
    let (status, out, err) = zn(
        &[
            "passwords",
            "build",
            "--from",
            "hashes.txt",
            "--out",
            "list.bin",
            "--shard-entries",
            "1000",
            "--source",
            "fixture",
        ],
        &env,
    )
    .await;
    assert_eq!(status, 0, "{err}");
    assert!(
        out.contains("5000 entries in 5 shard(s)") && out.contains("5000 lines read, 5000 kept"),
        "{out}"
    );
    assert!(!dir.0.join("list.bin.tmp").exists());

    let (status, out, err) = zn(&["passwords", "check", "list.bin"], &env).await;
    assert_eq!(status, 0, "{err}");
    assert!(
        out.contains("breached list verified")
            && out.contains("5000 entries in 5 shard(s)")
            && out.contains("built 0 day(s) ago")
            && out.contains("source \"fixture\""),
        "{out}"
    );

    // --min-count keeps only the hashes seen often enough (counts run 1 to 7).
    let (status, out, err) = zn(
        &[
            "passwords",
            "build",
            "--from",
            "hashes.txt",
            "--out",
            "few.bin",
            "--min-count",
            "7",
        ],
        &env,
    )
    .await;
    assert_eq!(status, 0, "{err}");
    assert!(out.contains("5000 lines read, 714 kept"), "{out}");
}

#[tokio::test]
async fn a_bad_line_names_its_place_and_leaves_nothing() {
    let dir = Dir::new("bad");
    let mut text = lines(10);
    text.push_str("not a hash line\n");
    write(&dir.0.join("hashes.txt"), &text);
    let env = dir.env(&[]);
    let (status, out, err) = zn(
        &[
            "passwords",
            "build",
            "--from",
            "hashes.txt",
            "--out",
            "list.bin",
        ],
        &env,
    )
    .await;
    assert_eq!(status, 1);
    assert_eq!(out, "");
    assert!(
        err.starts_with("ZN-A624") && err.contains("hashes.txt") && err.contains("11"),
        "{err}"
    );
    assert!(!dir.0.join("list.bin").exists() && !dir.0.join("list.bin.tmp").exists());
}

#[tokio::test]
async fn a_damaged_or_oversized_list_is_refused() {
    let dir = Dir::new("damaged");
    write(&dir.0.join("hashes.txt"), &lines(2_000));
    let env = dir.env(&[]);
    let (status, _, err) = zn(
        &[
            "passwords",
            "build",
            "--from",
            "hashes.txt",
            "--out",
            "list.bin",
        ],
        &env,
    )
    .await;
    assert_eq!(status, 0, "{err}");

    // Over the size limit before anything is read.
    let small = dir.env(&[("ZN_BREACHED_MAX_BYTES", "1024")]);
    let (status, _, err) = zn(&["passwords", "check", "list.bin"], &small).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-A622") && err.contains("ZN_BREACHED_MAX_BYTES"),
        "{err}"
    );

    // A limit out of range.
    let bad = dir.env(&[("ZN_BREACHED_MAX_SHARDS", "0")]);
    let (status, _, err) = zn(&["passwords", "check", "list.bin"], &bad).await;
    assert_eq!(status, 1);
    assert!(err.starts_with("ZN-H430: ZN_BREACHED_MAX_SHARDS"), "{err}");

    // One body byte flipped: the body's SHA-256 no longer matches.
    let path = dir.0.join("list.bin");
    let mut bytes = std::fs::read(&path).unwrap_or_default();
    assert!(bytes.len() > 100);
    if let Some(b) = bytes.get_mut(10) {
        *b ^= 1;
    }
    assert!(std::fs::write(&path, &bytes).is_ok());
    let (status, out, err) = zn(&["passwords", "check", "list.bin"], &env).await;
    assert_eq!(status, 1);
    assert_eq!(out, "");
    assert!(err.starts_with("ZN-A622"), "{err}");

    let (status, _, err) = zn(&["passwords", "check", "missing.bin"], &env).await;
    assert_eq!(status, 1);
    assert!(err.starts_with("ZN-A622"), "{err}");
}

#[tokio::test]
async fn usage_errors_exit_two() {
    let dir = Dir::new("usage");
    let env = dir.env(&[]);
    for args in [
        &["passwords"][..],
        &["passwords", "fetch"],
        &["passwords", "build", "--out", "x.bin"],
        &["passwords", "build", "--from", "x.txt"],
        &[
            "passwords",
            "build",
            "--from",
            "x",
            "--out",
            "y",
            "--min-count",
            "many",
        ],
        &["passwords", "build", "--from", "x", "--out", "y", "extra"],
        &["passwords", "check"],
        &["passwords", "check", "a.bin", "b.bin"],
    ] {
        let (status, _, err) = zn(args, &env).await;
        assert_eq!(status, 2, "{args:?}: {err}");
        assert!(err.starts_with("ZN-C701"), "{args:?}: {err}");
    }
    // Out-of-range options are the builder's refusal.
    let (status, _, err) = zn(
        &[
            "passwords",
            "build",
            "--from",
            "x",
            "--out",
            "y",
            "--min-count",
            "0",
        ],
        &env,
    )
    .await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-A627") && err.contains("--min-count"),
        "{err}"
    );

    for args in [&["passwords", "--help"][..], &["help", "passwords"]] {
        let (status, out, _) = zn(args, &env).await;
        assert_eq!(status, 0);
        assert!(out.starts_with("zn passwords build"), "{out}");
    }
    let (_, out, _) = zn(&["help"], &env).await;
    assert!(out.contains("passwords check <file>"), "{out}");
}

#[test]
fn the_age_is_whole_days_and_never_negative() {
    let checked = zn_auth::breached::Checked {
        entries: 3,
        shards: 1,
        bytes: 99,
        built_at: 1_000_000,
        source: "s".to_owned(),
    };
    let line = |now: u64| {
        let mut out = Vec::new();
        assert!(
            zn_cli::passwords::write_checked(&mut out, Path::new("l.bin"), &checked, now).is_ok()
        );
        String::from_utf8_lossy(&out).into_owned()
    };
    assert!(line(1_000_000 + 86_399).contains("built 0 day(s) ago"));
    assert!(line(1_000_000 + 86_400 * 31).contains("built 31 day(s) ago"));
    assert!(
        line(5).contains("built 0 day(s) ago"),
        "a clock behind the build"
    );
}
