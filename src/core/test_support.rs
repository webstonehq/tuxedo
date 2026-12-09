#![allow(clippy::unwrap_used)]

use super::Store;

/// Each test gets a unique path so parallel runs don't race on /tmp/x. The file
/// is seeded with `raw` so `reconcile` sees a consistent disk-vs-memory state.
pub(crate) fn test_path() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("tuxedo-core-test-{}-{}.txt", std::process::id(), n))
}

/// Build a `Store` rooted at a fresh temp file seeded with `raw`. Archive loads
/// synchronously (`open_sync`), and today is fixed at 2026-05-06.
pub(crate) fn build_store(raw: &str) -> Store {
    let path = test_path();
    std::fs::write(&path, raw).unwrap();
    Store::open_sync(path, raw.to_string(), "2026-05-06".into())
}

/// Makes every `todo.txt` write of a store fail until dropped:
/// `write_atomic` stages through `<todo>.tmp`, and a directory there can't
/// be written as a file.
pub(crate) struct PersistBlock(std::path::PathBuf);

pub(crate) fn block_persist(store: &Store) -> PersistBlock {
    let tmp = store.file_path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir(&tmp).unwrap();
    PersistBlock(tmp)
}

impl Drop for PersistBlock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}
