use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use super::Store;
use super::history::DoneUndo;
use super::outcome::{
    ArchiveDeleteOutcome, ArchiveOutcome, Reconcile, StoreError, UnarchiveOutcome,
};
use crate::todo::{self, Task};

/// Owns the archived (`done.txt`) tasks and the lifecycle around loading them
/// off-thread at startup. Fields are `pub(crate)` so the `Store` methods in this
/// file can mutate the archive directly; external callers go through the read
/// methods.
pub struct Archive {
    pub(crate) tasks: Vec<Task>,
    pub(crate) path: PathBuf,
    pub(crate) last_disk: String,
    /// Line ending used when rewriting done.txt: the one the file last had
    /// while non-empty, so emptying it doesn't lose CRLF. See [`adopt_eol`].
    pub(crate) eol: &'static str,
    pub(crate) loader: Option<Receiver<(String, Vec<Task>)>>,
}

/// Remember `body`'s line ending in `eol`, unless `body` has no line break
/// at all (empty, or a single line without a final newline) and so says
/// nothing about the file's convention.
pub(crate) fn adopt_eol(eol: &mut &'static str, body: &str) {
    if body.contains('\n') {
        *eol = todo::line_ending(body);
    }
}

fn done_path(todo_path: &Path) -> PathBuf {
    todo_path
        .parent()
        .map(|p| p.join("done.txt"))
        .unwrap_or_else(|| PathBuf::from("done.txt"))
}

impl Archive {
    /// Construct an `Archive` for the sibling `done.txt` of `todo_path` and
    /// spawn a worker thread to read+parse it. The first frame can render
    /// `todo.txt` immediately while the loader runs in the background.
    pub fn spawn(todo_path: &Path) -> Self {
        Self::spawn_at(done_path(todo_path))
    }

    /// Like [`Archive::spawn`] but for an explicit `done.txt` path (e.g. a
    /// `DONE_FILE` that isn't a sibling of the todo file).
    pub fn spawn_at(path: PathBuf) -> Self {
        let loader_path = path.clone();
        let (tx, rx) = mpsc::sync_channel::<(String, Vec<Task>)>(1);
        thread::spawn(move || {
            let body = std::fs::read_to_string(&loader_path).unwrap_or_default();
            let parsed = todo::parse_file(&body);
            let _ = tx.send((body, parsed));
        });
        Self {
            tasks: Vec::new(),
            path,
            last_disk: String::new(),
            eol: "\n",
            loader: Some(rx),
        }
    }

    /// Read and parse the sibling `done.txt` inline (no background thread).
    /// Used by the one-shot CLI, where spawning a loader would be wasteful.
    pub fn load_sync(todo_path: &Path) -> Self {
        Self::load_sync_at(done_path(todo_path))
    }

    /// Like [`Archive::load_sync`] but for an explicit `done.txt` path.
    pub fn load_sync_at(path: PathBuf) -> Self {
        let body = std::fs::read_to_string(&path).unwrap_or_default();
        let tasks = todo::parse_file(&body);
        Self {
            tasks,
            path,
            eol: todo::line_ending(&body),
            last_disk: body,
            loader: None,
        }
    }

    /// Test-only constructor that skips the worker thread and seeds in-memory
    /// state directly.
    #[cfg(test)]
    pub(crate) fn for_test(tasks: Vec<Task>, last_disk: String, path: PathBuf) -> Self {
        Self {
            tasks,
            path,
            eol: todo::line_ending(&last_disk),
            last_disk,
            loader: None,
        }
    }

    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

/// Internal result of refreshing `done.txt` before a mutation that writes it.
enum ArchiveRefresh {
    Ready,
    Reloaded,
    Error(std::io::Error),
}

impl Store {
    pub(crate) fn read_archive_body(&self) -> std::io::Result<String> {
        match std::fs::read_to_string(&self.archive.path) {
            Ok(body) => Ok(body),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e),
        }
    }

    fn refresh_archive_for_mutation(&mut self) -> ArchiveRefresh {
        let body = match self.read_archive_body() {
            Ok(b) => b,
            Err(e) => return ArchiveRefresh::Error(e),
        };
        if body != self.archive.last_disk {
            self.reload_done(body);
            return ArchiveRefresh::Reloaded;
        }
        self.archive.loader = None;
        ArchiveRefresh::Ready
    }

