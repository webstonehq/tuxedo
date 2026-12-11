//! Headless core: the durable task store, its persistence/I-O, and all task
//! mutations. Carries no view, input, or presentation state — operations return
//! structured [`outcome`] values rather than user-facing strings. Both the TUI
//! (`App` wraps a `Store`) and the CLI (`cmd`) drive this type.

use std::path::{Path, PathBuf};

use crate::hooks::{self, HookConfig, HookContext, HookEvent, HookExecution, HookReport};
use crate::todo::{self, Task};

mod archive;
mod external;
mod history;
mod lock;
mod mutations;

pub mod filter;
pub mod outcome;

#[cfg(test)]
pub(crate) mod test_support;

pub use archive::Archive;
pub use history::History;
pub use outcome::{
    AddOutcome, ArchiveDeleteOutcome, ArchiveOutcome, BulkCompleteOutcome, BulkDeleteOutcome,
    BulkUpdateOutcome, CompleteOutcome, DeleteOutcome, DrainReport, EditOutcome, HookRun,
    MoveOutcome, PriorityOutcome, Reconcile, RenameOutcome, ReplaceOutcome, StoreError,
    SubtaskOutcome, TagOutcome, UnarchiveOutcome, UndoOutcome,
};

/// The durable task store. Owns the live task list, the sibling `done.txt`
/// archive, undo history, and the on-disk reconciliation snapshot.
pub struct Store {
    pub(crate) tasks: Vec<Task>,
    pub(crate) history: History,
    pub(crate) archive: Archive,
    pub(crate) file_path: PathBuf,
    /// Snapshot of the file body the last time we read or wrote it; used by
    /// `reconcile` to detect external edits.
    pub(crate) last_disk: String,
    /// Line ending for rewrites of todo.txt: the one the file last had while
    /// non-empty, so emptying it doesn't lose CRLF.
    pub(crate) eol: &'static str,
    pub(crate) today: String,
    hooks: HookConfig,
    /// Event of the latest committed mutation whose hook hasn't run yet. See
    /// [`Store::run_pending_hook`].
    pending_hook: Option<HookEvent>,
    /// The cross-process write lock while this store holds it: during a
    /// write, and from a write that queued an after hook until
    /// [`Store::run_pending_hook`] has adopted the hook's rewrite. See
    /// [`Store::with_write_lock`].
    write_lock: Option<lock::FileLock>,
    /// `complete_parent_with_subtasks`: completing the last open subtask
    /// also completes its parent. Off unless the caller opts in.
    complete_parent_with_subtasks: bool,
    /// Opt-in `track_updated`: rewriting an existing line stamps it with
    /// `updated:<today>`. See [`Store::mark_rewritten`].
    track_updated: bool,
}

impl Store {
    /// Construct a store, loading the archive (`done.txt`) off-thread from the
    /// sibling of `file_path`. Used by the TUI so the first frame doesn't wait
    /// on the archive read.
    pub fn new(file_path: PathBuf, body: String, today: String) -> Self {
        let archive = Archive::spawn(&file_path);
        Self::assemble(file_path, archive, body, today)
    }

    /// Like [`Store::new`] but with an explicit `done.txt` path (e.g. from a
    /// `DONE_FILE` env var that isn't a sibling of the todo file).
    pub fn new_with_done(
        file_path: PathBuf,
        done_path: PathBuf,
        body: String,
        today: String,
    ) -> Self {
        let archive = Archive::spawn_at(done_path);
        Self::assemble(file_path, archive, body, today)
    }

    /// Construct a store, loading the sibling archive synchronously (no
    /// background thread). Used by the one-shot CLI.
    pub fn open_sync(file_path: PathBuf, body: String, today: String) -> Self {
        let archive = Archive::load_sync(&file_path);
        Self::assemble(file_path, archive, body, today)
    }

