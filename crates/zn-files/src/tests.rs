//! The filestore without a database: slots, rates, the spool and its shares, hashing and the type.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;

const T1: TenantId = TenantId(1);
const T2: TenantId = TenantId(2);
const T3: TenantId = TenantId(3);
const U1: i64 = 1;
const U2: i64 = 2;
const U3: i64 = 3;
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
        uploads_per_user: 1,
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

/// An upload of `tenant`'s first user, begun.
async fn begin(
    files: &Files,
    tenant: TenantId,
    limit: u64,
    now: Instant,
) -> Result<Upload<'_>, FilesError> {
    files.begin(files.admit(tenant, U1)?, limit, now).await
}

/// A hang guard for the waits below, never a bound on their time.
const HANG: Duration = Duration::from_secs(60);

/// Waits until `done`; `what` says what never came.
async fn until(what: &str, done: impl Fn() -> bool) {
    let reached = tokio::time::timeout(HANG, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "{what} never came");
}

/// Waits until every upload is over: no spool file, no slot and no spool byte held. A dropped upload
/// removes its file as a task of its own, so its end comes a little later.
async fn cleared(files: &Files) {
    until("the end of every upload", || {
        let s = files.stats();
        let held = s.uploads.in_use + s.uploads_user.in_use + s.spool.in_use;
        held == 0 && spool_files(files) == 0
    })
    .await;
}

/// Takes a file step for a third tenant, whose disk stalls until the sender is used or dropped.
async fn stall(files: &Files) -> mpsc::Sender<()> {
    let (release, disk) = mpsc::channel::<()>();
    let steps = files.steps.clone();
    tokio::spawn(async move {
        steps
            .run(T3, move || {
                let _ = disk.recv();
                Ok(())
            })
            .await
    });
    until("the stalled step", || files.stats().steps.in_use == 1).await;
    release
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
    // A share no upload would fit in.
    let s = Settings {
        uploads_per_user: 0,
        ..settings(&t.0)
    };
    assert!(matches!(
        Files::open(s),
        Err(FilesError::Setting {
            var: "ZN_FILES_UPLOADS_PER_USER",
            ..
        })
    ));
    // The refused starts left no spool directory behind.
    assert_eq!(
        std::fs::read_dir(t.0.join("spool")).map_or(0, Iterator::count),
        0
    );
}

#[test]
fn slots_are_never_queued_and_a_tenant_keeps_to_its_share() {
    let t = Temp::new("slots");
    let files = open(settings(&t.0));
    let a = files.admit(T1, U1).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(a.tenant(), T1);
    assert!(matches!(
        files.admit(T1, U2),
        Err(FilesError::Busy(Slots::Tenant))
    ));
    let b = files.admit(T2, U1).unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(
        files.admit(T3, U1),
        Err(FilesError::Busy(Slots::Process))
    ));
    drop(a);
    assert!(files.admit(T1, U1).is_ok());
    drop(b);
    let s = files.stats();
    assert_eq!(
        (s.uploads.total, s.uploads.per_key, s.uploads.in_use),
        (2, 1, 0)
    );
    assert_eq!((s.spool.total, s.spool.per_key), (3, 2));
}

#[test]
fn a_user_at_their_share_leaves_the_tenants_other_slots_to_their_colleagues() {
    let t = Temp::new("users");
    let files = open(Settings {
        uploads: 3,
        uploads_per_tenant: 2,
        uploads_per_user: 1,
        ..settings(&t.0)
    });
    let in_use = || {
        let s = files.stats();
        (s.uploads.in_use, s.uploads_user.in_use)
    };
    let first = files.admit(T1, U1).unwrap_or_else(|e| panic!("{e}"));
    // At the limit: the user's next upload is refused and takes nothing of the tenant's.
    assert!(matches!(
        files.admit(T1, U1),
        Err(FilesError::Busy(Slots::User))
    ));
    assert_eq!(in_use(), (1, 1));
    // A second user's starts while the first holds all of their share.
    let second = files.admit(T1, U2).unwrap_or_else(|e| panic!("{e}"));
    // Now the tenant is full: a third user is refused for it and keeps nothing of their own share.
    assert!(matches!(
        files.admit(T1, U3),
        Err(FilesError::Busy(Slots::Tenant))
    ));
    assert_eq!(in_use(), (2, 2));
    // The same user id in another tenant is another user.
    let other = files.admit(T2, U1).unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(
        files.admit(T3, U1),
        Err(FilesError::Busy(Slots::Process))
    ));
    drop((second, other));
    assert_eq!(in_use(), (1, 1));
    drop(first);
    assert!(files.admit(T1, U1).is_ok(), "the share came back");
    // Each refusal is counted where its bound is: the full process by the slots, never by the users'.
    let s = files.stats();
    let (slots, users) = (s.uploads, s.uploads_user);
    assert_eq!((slots.total, slots.per_key, slots.in_use), (3, 2, 0));
    assert_eq!((slots.busy_total, slots.busy_key), (1, 1));
    assert_eq!((users.total, users.per_key, users.in_use), (6, 1, 0));
    assert_eq!((users.busy_total, users.busy_key), (0, 1));
}

