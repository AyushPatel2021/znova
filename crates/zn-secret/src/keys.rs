//! The master key and the tenants' data keys (docs/decisions.md 7.6 "Envelope encryption", "Key
//! file", "Memory", "Later: a KMS").
//!
//! - [`MasterKey::load`] reads `ZN_KEY_FILE`: a regular file or a symbolic link to one (secret
//!   mounts are links), opened once and checked on the open file (so nothing is swapped in between):
//!   still the file the path named, owned by the server's user or root, no permission for other
//!   users and no write for the group, exactly 32 bytes. The buffer it was read into is wiped.
//! - [`keygen`] writes a correct key file: 32 random bytes from aws-lc-rs, mode 0600, never over
//!   an existing file.
//! - [`Wrapper`] wraps and unwraps data keys and makes and verifies the key check value. The key
//!   file is its one implementation; a KMS is another later (its unwrap is a network call, so that
//!   mode brings a bounded data key cache and an async form, decided when it is built).
//! - [`DataKey`] seals and opens a tenant's secret values.

use std::fmt;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::binding;
use crate::cipher::{KEY_BYTES, Key, KeyBytes, Plain, wipe};
use crate::error::SecretError;
use crate::limits::Version;
use crate::rules::{Name, Origins, Uses};

/// Permission bits none may hold on the key file: any for other users, and write for the group (a
/// group member who could write it could put a key of their own in place). The group may read it,
/// for a secret mount shared through a group.
const LOOSE: u32 = 0o027;

/// `O_NONBLOCK` for the open of the key file, so a FIFO swapped in between the kind check and the
/// open cannot block the start (the open file is checked again and refused, `ZN-G842`). The
/// value is the kernel's generic one, used by every architecture listed; std has no constant for it
/// and a C binding crate is not worth one flag (CLAUDE.md rule 15). Elsewhere the flag is left out
/// and only the kind check before the open guards it.
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "loongarch64",
        target_arch = "powerpc64"
    )
))]
const NONBLOCK: i32 = 0o4000;
#[cfg(not(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "loongarch64",
        target_arch = "powerpc64"
    )
)))]
const NONBLOCK: i32 = 0;

/// The effective user id of this process: the owner of `/proc/self` (Linux; the files of a
/// process belong to its effective user). Read without `unsafe` (CLAUDE.md rule 13).
///
/// # Errors
/// `ZN-G841` when `/proc/self` cannot be read, so the owner check cannot be made.
pub fn process_user() -> Result<u32, SecretError> {
    std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .map_err(|e| SecretError::KeyFileRead {
            path: "/proc/self".into(),
            reason: format!("the server's user cannot be read ({})", e.kind()),
        })
}

/// The master key: the key object and its version. Its `Debug` shows only the version.
pub struct MasterKey {
    key: Key,
    version: Version,
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MasterKey")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl MasterKey {
    /// The key file at `path` as master key `version`, checked against this process's user.
    ///
    /// # Errors
    /// `ZN-G841` unreadable, `ZN-G842` not a regular file (or one behind a link), `ZN-G843`
    /// another owner, `ZN-G844` a permission for others or group write, `ZN-G845` not 32 bytes,
    /// `ZN-G847`.
    pub fn load(path: &Path, version: Version) -> Result<Self, SecretError> {
        Self::load_for(path, version, process_user()?)
    }

