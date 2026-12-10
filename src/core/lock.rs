//! Cross-process write lock for one todo file. Every [`Store`](super::Store)
//! write takes it, and a store keeps it from a write that queued an after
//! hook until that hook's rewrite is adopted, so another tuxedo process (a
//! second TUI, the CLI, `tuxedo serve`'s inbox drain) can't write in between
//! and have its change mistaken for the hook's.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

const SUFFIX: &str = ".tuxedo-lock";

/// `<todo file name>.tuxedo-lock` next to the real todo file (symlinks
/// resolved), so processes reaching the file through different paths share
/// one lock.
pub(crate) fn path_for(todo_path: &Path) -> PathBuf {
    let real = std::fs::canonicalize(todo_path).unwrap_or_else(|_| todo_path.to_path_buf());
    let mut name = real
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("todo.txt"));
    name.push(SUFFIX);
    real.with_file_name(name)
}

/// Whether this process was started by a hook that tuxedo runs for
/// `todo_path` (the hook environment names it in `TUXEDO_TODO_FILE`). The
/// tuxedo running the hook holds the lock until the hook exits, so a `tuxedo`
/// command inside the hook must write without it: its writes are part of the
/// hook's rewrite, and waiting would only run the hook into its timeout.
pub(crate) fn inside_hook_for(todo_path: &Path) -> bool {
    std::env::var_os("TUXEDO_TODO_FILE")
        .is_some_and(|hooked| same_file(Path::new(&hooked), todo_path))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => super::absolute_path(a) == super::absolute_path(b),
    }
}

/// Exclusive advisory lock (`flock` on Unix, `LockFileEx` on Windows via
/// `std::fs::File::lock`), released when dropped, or by the OS if the
/// process dies. Same scheme as the inbox lock: on Unix the lock file is
/// unlinked while still held so nothing lingers next to `todo.txt`, and a
/// waiter that locked the unlinked inode notices and retries on a fresh file.
/// Windows can't safely delete a file another process may be opening, so
/// there the lock file stays.
#[derive(Debug)]
pub(crate) struct FileLock {
    file: std::fs::File,
    #[cfg_attr(not(unix), allow(dead_code))]
    path: PathBuf,
}

impl FileLock {
    /// Block until the lock at `path` is ours.
    pub(crate) fn acquire(path: PathBuf) -> std::io::Result<Self> {
        loop {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)?;
            file.lock()?;
            if locked_file_is_at(&file, &path)? {
                return Ok(Self { file, path });
            }
            // The holder we waited on unlinked the path: this lock guards
            // an orphaned inode. Drop it and retry on a fresh file.
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.path);
        let _ = self.file.unlock();
    }
}

#[cfg(unix)]
fn locked_file_is_at(file: &std::fs::File, path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let held = file.metadata()?;
    match std::fs::metadata(path) {
        Ok(on_disk) => Ok(held.dev() == on_disk.dev() && held.ino() == on_disk.ino()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(not(unix))]
fn locked_file_is_at(_file: &std::fs::File, _path: &Path) -> std::io::Result<bool> {
    Ok(true)
}
