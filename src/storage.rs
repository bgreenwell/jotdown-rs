//! Filesystem transactions. Callers hold the journal lock across mutations.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result};
use tempfile::{NamedTempFile, TempDir};

pub fn with_journal_lock<T>(action: impl FnOnce() -> Result<T>) -> Result<T> {
    let root = crate::helpers::resolve_jd_dir_root()?;
    fs::create_dir_all(&root)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(root.join(".jd.lock"))?;
    let mut lock = fd_lock::RwLock::new(file);
    let _guard = lock.write().context("Could not lock journal")?;
    crate::helpers::invalidate_crypto_cache();
    action()
}

pub fn private_temp_dir(parent: &Path, prefix: &str) -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir_in(parent)?;
    Ok(dir)
}

fn prepared_file_with(
    path: &Path,
    fill: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> Result<NamedTempFile> {
    let parent = path
        .parent()
        .context("Destination has no parent directory")?;
    let mut file = tempfile::Builder::new()
        .prefix(".jd-write-")
        .tempfile_in(parent)?;
    fill(file.as_file_mut())?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn prepared_file(path: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    prepared_file_with(path, |file| file.write_all(bytes))
}

fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(
        path.parent()
            .context("Destination has no parent directory")?,
    )?
    .sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_with(path, |file| file.write_all(bytes))
}

fn atomic_write_with(
    path: &Path,
    fill: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> Result<()> {
    prepared_file_with(path, fill)?
        .persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("Could not replace {}", path.display()))?;
    sync_parent(path)
}

/// Returns false if another file already owns this name; never overwrites it.
pub fn create_note(path: &Path, bytes: &[u8]) -> Result<bool> {
    match prepared_file(path, bytes)?.persist_noclobber(path) {
        Ok(_) => {
            sync_parent(path)?;
            Ok(true)
        }
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.error.into()),
    }
}

/// Never put plaintext working copies inside the journal, even if TMPDIR
/// points there. Canonical paths also catch symlink aliases of the journal.
pub fn private_editor_dir() -> Result<TempDir> {
    let root = crate::helpers::get_jd_dir_root()?.canonicalize()?;
    let candidates = [
        Some(std::env::temp_dir()),
        root.parent().map(Path::to_path_buf),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Ok(parent) = candidate.canonicalize() {
            if !parent.starts_with(&root) {
                return private_temp_dir(&parent, "jd-edit-");
            }
        }
    }
    anyhow::bail!("No private temporary location outside the journal is available")
}

/// Both paths are on the journal filesystem and the caller holds its lock.
pub fn publish_directory(staging: &Path, destination: &Path) -> Result<()> {
    if fs::symlink_metadata(destination).is_ok() {
        anyhow::bail!(
            "Import destination already exists: {}",
            destination.display()
        );
    }
    fs::rename(staging, destination)?;
    sync_parent(destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_write_keeps_original_and_cleans_staging_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("note.md");
        fs::write(&path, "original")?;
        let result = atomic_write_with(&path, |file| {
            file.write_all(b"partial replacement")?;
            Err(io::Error::other("simulated disk write failure"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path)?, "original");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn exclusive_creation_preserves_existing_content() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("note.md");
        assert!(create_note(&path, b"first")?);
        assert!(!create_note(&path, b"second")?);
        assert_eq!(fs::read(&path)?, b"first");
        Ok(())
    }
}
