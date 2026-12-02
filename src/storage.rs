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
    let dir = tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

fn prepared_file(path: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let parent = path
        .parent()
        .context("Destination has no parent directory")?;
    let mut file = tempfile::Builder::new()
        .prefix(".jd-write-")
        .tempfile_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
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
    prepared_file(path, bytes)?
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
