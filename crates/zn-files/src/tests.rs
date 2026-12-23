//! The filestore without a database: slots, rates, the spool and its shares, hashing and the type.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::*;

const T1: TenantId = TenantId(1);
const T2: TenantId = TenantId(2);
const T3: TenantId = TenantId(3);
const MIB: u64 = 1 << 20;

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("zn-files-lib-{name}-{}", std::process::id())))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Small shares, so the edges are reached with a few MiB.
fn settings(root: &Path) -> Settings {
    Settings {
        store: Some(StoreKind::Local {
            dir: root.join("files"),
        }),
        spool_dir: root.join("spool"),
        max_bytes: MIB,
        uploads: 2,
        uploads_per_tenant: 1,
        spool_bytes: 3 * MIB,
        spool_tenant_bytes: 2 * MIB,
        ..Settings::default()
    }
}

fn open(s: Settings) -> Files {
    match Files::open(s) {
        Ok(Some(f)) => f,
        other => panic!("expected a filestore, got {other:?}"),
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|e| panic!("{e}"))
}

fn spool_files(files: &Files) -> usize {
    std::fs::read_dir(files.spool.dir()).map_or(0, Iterator::count)
}

#[test]
fn no_store_is_no_filestore() {
    assert!(matches!(Files::open(Settings::default()), Ok(None)));
}

#[test]
fn an_inconsistent_or_unusable_store_is_refused_at_start() {
    let t = Temp::new("refused");
    let s = Settings {
        max_bytes: 3 * MIB,
        ..settings(&t.0)
    };
    assert!(matches!(
        Files::open(s),
        Err(FilesError::Setting {
            var: "ZN_FILES_MAX_BYTES",
            ..
        })
    ));
    std::fs::create_dir_all(&t.0).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(t.0.join("plain"), b"x").unwrap_or_else(|e| panic!("{e}"));
    let s = Settings {
        store: Some(StoreKind::Local {
            dir: t.0.join("plain"),
        }),
        ..settings(&t.0)
    };
    assert!(matches!(
        Files::open(s),
        Err(FilesError::Setting {
            var: "ZN_FILES_DIR",
            ..
        })
    ));
    // The refused start left no spool directory behind.
    assert_eq!(
        std::fs::read_dir(t.0.join("spool")).map_or(0, Iterator::count),
        0
    );
}

#[test]
fn slots_are_never_queued_and_a_tenant_keeps_to_its_share() {
    let t = Temp::new("slots");
    let files = open(settings(&t.0));
    let a = files.admit(T1).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(a.tenant(), T1);
    assert!(matches!(
        files.admit(T1),
        Err(FilesError::Busy { tenant: true })
    ));
    let b = files.admit(T2).unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(
        files.admit(T3),
        Err(FilesError::Busy { tenant: false })
    ));
    drop(a);
    assert!(files.admit(T1).is_ok());
    drop(b);
    let s = files.stats();
    assert_eq!(
        (s.uploads.total, s.uploads.per_key, s.uploads.in_use),
        (2, 1, 0)
    );
    assert_eq!((s.spool.total, s.spool.per_key), (3, 2));
}

#[test]
fn a_tenant_is_refused_past_its_uploads_per_minute() {
    let t = Temp::new("rate");
    let files = open(Settings {
        tenant_uploads_per_minute: 1,
        ..settings(&t.0)
    });
    let now = Instant::now();
    let first = files.admit(T1).and_then(|s| files.begin(s, MIB, now));
    assert!(first.is_ok());
    drop(first);
    let again = files.admit(T1).and_then(|s| files.begin(s, MIB, now));
    assert!(
        matches!(
            again,
            Err(FilesError::Rate {
                setting: "ZN_FILES_TENANT_UPLOADS_PER_MINUTE",
                ..
            })
        ),
        "{again:?}"
    );
    assert!(
        files
            .admit(T2)
            .and_then(|s| files.begin(s, MIB, now))
            .is_ok()
    );
}

