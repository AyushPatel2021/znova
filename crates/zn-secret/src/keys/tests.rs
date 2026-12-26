use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::limits::Limits;

/// A fresh, empty folder of this test process, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-secret-test-{}-{}",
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

    /// A file of `bytes` with `mode`.
    fn file(&self, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
        let p = self.path(name);
        assert!(std::fs::write(&p, bytes).is_ok());
        assert!(std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).is_ok());
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn v(n: u32) -> Version {
    Version::new(n).unwrap_or(Version::FIRST)
}

fn me() -> Result<u32, SecretError> {
    process_user()
}

#[test]
fn keygen_writes_a_key_file_load_accepts_and_never_replaces() -> Result<(), SecretError> {
    let s = Scratch::new();
    let p = s.path("znova.key");
    keygen(&p)?;
    let meta = std::fs::metadata(&p).map_err(|_| SecretError::Crypto)?;
    assert_eq!(meta.len(), 32);
    assert_eq!(meta.mode() & 0o077, 0, "mode {:o}", meta.mode());
    let key = MasterKey::load(&p, v(1))?;
    assert_eq!(key.version(), v(1));
    assert_eq!(
        keygen(&p).err(),
        Some(SecretError::KeygenExists { path: p.clone() })
    );
    let missing_dir = s.path("no/such/dir/znova.key");
    assert_eq!(
        keygen(&missing_dir).err().map(|e| e.code()),
        Some("ZN-G858")
    );
    // Two key files are two keys.
    let q = s.path("other.key");
    keygen(&q)?;
    let other = MasterKey::load(&q, v(1))?;
    assert_eq!(
        other.verify_check(&key.check_value()?).err(),
        Some(SecretError::WrongKey { version: 1 })
    );
    Ok(())
}

#[test]
fn a_loose_mode_a_bad_length_and_other_kinds_are_refused() -> Result<(), SecretError> {
    let s = Scratch::new();
    let user = me()?;
    let ok = [7_u8; 32];
    assert!(MasterKey::load_for(&s.file("a", &ok, 0o600), v(1), user).is_ok());
    assert!(MasterKey::load_for(&s.file("b", &ok, 0o400), v(1), user).is_ok());
    // The group may read (secret mounts often use a group), never write; other users nothing.
    assert!(MasterKey::load_for(&s.file("c", &ok, 0o640), v(1), user).is_ok());
    assert!(MasterKey::load_for(&s.file("c4", &ok, 0o440), v(1), user).is_ok());
    for (name, mode) in [
        ("d", 0o644),
        ("e", 0o604),
        ("f", 0o602),
        ("g", 0o601),
        ("h", 0o660),
        ("i", 0o620),
        ("j", 0o670),
    ] {
        let p = s.file(name, &ok, mode);
        assert_eq!(
            MasterKey::load_for(&p, v(1), user).err(),
            Some(SecretError::KeyFileMode { path: p, mode }),
            "{mode:o}"
        );
    }
    for (name, bytes) in [("h", 0_usize), ("i", 31), ("j", 33), ("k", 64)] {
        let p = s.file(name, &vec![1; bytes], 0o600);
        assert_eq!(
            MasterKey::load_for(&p, v(1), user).err(),
            Some(SecretError::KeyFileLength {
                path: p,
                bytes: bytes as u64
            })
        );
    }
    // Hex text of a key, with its newline, is not a key.
    let hex = s.file("l", format!("{}\n", "ab".repeat(32)).as_bytes(), 0o600);
    assert_eq!(
        MasterKey::load_for(&hex, v(1), user)
            .err()
            .map(|e| e.code()),
        Some("ZN-G845")
    );
    let dir = s.path("dir");
    assert!(std::fs::create_dir(&dir).is_ok());
    assert_eq!(
        MasterKey::load_for(&dir, v(1), user).err(),
        Some(SecretError::KeyFileKind { path: dir.clone() })
    );
    let missing = s.path("missing");
    assert_eq!(
        MasterKey::load_for(&missing, v(1), user)
            .err()
            .map(|e| e.code()),
        Some("ZN-G841")
    );
    Ok(())
}

