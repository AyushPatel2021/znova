//! The local driver on a temporary directory.

use std::os::unix::fs::PermissionsExt as _;

use super::*;

const T1: TenantId = TenantId(1);
const T2: TenantId = TenantId(2);
const WAIT: Duration = Duration::from_secs(10);

struct Dirs {
    root: PathBuf,
}

fn steps(total: u32, per_tenant: u32, wait: Duration) -> Steps {
    let fair = zn_fair::Fair::new(total, per_tenant).unwrap_or_else(|e| panic!("{e}"));
    Steps::new(fair, wait)
}

impl Dirs {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("zn-files-store-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("spool")).unwrap_or_else(|e| panic!("{e}"));
        Self { root }
    }

    fn store(&self) -> Store {
        self.store_under(steps(64, 16, WAIT))
    }

    fn store_under(&self, steps: Steps) -> Store {
        let local = Local::open(&self.root.join("files"), &self.root.join("spool"), steps)
            .unwrap_or_else(|e| panic!("{e}"));
        Store::Local(local)
    }

    fn spooled(&self, name: &str, bytes: &[u8]) -> PathBuf {
        // Private, as `Spool::create` makes it: the object is the same file.
        let path = self.root.join("spool").join(name);
        std::fs::write(&path, bytes).unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .unwrap_or_else(|e| panic!("{e}"));
        path
    }
}

impl Drop for Dirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|e| panic!("{e}"))
}

async fn read_all(
    store: &Store,
    key: Key,
    range: Option<std::ops::Range<u64>>,
) -> Result<Vec<u8>, FilesError> {
    let mut stream = store.get(key, range, WAIT).await?;
    let mut out = Vec::new();
    while let Some(chunk) = stream.chunk().await? {
        assert!(chunk.len() <= CHUNK);
        out.extend(chunk);
    }
    Ok(out)
}

#[test]
fn a_stored_object_is_the_spool_file_linked_under_its_key() {
    let dirs = Dirs::new("put");
    let store = dirs.store();
    let bytes: Vec<u8> = (0..200_000_u32)
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let spool = dirs.spooled("a", &bytes);
    let key = Key::new(T1, BlobId(7));
    assert_eq!(key.to_string(), "t/1/7");
    assert_eq!((key.tenant(), key.blob()), (T1, BlobId(7)));
    rt().block_on(async {
        let sha = [0; 32];
        let turns = Turns::default();
        let source = Source {
            path: &spool,
            len: bytes.len() as u64,
            sha256: &sha,
            turns: &turns,
        };
        store
            .put(key, source, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        // The same bytes again (two uploads of new bytes at once) are harmless.
        store
            .put(key, source, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let path = dirs.root.join("files/t/1/7");
        let mode = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.permissions().mode() & 0o777);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dirs.root.join("files/t/1")), 0o700);
        assert_eq!(mode(&dirs.root.join("files/t")), 0o700);
        // The spool file stays (its guard removes it); the object outlives it.
        std::fs::remove_file(&spool).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            store.head(key, WAIT).await.ok(),
            Some(Some(Meta {
                len: bytes.len() as u64
            }))
        );
        assert_eq!(
            store.head(Key::new(T2, BlobId(7)), WAIT).await.ok(),
            Some(None)
        );
        assert_eq!(read_all(&store, key, None).await.ok(), Some(bytes.clone()));
        assert_eq!(
            read_all(&store, key, Some(70_000..140_001)).await.ok(),
            Some(bytes[70_000..140_001].to_vec())
        );
        assert_eq!(
            read_all(&store, key, Some(5..5)).await.ok(),
            Some(Vec::new())
        );
        // A range past the object, or reversed, is unlike its metadata.
        let past = store.get(key, Some(0..200_001), WAIT).await;
        assert!(matches!(past, Err(FilesError::Mismatch { .. })), "{past:?}");
        #[allow(clippy::reversed_empty_ranges)]
        let reversed = store.get(key, Some(9..3), WAIT).await;
        assert!(
            matches!(reversed, Err(FilesError::Mismatch { .. })),
            "{reversed:?}"
        );
        // An object cut after its read began ends early: unlike its metadata.
        let mut stream = store
            .get(key, None, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_len(10))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            stream.chunk().await.ok().flatten().map(|c| c.len()),
            Some(10)
        );
        assert!(matches!(
            stream.chunk().await,
            Err(FilesError::Mismatch { .. })
        ));
        // A missing object cannot be read.
        assert!(matches!(
            store.get(Key::new(T2, BlobId(1)), None, WAIT).await,
            Err(FilesError::Store(_))
        ));
    });
}