    /// Pump archive state. Returns true when the visible archive changed: the
    /// startup loader landed, or an external edit to `done.txt` was picked up.
    /// Non-blocking. The caller (TUI) is responsible for any view recompute.
    pub fn poll_archive(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.archive.loader {
            match rx.try_recv() {
                Ok((body, tasks)) => {
                    adopt_eol(&mut self.archive.eol, &body);
                    self.archive.last_disk = body;
                    self.archive.tasks = tasks;
                    self.archive.loader = None;
                    changed = true;
                }
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.archive.loader = None;
                }
            }
        }
        if !changed {
            let read = std::fs::read_to_string(&self.archive.path);
            changed = self.apply_archive_read(read);
        }
        changed
    }

    /// Apply a read result for `done.txt`. `NotFound` is treated as an empty
    /// archive; any other I/O error preserves in-memory state and returns
    /// `false` rather than wiping the archive.
    pub(crate) fn apply_archive_read(&mut self, read: std::io::Result<String>) -> bool {
        let on_disk = match read {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => return false,
        };
        if on_disk == self.archive.last_disk {
            return false;
        }
        self.archive.tasks = todo::parse_file(&on_disk);
        adopt_eol(&mut self.archive.eol, &on_disk);
        self.archive.last_disk = on_disk;
        true
    }

    pub fn archive_completed(&mut self) -> ArchiveOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return ArchiveOutcome::Aborted(other),
        }
        let to_move: Vec<Task> = self.tasks.iter().filter(|t| t.done).cloned().collect();
        if to_move.is_empty() {
            return ArchiveOutcome::Nothing;
        }
        let moving = to_move.iter().map(|t| t.raw.as_str());
        if let Err(e) = self.pre_commit(crate::hooks::HookEvent::Archive, moving) {
            return ArchiveOutcome::Error(e);
        }
        let count = to_move.len();
        let committed = self.with_write_lock(|store| {
            // Read under the lock, so an edit to done.txt since startup (or
            // by a writer we just waited for) isn't lost.
            let before = store.read_archive_body().map_err(StoreError::ArchiveIo)?;
            let mut eol = store.archive.eol;
            adopt_eol(&mut eol, &before);
            let mut after = before.clone();
            if !after.is_empty() && !after.ends_with('\n') {
                after.push_str(eol);
            }
            after.push_str(&todo::serialize_eol(&to_move, eol));
            // done.txt gains the tasks, so it is written before todo.txt
            // drops them and rolled back if the todo write fails.
            let done = DoneUndo { before, after };
            store.commit_with_done(crate::hooks::HookEvent::Archive, done, |store| {
                store.tasks.retain(|t| !t.done);
                Ok(())
            })
        });
        match committed {
            Ok(()) => ArchiveOutcome::Archived { count },
            Err(StoreError::Stale(r)) => ArchiveOutcome::Aborted(r),
            Err(e) => ArchiveOutcome::Error(e),
        }
    }

    /// Move an archived task back into the live list. `archive_idx` indexes
    /// `self.archive.tasks()`.
    pub fn unarchive(&mut self, archive_idx: usize) -> UnarchiveOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return UnarchiveOutcome::Aborted(other),
        }
        match self.refresh_archive_for_mutation() {
            ArchiveRefresh::Ready => {}
            ArchiveRefresh::Reloaded => return UnarchiveOutcome::DoneReloaded,
            ArchiveRefresh::Error(e) => return UnarchiveOutcome::Error(StoreError::ArchiveIo(e)),
        }
        if archive_idx >= self.archive.tasks.len() {
            return UnarchiveOutcome::OutOfRange;
        }
        let line = self.archive.tasks[archive_idx].raw.as_str();
        if let Err(e) = self.pre_commit(crate::hooks::HookEvent::Unarchive, [line]) {
            return UnarchiveOutcome::Error(e);
        }
        let mut task = self.archive.tasks[archive_idx].clone();
        if let Err(e) = task.unmark_done() {
            return UnarchiveOutcome::Error(StoreError::Parse(e));
        }
        let new_archive: Vec<Task> = self
            .archive
            .tasks
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != archive_idx)
            .map(|(_, t)| t.clone())
            .collect();
        let done = DoneUndo {
            before: self.archive.last_disk.clone(),
            after: todo::serialize_eol(&new_archive, self.archive.eol),
        };
        // todo.txt gains the task, so it is written before done.txt drops
        // it: a failed write leaves the task in both files, never in neither.
        let committed = self.commit_with_done(crate::hooks::HookEvent::Unarchive, done, |store| {
            store.tasks.push(task);
            Ok(())
        });
        match committed {
            Ok(()) => UnarchiveOutcome::Unarchived,
            Err(StoreError::Stale(r)) => UnarchiveOutcome::Aborted(r),
            Err(StoreError::DoneChanged) => UnarchiveOutcome::DoneReloaded,
            Err(e) => UnarchiveOutcome::Error(e),
        }
    }

    /// Permanently remove an archived task from `done.txt`.
    pub fn archive_delete(&mut self, archive_idx: usize) -> ArchiveDeleteOutcome {
        match self.refresh_archive_for_mutation() {
            ArchiveRefresh::Ready => {}
            ArchiveRefresh::Reloaded => return ArchiveDeleteOutcome::DoneReloaded,
            ArchiveRefresh::Error(e) => {
                return ArchiveDeleteOutcome::Error(StoreError::ArchiveIo(e));
            }
        }
        if archive_idx >= self.archive.tasks.len() {
            return ArchiveDeleteOutcome::OutOfRange;
        }
        let line = self.archive.tasks[archive_idx].raw.as_str();
        if let Err(e) = self.pre_commit(crate::hooks::HookEvent::Delete, [line]) {
            return ArchiveDeleteOutcome::Error(e);
        }
        let new_archive: Vec<Task> = self
            .archive
            .tasks
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != archive_idx)
            .map(|(_, t)| t.clone())
            .collect();
        let archive_body = todo::serialize_eol(&new_archive, self.archive.eol);
        // Only done.txt is written, so a todo.txt change needn't abort this.
        let written = self.with_write_lock_unverified(|store| {
            // done.txt may have changed while the hook ran or we waited for
            // the lock; deleting by index would then hit the wrong line.
            let on_disk = store.read_archive_body().map_err(StoreError::ArchiveIo)?;
            if on_disk != store.archive.last_disk {
                store.reload_done(on_disk);
                return Err(StoreError::DoneChanged);
            }
            todo::write_atomic(&store.archive.path, &archive_body)
                .map_err(StoreError::ArchiveIo)?;
            store.archive.tasks = new_archive;
            store.archive.last_disk = archive_body;
            store.post_commit(crate::hooks::HookEvent::Delete);
            Ok(())
        });
        match written {
            Ok(()) => ArchiveDeleteOutcome::Deleted,
            Err(StoreError::DoneChanged) => ArchiveDeleteOutcome::DoneReloaded,
            Err(e) => ArchiveDeleteOutcome::Error(e),
        }
    }

    /// Make `body`, just read from done.txt, the archive and its baseline.
    pub(crate) fn reload_done(&mut self, body: String) {
        self.archive.tasks = todo::parse_file(&body);
        adopt_eol(&mut self.archive.eol, &body);
        self.archive.last_disk = body;
        self.archive.loader = None;
    }

    /// Write the live tasks to todo.txt in the line ending it uses, and make
    /// that the new baseline.
    pub(crate) fn persist(&mut self) -> Result<(), StoreError> {
        let body = todo::serialize_eol(&self.tasks, self.eol);
        match todo::write_atomic(&self.file_path, &body) {
            Ok(()) => {
                self.last_disk = body;
                Ok(())
            }
            Err(e) => Err(StoreError::Write(e)),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::Store;
    use crate::core::outcome::UndoOutcome;
    use crate::core::test_support::build_store;
    use crate::hooks::{HookConfig, HookEvent};
    use std::time::{Duration, Instant};

    fn dir_for(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-archive-test-{}-{}",
            std::process::id(),
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn archive_writes_done_file_then_truncates_todo() {
        let dir = dir_for("ok");
        let todo_path = dir.join("todo.txt");
        let raw = "(A) 2026-05-01 keep this +work\n\
                   x 2026-05-05 2026-05-01 archive this +work\n";
        std::fs::write(&todo_path, raw).unwrap();
        let mut store = Store::open_sync(todo_path.clone(), raw.to_string(), "2026-05-06".into());
        assert!(matches!(
            store.archive_completed(),
            ArchiveOutcome::Archived { count: 1 }
        ));
        let done = std::fs::read_to_string(dir.join("done.txt")).unwrap();
        assert!(done.contains("archive this"));
        let todo = std::fs::read_to_string(&todo_path).unwrap();
        assert!(todo.contains("keep this"));
        assert!(!todo.contains("archive this"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_appends_to_existing_done_file() {
        let dir = dir_for("append");
        let todo_path = dir.join("todo.txt");
        std::fs::write(dir.join("done.txt"), "x 2026-04-01 2026-03-01 prior\n").unwrap();
        let raw = "x 2026-05-05 2026-05-01 fresh +work\n";
        std::fs::write(&todo_path, raw).unwrap();
        let mut store = Store::open_sync(todo_path, raw.to_string(), "2026-05-06".into());
        store.archive_completed();
        let done = std::fs::read_to_string(dir.join("done.txt")).unwrap();
        assert!(done.contains("prior"));
        assert!(done.contains("fresh"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_nothing_when_no_completed() {
        let mut store = build_store("a\nb\n");
        assert!(matches!(store.archive_completed(), ArchiveOutcome::Nothing));
    }

    #[test]
    fn archive_emits_one_hook_after_both_files_commit() {
        let mut store = build_store("x 2026-05-05 2026-05-01 done\n");
        store.set_hooks(HookConfig {
            after_mutation: Some("/definitely/not/a/tuxedo-hook".into()),
            ..Default::default()
        });

        assert!(matches!(
            store.archive_completed(),
            ArchiveOutcome::Archived { count: 1 }
        ));
        let report = store.run_pending_hook().expect("hook run").report;
        assert_eq!(report.event, HookEvent::Archive);
        assert!(store.run_pending_hook().is_none(), "hook runs once");
    }

    #[test]
    fn generic_hook_covers_unarchive_and_archive_delete() {
        let dir = dir_for("generic-events");
        let todo_path = dir.join("todo.txt");
        let done_path = dir.join("done.txt");
        let generic = std::path::PathBuf::from("/definitely/not/a/generic-hook");

        std::fs::write(&todo_path, "").unwrap();
        std::fs::write(&done_path, "x 2026-05-05 2026-05-01 archived\n").unwrap();
        let mut store = Store::open_sync(todo_path.clone(), "".into(), "2026-05-06".into());
        store.set_hooks(HookConfig {
            after_mutation: Some(generic.clone()),
            ..Default::default()
        });
        assert!(matches!(store.unarchive(0), UnarchiveOutcome::Unarchived));
        let report = store.run_pending_hook().expect("unarchive report").report;
        assert_eq!(report.event, HookEvent::Unarchive);
        assert_eq!(report.script, generic);

        std::fs::write(&todo_path, "").unwrap();
        std::fs::write(&done_path, "x 2026-05-05 2026-05-01 archived\n").unwrap();
        let mut store = Store::open_sync(todo_path, "".into(), "2026-05-06".into());
        store.set_hooks(HookConfig {
            after_mutation: Some("/definitely/not/a/generic-hook".into()),
            ..Default::default()
        });
        assert!(matches!(
            store.archive_delete(0),
            ArchiveDeleteOutcome::Deleted
        ));
        let report = store.run_pending_hook().expect("hook run").report;
        assert_eq!(report.event, HookEvent::Delete);
        assert!(store.run_pending_hook().is_none(), "hook runs once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn wait_archive_loaded(store: &mut Store) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while store.archive.loader.is_some() && Instant::now() < deadline {
            let _ = store.poll_archive();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(store.archive.loader.is_none());
    }

    #[test]
    fn archive_loader_populates_archived_from_done_file() {
        let dir = dir_for("loader");
        let todo_path = dir.join("todo.txt");
        std::fs::write(
            dir.join("done.txt"),
            "x 2026-05-01 2026-04-01 first\nx 2026-05-02 2026-04-15 second\n",
        )
        .unwrap();
        std::fs::write(&todo_path, "(A) 2026-05-06 still open\n").unwrap();
        let mut store = Store::new(
            todo_path,
            "(A) 2026-05-06 still open\n".to_string(),
            "2026-05-06".into(),
        );
        wait_archive_loaded(&mut store);
        assert_eq!(store.archive.len(), 2);
        assert!(
            store
                .archive
                .tasks()
                .iter()
                .any(|t| t.raw.contains("first"))
        );
        assert_eq!(store.tasks().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_completed_populates_in_memory_archived() {
        let dir = dir_for("memsync");
        let todo_path = dir.join("todo.txt");
        let raw = "x 2026-05-05 2026-05-01 done one\nx 2026-05-06 2026-05-01 done two\n";
        std::fs::write(&todo_path, raw).unwrap();
        let mut store = Store::new(todo_path, raw.to_string(), "2026-05-06".into());
        store.archive_completed();
        assert_eq!(store.archive.len(), 2);
        let _ = store.poll_archive();
        std::thread::sleep(Duration::from_millis(20));
        let _ = store.poll_archive();
        assert_eq!(store.archive.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_archive_detects_external_done_edit() {
        let dir = dir_for("external");
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, "(A) 2026-05-06 a\n").unwrap();
        std::fs::write(dir.join("done.txt"), "").unwrap();
        let mut store = Store::new(
            todo_path,
            "(A) 2026-05-06 a\n".to_string(),
            "2026-05-06".into(),
        );
        wait_archive_loaded(&mut store);
        assert!(store.archive.is_empty());
        std::fs::write(
            dir.join("done.txt"),
            "x 2026-05-05 2026-05-01 added externally\n",
        )
        .unwrap();
        assert!(store.poll_archive());
        assert_eq!(store.archive.len(), 1);
        assert!(store.archive.tasks()[0].raw.contains("added externally"));
        assert!(!store.poll_archive());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_archive_preserves_archived_on_io_error() {
        let mut store = build_store("a\n");
        let path = store.archive.path().to_path_buf();
        store.archive = Archive::for_test(
            todo::parse_file("x 2026-05-01 2026-04-01 prior\n"),
            "x 2026-05-01 2026-04-01 prior\n".to_string(),
            path,
        );
        let err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        assert!(!store.apply_archive_read(Err(err)));
        assert_eq!(store.archive.len(), 1);
    }

    #[test]
    fn archive_delete_refreshes_done_txt_before_writing() {
        let dir = dir_for("delete-refresh");
        let todo_path = dir.join("todo.txt");
        let done_path = dir.join("done.txt");
        std::fs::write(&todo_path, "open\n").unwrap();
        std::fs::write(&done_path, "x 2026-05-01 2026-04-01 stale\n").unwrap();
        let mut store = Store::new(todo_path, "open\n".to_string(), "2026-05-06".into());
        wait_archive_loaded(&mut store);
        std::fs::write(
            &done_path,
            "x 2026-05-01 2026-04-01 stale\nx 2026-05-02 2026-04-02 external\n",
        )
        .unwrap();
        assert!(matches!(
            store.archive_delete(0),
            ArchiveDeleteOutcome::DoneReloaded
        ));
        let done = std::fs::read_to_string(&done_path).unwrap();
        assert!(done.contains("stale"));
        assert!(done.contains("external"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unarchive_recomplete_does_not_duplicate_recurring_successor() {
        let dir = dir_for("rec-roundtrip");
        let todo_path = dir.join("todo.txt");
        let raw = "Water plants due:2026-05-06 rec:1d\n";
        std::fs::write(&todo_path, raw).unwrap();
        let mut store = Store::new(todo_path, raw.to_string(), "2026-05-06".into());
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        store.archive_completed();
        assert_eq!(store.tasks().len(), 1);
        assert_eq!(store.archive.len(), 1);
        store.unarchive(0);
        assert_eq!(store.tasks().len(), 2);
        let idx = store
            .tasks()
            .iter()
            .position(|t| !t.done && t.due.as_deref() == Some("2026-05-06"))
            .unwrap();
        store.toggle_complete(idx);
        assert_eq!(store.tasks().len(), 2);
        let next_count = store
            .tasks()
            .iter()
            .filter(|t| !t.done && t.due.as_deref() == Some("2026-05-07"))
            .count();
        assert_eq!(next_count, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_reports_write_failure() {
        let mut store = build_store("a\n");
        let missing_parent = std::env::temp_dir()
            .join(format!("tuxedo-missing-parent-{}", std::process::id()))
            .join("todo.txt");
        let _ = std::fs::remove_dir_all(missing_parent.parent().unwrap());
        store.file_path = missing_parent;
        assert!(store.persist().is_err());
    }

    const OLD_DONE: &str = "x 2026-05-01 2026-04-01 old\n";

    /// A store over `todo` / `done` written into a fresh dir.
    fn store_with_done(tag: &str, todo: &str, done: &str) -> (Store, std::path::PathBuf) {
        let dir = dir_for(tag);
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, todo).unwrap();
        std::fs::write(dir.join("done.txt"), done).unwrap();
        let store = Store::open_sync(todo_path, todo.to_string(), "2026-05-06".into());
        (store, dir)
    }

    fn read(dir: &std::path::Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap()
    }

    #[test]
    fn undo_after_archive_takes_tasks_back_out_of_done() {
        let todo = "open\nx 2026-05-05 2026-05-01 finished\n";
        let (mut store, dir) = store_with_done("undo-archive", todo, OLD_DONE);
        assert!(matches!(
            store.archive_completed(),
            ArchiveOutcome::Archived { count: 1 }
        ));
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(read(&dir, "todo.txt"), todo);
        assert_eq!(read(&dir, "done.txt"), OLD_DONE, "no duplicate in done.txt");
        assert_eq!(store.archive.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_after_unarchive_puts_the_task_back_in_done() {
        let done = format!("{OLD_DONE}x 2026-05-05 2026-05-01 finished\n");
        let (mut store, dir) = store_with_done("undo-unarchive", "open\n", &done);
        assert!(matches!(store.unarchive(1), UnarchiveOutcome::Unarchived));
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(read(&dir, "todo.txt"), "open\n");
        assert_eq!(
            read(&dir, "done.txt"),
            done,
            "task not lost from both files"
        );
        assert_eq!(store.archive.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_of_archive_leaves_an_externally_edited_done_alone() {
        let todo = "open\nx 2026-05-05 2026-05-01 finished\n";
        let (mut store, dir) = store_with_done("undo-external", todo, OLD_DONE);
        store.archive_completed();
        let edited = format!(
            "{}x 2026-05-06 2026-05-06 synced in\n",
            read(&dir, "done.txt")
        );
        std::fs::write(dir.join("done.txt"), &edited).unwrap();
        assert!(matches!(store.undo(), UndoOutcome::DoneChanged));
        assert_eq!(read(&dir, "done.txt"), edited);
        assert_eq!(read(&dir, "todo.txt"), "open\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redo_after_undo_of_archive_moves_tasks_back_into_done() {
        let todo = "open\nx 2026-05-05 2026-05-01 finished\n";
        let (mut store, dir) = store_with_done("redo-archive", todo, OLD_DONE);
        store.archive_completed();
        let archived_done = read(&dir, "done.txt");
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert!(matches!(store.redo(), UndoOutcome::Undone));
        assert_eq!(read(&dir, "todo.txt"), "open\n");
        assert_eq!(read(&dir, "done.txt"), archived_done);
        assert_eq!(store.archive.len(), 2);
        // And it undoes again cleanly.
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(read(&dir, "todo.txt"), todo);
        assert_eq!(read(&dir, "done.txt"), OLD_DONE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redo_after_undo_of_unarchive_takes_the_task_out_of_done_again() {
        let done = format!("{OLD_DONE}x 2026-05-05 2026-05-01 finished\n");
        let (mut store, dir) = store_with_done("redo-unarchive", "open\n", &done);
        assert!(matches!(store.unarchive(1), UnarchiveOutcome::Unarchived));
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert!(matches!(store.redo(), UndoOutcome::Undone));
        assert_eq!(read(&dir, "done.txt"), OLD_DONE);
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.archive.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redo_of_archive_leaves_an_externally_edited_done_alone() {
        let todo = "open\nx 2026-05-05 2026-05-01 finished\n";
        let (mut store, dir) = store_with_done("redo-external", todo, OLD_DONE);
        store.archive_completed();
        store.undo();
        let edited = format!("{OLD_DONE}x 2026-05-06 2026-05-06 synced in\n");
        std::fs::write(dir.join("done.txt"), &edited).unwrap();
        assert!(matches!(store.redo(), UndoOutcome::DoneChanged));
        assert_eq!(read(&dir, "done.txt"), edited);
        assert_eq!(read(&dir, "todo.txt"), todo);
        assert_eq!(store.history.redo_len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Make every write of `name` fail while the guard lives.
    fn block_writes(dir: &std::path::Path, name: &str) -> crate::todo::BlockedWrite {
        crate::todo::block_writes_for_test(&dir.join(name))
    }

    #[test]
    fn failed_undo_of_archive_rolls_todo_back_and_keeps_the_step() {
        let todo = "open\nx 2026-05-05 2026-05-01 finished\n";
        let (mut store, dir) = store_with_done("undo-archive-fail", todo, OLD_DONE);
        store.archive_completed();
        let archived = read(&dir, "done.txt");
        let _block = block_writes(&dir, "done.txt");
        assert!(matches!(store.undo(), UndoOutcome::Error(_)));
        assert_eq!(read(&dir, "todo.txt"), "open\n", "todo.txt rolled back");
        assert_eq!(read(&dir, "done.txt"), archived);
        assert_eq!(store.history.len(), 1, "the step can be retried");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_unarchive_keeps_the_task_in_done() {
        let done = "x 2026-05-05 2026-05-01 finished\n";
        for blocked in ["todo.txt", "done.txt"] {
            let tag = format!("unarchive-fail-{blocked}");
            let (mut store, dir) = store_with_done(&tag, "open\n", done);
            let _block = block_writes(&dir, blocked);
            assert!(matches!(store.unarchive(0), UnarchiveOutcome::Error(_)));
            assert_eq!(read(&dir, "todo.txt"), "open\n", "blocked {blocked}");
            assert_eq!(read(&dir, "done.txt"), done, "blocked {blocked}");
            assert_eq!(store.tasks().len(), 1);
            assert!(store.history.is_empty());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn failed_archive_changes_neither_file_nor_history() {
        let todo = "open\nx 2026-05-05 2026-05-01 finished\n";
        for blocked in ["todo.txt", "done.txt"] {
            let tag = format!("archive-fail-{blocked}");
            let (mut store, dir) = store_with_done(&tag, todo, OLD_DONE);
            let _block = block_writes(&dir, blocked);
            assert!(matches!(
                store.archive_completed(),
                ArchiveOutcome::Error(_)
            ));
            assert_eq!(read(&dir, "todo.txt"), todo, "blocked {blocked}");
            assert_eq!(read(&dir, "done.txt"), OLD_DONE, "blocked {blocked}");
            assert_eq!(store.tasks().len(), 2, "blocked {blocked}");
            assert_eq!(store.archive.len(), 1, "blocked {blocked}");
            assert!(store.history.is_empty(), "blocked {blocked}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn archive_and_unarchive_keep_crlf_line_endings() {
        let todo = "open\r\nx 2026-05-05 2026-05-01 finished\r\n";
        let prior = "x 2026-04-01 2026-03-01 prior\r\n";
        let (mut store, dir) = store_with_done("crlf", todo, prior);
        assert!(matches!(
            store.archive_completed(),
            ArchiveOutcome::Archived { count: 1 }
        ));
        assert_eq!(read(&dir, "todo.txt"), "open\r\n");
        assert_eq!(
            read(&dir, "done.txt"),
            "x 2026-04-01 2026-03-01 prior\r\nx 2026-05-05 2026-05-01 finished\r\n"
        );
        assert!(matches!(store.unarchive(1), UnarchiveOutcome::Unarchived));
        assert_eq!(read(&dir, "todo.txt"), "open\r\n2026-05-01 finished\r\n");
        assert_eq!(read(&dir, "done.txt"), prior);
        assert!(matches!(
            store.archive_delete(0),
            ArchiveDeleteOutcome::Deleted
        ));
        assert_eq!(read(&dir, "done.txt"), "");
        // done.txt is empty now, but the next archive still writes CRLF.
        assert!(matches!(
            store.toggle_complete(0),
            super::super::CompleteOutcome::Completed { .. }
        ));
        assert!(matches!(
            store.archive_completed(),
            ArchiveOutcome::Archived { count: 1 }
        ));
        assert_eq!(read(&dir, "done.txt"), "x 2026-05-06 2026-05-06 open\r\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_done_txt_without_line_breaks_keeps_crlf() {
        let todo = "x 2026-05-05 2026-05-01 finished\r\n";
        let prior = "x 2026-04-01 2026-03-01 prior\r\n";
        let (mut store, dir) = store_with_done("crlf-nobreak", todo, prior);
        std::fs::write(dir.join("done.txt"), "x 2026-04-01 2026-03-01 prior")
            .expect("rewrite done.txt");
        assert!(matches!(
            store.archive_completed(),
            ArchiveOutcome::Archived { count: 1 }
        ));
        assert_eq!(
            read(&dir, "done.txt"),
            "x 2026-04-01 2026-03-01 prior\r\nx 2026-05-05 2026-05-01 finished\r\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