    /// [`MasterKey::load`] with `user` as the server's user (tests).
    ///
    /// # Errors
    /// As [`MasterKey::load`].
    pub fn load_for(path: &Path, version: Version, user: u32) -> Result<Self, SecretError> {
        let read = |e: &std::io::Error| SecretError::KeyFileRead {
            path: path.to_owned(),
            reason: e.kind().to_string(),
        };
        let kind = || SecretError::KeyFileKind {
            path: path.to_owned(),
        };
        let link = std::fs::symlink_metadata(path).map_err(|e| read(&e))?;
        if !link.file_type().is_file() && !link.file_type().is_symlink() {
            return Err(kind());
        }
        // Followed: the target must be a regular file. Checked before the open, so a FIFO or a
        // device is never opened (an open could block on it).
        let target = std::fs::metadata(path).map_err(|e| read(&e))?;
        if !target.is_file() {
            return Err(kind());
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(NONBLOCK)
            .open(path)
            .map_err(|e| read(&e))?;
        // The open file decides: still the same regular file, owner, mode and length.
        let meta = file.metadata().map_err(|e| read(&e))?;
        if !meta.is_file() || meta.dev() != target.dev() || meta.ino() != target.ino() {
            return Err(kind());
        }
        if meta.uid() != user && meta.uid() != 0 {
            return Err(SecretError::KeyFileOwner {
                path: path.to_owned(),
                owner: meta.uid(),
                user,
            });
        }
        if meta.mode() & LOOSE != 0 {
            return Err(SecretError::KeyFileMode {
                path: path.to_owned(),
                mode: meta.mode() & 0o7777,
            });
        }
        let length = |bytes: u64| SecretError::KeyFileLength {
            path: path.to_owned(),
            bytes,
        };
        if meta.len() != KEY_BYTES as u64 {
            return Err(length(meta.len()));
        }
        // One byte more than a key, to see a file that grew after the check.
        let mut buf = [0_u8; KEY_BYTES + 1];
        let mut got = 0;
        while let Some(rest) = buf.get_mut(got..) {
            if rest.is_empty() {
                break;
            }
            match file.read(rest) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    wipe(&mut buf);
                    return Err(read(&e));
                }
            }
        }
        let mut bytes = KeyBytes([0; KEY_BYTES]);
        let complete = got == KEY_BYTES;
        if let Some(first) = buf.get(..KEY_BYTES) {
            bytes.0.copy_from_slice(first);
        }
        wipe(&mut buf);
        if !complete {
            return Err(length(got as u64));
        }
        Ok(Self {
            key: Key::new(&bytes)?,
            version,
        })
    }

    /// A master key of `bytes` (tests and rotation tooling); the bytes are wiped.
    ///
    /// # Errors
    /// `ZN-G847`.
    pub fn from_bytes(mut bytes: [u8; KEY_BYTES], version: Version) -> Result<Self, SecretError> {
        let kept = KeyBytes(bytes);
        wipe(&mut bytes);
        Ok(Self {
            key: Key::new(&kept)?,
            version,
        })
    }

    /// A random master key (tests).
    ///
    /// # Errors
    /// `ZN-G847`.
    pub fn random(version: Version) -> Result<Self, SecretError> {
        Ok(Self {
            key: Key::new(&KeyBytes::random()?)?,
            version,
        })
    }
}

/// Writes a new key file at `path`: 32 random bytes, mode 0600 (the umask can only tighten it),
/// flushed to disk. Never replaces a file.
///
/// # Errors
/// `ZN-G857` when the path exists, `ZN-G858` when it cannot be written, `ZN-G847`.
pub fn keygen(path: &Path) -> Result<(), SecretError> {
    let bytes = KeyBytes::random()?;
    let write = |e: &std::io::Error| SecretError::KeygenWrite {
        path: path.to_owned(),
        reason: e.kind().to_string(),
    };
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(SecretError::KeygenExists {
                path: path.to_owned(),
            });
        }
        Err(e) => return Err(write(&e)),
    };
    let written = file.write_all(&bytes.0).and_then(|()| file.sync_all());
    if let Err(e) = written {
        drop(file);
        // A partial key file must not be mistaken for one.
        let _ = std::fs::remove_file(path);
        return Err(write(&e));
    }
    Ok(())
}

/// Wraps and unwraps tenants' data keys and makes and verifies the key check value
/// (docs/decisions.md 7.6 "Later: a KMS").
pub trait Wrapper: Send + Sync {
    /// The master key version it wraps under.
    fn version(&self) -> Version;

    /// `key` wrapped for `tenant` as data key `data_version`.
    ///
    /// # Errors
    /// `ZN-G847`.
    fn wrap(
        &self,
        tenant: i64,
        data_version: Version,
        key: &[u8; KEY_BYTES],
    ) -> Result<Vec<u8>, SecretError>;

    /// The data key `wrapped` holds, if it was wrapped for exactly `tenant`, `data_version` and
    /// `master_version`.
    ///
    /// # Errors
    /// `ZN-G860` another master version than this one, `ZN-G848`, `ZN-G849`, `ZN-G847`.
    fn unwrap(
        &self,
        tenant: i64,
        data_version: Version,
        master_version: Version,
        wrapped: &[u8],
    ) -> Result<DataKey, SecretError>;

    /// The key check value of this master key's version: the check label sealed under it.
    ///
    /// # Errors
    /// `ZN-G847`.
    fn check_value(&self) -> Result<Vec<u8>, SecretError>;