#[test]
fn a_key_held_with_another_length_is_refused() {
    let dirs = Dirs::new("mismatch");
    let store = dirs.store();
    let key = Key::new(T1, BlobId(1));
    rt().block_on(async {
        let sha = [0; 32];
        let turns = Turns::default();
        let a = dirs.spooled("a", b"first");
        let b = dirs.spooled("b", b"second!");
        store
            .put(
                key,
                Source {
                    path: &a,
                    len: 5,
                    sha256: &sha,
                    turns: &turns,
                },
                WAIT,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let refused = store
            .put(
                key,
                Source {
                    path: &b,
                    len: 7,
                    sha256: &sha,
                    turns: &turns,
                },
                WAIT,
            )
            .await;
        assert!(
            matches!(refused, Err(FilesError::Mismatch { .. })),
            "{refused:?}"
        );
        let missing = dirs.root.join("spool/none");
        let refused = store
            .put(
                Key::new(T1, BlobId(2)),
                Source {
                    path: &missing,
                    len: 0,
                    sha256: &sha,
                    turns: &turns,
                },
                WAIT,
            )
            .await;
        assert!(matches!(refused, Err(FilesError::Store(_))), "{refused:?}");
    });
}

#[test]
fn delete_and_list_page_by_blob_id() {
    let dirs = Dirs::new("list");
    let store = dirs.store();
    rt().block_on(async {
        let sha = [0; 32];
        let turns = Turns::default();
        let src = dirs.spooled("x", b"x");
        for id in [3, 1, 10, 2, 7] {
            store
                .put(
                    Key::new(T1, BlobId(id)),
                    Source {
                        path: &src,
                        len: 1,
                        sha256: &sha,
                        turns: &turns,
                    },
                    WAIT,
                )
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(dirs.root.join("files/t/1/stray"), b"").unwrap_or_else(|e| panic!("{e}"));
        let first = store
            .list(T1, BlobId(0), 2, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            first,
            Listed {
                blobs: vec![BlobId(1), BlobId(2)],
                more: true
            }
        );
        let next = store
            .list(T1, BlobId(2), 2, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            next,
            Listed {
                blobs: vec![BlobId(3), BlobId(7)],
                more: true
            }
        );
        let last = store
            .list(T1, BlobId(7), 2, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            last,
            Listed {
                blobs: vec![BlobId(10)],
                more: false
            }
        );
        let none = store
            .list(T2, BlobId(0), 2, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            none,
            Listed {
                blobs: Vec::new(),
                more: false
            }
        );
        store
            .delete(&[Key::new(T1, BlobId(3)), Key::new(T1, BlobId(99))], WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            store.head(Key::new(T1, BlobId(3)), WAIT).await.ok(),
            Some(None)
        );
        let after = store
            .list(T1, BlobId(0), 10, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            after.blobs,
            vec![BlobId(1), BlobId(2), BlobId(7), BlobId(10)]
        );
    });
}

#[test]
fn a_store_call_past_its_timeout_is_refused() {
    rt().block_on(async {
        let slow = within(
            Duration::from_millis(1),
            std::future::pending::<Result<(), FilesError>>(),
        )
        .await;
        let Err(FilesError::Store(detail)) = slow else {
            panic!("expected ZN-F244, got {slow:?}");
        };
        assert!(detail.contains("ZN_FILES_STORE_TIMEOUT_MS"));
    });
}

#[test]
fn the_store_and_the_spool_must_share_a_filesystem() {
    let dirs = Dirs::new("fs");
    let shm = Path::new("/dev/shm");
    let other = shm.join(format!("zn-files-fs-{}", std::process::id()));
    if std::fs::create_dir_all(&other).is_err() {
        return;
    }
    let differ = device(&other).ok() != device(&dirs.root).ok();
    let refused = Local::open(&dirs.root.join("files"), &other, steps(1, 1, WAIT));
    if differ {
        assert!(
            matches!(&refused, Err(FilesError::Setting { var: "ZN_FILES_DIR", reason }) if reason.contains("another filesystem")),
            "{refused:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&other);
    // A store directory that cannot be made.
    let file = dirs.spooled("plain", b"x");
    let refused = Local::open(&file, &dirs.root.join("spool"), steps(1, 1, WAIT));
    assert!(
        matches!(
            refused,
            Err(FilesError::Setting {
                var: "ZN_FILES_DIR",
                ..
            })
        ),
        "{refused:?}"
    );
}

#[test]
fn an_existing_store_directory_open_to_others_is_made_private() {
    let dirs = Dirs::new("mode");
    let files = dirs.root.join("files");
    std::fs::create_dir_all(files.join("t")).unwrap_or_else(|e| panic!("{e}"));
    let mode = |p: &Path| {
        std::fs::metadata(p)
            .unwrap_or_else(|e| panic!("{e}"))
            .permissions()
            .mode()
            & 0o777
    };
    for (path, loose) in [(&files, 0o755), (&files.join("t"), 0o777)] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(loose))
            .unwrap_or_else(|e| panic!("{e}"));
    }
    drop(dirs.store());
    assert_eq!(mode(&files), 0o700);
    assert_eq!(mode(&files.join("t")), 0o700);
    // A private one is left as it is; one that cannot be read is refused with the reason.
    assert_eq!(tighten(&files), Ok(()));
    let gone = tighten(&dirs.root.join("gone"));
    assert!(
        gone.as_ref()
            .is_err_and(|r| r.starts_with("cannot be read")),
        "{gone:?}"
    );
}

// ── a store step that panics never shows its payload ──

#[test]
fn a_store_step_that_panics_answers_fixed_text() {
    let canary = format!("canary-store-{}-bearer", std::process::id());
    let payload = canary.clone();
    let under = steps(1, 1, WAIT);
    let failed = rt().block_on(under.run(T1, move || -> Result<(), FilesError> {
        assert!(payload.is_empty(), "a store step broke holding {payload}");
        Ok(())
    }));
    let Err(e) = failed else {
        panic!("the step panicked, so it failed");
    };
    let shown = format!("{e} {e:?}");
    assert!(shown.contains("the task panicked"), "{shown}");
    assert!(!shown.contains(&canary), "{shown}");
}

// ── every store call is a file step of its key's tenant ──

#[test]
fn a_store_call_without_a_free_step_is_refused_and_touches_nothing() {
    let dirs = Dirs::new("steps");
    let fair = zn_fair::Fair::new(2, 1).unwrap_or_else(|e| panic!("{e}"));
    let store = dirs.store_under(Steps::new(fair.clone(), Duration::ZERO));
    let src = dirs.spooled("a", b"bytes");
    let sha = [0; 32];
    let turns = Turns::default();
    let source = || Source {
        path: &src,
        len: 5,
        sha256: &sha,
        turns: &turns,
    };
    rt().block_on(async {
        // T1 holds its one step (a stalled call): its next call is refused, T2's still runs.
        let held = fair.try_acquire(&T1, 1).unwrap_or_else(|b| panic!("{b:?}"));
        let refused = store.put(Key::new(T1, BlobId(1)), source(), WAIT).await;
        assert!(
            matches!(refused, Err(FilesError::Steps { tenant: true })),
            "{refused:?}"
        );
        let looked = store.head(Key::new(T1, BlobId(1)), WAIT).await;
        assert!(
            matches!(looked, Err(FilesError::Steps { tenant: true })),
            "{looked:?}"
        );
        assert!(
            !dirs.root.join("files/t/1").exists(),
            "a refused put made nothing"
        );
        let other = store.put(Key::new(T2, BlobId(1)), source(), WAIT).await;
        assert!(other.is_ok(), "{other:?}");
        // Both steps held: every tenant is refused, a chunk read too.
        let mut stream = store
            .get(Key::new(T2, BlobId(1)), None, WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let held2 = fair.try_acquire(&T2, 1).unwrap_or_else(|b| panic!("{b:?}"));
        let chunk = stream.chunk().await;
        assert!(
            matches!(chunk, Err(FilesError::Steps { tenant: true })),
            "{chunk:?}"
        );
        let listed = store.list(TenantId(3), BlobId(0), 10, WAIT).await;
        assert!(
            matches!(listed, Err(FilesError::Steps { tenant: false })),
            "{listed:?}"
        );
        drop((held, held2));
        assert_eq!(
            stream.chunk().await.ok().flatten().as_deref(),
            Some(&b"bytes"[..])
        );
        // Deleting nothing takes no step.
        assert!(store.delete(&[], WAIT).await.is_ok());
    });
}

#[test]
fn a_delete_naming_two_tenants_is_refused_and_deletes_nothing() {
    let dirs = Dirs::new("mixed");
    let store = dirs.store();
    rt().block_on(async {
        let sha = [0; 32];
        let turns = Turns::default();
        let src = dirs.spooled("x", b"x");
        for key in [Key::new(T1, BlobId(1)), Key::new(T2, BlobId(1))] {
            let source = Source {
                path: &src,
                len: 1,
                sha256: &sha,
                turns: &turns,
            };
            store
                .put(key, source, WAIT)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        // Each step runs under one tenant's share: a batch of two tenants is a caller's bug.
        let mixed = [Key::new(T1, BlobId(1)), Key::new(T2, BlobId(1))];
        let refused = store.delete(&mixed, WAIT).await;
        assert!(
            matches!(refused, Err(FilesError::MixedTenants)),
            "{refused:?}"
        );
        for key in mixed {
            let held = store.head(key, WAIT).await.ok().flatten();
            assert!(held.is_some(), "{key} is still held");
        }
        // One tenant's keys still delete.
        store
            .delete(&[Key::new(T2, BlobId(1))], WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            store.head(Key::new(T2, BlobId(1)), WAIT).await.ok(),
            Some(None)
        );
    });
}

// ── a spool file is never removed under a write of it | #1007 ──

#[test]
fn a_put_that_outlives_its_caller_keeps_its_turn_at_the_spool_file() {
    let dirs = Dirs::new("turn");
    let fair = zn_fair::Fair::new(2, 2).unwrap_or_else(|e| panic!("{e}"));
    let store = dirs.store_under(Steps::new(fair.clone(), WAIT));
    // A spool file whose open blocks, as on a stalled disk, until somebody opens it for writing.
    let fifo = dirs.root.join("spool/fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo failed");
    let sha = [0; 32];
    let turns = Turns::default();
    let source = Source {
        path: &fifo,
        len: 5,
        sha256: &sha,
        turns: &turns,
    };
    let hang = Duration::from_secs(60);
    rt().block_on(async {
        let started = async {
            while fair.stats().in_use == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        // The caller lets go while the thread is at the file.
        tokio::select! {
            biased;
            early = store.put(Key::new(T1, BlobId(1)), source, hang) => {
                panic!("it stored a file nobody can open: {early:?}")
            }
            () = started => {}
        }
        let free = tokio::select! {
            biased;
            _ = turns.take() => true,
            () = tokio::task::yield_now() => false,
        };
        // The disk answers; only then is the verdict read, so a failure leaves no thread behind.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&fifo)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            !free,
            "the turn came back with the thread still at the file"
        );
        let after = tokio::time::timeout(hang, turns.take()).await;
        assert!(after.is_ok(), "the turn never came back");
    });
}