#[test]
fn a_symlink_to_a_key_file_is_followed_and_one_to_anything_else_refused() -> Result<(), SecretError>
{
    let s = Scratch::new();
    let user = me()?;
    let target = s.file("target", &[9; 32], 0o600);
    let link = s.path("link");
    assert!(std::os::unix::fs::symlink(&target, &link).is_ok());
    assert!(MasterKey::load_for(&link, v(1), user).is_ok());
    // The target's mode decides, not the link's.
    assert!(std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).is_ok());
    assert_eq!(
        MasterKey::load_for(&link, v(1), user)
            .err()
            .map(|e| e.code()),
        Some("ZN-G844")
    );
    let dir = s.path("dir");
    assert!(std::fs::create_dir(&dir).is_ok());
    let to_dir = s.path("to-dir");
    assert!(std::os::unix::fs::symlink(&dir, &to_dir).is_ok());
    assert_eq!(
        MasterKey::load_for(&to_dir, v(1), user)
            .err()
            .map(|e| e.code()),
        Some("ZN-G842")
    );
    let dangling = s.path("dangling");
    assert!(std::os::unix::fs::symlink(s.path("gone"), &dangling).is_ok());
    assert_eq!(
        MasterKey::load_for(&dangling, v(1), user)
            .err()
            .map(|e| e.code()),
        Some("ZN-G841")
    );
    Ok(())
}

#[test]
fn another_owner_is_refused_and_root_accepted() -> Result<(), SecretError> {
    let s = Scratch::new();
    let user = me()?;
    let p = s.file("k", &[3; 32], 0o600);
    if user == 0 {
        // Root owns the file: accepted for any server user.
        assert!(MasterKey::load_for(&p, v(1), 4242).is_ok());
        return Ok(());
    }
    let other = user.wrapping_add(1);
    assert_eq!(
        MasterKey::load_for(&p, v(1), other).err(),
        Some(SecretError::KeyFileOwner {
            path: p,
            owner: user,
            user: other
        })
    );
    // A root-owned system file passes the owner check (and fails only on what follows).
    let root_owned = Path::new("/etc/hostname");
    if std::fs::metadata(root_owned).is_ok_and(|m| m.uid() == 0) {
        let code = MasterKey::load_for(root_owned, v(1), other)
            .err()
            .map(|e| e.code());
        assert_ne!(code, Some("ZN-G843"));
    }
    Ok(())
}

#[test]
fn data_keys_unwrap_only_where_they_were_wrapped() -> Result<(), SecretError> {
    let master = MasterKey::random(v(1))?;
    let new = new_data_key(&master, 7, v(1))?;
    assert_eq!((new.key.tenant(), new.key.version()), (7, v(1)));
    let back = master.unwrap(7, v(1), v(1), &new.wrapped)?;
    let l = Limits::DEFAULT;
    let name = Name::new("api", &l)?;
    let origins = Origins::new(&["https://a.example"], &l)?;
    let uses = Uses::new(&["contacts"], &l)?;
    let sealed = new.key.seal(&name, &origins, &uses, b"canary")?;
    assert_eq!(
        back.open(&name, &origins, &uses, &sealed)?.expose(),
        b"canary"
    );
    let open = |t, d, m| master.unwrap(t, v(d), v(m), &new.wrapped).err();
    assert_eq!(
        open(8, 1, 1),
        Some(SecretError::Open {
            what: "wrapped data key"
        })
    );
    assert_eq!(
        open(7, 2, 1),
        Some(SecretError::Open {
            what: "wrapped data key"
        })
    );
    assert_eq!(
        open(7, 1, 2),
        Some(SecretError::MasterVersion {
            wrapped: 2,
            given: 1
        })
    );
    // Another master key of the same version does not open it.
    let other = MasterKey::random(v(1))?;
    assert_eq!(
        other.unwrap(7, v(1), v(1), &new.wrapped).err(),
        Some(SecretError::Open {
            what: "wrapped data key"
        })
    );
    // A wrapped value that holds something else than a key is refused.
    let not_a_key = master.key.seal(&binding::wrap(7, v(1), v(1)), b"short")?;
    assert_eq!(
        master.unwrap(7, v(1), v(1), &not_a_key).err(),
        Some(SecretError::Format {
            what: "wrapped data key"
        })
    );
    Ok(())
}

