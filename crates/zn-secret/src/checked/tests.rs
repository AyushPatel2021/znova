use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::*;

/// A fresh, empty folder of this test process, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-checked-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::fs::create_dir_all(&dir).is_ok());
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn file(&self, name: &str, mode: u32) -> PathBuf {
        let p = self.path(name);
        assert!(std::fs::write(&p, b"value").is_ok());
        assert!(std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).is_ok());
        p
    }

    /// A FIFO, made by `mkfifo` (std makes none without `unsafe`).
    fn fifo(&self, name: &str) -> PathBuf {
        let p = self.path(name);
        let made = std::process::Command::new("mkfifo")
            .arg("-m")
            .arg("600")
            .arg(&p)
            .status();
        assert!(made.is_ok_and(|s| s.success()), "mkfifo failed");
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn me() -> u32 {
    process_user().unwrap_or_else(|e| panic!("the test's user: {e}"))
}

/// [`open_for`] on another thread: a FIFO opened for reading would block until a writer comes, so
/// a refusal must arrive at once; the bound only stops a hung test.
fn opened(path: PathBuf, user: u32) -> Result<(), Refusal> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(open_for(&path, user).map(|_| ()));
    });
    rx.recv_timeout(Duration::from_secs(30))
        .unwrap_or_else(|_| panic!("the open blocked"))
}

#[test]
fn a_regular_file_and_a_link_to_one_open() {
    let s = Scratch::new();
    let user = me();
    let p = s.file("a", 0o600);
    let o = open_for(&p, user).unwrap_or_else(|e| panic!("{e}"));
    assert!(o.meta.is_file());
    assert_eq!(o.meta.len(), 5);
    let link = s.path("link");
    assert!(std::os::unix::fs::symlink(&p, &link).is_ok());
    assert_eq!(opened(link, user), Ok(()));
    assert_eq!(opened(s.file("ro", 0o400), user), Ok(()));
    assert!(open(&p).is_ok(), "this process's user owns it");
}

#[test]
fn a_fifo_a_folder_and_links_to_them_are_refused_at_once() {
    let s = Scratch::new();
    let user = me();
    let fifo = s.fifo("fifo");
    assert_eq!(opened(fifo.clone(), user), Err(Refusal::Kind));
    let to_fifo = s.path("to-fifo");
    assert!(std::os::unix::fs::symlink(&fifo, &to_fifo).is_ok());
    assert_eq!(opened(to_fifo, user), Err(Refusal::Kind));
    let dir = s.path("dir");
    assert!(std::fs::create_dir(&dir).is_ok());
    assert_eq!(opened(dir.clone(), user), Err(Refusal::Kind));
    let to_dir = s.path("to-dir");
    assert!(std::os::unix::fs::symlink(&dir, &to_dir).is_ok());
    assert_eq!(opened(to_dir, user), Err(Refusal::Kind));
    assert_eq!(
        opened(PathBuf::from("/dev/null"), user),
        Err(Refusal::Kind),
        "a device"
    );
}

#[test]
fn a_missing_file_and_a_dangling_link_cannot_be_read() {
    let s = Scratch::new();
    let user = me();
    assert!(matches!(
        opened(s.path("missing"), user),
        Err(Refusal::Read(_))
    ));
    let dangling = s.path("dangling");
    assert!(std::os::unix::fs::symlink(s.path("gone"), &dangling).is_ok());
    assert!(matches!(opened(dangling, user), Err(Refusal::Read(_))));
}

#[test]
fn modes_for_others_or_group_write_are_refused() {
    let s = Scratch::new();
    let user = me();
    for mode in [0o600, 0o400, 0o640, 0o440] {
        assert_eq!(opened(s.file(&format!("ok{mode:o}"), mode), user), Ok(()));
    }
    for mode in [0o644, 0o604, 0o602, 0o601, 0o660, 0o620, 0o670, 0o666] {
        assert_eq!(
            opened(s.file(&format!("loose{mode:o}"), mode), user),
            Err(Refusal::Mode(mode)),
            "{mode:o}"
        );
    }
    // The target's mode decides, not the link's.
    let target = s.file("target", 0o644);
    let link = s.path("link");
    assert!(std::os::unix::fs::symlink(&target, &link).is_ok());
    assert_eq!(opened(link, user), Err(Refusal::Mode(0o644)));
}

#[test]
fn another_owner_is_refused_and_root_accepted() {
    let s = Scratch::new();
    let user = me();
    let p = s.file("k", 0o600);
    if user == 0 {
        // Root owns the file: accepted for any server user.
        assert_eq!(opened(p, 4242), Ok(()));
        return;
    }
    let other = user.wrapping_add(1);
    assert_eq!(
        opened(p, other),
        Err(Refusal::Owner {
            owner: user,
            user: other
        })
    );
    // A root-owned system file passes the owner check (and fails only on what follows, if at all).
    let root_owned = PathBuf::from("/etc/hostname");
    if std::fs::metadata(&root_owned).is_ok_and(|m| m.uid() == 0) {
        assert!(!matches!(
            opened(root_owned, other),
            Err(Refusal::Owner { .. })
        ));
    }
}

#[test]
fn a_refusal_names_no_content() {
    for (refusal, shown) in [
        (
            Refusal::Read("not found".to_owned()),
            "cannot be read (not found)",
        ),
        (Refusal::Kind, "is not a regular file"),
        (
            Refusal::Owner { owner: 5, user: 6 },
            "is owned by user 5, neither the server's user 6 nor root",
        ),
        (
            Refusal::Mode(0o644),
            "has mode 644: others may read it or the group write it; chmod 600 or 640",
        ),
    ] {
        assert_eq!(refusal.to_string(), shown);
    }
}