    /// Like [`Store::open_sync`] but with an explicit `done.txt` path.
    pub fn open_sync_with_done(
        file_path: PathBuf,
        done_path: PathBuf,
        body: String,
        today: String,
    ) -> Self {
        let archive = Archive::load_sync_at(done_path);
        Self::assemble(file_path, archive, body, today)
    }

    fn assemble(file_path: PathBuf, archive: Archive, body: String, today: String) -> Self {
        let tasks = todo::parse_file(&body);
        Self {
            tasks,
            history: History::default(),
            archive,
            file_path,
            eol: todo::line_ending(&body),
            last_disk: body,
            today,
            hooks: HookConfig::default(),
            pending_hook: None,
            write_lock: None,
            complete_parent_with_subtasks: false,
            track_updated: false,
        }
    }

    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    pub fn archive(&self) -> &Archive {
        &self.archive
    }

    pub fn today(&self) -> &str {
        &self.today
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// Replace the active post-commit hook settings. Invalid configured paths
    /// are retained so the matching mutation can report a clear warning.
    pub fn set_hooks(&mut self, hooks: HookConfig) {
        self.hooks = hooks;
    }

    /// Turn the `complete_parent_with_subtasks` cascade on or off.
    pub fn set_complete_parent_with_subtasks(&mut self, on: bool) {
        self.complete_parent_with_subtasks = on;
    }

    pub fn complete_parent_with_subtasks(&self) -> bool {
        self.complete_parent_with_subtasks
    }

    /// Clone the active settings when a caller needs to replace this store
    /// while keeping the same process configuration.
    pub fn hooks(&self) -> HookConfig {
        self.hooks.clone()
    }

    /// Turn `updated:<today>` stamping of rewritten lines on or off.
    pub fn set_track_updated(&mut self, on: bool) {
        self.track_updated = on;
    }

    pub fn track_updated(&self) -> bool {
        self.track_updated
    }

    /// Run the configured hook once for everything committed since the last
    /// call, then adopt any rewrite it made to `todo.txt` / `done.txt` as the
    /// new on-disk baseline. Unlike an external edit, adopting keeps undo
    /// history (undo restores the pre-mutation tasks, and `done.txt` as it was
    /// before an archive or unarchive) because the rewrite is the hook's
    /// reaction to our own write. Returns `None` when no mutation committed or
    /// no hook is configured. Releases the write lock the pending hook kept,
    /// so other tuxedo processes can write again.
    ///
    /// Callers run this once per unit of work — the CLI after the whole
    /// command, the TUI after each key — so a multi-task command fires a
    /// single hook, and a hook that rewrites the file can't make the next
    /// mutation in the same command abort as "file changed on disk".
    pub fn run_pending_hook(&mut self) -> Option<HookRun> {
        let run = self
            .pending_hook
            .take()
            .and_then(|event| self.run_after_hook(event));
        self.write_lock = None;
        run
    }

    fn run_after_hook(&mut self, event: HookEvent) -> Option<HookRun> {
        let script = self.hooks.after_mutation.clone()?;
        let report = match hook_context(&self.file_path, self.archive.path()) {
            Some(context) => hooks::run(event, &script, &context),
            None => HookReport {
                event,
                script,
                execution: HookExecution::SpawnFailed,
            },
        };
        let adopted = self.adopt_hook_rewrite();
        Some(HookRun { report, adopted })
    }

    /// Run `write` holding the cross-process write lock on the todo file,
    /// so tuxedo processes writing the same file take turns. Re-entrant: a
    /// store that already holds the lock just runs `write`. When `write`
    /// queues an after hook the lock stays held until
    /// [`Store::run_pending_hook`] has adopted the hook's rewrite; otherwise
    /// another process writing while the hook runs would have its change
    /// taken for the hook's, and a later undo would silently erase it.
    ///
    /// Taking the lock afresh re-reads todo.txt: callers reconciled before
    /// waiting for it (and before the before hook ran), so another writer
    /// may have landed in between. Then the disk content is adopted like a
    /// [`Reconcile::Reloaded`] and `write` doesn't run: the call fails with
    /// [`StoreError::Stale`], which mutators report as `Aborted`.
    ///
    /// Every store write goes through here. A caller that also takes the
    /// inbox lock must take this one first, so the two are always acquired
    /// in the same order.
    pub(crate) fn with_write_lock<T>(
        &mut self,
        write: impl FnOnce(&mut Self) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let outermost = self.begin_write(true)?;
        let result = write(self);
        self.end_write(outermost);
        result
    }

    /// [`Store::with_write_lock`] without the todo.txt re-check, for writes
    /// that don't persist the caller's view of it: the inbox drain (which
    /// reconciles itself under the lock before appending) and deleting from
    /// done.txt.
    pub(crate) fn with_write_lock_unverified<T>(
        &mut self,
        write: impl FnOnce(&mut Self) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let outermost = self.begin_write(false)?;
        let result = write(self);
        self.end_write(outermost);
        result
    }

    /// First half of [`Store::with_write_lock`]: take the lock unless this
    /// store already holds it (or runs inside a hook for this file), and
    /// with `verify`, check todo.txt against `last_disk` once it is newly
    /// taken. Returns whether this call is the outermost one, to hand to
    /// [`Store::end_write`]; on error the lock is already released.
    pub(crate) fn begin_write(&mut self, verify: bool) -> Result<bool, StoreError> {
        let outermost = self.write_lock.is_none();
        if outermost && !lock::inside_hook_for(&self.file_path) {
            let lock = lock::FileLock::acquire(lock::path_for(&self.file_path))
                .map_err(StoreError::Write)?;
            self.write_lock = Some(lock);
            if verify {
                match self.reconcile() {
                    Reconcile::Unchanged => {}
                    other => {
                        self.end_write(true);
                        return Err(StoreError::Stale(other));
                    }
                }
            }
        }
        Ok(outermost)
    }

    /// Second half of [`Store::with_write_lock`]: release the lock taken by
    /// the outermost call unless an after hook is pending.
    pub(crate) fn end_write(&mut self, outermost: bool) {
        if outermost && self.pending_hook.is_none() {
            self.write_lock = None;
        }
    }

    /// Cloned `raw` for the task at `abs`, or `None` if out of range.
    pub fn task_raw(&self, abs: usize) -> Option<String> {
        self.tasks.get(abs).map(|t| t.raw.clone())
    }

    /// True when at least one live task is marked done.
    pub fn has_completed(&self) -> bool {
        self.tasks.iter().any(|t| t.done)
    }

    /// Update the cached "today". Returns `true` iff the value changed, so the
    /// caller knows to recompute any date-dependent view state.
    pub fn set_today(&mut self, today: String) -> bool {
        if self.today == today {
            return false;
        }
        self.today = today;
        true
    }

    /// Ask the `before_mutation` hook whether `event` may be written. `lines`
    /// are the affected task lines as they are before the change (for a
    /// create, the new lines); they are fed to the hook one per line. Must be
    /// called before any in-memory change or undo snapshot, so a veto leaves
    /// nothing to roll back.
    pub(crate) fn pre_commit<'a>(
        &self,
        event: HookEvent,
        lines: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), StoreError> {
        let Some(script) = &self.hooks.before_mutation else {
            return Ok(());
        };
        let Some(context) = hook_context(&self.file_path, self.archive.path()) else {
            return Err(StoreError::Vetoed(format!(
                "could not start {}",
                script.display()
            )));
        };
        let mut stdin = String::new();
        for line in lines {
            stdin.push_str(line);
            stdin.push('\n');
        }
        hooks::run_before(event, script, &context, stdin)
            .map_err(|e| StoreError::Vetoed(e.to_string()))
    }