#[test]
fn the_body_is_counted_hashed_and_sniffed_from_its_spool_file() {
    let t = Temp::new("body");
    let files = open(settings(&t.0));
    rt().block_on(async {
        let now = Instant::now();
        let mut up = files
            .admit(T1)
            .and_then(|s| files.begin(s, 10, now))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(up.is_empty());
        assert_eq!(spool_files(&files), 1);
        up.push(b"ab", now).await.unwrap_or_else(|e| panic!("{e}"));
        up.push(b"c", now).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(up.len(), 3);
        let spooled = up.finish().await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(spooled.len, 3);
        assert_eq!(spooled.tenant(), T1);
        // SHA-256 of "abc" (FIPS 180-2, appendix B.1).
        let hex: String = spooled.sha256.iter().fold(String::new(), |mut out, b| {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{b:02x}"));
            out
        });
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(spooled.sniffed.kind, sniff::Kind::Known(sniff::TEXT));
        assert!(
            !format!("{spooled:?}").contains("ba78"),
            "Debug never prints the hash"
        );
        drop(spooled);
        assert_eq!(
            spool_files(&files),
            0,
            "the spool file goes with its upload"
        );
        let s = files.stats();
        assert_eq!((s.bytes, s.uploads.in_use, s.spool.in_use), (3, 0, 0));
    });
}

#[test]
fn the_size_limit_holds_at_its_edge_and_an_abandoned_upload_leaves_nothing() {
    let t = Temp::new("limit");
    let files = open(settings(&t.0));
    rt().block_on(async {
        let now = Instant::now();
        let mut up = files
            .admit(T1)
            .and_then(|s| files.begin(s, 10, now))
            .unwrap_or_else(|e| panic!("{e}"));
        up.push(&[b'x'; 10], now)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let over = up.push(b"y", now).await;
        assert!(
            matches!(over, Err(FilesError::TooLarge { limit: 10 })),
            "{over:?}"
        );
        assert_eq!(up.len(), 10, "nothing of the refused chunk was written");
        drop(up);
        assert_eq!(spool_files(&files), 0);
        assert_eq!(files.stats().uploads.in_use, 0);
    });
}

#[test]
fn the_spool_is_reserved_in_steps_against_the_tenant_share_and_the_whole() {
    let t = Temp::new("spool");
    let files = open(Settings {
        uploads: 4,
        uploads_per_tenant: 2,
        ..settings(&t.0)
    });
    rt().block_on(async {
        let now = Instant::now();
        let mb = vec![0_u8; usize::try_from(MIB).unwrap_or(0)];
        let mut a = files
            .admit(T1)
            .and_then(|s| files.begin(s, 4 * MIB, now))
            .unwrap_or_else(|e| panic!("{e}"));
        a.push(&mb, now).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(files.stats().spool.in_use, 1);
        a.push(&mb, now).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(files.stats().spool.in_use, 2);
        // The tenant's share (2 MiB) is full: one byte more is refused, the upload keeps its steps.
        let full = a.push(b"x", now).await;
        assert!(matches!(full, Err(FilesError::SpoolFull)), "{full:?}");
        // So is a second upload of the tenant, at its first step.
        let second = files.admit(T1).and_then(|s| files.begin(s, MIB, now));
        assert!(matches!(second, Err(FilesError::SpoolFull)), "{second:?}");
        // Another tenant gets the one step the whole has left, and not a second.
        let mut b = files
            .admit(T2)
            .and_then(|s| files.begin(s, 4 * MIB, now))
            .unwrap_or_else(|e| panic!("{e}"));
        b.push(&mb, now).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            b.push(b"x", now).await,
            Err(FilesError::SpoolFull)
        ));
        drop(a);
        assert!(
            b.push(b"x", now).await.is_ok(),
            "the freed steps serve the next one"
        );
    });
}

#[test]
fn a_tenant_is_refused_past_its_bytes_per_minute_as_they_arrive() {
    let t = Temp::new("bytes");
    let files = open(Settings {
        tenant_upload_bytes_per_minute: 100,
        // Low enough for the start checks: one upload at it brings 60 bytes a minute, and the
        // largest file arrives at it in 1,024 s.
        upload_min_rate: 1,
        max_bytes: 1024,
        ..settings(&t.0)
    });
    rt().block_on(async {
        let now = Instant::now();
        let mut up = files
            .admit(T1)
            .and_then(|s| files.begin(s, MIB, now))
            .unwrap_or_else(|e| panic!("{e}"));
        up.push(&[0; 100], now).await.unwrap_or_else(|e| panic!("{e}"));
        let over = up.push(&[0; 1], now).await;
        assert!(
            matches!(over, Err(FilesError::Rate { setting: "ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE", retry }) if retry > Duration::ZERO),
            "{over:?}"
        );
    });
}

#[test]
fn close_removes_the_instance_spool_directory() {
    let t = Temp::new("close");
    let files = open(settings(&t.0));
    let dir = files.spool.dir().to_owned();
    assert!(dir.exists());
    assert!(matches!(files.store(), Store::Local(_)));
    assert_eq!(files.settings().uploads, 2);
    files.close();
    assert!(!dir.exists());
}