#[test]
fn a_tenant_is_refused_past_its_uploads_per_minute() {
    let t = Temp::new("rate");
    let files = open(Settings {
        tenant_uploads_per_minute: 1,
        ..settings(&t.0)
    });
    rt().block_on(async {
        let now = Instant::now();
        let first = begin(&files, T1, MIB, now).await;
        assert!(first.is_ok(), "{first:?}");
        drop(first);
        cleared(&files).await;
        let again = begin(&files, T1, MIB, now).await;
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
        assert!(begin(&files, T2, MIB, now).await.is_ok());
    });
}

#[test]
fn the_body_is_counted_hashed_and_sniffed_from_its_spool_file() {
    let t = Temp::new("body");
    let files = open(settings(&t.0));
    rt().block_on(async {
        let now = Instant::now();
        let mut up = begin(&files, T1, 10, now)
            .await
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
        // A wait nothing cuts short: once it is over, so is the upload.
        spooled.held.remove(HANG).await;
        assert_eq!(
            spool_files(&files),
            0,
            "the spool file goes with its upload"
        );
        let s = files.stats();
        assert_eq!((s.bytes, s.uploads.in_use, s.spool.in_use), (3, 0, 0));
        assert_eq!(s.uploads_user.in_use, 0);
    });
}

#[test]
fn the_size_limit_holds_at_its_edge_and_an_abandoned_upload_leaves_nothing() {
    let t = Temp::new("limit");
    let files = open(settings(&t.0));
    rt().block_on(async {
        let now = Instant::now();
        let mut up = begin(&files, T1, 10, now)
            .await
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
        cleared(&files).await;
    });
}

