//! The upload spool (docs/decisions.md 7.8 "The upload path", step 2): a directory of this instance's
//! own under `ZN_FILES_SPOOL_DIR`, named by a random instance id made at start (`0700`), holding one
//! `0600` file with a random name per upload in flight. A spool file is removed on every exit path
//! (a drop guard); the directory is removed at stop ([`Spool::close`]). Nothing here reads another
//! instance's directory, so a spool on a shared mount is safe; `zn maintain` clears the directories
//! of dead instances (a later step).

use std::fmt::Write as _;
use std::fs::{DirBuilder, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use crate::error::{FilesError, spool_io};

/// `count` random bytes as lowercase hex.
pub(crate) fn random_hex(count: usize) -> Result<String, FilesError> {
    let mut bytes = vec![0_u8; count];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| FilesError::Spool(io::ErrorKind::Other))?;
    Ok(bytes
        .iter()
        .fold(String::with_capacity(count * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        }))
}

/// Creates `path` and its missing parents, each `0700`.
pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// The filesystem `path` lives on.
pub(crate) fn device(path: &Path) -> io::Result<u64> {
    std::fs::metadata(path).map(|m| m.dev())
}

/// This instance's spool directory.
#[derive(Debug)]
pub struct Spool {
    dir: PathBuf,
}

impl Spool {
    /// Makes this instance's directory under `parent` (created when missing, `0700`).
    ///
    /// # Errors
    /// `ZN-F245` when the directory cannot be made.
    pub fn open(parent: &Path) -> Result<Self, FilesError> {
        let dir = parent.join(random_hex(16)?);
        private_dir(&dir).map_err(|e| FilesError::Setting {
            var: "ZN_FILES_SPOOL_DIR",
            reason: format!("cannot hold this instance's spool: {}", e.kind()),
        })?;
        Ok(Self { dir })
    }

    /// The directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A new empty spool file, `0600`, with a random name.
    pub(crate) fn create(&self) -> Result<(std::fs::File, Removal), FilesError> {
        let path = self.dir.join(random_hex(16)?);
        let file = OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| spool_io(&e))?;
        Ok((file, Removal(Some(path))))
    }

    /// Removes the directory and whatever is left in it (at stop, once no upload is in flight).
    pub fn close(&self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(error = %e.kind(), "the upload spool directory could not be removed");
        }
    }
}

/// Removes its spool file when dropped, on every exit path.
#[derive(Debug)]
pub(crate) struct Removal(Option<PathBuf>);

impl Removal {
    pub(crate) fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or_else(|| Path::new(""))
    }
}

impl Drop for Removal {
    fn drop(&mut self) {
        if let Some(path) = self.0.take()
            && let Err(e) = std::fs::remove_file(&path)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(error = %e.kind(), "a spool file could not be removed");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("zn-files-spool-{name}-{}", std::process::id()))
    }

    #[test]
    fn each_instance_gets_its_own_private_directory_and_files() {
        let parent = temp("own");
        let a = Spool::open(&parent).unwrap_or_else(|e| panic!("{e}"));
        let b = Spool::open(&parent).unwrap_or_else(|e| panic!("{e}"));
        assert_ne!(a.dir(), b.dir());
        let mode = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.permissions().mode() & 0o777);
        assert_eq!(mode(a.dir()), 0o700);
        let (_file, removal) = a.create().unwrap_or_else(|e| panic!("{e}"));
        let path = removal.path().to_owned();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(path.parent(), Some(a.dir()));
        drop(removal);
        assert!(!path.exists(), "the drop guard removes the spool file");
        // Dropping a guard whose file is gone already is quiet.
        let (_file, removal) = a.create().unwrap_or_else(|e| panic!("{e}"));
        std::fs::remove_file(removal.path()).unwrap_or_else(|e| panic!("{e}"));
        drop(removal);
        a.close();
        assert!(!a.dir().exists());
        a.close();
        b.close();
        std::fs::remove_dir_all(&parent).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn an_unusable_parent_is_refused_at_start() {
        let file = temp("file");
        std::fs::write(&file, b"x").unwrap_or_else(|e| panic!("{e}"));
        let refused = Spool::open(&file);
        assert!(
            matches!(
                &refused,
                Err(FilesError::Setting {
                    var: "ZN_FILES_SPOOL_DIR",
                    ..
                })
            ),
            "{refused:?}"
        );
        std::fs::remove_file(&file).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(random_hex(4).map(|h| h.len()).ok(), Some(8));
        assert!(device(&std::env::temp_dir()).is_ok());
    }
}