    /// Note a committed mutation for the next [`Store::run_pending_hook`].
    /// When several mutations commit before it runs, the hook receives the
    /// latest one's event.
    pub(crate) fn post_commit(&mut self, event: HookEvent) {
        if self.hooks.after_mutation.is_some() {
            self.pending_hook = Some(event);
        }
    }

    /// Re-read both task files after a hook ran and take in whatever it
    /// wrote, without touching undo history. Returns `true` when either file
    /// differed from the last known body. An unreadable file is left for the
    /// next `reconcile` to report.
    fn adopt_hook_rewrite(&mut self) -> bool {
        let mut adopted = match std::fs::read_to_string(&self.file_path) {
            Ok(body) => self.adopt_todo_body(body),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.adopt_todo_body(String::new())
            }
            Err(_) => false,
        };
        // While the startup loader is still reading done.txt it owns the
        // archive; `poll_archive` picks the rewrite up once it lands.
        if self.archive.loader.is_none() {
            let read = self.read_archive_body();
            if let Ok(body) = &read
                && *body != self.archive.last_disk
            {
                // Undo/redo of the step that wrote done.txt must expect the
                // hook's rewrite, not report it as an external edit.
                self.history.retarget_done(&self.archive.last_disk, body);
            }
            adopted |= self.apply_archive_read(read);
        }
        adopted
    }
}