#[test]
fn the_spool_is_reserved_in_steps_against_the_tenant_share_and_the_whole() {
    let t = Temp::new("spool");
    let files = open(Settings {
        uploads: 4,
        uploads_per_tenant: 2,
        uploads_per_user: 2,
        ..settings(&t.0)
    });
    rt().block_on(async {
        let now = Instant::now();
        let mb = vec![0_u8; usize::try_from(MIB).unwrap_or(0)];
        let mut a = begin(&files, T1, 4 * MIB, now)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        a.push(&mb, now).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(files.stats().spool.in_use, 1);
        a.push(&mb, now).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(files.stats().spool.in_use, 2);
        // The tenant's share (2 MiB) is full: one byte more is refused, the upload keeps its steps.
        let full = a.push(b"x", now).await;
        assert!(matches!(full, Err(FilesError::SpoolFull)), "{full:?}");
        // So is a second upload of the tenant, at its first step.
        let second = begin(&files, T1, MIB, now).await;
        assert!(matches!(second, Err(FilesError::SpoolFull)), "{second:?}");
        // Another tenant gets the one step the whole has left, and not a second.
        let mut b = begin(&files, T2, 4 * MIB, now)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        b.push(&mb, now).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            b.push(b"x", now).await,
            Err(FilesError::SpoolFull)
        ));
        drop(a);
        until("the first upload's spool bytes", || {
            files.stats().spool.in_use == 1
        })
        .await;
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
        let mut up = begin(&files, T1, MIB, now)
            .await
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

// ── No file step on an async thread | #1007 ──
// One thread runs every task of these tests, so a blocking call on it would hang them.

/// One file step for the whole process, so one stalled disk holds up every other step.
fn one_step(root: &Path) -> Settings {
    Settings {
        store_steps: 1,
        store_steps_per_tenant: 1,
        ..settings(root)
    }
}

#[test]
fn an_upload_begins_and_ends_through_the_file_steps() {
    let t = Temp::new("steps");
    let files = open(one_step(&t.0));
    rt().block_on(async {
        let release = stall(&files).await;
        let slot = files.admit(T1, U1).unwrap_or_else(|e| panic!("{e}"));
        let mut starting = std::pin::pin!(files.begin(slot, MIB, Instant::now()));
        tokio::select! {
            biased;
            early = &mut starting => panic!("it began without a file step: {early:?}"),
            () = tokio::task::yield_now() => {}
        }
        assert_eq!(spool_files(&files), 0, "no step, no file");
        let _ = release.send(());
        let up = starting.await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(spool_files(&files), 1);

        // The disk stalls again, and the upload is dropped: its file waits for a step, and the slot and
        // the bytes wait with it.
        let release = stall(&files).await;
        drop(up);
        until("the waiting removal", || files.stats().steps.waiters == 1).await;
        let s = files.stats();
        assert_eq!((s.uploads.in_use, s.spool.in_use), (1, 1));
        assert_eq!(spool_files(&files), 1);
        assert!(matches!(
            files.admit(T1, U1),
            Err(FilesError::Busy(Slots::User))
        ));
        let _ = release.send(());
        cleared(&files).await;
    });
}

#[test]
fn an_upload_cut_while_its_file_is_made_keeps_its_slot_until_the_file_is_gone() {
    let t = Temp::new("cut");
    let files = open(settings(&t.0));
    rt().block_on(async {
        let slot = files.admit(T1, U1).unwrap_or_else(|e| panic!("{e}"));
        let (release, disk) = mpsc::channel::<()>();
        // The disk stalls while the file is made; another task of the same thread goes on, and then the
        // upload is cut.
        tokio::select! {
            biased;
            early = files.begin_with(slot, MIB, Instant::now(), move |path| {
                let _ = disk.recv();
                spool::create(path)
            }) => panic!("it began on a stalled disk: {early:?}"),
            () = until("the step making the file", || files.stats().steps.in_use == 1) => {}
        }
        let s = files.stats();
        assert_eq!((s.uploads.in_use, s.spool.in_use), (1, 1));
        assert!(matches!(
            files.admit(T1, U1),
            Err(FilesError::Busy(Slots::User))
        ));
        let _ = release.send(());
        cleared(&files).await;
        assert!(files.admit(T1, U1).is_ok());
    });
}

#[test]
fn a_begin_that_fails_gives_its_slot_back_at_once() {
    let t = Temp::new("fails");
    let files = open(Settings {
        // A step waits half of it for its permit: not at all.
        store_timeout: Duration::ZERO,
        ..one_step(&t.0)
    });
    rt().block_on(async {
        let none_held = || {
            let s = files.stats();
            (s.uploads.in_use, s.spool.in_use) == (0, 0)
        };
        // The disk is full when the file is made.
        let slot = files.admit(T1, U1).unwrap_or_else(|e| panic!("{e}"));
        let full = files
            .begin_with(slot, MIB, Instant::now(), |_| {
                Err(io::ErrorKind::StorageFull.into())
            })
            .await;
        assert!(matches!(full, Err(FilesError::SpoolFull)), "{full:?}");
        assert!(none_held());
        // A step that panics is the spool failing, not the store.
        let slot = files.admit(T1, U1).unwrap_or_else(|e| panic!("{e}"));
        let broken = files
            .begin_with(slot, MIB, Instant::now(), |_| panic!("canary-open-text"))
            .await;
        assert!(
            matches!(broken, Err(FilesError::Spool(io::ErrorKind::Other))),
            "{broken:?}"
        );
        assert!(none_held());
        // No file step comes free.
        let release = stall(&files).await;
        let busy = begin(&files, T1, MIB, Instant::now()).await;
        assert!(
            matches!(busy, Err(FilesError::Steps { tenant: false })),
            "{busy:?}"
        );
        assert!(none_held());
        assert_eq!(spool_files(&files), 0);
        drop(release);
    });
}

#[test]
fn a_removal_refused_its_file_step_asks_again_until_the_file_is_gone() {
    let t = Temp::new("again");
    let files = open(Settings {
        store_timeout: Duration::ZERO,
        ..one_step(&t.0)
    });
    rt().block_on(async {
        let up = begin(&files, T1, MIB, Instant::now())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let release = stall(&files).await;
        drop(up);
        until("the second refusal", || files.stats().steps.busy_total >= 2).await;
        assert_eq!(spool_files(&files), 1);
        assert_eq!(files.stats().uploads.in_use, 1);
        drop(release);
        cleared(&files).await;
    });
}

#[test]
fn a_stored_upload_never_waits_for_a_stalled_disk_to_remove_its_spool_file() {
    let t = Temp::new("removal");
    let files = open(one_step(&t.0));
    rt().block_on(async {
        let spooled = async || {
            let up = begin(&files, T1, MIB, Instant::now()).await;
            let up = up.unwrap_or_else(|e| panic!("{e}"));
            up.finish().await.unwrap_or_else(|e| panic!("{e}"))
        };
        let first = spooled().await;
        let release = stall(&files).await;
        // Its wait is over with the disk still stalled: the file and the slot are there.
        first.held.remove(Duration::ZERO).await;
        assert_eq!(spool_files(&files), 1);
        assert_eq!(files.stats().uploads.in_use, 1);
        // The removal goes on by itself.
        drop(release);
        cleared(&files).await;
        // The same through the door the server uses.
        spooled().await.remove().await;
        cleared(&files).await;
    });
}

#[test]
fn an_upload_cut_in_the_middle_of_a_step_keeps_its_slot_until_the_step_ends() {
    let t = Temp::new("middle");
    // Steps to spare, so nothing but the step on the file holds the removal back.
    let files = open(settings(&t.0));
    rt().block_on(async {
        let up = begin(&files, T1, MIB, Instant::now())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let (release, disk) = mpsc::channel::<()>();
        // The disk stalls in the middle of a write, and the upload is cut there.
        tokio::select! {
            biased;
            early = up.held.step(move |_| {
                let _ = disk.recv();
                Ok(())
            }) => panic!("the write ended on a stalled disk: {early:?}"),
            () = until("the stalled write", || files.stats().steps.in_use == 1) => {}
        }
        drop(up);
        // One thread runs the tasks in the order they were spawned: the removal had its go before this.
        let _ = tokio::spawn(async {}).await;
        let s = files.stats();
        assert_eq!(
            (s.uploads.in_use, s.uploads_user.in_use, s.spool.in_use),
            (1, 1, 1)
        );
        assert_eq!(
            (s.steps.in_use, s.steps.waiters),
            (1, 0),
            "the removal takes no permit, and waits for none, before the write has ended"
        );
        assert_eq!(spool_files(&files), 1);
        let _ = release.send(());
        cleared(&files).await;
        assert!(files.admit(T1, U1).is_ok());
    });
}

#[test]
fn a_cut_while_the_end_of_a_stored_upload_waits_stops_no_removal() {
    let t = Temp::new("waiting");
    let files = open(one_step(&t.0));
    rt().block_on(async {
        let up = begin(&files, T1, MIB, Instant::now())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let spooled = up.finish().await.unwrap_or_else(|e| panic!("{e}"));
        let release = stall(&files).await;
        // The client leaves while its stored upload waits for the spool file to go.
        tokio::select! {
            biased;
            () = spooled.held.remove(HANG) => panic!("it was removed without a file step"),
            () = until("the waiting removal", || files.stats().steps.waiters == 1) => {}
        }
        assert_eq!(files.stats().steps.waiters, 1, "the removal still waits");
        assert_eq!(files.stats().uploads.in_use, 1);
        assert_eq!(spool_files(&files), 1);
        drop(release);
        cleared(&files).await;
    });
}

#[test]
fn a_write_that_waits_longer_than_a_window_for_its_step_is_not_the_clients_fault() {
    let t = Temp::new("pace");
    let files = open(one_step(&t.0));
    rt().block_on(async {
        let mut up = begin(&files, T1, MIB, Instant::now())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let release = stall(&files).await;
        let window = Duration::from_millis(20);
        let start = Instant::now();
        let mut pace = Pace::with(start, window, 100, Duration::from_secs(3600));
        assert!(pace.arrived(start, 10).is_ok());
        // The disk is busy for two windows while the client's ten bytes wait to be written.
        let busy = async move {
            tokio::time::sleep(2 * window).await;
            drop(release);
        };
        let (written, ()) = tokio::join!(pace.step(up.push(&[b'x'; 10], start)), busy);
        written.unwrap_or_else(|e| panic!("{e}"));
        // The instants are made up from here on, so a slow machine decides nothing.
        let on_time = pace.waited(start + 2 * window);
        assert!(on_time.is_ok(), "refused for the disk's time: {on_time:?}");
        // The client's own time still counts: nothing more by the end of its window is too slow.
        let late = pace.waited(pace.deadline());
        assert!(
            matches!(
                late,
                Err(FilesError::TooSlow {
                    setting: "ZN_FILES_UPLOAD_MIN_RATE"
                })
            ),
            "{late:?}"
        );
    });
}