    /// Whether `check` is this version's check value sealed under this key.
    ///
    /// # Errors
    /// `ZN-G846` when it does not open.
    fn verify_check(&self, check: &[u8]) -> Result<(), SecretError>;
}

impl Wrapper for MasterKey {
    fn version(&self) -> Version {
        self.version
    }

    fn wrap(
        &self,
        tenant: i64,
        data_version: Version,
        key: &[u8; KEY_BYTES],
    ) -> Result<Vec<u8>, SecretError> {
        self.key
            .seal(&binding::wrap(tenant, data_version, self.version), key)
    }

    fn unwrap(
        &self,
        tenant: i64,
        data_version: Version,
        master_version: Version,
        wrapped: &[u8],
    ) -> Result<DataKey, SecretError> {
        if master_version != self.version {
            return Err(SecretError::MasterVersion {
                wrapped: master_version.get(),
                given: self.version.get(),
            });
        }
        let what = "wrapped data key";
        let plain = self.key.open(
            &binding::wrap(tenant, data_version, master_version),
            wrapped,
            what,
        )?;
        let mut bytes = KeyBytes([0; KEY_BYTES]);
        if plain.len() != KEY_BYTES {
            return Err(SecretError::Format { what });
        }
        bytes.0.copy_from_slice(plain.expose());
        Ok(DataKey {
            tenant,
            version: data_version,
            key: Key::new(&bytes)?,
        })
    }

    fn check_value(&self) -> Result<Vec<u8>, SecretError> {
        let aad = binding::check(self.version);
        self.key.seal(&aad, binding::CHECK.as_bytes())
    }

    fn verify_check(&self, check: &[u8]) -> Result<(), SecretError> {
        let wrong = SecretError::WrongKey {
            version: self.version.get(),
        };
        match self
            .key
            .open(&binding::check(self.version), check, "key check value")
        {
            Ok(plain) if plain.expose() == binding::CHECK.as_bytes() => Ok(()),
            _ => Err(wrong),
        }
    }
}

/// A new data key and its wrapped form, to store.
pub struct NewDataKey {
    pub key: DataKey,
    pub wrapped: Vec<u8>,
}

impl fmt::Debug for NewDataKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewDataKey")
            .field("key", &self.key)
            .field("wrapped_bytes", &self.wrapped.len())
            .finish()
    }
}

/// A new random data key for `tenant` as `version`, wrapped by `master`; its bytes are wiped.
///
/// # Errors
/// `ZN-G847`.
pub fn new_data_key(
    master: &dyn Wrapper,
    tenant: i64,
    version: Version,
) -> Result<NewDataKey, SecretError> {
    let bytes = KeyBytes::random()?;
    let wrapped = master.wrap(tenant, version, &bytes.0)?;
    Ok(NewDataKey {
        key: DataKey {
            tenant,
            version,
            key: Key::new(&bytes)?,
        },
        wrapped,
    })
}

/// One tenant's data key of one version. Its `Debug` shows the tenant and version only.
pub struct DataKey {
    tenant: i64,
    version: Version,
    key: Key,
}

impl fmt::Debug for DataKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataKey")
            .field("tenant", &self.tenant)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl DataKey {
    #[must_use]
    pub fn version(&self) -> Version {
        self.version
    }

    #[must_use]
    pub fn tenant(&self) -> i64 {
        self.tenant
    }

    /// `value` sealed under this key, bound to its tenant, `name`, this version, `origins` and
    /// `uses`.
    ///
    /// # Errors
    /// `ZN-G847`.
    pub fn seal(
        &self,
        name: &Name,
        origins: &Origins,
        uses: &Uses,
        value: &[u8],
    ) -> Result<Vec<u8>, SecretError> {
        let aad = binding::seal(self.tenant, name, self.version, origins, uses);
        self.key.seal(&aad, value)
    }

    /// The value `sealed` holds, if it was sealed under this key for exactly `name`, `origins`
    /// and `uses`.
    ///
    /// # Errors
    /// `ZN-G848`, `ZN-G849`.
    pub fn open(
        &self,
        name: &Name,
        origins: &Origins,
        uses: &Uses,
        sealed: &[u8],
    ) -> Result<Plain, SecretError> {
        let aad = binding::seal(self.tenant, name, self.version, origins, uses);
        self.key.open(&aad, sealed, "sealed value")
    }
}

#[cfg(test)]
mod tests;