fn hook_context(todo_path: &Path, done_path: &Path) -> Option<HookContext> {
    let todo_file = absolute_path(todo_path)?;
    let done_file = absolute_path(done_path)?;
    let root = todo_file.parent()?.to_path_buf();
    Some(HookContext {
        root,
        todo_file,
        done_file,
    })
}

fn absolute_path(path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        std::env::current_dir().ok().map(|cwd| cwd.join(path))
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod hook_tests {
    use super::*;
    use crate::hooks::{test_dir, write_test_script};

    /// Store over `todo.txt` / `done.txt` in a fresh directory, with a hook
    /// script whose body is `script_body`.
    fn store_with_hook(body: &str, script_body: &str) -> (Store, PathBuf) {
        let dir = test_dir("store");
        let todo = dir.join("todo.txt");
        std::fs::write(&todo, body).unwrap();
        let script = write_test_script(&dir, script_body);
        let mut store = Store::open_sync(todo, body.into(), "2026-05-06".into());
        store.set_hooks(HookConfig {
            after_mutation: Some(script),
            ..Default::default()
        });
        (store, dir)
    }

    /// Store over `body` with only a `before_mutation` hook.
    fn store_with_guard(body: &str, script_body: &str) -> (Store, PathBuf) {
        let dir = test_dir("guard");
        let todo = dir.join("todo.txt");
        std::fs::write(&todo, body).unwrap();
        let script = write_test_script(&dir, script_body);
        let mut store = Store::open_sync(todo, body.into(), "2026-05-06".into());
        store.set_hooks(HookConfig {
            before_mutation: Some(script),
            ..Default::default()
        });
        (store, dir)
    }

    fn raws(store: &Store) -> Vec<&str> {
        store.tasks().iter().map(|t| t.raw.as_str()).collect()
    }

    #[test]
    fn hook_rewrite_is_adopted_and_undo_still_works() {
        // A linter that rewrites todo.txt in place, idempotently.
        let (mut store, dir) = store_with_hook(
            "a\n",
            r#"f="$TUXEDO_TODO_FILE"; awk '{ if ($0 !~ /[+]linted$/) $0 = $0 " +linted"; print }' "$f" > "$f.tmp" && mv "$f.tmp" "$f""#,
        );

        assert!(matches!(
            store.add_finalized("b"),
            AddOutcome::Added { abs: 1 }
        ));
        let run = store.run_pending_hook().expect("hook ran");
        assert_eq!(run.report.execution, HookExecution::Succeeded);
        assert!(run.adopted);
        assert_eq!(store.tasks().len(), 2);
        assert!(raws(&store).iter().all(|raw| raw.ends_with(" +linted")));
        // Our own hook's rewrite is the new baseline, not an external edit.
        assert_eq!(store.reconcile(), Reconcile::Unchanged);

        // Undo history survived: undo restores the pre-add tasks.
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a"]);
        let run = store.run_pending_hook().expect("hook ran after undo");
        assert!(run.adopted);
        assert_eq!(raws(&store), ["a +linted"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_rewrite_of_done_file_is_adopted() {
        let (mut store, dir) = store_with_hook(
            "a\n",
            r#"printf 'x 2026-05-06 2026-05-01 filed by hook\n' >> "$TUXEDO_DONE_FILE""#,
        );

        assert!(matches!(store.add_finalized("b"), AddOutcome::Added { .. }));
        let run = store.run_pending_hook().expect("hook ran");
        assert!(run.adopted);
        assert_eq!(store.archive().len(), 1);
        assert_eq!(
            store.archive().tasks()[0].raw,
            "x 2026-05-06 2026-05-01 filed by hook"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_and_redo_of_archive_take_the_hooks_done_rewrite_along() {
        let (mut store, dir) = store_with_hook(
            "open\nx 2026-05-05 2026-05-01 finished\n",
            r#"printf 'x 2026-05-06 2026-05-01 filed by hook\n' >> "$TUXEDO_DONE_FILE""#,
        );
        let done = dir.join("done.txt");
        assert!(matches!(
            store.archive_completed(),
            ArchiveOutcome::Archived { count: 1 }
        ));
        assert!(store.run_pending_hook().expect("hook ran").adopted);

        // The hook's append is part of the archive step, not an outside edit.
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["open", "x 2026-05-05 2026-05-01 finished"]);
        assert_eq!(std::fs::read_to_string(&done).unwrap(), "");
        // The hook appends again after the undo; redo takes that along too.
        assert!(store.run_pending_hook().expect("hook ran").adopted);
        assert!(matches!(store.redo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["open"]);
        assert_eq!(
            std::fs::read_to_string(&done).unwrap(),
            "x 2026-05-05 2026-05-01 finished\nx 2026-05-06 2026-05-01 filed by hook\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_store_waits_for_the_pending_hook_before_writing() {
        let (mut store, dir) = store_with_hook("a\n", "true");
        let todo = dir.join("todo.txt");
        assert!(matches!(store.add_finalized("b"), AddOutcome::Added { .. }));
        // A second tuxedo writes the same file while our hook is pending.
        let (tx, rx) = std::sync::mpsc::channel();
        let other = std::thread::spawn({
            let todo = todo.clone();
            move || {
                let body = std::fs::read_to_string(&todo).unwrap();
                let mut other = Store::open_sync(todo, body, "2026-05-06".into());
                let added = matches!(other.add_finalized("c"), AddOutcome::Added { .. });
                tx.send(()).unwrap();
                added
            }
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "the other write waits until the hook's rewrite is adopted"
        );
        let run = store.run_pending_hook().expect("hook ran");
        assert!(!run.adopted, "nothing but our own write on disk");
        assert!(other.join().unwrap());
        // The other write is an external edit: undo reloads instead of
        // silently erasing it.
        assert!(matches!(
            store.undo(),
            UndoOutcome::Aborted(Reconcile::Reloaded)
        ));
        assert_eq!(raws(&store), ["a", "2026-05-06 b", "2026-05-06 c"]);
        assert!(!lock::path_for(&todo).exists(), "no lock file left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mutations_before_a_run_fire_one_hook_with_the_latest_event() {
        let (mut store, dir) = store_with_hook(
            "a\n",
            r#"echo "$TUXEDO_HOOK_EVENT" >> "$TUXEDO_ROOT/events""#,
        );

        assert!(matches!(store.add_finalized("b"), AddOutcome::Added { .. }));
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        let run = store.run_pending_hook().expect("hook ran");
        assert_eq!(run.report.event, HookEvent::Complete);
        assert!(!run.adopted);
        assert!(store.run_pending_hook().is_none());
        assert_eq!(
            std::fs::read_to_string(dir.join("events")).unwrap(),
            "complete\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vetoing_guard_blocks_create_delete_and_complete() {
        let (mut store, dir) = store_with_guard(
            "a lock:yes\nb\n",
            "echo \"$TUXEDO_HOOK_EVENT\" >> \"$TUXEDO_ROOT/events\"\ncat >> \"$TUXEDO_ROOT/stdin\"\necho 'task is locked' >&2\nexit 1",
        );
        let todo = dir.join("todo.txt");
        let vetoed = |e: &StoreError| matches!(e, StoreError::Vetoed(r) if r == "task is locked");

        assert!(matches!(&store.add_finalized("c"), AddOutcome::Error(e) if vetoed(e)));
        assert!(matches!(&store.delete(0), DeleteOutcome::Error(e) if vetoed(e)));
        assert!(matches!(&store.toggle_complete(1), CompleteOutcome::Error(e) if vetoed(e)));
        assert!(matches!(
            &store.delete_many(&[0, 1]),
            BulkDeleteOutcome::Error(e) if vetoed(e)
        ));

        assert_eq!(raws(&store), ["a lock:yes", "b"]);
        assert_eq!(std::fs::read_to_string(&todo).unwrap(), "a lock:yes\nb\n");
        assert!(
            matches!(store.undo(), UndoOutcome::Nothing),
            "no undo entry"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("events")).unwrap(),
            "create\ndelete\ncomplete\ndelete\n"
        );
        // Before-state lines; for create, the new line (finalize prefixes the
        // creation date).
        assert_eq!(
            std::fs::read_to_string(dir.join("stdin")).unwrap(),
            "2026-05-06 c\na lock:yes\nb\nb\na lock:yes\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_can_veto_by_tag_and_allow_the_rest() {
        let (mut store, dir) = store_with_guard(
            "a lock:yes\nb\n",
            "if grep -q 'lock:yes'; then echo locked >&2; exit 1; fi",
        );

        assert!(matches!(
            store.delete(0),
            DeleteOutcome::Error(StoreError::Vetoed(_))
        ));
        assert!(matches!(store.delete(1), DeleteOutcome::Deleted { abs: 1 }));
        assert_eq!(raws(&store), ["a lock:yes"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("todo.txt")).unwrap(),
            "a lock:yes\n"
        );
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a lock:yes", "b"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_sees_subtask_parent_lines_and_a_veto_changes_nothing() {
        let (mut store, dir) = store_with_guard(
            "ship\nroot id:1\nleaf p:1\n",
            "echo \"$TUXEDO_HOOK_EVENT\" >> \"$TUXEDO_ROOT/events\"\ncat >> \"$TUXEDO_ROOT/stdin\"\nif [ -e \"$TUXEDO_ROOT/deny\" ]; then echo 'frozen' >&2; exit 1; fi",
        );
        store.set_complete_parent_with_subtasks(true);
        let todo = dir.join("todo.txt");
        let vetoed = |e: &StoreError| matches!(e, StoreError::Vetoed(r) if r == "frozen");

        std::fs::write(dir.join("deny"), "").unwrap();
        assert!(matches!(&store.add_subtask(0, "pack"), SubtaskOutcome::Error(e) if vetoed(e)));
        assert!(matches!(&store.toggle_complete(2), CompleteOutcome::Error(e) if vetoed(e)));
        assert!(matches!(
            &store.complete_many(&[2], None),
            BulkCompleteOutcome::Error(e) if vetoed(e)
        ));
        assert_eq!(raws(&store), ["ship", "root id:1", "leaf p:1"]);
        assert_eq!(
            std::fs::read_to_string(&todo).unwrap(),
            "ship\nroot id:1\nleaf p:1\n"
        );
        assert!(matches!(store.undo(), UndoOutcome::Nothing));
        assert_eq!(
            std::fs::read_to_string(dir.join("events")).unwrap(),
            "create\ncomplete\ncomplete\n"
        );
        // The new subtask and the parent about to get an `id:`; the subtask
        // and the parent the cascade would complete.
        assert_eq!(
            std::fs::read_to_string(dir.join("stdin")).unwrap(),
            "2026-05-06 pack p:2\nship\nleaf p:1\nroot id:1\nleaf p:1\nroot id:1\n"
        );

        std::fs::remove_file(dir.join("deny")).unwrap();
        assert!(matches!(
            store.complete_many(&[2], None),
            BulkCompleteOutcome::Done {
                completed: 1,
                spawned: 0,
                parents: 1
            }
        ));
        assert!(store.tasks()[1].done && store.tasks()[2].done);
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["ship", "root id:1", "leaf p:1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_rewrites_pass_the_guard_stamp_updated_and_redo() {
        let (mut store, dir) = store_with_guard(
            "a status:todo\n",
            "echo \"$TUXEDO_HOOK_EVENT\" >> \"$TUXEDO_ROOT/events\"\nif [ -e \"$TUXEDO_ROOT/deny\" ]; then echo 'frozen' >&2; exit 1; fi",
        );
        store.set_track_updated(true);
        std::fs::write(dir.join("deny"), "").unwrap();
        assert!(matches!(
            store.set_status_at(0, Some("doing")),
            EditOutcome::Error(StoreError::Vetoed(_))
        ));
        assert!(matches!(
            store.toggle_complete_with_status(0, Some(Some("done"))),
            CompleteOutcome::Error(StoreError::Vetoed(_))
        ));
        assert_eq!(raws(&store), ["a status:todo"]);

        std::fs::remove_file(dir.join("deny")).unwrap();
        assert!(matches!(
            store.set_status_at(0, Some("doing")),
            EditOutcome::Saved { abs: 0 }
        ));
        assert_eq!(raws(&store), ["a status:doing updated:2026-05-06"]);
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a status:todo"]);
        assert!(matches!(store.redo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a status:doing updated:2026-05-06"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("events")).unwrap(),
            "update\ncomplete\nupdate\nundo\nredo\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_runs_for_redo_and_a_veto_keeps_the_redo_step() {
        let (mut store, dir) = store_with_guard(
            "a\nb\n",
            "echo \"$TUXEDO_HOOK_EVENT\" >> \"$TUXEDO_ROOT/events\"\ncat > \"$TUXEDO_ROOT/stdin\"\nif [ -e \"$TUXEDO_ROOT/deny\" ]; then echo 'no redo' >&2; exit 1; fi",
        );
        let todo = dir.join("todo.txt");
        assert!(matches!(store.delete(1), DeleteOutcome::Deleted { .. }));
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a", "b"]);

        std::fs::write(dir.join("deny"), "").unwrap();
        assert!(matches!(
            store.redo(),
            UndoOutcome::Error(StoreError::Vetoed(r)) if r == "no redo"
        ));
        // Nothing written, and both stacks are as they were.
        assert_eq!(raws(&store), ["a", "b"]);
        assert_eq!(std::fs::read_to_string(&todo).unwrap(), "a\nb\n");
        assert_eq!(store.history.redo_len(), 1);
        assert!(store.history.is_empty());
        // The hook saw the redo and the line it would remove.
        assert_eq!(
            std::fs::read_to_string(dir.join("events")).unwrap(),
            "delete\nundo\nredo\n"
        );
        assert_eq!(std::fs::read_to_string(dir.join("stdin")).unwrap(), "b\n");

        // Once allowed, the kept step redoes normally.
        std::fs::remove_file(dir.join("deny")).unwrap();
        assert!(matches!(store.redo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a"]);
        assert_eq!(std::fs::read_to_string(&todo).unwrap(), "a\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_landing_after_reconcile_aborts_the_mutation() {
        // The before hook stands in for another writer that lands between
        // the mutator's reconcile and its locked write.
        let (mut store, dir) = store_with_guard(
            "a\nb\n",
            r#"if [ -e "$TUXEDO_ROOT/meddle" ]; then printf 'a\nmeddled\n' > "$TUXEDO_TODO_FILE"; fi"#,
        );
        let todo = dir.join("todo.txt");
        assert!(matches!(store.delete(1), DeleteOutcome::Deleted { abs: 1 }));
        std::fs::write(dir.join("meddle"), "").unwrap();

        assert!(matches!(
            store.add_finalized("c"),
            AddOutcome::Aborted(Reconcile::Reloaded)
        ));
        assert_eq!(std::fs::read_to_string(&todo).unwrap(), "a\nmeddled\n");
        assert_eq!(raws(&store), ["a", "meddled"]);
        assert!(
            matches!(store.undo(), UndoOutcome::Nothing),
            "history cleared"
        );

        // Undo/redo take the same check.
        std::fs::remove_file(dir.join("meddle")).unwrap();
        assert!(matches!(store.delete(1), DeleteOutcome::Deleted { abs: 1 }));
        std::fs::write(dir.join("meddle"), "").unwrap();
        assert!(matches!(
            store.undo(),
            UndoOutcome::Aborted(Reconcile::Reloaded)
        ));
        assert_eq!(std::fs::read_to_string(&todo).unwrap(), "a\nmeddled\n");
        assert_eq!(raws(&store), ["a", "meddled"]);
        assert!(matches!(store.redo(), UndoOutcome::Nothing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_writer_waiting_on_the_lock_keeps_the_hooks_rewrite() {
        // A linter that rewrites todo.txt in place, idempotently.
        let (mut store, dir) = store_with_hook(
            "a\n",
            r#"f="$TUXEDO_TODO_FILE"; awk '{ if ($0 !~ /[+]linted$/) $0 = $0 " +linted"; print }' "$f" > "$f.tmp" && mv "$f.tmp" "$f""#,
        );
        let todo = dir.join("todo.txt");
        assert!(matches!(store.add_finalized("b"), AddOutcome::Added { .. }));
        // The other process looks at the file before our hook rewrites it,
        // then waits for the lock our pending hook holds.
        let body = std::fs::read_to_string(&todo).unwrap();
        let other = std::thread::spawn({
            let todo = todo.clone();
            move || {
                let mut other = Store::open_sync(todo, body, "2026-05-06".into());
                matches!(
                    other.add_finalized("c"),
                    AddOutcome::Aborted(Reconcile::Reloaded)
                )
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(store.run_pending_hook().expect("hook ran").adopted);
        assert!(other.join().unwrap(), "the stale write aborts");
        assert_eq!(
            std::fs::read_to_string(&todo).unwrap(),
            "a +linted\n2026-05-06 b +linted\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn done_txt_changed_after_the_check_aborts_unarchive_and_archive_delete() {
        let (mut store, dir) = store_with_guard(
            "open\n",
            r#"printf 'x 2026-05-06 2026-05-01 filed elsewhere\n' >> "$TUXEDO_DONE_FILE""#,
        );
        let todo = dir.join("todo.txt");
        let done = dir.join("done.txt");
        std::fs::write(&done, "x 2026-05-05 2026-05-01 finished\n").unwrap();
        assert!(store.poll_archive());

        assert!(matches!(store.unarchive(0), UnarchiveOutcome::DoneReloaded));
        assert_eq!(std::fs::read_to_string(&todo).unwrap(), "open\n");
        assert_eq!(raws(&store), ["open"]);
        assert_eq!(store.archive().len(), 2, "archive reloaded");

        assert!(matches!(
            store.archive_delete(0),
            ArchiveDeleteOutcome::DoneReloaded
        ));
        assert_eq!(store.archive().len(), 3);
        assert_eq!(
            std::fs::read_to_string(&done).unwrap(),
            "x 2026-05-05 2026-05-01 finished\n\
             x 2026-05-06 2026-05-01 filed elsewhere\n\
             x 2026-05-06 2026-05-01 filed elsewhere\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