#[test]
fn a_sealed_value_moved_or_rebound_never_opens() -> Result<(), SecretError> {
    let master = MasterKey::random(v(1))?;
    let l = Limits::DEFAULT;
    let a = new_data_key(&master, 1, v(1))?.key;
    let b = new_data_key(&master, 2, v(1))?.key;
    let name = Name::new("api", &l)?;
    let origins = Origins::new(&["https://a.example"], &l)?;
    let uses = Uses::new(&["contacts"], &l)?;
    let sealed = a.seal(&name, &origins, &uses, b"canary")?;
    let refused = Some(SecretError::Open {
        what: "sealed value",
    });
    assert_eq!(
        b.open(&name, &origins, &uses, &sealed).err(),
        refused,
        "another tenant"
    );
    assert_eq!(
        a.open(&Name::new("api2", &l)?, &origins, &uses, &sealed)
            .err(),
        refused,
        "another name"
    );
    let wider = Origins::new(&["https://a.example", "https://evil.example"], &l)?;
    assert_eq!(
        a.open(&name, &wider, &uses, &sealed).err(),
        refused,
        "origins edited"
    );
    let more = Uses::new(&["contacts", "billing"], &l)?;
    assert_eq!(
        a.open(&name, &origins, &more, &sealed).err(),
        refused,
        "uses edited"
    );
    // The same tenant's data key of another version is another key.
    let a2 = new_data_key(&master, 1, v(2))?.key;
    assert_eq!(a2.open(&name, &origins, &uses, &sealed).err(), refused);
    Ok(())
}

#[test]
fn the_check_value_opens_only_under_its_key_and_version() -> Result<(), SecretError> {
    let bytes = [5_u8; 32];
    let one = MasterKey::from_bytes(bytes, v(1))?;
    let check = one.check_value()?;
    one.verify_check(&check)?;
    MasterKey::from_bytes(bytes, v(1))?.verify_check(&check)?;
    assert_eq!(
        MasterKey::from_bytes(bytes, v(2))?
            .verify_check(&check)
            .err(),
        Some(SecretError::WrongKey { version: 2 })
    );
    assert_eq!(
        MasterKey::from_bytes([6; 32], v(1))?
            .verify_check(&check)
            .err(),
        Some(SecretError::WrongKey { version: 1 })
    );
    assert_eq!(
        one.verify_check(b"garbage").err(),
        Some(SecretError::WrongKey { version: 1 })
    );
    Ok(())
}

#[test]
fn debug_never_shows_key_material() -> Result<(), SecretError> {
    let master = MasterKey::from_bytes([0x41; 32], v(3))?;
    assert_eq!(
        format!("{master:?}"),
        "MasterKey { version: Version(3), .. }"
    );
    let new = new_data_key(&master, 9, v(1))?;
    let shown = format!("{new:?}");
    assert_eq!(
        shown,
        format!(
            "NewDataKey {{ key: DataKey {{ tenant: 9, version: Version(1), .. }}, wrapped_bytes: {} }}",
            new.wrapped.len()
        )
    );
    assert!(!shown.contains("65") && !shown.contains("AAAA"), "{shown}");
    Ok(())
}

// ── the key file goes through the checked open of secret files ──

#[test]
fn a_fifo_or_a_link_to_one_is_refused_at_once() -> Result<(), SecretError> {
    let s = Scratch::new();
    let user = me()?;
    let fifo = s.path("fifo");
    let made = std::process::Command::new("mkfifo")
        .arg("-m")
        .arg("600")
        .arg(&fifo)
        .status();
    assert!(made.is_ok_and(|st| st.success()), "mkfifo failed");
    let link = s.path("to-fifo");
    assert!(std::os::unix::fs::symlink(&fifo, &link).is_ok());
    for path in [fifo, link] {
        // On another thread: a FIFO opened for reading would wait for a writer; the bound only
        // stops a hung test.
        let (tx, rx) = std::sync::mpsc::channel();
        let at = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(MasterKey::load_for(&at, v(1), user).err());
        });
        let refused = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap_or_else(|_| panic!("{} blocked the load", path.display()));
        assert_eq!(refused, Some(SecretError::KeyFileKind { path }));
    }
    Ok(())
}
