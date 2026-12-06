//! Commit primitives: the per-binding OS file lock, atomic JSON writes, and the fault points the
//! commit tests arm.

use crate::error::{PackageError, Result};
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// The lock file inside each binding folder.
pub const LOCK_FILE: &str = ".lock";

/// An OS file lock on one binding. Dropping it releases the lock.
pub struct BindingLock {
    _file: File,
}

/// Takes the binding's lock exclusively, creating the binding folder when needed.
pub fn lock_exclusive(binding_dir: &Path) -> Result<BindingLock> {
    let file = open_lock_file(binding_dir)?;
    file.lock()?;
    Ok(BindingLock { _file: file })
}

/// Takes the binding's lock shared. Returns `None` when the binding has never been written, so
/// reads do not create folders.
pub fn lock_shared(binding_dir: &Path) -> Result<Option<BindingLock>> {
    if !binding_dir.is_dir() {
        return Ok(None);
    }
    let file = open_lock_file(binding_dir)?;
    file.lock_shared()?;
    Ok(Some(BindingLock { _file: file }))
}

fn open_lock_file(binding_dir: &Path) -> Result<File> {
    fs::create_dir_all(binding_dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(binding_dir.join(LOCK_FILE))?;
    Ok(file)
}

/// Writes `value` through a unique temporary sibling, syncs it, and renames it over `path`.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| PackageError::CorruptRegistry(error.to_string()))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = dir.join(temporary_name(&name));
    let written = write_synced(&temporary, &bytes).and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written?;
    sync_dir(dir)?;
    Ok(())
}

/// A unique name for a temporary sibling of `name`. Recovery removes these after a crash.
pub fn temporary_name(name: &str) -> String {
    format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple())
}

pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// The points in an install where a failure can be injected by the commit tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The new version's files are staged, not yet moved into `versions/`.
    Staged,
    /// The new version folder is in place; the record still names the old one.
    VersionPlaced,
    /// The protected successor has been anchored, before the index is written.
    AnchorWritten,
    /// The new record is written; the pointer still names the old version.
    RecordWritten,
    /// The pointer names the new version.
    PointerSwitched,
}

#[cfg(test)]
thread_local! {
    /// The step whose checkpoint fails on the next pass, for this thread only.
    pub(crate) static FAIL_AT: std::cell::Cell<Option<Step>> = const { std::cell::Cell::new(None) };
}

/// Fails with an injected error when the commit tests armed `step` on this thread.
pub fn checkpoint(step: Step) -> Result<()> {
    #[cfg(test)]
    {
        let armed = FAIL_AT.with(|cell| cell.get());
        if armed == Some(step) {
            FAIL_AT.with(|cell| cell.set(None));
            return Err(io::Error::other(format!("injected fault at {step:?}")).into());
        }
    }
    #[cfg(not(test))]
    let _ = step;
    Ok(())
}
