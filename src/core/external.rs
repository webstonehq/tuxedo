use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use super::Store;
use super::outcome::{DrainReport, Reconcile};
use crate::hooks::{self, BeforeHookError, HookEvent};
use crate::{inbox, todo};

/// After the `before_mutation` hook fails to run on a capture, how long the
/// drain leaves the staged captures alone (unless the inbox, the staging
/// file or the hook changes first). Each attempt can block for the hook's
/// whole timeout, and drains run on every idle tick and key press.
const HOOK_FAILURE_BACKOFF: Duration = Duration::from_secs(30);

/// With a `before_mutation` hook, the most captures one drain pass guards
/// (one hook run each); the rest stay staged for the next pass, so a huge
/// capture can't block the caller for thousands of hook runs.
const MAX_GUARDED_CAPTURES: usize = 100;

/// Length and modification time of a file, to notice it changed.
type FileStamp = Option<(u64, Option<SystemTime>)>;

fn stamp(path: &Path) -> FileStamp {
    std::fs::metadata(path)
        .ok()
        .map(|m| (m.len(), m.modified().ok()))
}

/// A drain held back after its before hook failed to run.
struct Backoff {
    staging: PathBuf,
    hook: PathBuf,
    until: Instant,
    inbox: FileStamp,
    staged: FileStamp,
}

/// Per staging file, process-wide: the headless server opens a fresh store
/// every tick, so the store itself can't remember the failure.
static BACKOFFS: Mutex<Vec<Backoff>> = Mutex::new(Vec::new());

impl Store {
    /// Reconcile in-memory tasks against the todo file on disk. Mutators call
    /// this first; `Reloaded`/`ReadError` mean they must abort.
    ///
    /// Unlike the old `App::check_external_changes`, this does **not** drain
    /// the inbox — draining is a separate, explicitly-invoked step (the TUI run
    /// loop and the CLI's mutating commands call [`Store::drain_inbox`]).
    pub fn reconcile(&mut self) -> Reconcile {
        let read = std::fs::read_to_string(&self.file_path);
        self.apply_external_state(read)
    }

    /// Decide what to do with a read result for the todo file. `NotFound`
    /// reloads as empty (the user may have deleted the file out from under us);
    /// any other I/O error preserves in-memory tasks and signals the caller to
    /// abort, since persisting on top of an unverified file could overwrite
    /// content we couldn't read.
    pub(crate) fn apply_external_state(&mut self, read: std::io::Result<String>) -> Reconcile {
        let on_disk = match read {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => return Reconcile::ReadError,
        };
        if !self.adopt_todo_body(on_disk) {
            return Reconcile::Unchanged;
        }
        self.history.clear();
        Reconcile::Reloaded
    }

    /// Make `on_disk` the live tasks and the reconcile baseline. Returns
    /// `false` (and changes nothing) when it already is the baseline.
    pub(crate) fn adopt_todo_body(&mut self, on_disk: String) -> bool {
        if on_disk == self.last_disk {
            return false;
        }
        self.tasks = todo::parse_file(&on_disk);
        super::archive::adopt_eol(&mut self.eol, &on_disk);
        self.last_disk = on_disk;
        true
    }

    /// Merge any sibling `inbox.txt` (or recovered staging file from a previous
    /// interrupted drain) into `todo.txt`. Each line is run through the
    /// natural-language pipeline; invalid lines are skipped and counted. The
    /// `before_mutation` hook guards each capture on its own: vetoed ones are
    /// moved to [`inbox::rejected_path_for`], and a hook that fails to run
    /// leaves everything staged for the next drain. Right before writing, the
    /// todo file is reconciled with disk under the inbox lock, so a change made
    /// since the caller last looked (say, while a hook ran) is adopted and the
    /// captures are appended to it rather than overwriting it. The returned
    /// [`DrainReport`] tells the caller what happened so it can render a
    /// message — the core never flashes.
    pub fn drain_inbox(&mut self) -> DrainReport {
        // Fast path: if neither the inbox nor a recovered staging file
        // exists, there's nothing to drain — skip the lock entirely so the
        // common case (no capture activity) doesn't litter a lock file next
        // to todo.txt. A POST that creates inbox.txt between this check and
        // the next tick is benign: it takes the lock itself when appending,
        // and the next drain picks the line up.
        if !inbox::path_for(&self.file_path).exists()
            && !inbox::staging_path_for(&self.file_path).exists()
        {
            return DrainReport::default();
        }
        if self.drain_backing_off() {
            return DrainReport::default();
        }
        let cap = if self.hooks.before_mutation.is_some() {
            MAX_GUARDED_CAPTURES
        } else {
            usize::MAX
        };
        // Take the store's write lock before the inbox lock, the order every
        // writer uses. The drain reconciles todo.txt itself under the lock,
        // adopting a change instead of aborting on it.
        match self.with_write_lock_unverified(|store| Ok(store.drain_staged(cap))) {
            Ok(report) => report,
            Err(e) => DrainReport {
                error: Some(format!("todo lock failed: {e}")),
                ..Default::default()
            },
        }
    }

    /// True while a recent hook failure holds the drain back: the same
    /// before hook failed less than [`HOOK_FAILURE_BACKOFF`] ago and neither
    /// the inbox nor the staging file changed since. Forgets the failure
    /// once it no longer applies.
    fn drain_backing_off(&self) -> bool {
        let staging = inbox::staging_path_for(&self.file_path);
        let mut backoffs = BACKOFFS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(i) = backoffs.iter().position(|b| b.staging == staging) else {
            return false;
        };
        let b = &backoffs[i];
        let holding = self.hooks.before_mutation.as_ref() == Some(&b.hook)
            && Instant::now() < b.until
            && stamp(&inbox::path_for(&self.file_path)) == b.inbox
            && stamp(&staging) == b.staged;
        if !holding {
            backoffs.swap_remove(i);
        }
        holding
    }

    /// Remember that `hook` failed to run for the captures staged now.
    fn back_off_drain(&self, hook: PathBuf) {
        let staging = inbox::staging_path_for(&self.file_path);
        let backoff = Backoff {
            inbox: stamp(&inbox::path_for(&self.file_path)),
            staged: stamp(&staging),
            until: Instant::now() + HOOK_FAILURE_BACKOFF,
            hook,
            staging,
        };
        let mut backoffs = BACKOFFS.lock().unwrap_or_else(|e| e.into_inner());
        backoffs.retain(|b| b.staging != backoff.staging);
        backoffs.push(backoff);
    }

    /// [`Store::drain_inbox`] past its fast path. Merges at most `cap`
    /// captures; the rest stay staged for the next pass.
    fn drain_staged(&mut self, cap: usize) -> DrainReport {
        let staging = inbox::staging_path_for(&self.file_path);
        let inbox_path = inbox::path_for(&self.file_path);
        let err = |msg: String| DrainReport {
            error: Some(msg),
            ..Default::default()
        };

        // Coordinate with `tuxedo serve`'s POST handler (and other tuxedo
        // instances). The lock spans the rename + read + cleanup.
        let _lock = match inbox::acquire_lock(&self.file_path) {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return DrainReport::default(),
            Err(e) => return err(format!("inbox lock failed: {e}")),
        };

        // Step 1: stage. Reuse an existing staging file (crash recovery);
        // otherwise atomically rename inbox.txt → staging so concurrent
        // appends go to a fresh file. If neither exists, nothing to do.
        let staging_body = match std::fs::read_to_string(&staging) {
            Ok(body) => body,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::rename(&inbox_path, &staging) {
                    Ok(()) => match std::fs::read_to_string(&staging) {
                        Ok(body) => body,
                        Err(e) => return err(format!("inbox read failed: {e}")),
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return DrainReport::default();
                    }
                    Err(e) => return err(format!("inbox stage failed: {e}")),
                }
            }
            Err(e) => return err(format!("inbox read failed: {e}")),
        };

        // Step 2: parse each non-empty, non-comment line, up to `cap`
        // captures. Today is re-parsed from the snapshot so relative dates
        // resolve at merge time.
        let today = match chrono::NaiveDate::parse_from_str(&self.today, "%Y-%m-%d") {
            Ok(d) => d,
            Err(_) => return err("inbox: invalid today date".to_string()),
        };
        let mut new_tasks: Vec<todo::Task> = Vec::new();
        let mut skipped = 0usize;
        // What stays staged for the next pass once `cap` is reached.
        let mut rest = "";
        let mut offset = 0;
        for line in staging_body.split_inclusive('\n') {
            if new_tasks.len() == cap {
                rest = &staging_body[offset..];
                break;
            }
            offset += line.len();
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            match inbox::canonicalize_line(trimmed, today) {
                Ok(task) => new_tasks.push(task),
                Err(_) => skipped += 1,
            }
        }

        // Nothing parseable — drop staging without recording undo.
        if new_tasks.is_empty() {
            if let Err(e) = finish_staging(&staging, rest) {
                return err(format!("inbox cleanup failed: {e}"));
            }
            return DrainReport {
                skipped,
                ..Default::default()
            };
        }

        // Step 3: guard each capture. A veto rejects only that capture; a hook
        // that couldn't run says nothing about any of them, so everything
        // stays staged, and the drain backs off before trying again.
        let mut accepted = Vec::with_capacity(new_tasks.len());
        let mut rejected = Vec::new();
        let mut veto_reason = String::new();
        for task in new_tasks {
            match self.guard_capture(&task.raw) {
                Ok(()) => accepted.push(task),
                Err(BeforeHookError::Vetoed(reason)) => {
                    rejected.push(task.raw);
                    veto_reason = reason;
                }
                Err(BeforeHookError::Failed(reason)) => {
                    if let Some(hook) = self.hooks.before_mutation.clone() {
                        self.back_off_drain(hook);
                    }
                    return err(format!(
                        "before_mutation hook failed: {reason}; inbox kept for retry"
                    ));
                }
            }
        }

        // Step 4: adopt whatever todo.txt holds now. The caller's view may
        // predate a write made since (e.g. while the hooks ran); committing
        // it blindly would overwrite that write.
        let reloaded = match self.reconcile() {
            Reconcile::Unchanged => false,
            Reconcile::Reloaded => true,
            Reconcile::ReadError => {
                return err(format!(
                    "inbox: could not read {}; captures kept for retry",
                    self.file_path.display()
                ));
            }
        };
        let report = |merged: usize, error: Option<String>| DrainReport {
            merged,
            skipped,
            error,
            reloaded,
        };

        // Step 5: keep vetoed captures out of the way but not lost.
        let vetoed = (!rejected.is_empty()).then(|| {
            format!(
                "blocked by hook: {veto_reason} ({} kept in {})",
                rejected.len(),
                inbox::REJECTED_FILENAME
            )
        });
        if !rejected.is_empty()
            && let Err(e) = inbox::append_rejected(&self.file_path, &rejected)
        {
            return report(
                0,
                Some(format!("inbox: saving vetoed captures failed: {e}")),
            );
        }

        // Step 6: append and persist atomically as one undo step. A failed
        // write rolls the append back; staging stays for the next retry.
        let merged = accepted.len();
        if merged > 0
            && let Err(e) = self.commit(HookEvent::Create, |store| {
                store.tasks.extend(accepted);
                Ok(())
            })
        {
            return report(0, Some(format!("inbox {e}")));
        }

        // Step 7: only after the write succeeds, drop the merged captures
        // from staging.
        if let Err(e) = finish_staging(&staging, rest) {
            return report(merged, Some(format!("inbox cleanup failed: {e}")));
        }
        report(merged, vetoed)
    }

    /// Ask the `before_mutation` hook whether one inbox capture may be
    /// created. Unlike [`Store::pre_commit`] it tells a veto apart from a
    /// hook that could not run.
    fn guard_capture(&self, line: &str) -> Result<(), BeforeHookError> {
        let Some(script) = &self.hooks.before_mutation else {
            return Ok(());
        };
        let Some(context) = super::hook_context(&self.file_path, self.archive.path()) else {
            return Err(BeforeHookError::Failed(format!(
                "could not start {}",
                script.display()
            )));
        };
        hooks::run_before(HookEvent::Create, script, &context, format!("{line}\n"))
    }
}

/// Done with the merged part of the staging file: delete it, or keep only
/// `rest` (the captures past this pass's cap) staged.
fn finish_staging(staging: &Path, rest: &str) -> std::io::Result<()> {
    if rest.trim().is_empty() {
        std::fs::remove_file(staging)
    } else {
        todo::write_atomic(staging, rest)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::Store;
    use crate::core::UndoOutcome;
    use crate::core::test_support::{block_persist, build_store, test_path};
    use crate::hooks::{HookConfig, HookEvent};

    #[test]
    fn external_edit_reloads_and_aborts_mutation() {
        let path = test_path();
        std::fs::write(&path, "(A) 2026-05-01 a\n").unwrap();
        let mut store = Store::open_sync(
            path.clone(),
            "(A) 2026-05-01 a\n".to_string(),
            "2026-05-06".into(),
        );
        std::fs::write(&path, "(B) 2026-05-02 b\n(B) 2026-05-02 c\n").unwrap();
        // A delete that would otherwise remove the only task is aborted.
        assert!(matches!(
            store.delete(0),
            crate::core::DeleteOutcome::Aborted(Reconcile::Reloaded)
        ));
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.tasks()[0].priority, Some('B'));
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("(B) 2026-05-02 b"));
        assert!(on_disk.contains("(B) 2026-05-02 c"));
    }

    #[test]
    fn reconcile_reports_reloaded_then_unchanged() {
        let path = test_path();
        std::fs::write(&path, "a\nb\n").unwrap();
        let mut store = Store::open_sync(path.clone(), "a\nb\n".to_string(), "2026-05-06".into());
        std::fs::write(&path, "x\ny\nz\n").unwrap();
        assert_eq!(store.reconcile(), Reconcile::Reloaded);
        assert_eq!(store.tasks().len(), 3);
        assert_eq!(store.tasks()[0].raw, "x");
        assert_eq!(store.reconcile(), Reconcile::Unchanged);
    }

    #[test]
    fn redo_after_external_edit_reloads_and_clears_redo() {
        let path = test_path();
        std::fs::write(&path, "a\nb\n").unwrap();
        let mut store = Store::open_sync(path.clone(), "a\nb\n".to_string(), "2026-05-06".into());
        store.delete(0);
        store.undo();
        assert_eq!(store.history.redo_len(), 1);
        std::fs::write(&path, "x\ny\nz\n").unwrap();
        assert!(matches!(store.redo(), UndoOutcome::Aborted(_)));
        assert_eq!(store.tasks().len(), 3);
        assert_eq!(store.history.redo_len(), 0);
        assert!(matches!(store.redo(), UndoOutcome::Nothing));
    }

    #[test]
    fn external_edit_clears_undo_history() {
        let path = test_path();
        std::fs::write(&path, "a\nb\n").unwrap();
        let mut store = Store::open_sync(path.clone(), "a\nb\n".to_string(), "2026-05-06".into());
        store.delete(0);
        assert!(!store.history.is_empty());
        std::fs::write(&path, "x\ny\nz\n").unwrap();
        store.delete(0);
        assert!(store.history.is_empty());
    }

    #[test]
    fn apply_external_state_preserves_tasks_on_io_error() {
        let mut store = build_store("(A) 2026-05-01 keep me\n");
        let err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        assert_eq!(store.apply_external_state(Err(err)), Reconcile::ReadError);
        assert_eq!(store.tasks().len(), 1);
        assert_eq!(store.tasks()[0].priority, Some('A'));
    }

    #[test]
    fn apply_external_state_treats_not_found_as_empty() {
        let mut store = build_store("(A) 2026-05-01 a\n");
        let err = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        assert_eq!(store.apply_external_state(Err(err)), Reconcile::Reloaded);
        assert!(store.tasks().is_empty());
    }

    // ----- inbox drain tests ---------------------------------------------

    fn build_store_with_dir(todo_raw: &str) -> (Store, std::path::PathBuf, std::path::PathBuf) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tuxedo-inbox-{}-{}", std::process::id(), n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, todo_raw).unwrap();
        let store = Store::open_sync(todo_path.clone(), todo_raw.to_string(), "2026-05-13".into());
        (store, dir, todo_path)
    }

    #[test]
    fn drain_merges_natural_language_lines() {
        let (mut store, dir, todo_path) = build_store_with_dir("(A) 2026-05-01 existing\n");
        std::fs::write(
            dir.join("inbox.txt"),
            "Buy milk tomorrow\nCall mom every friday\n",
        )
        .unwrap();
        let report = store.drain_inbox();
        assert_eq!(report.merged, 2);
        assert_eq!(report.skipped, 0);
        assert!(report.error.is_none());
        assert_eq!(store.tasks().len(), 3);
        assert!(store.tasks()[1].raw.contains("Buy milk"));
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-05-14"));
        assert!(store.tasks()[2].rec.is_some());
        let on_disk = std::fs::read_to_string(&todo_path).unwrap();
        assert!(on_disk.contains("Buy milk"));
        assert!(on_disk.contains("Call mom"));
        assert!(!dir.join("inbox.txt").exists());
        assert!(!dir.join("inbox.txt.tuxedo-staging").exists());
    }

    #[test]
    fn drain_emits_one_create_hook_for_a_batch() {
        let (mut store, dir, _) = build_store_with_dir("existing\n");
        store.set_hooks(HookConfig {
            after_mutation: Some("/definitely/not/a/tuxedo-hook".into()),
            ..Default::default()
        });
        std::fs::write(dir.join("inbox.txt"), "one\ntwo\n").unwrap();

        assert_eq!(store.drain_inbox().merged, 2);
        let report = store.run_pending_hook().expect("hook run").report;
        assert_eq!(report.event, HookEvent::Create);
        assert!(store.run_pending_hook().is_none(), "hook runs once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drain_with_no_inbox_is_noop() {
        let (mut store, _dir, _) = build_store_with_dir("a\n");
        let report = store.drain_inbox();
        assert!(report.is_noop());
        assert_eq!(store.tasks().len(), 1);
    }

    #[test]
    fn drain_with_no_inbox_does_not_create_lock_file() {
        let (mut store, dir, _) = build_store_with_dir("a\n");
        let report = store.drain_inbox();
        assert!(report.is_noop());
        assert!(
            !dir.join(inbox::LOCK_FILENAME).exists(),
            "drain with no inbox must not leave a lock file behind",
        );
    }

    #[test]
    fn drain_skips_invalid_and_reports_count() {
        let (mut store, dir, _) = build_store_with_dir("a\n");
        std::fs::write(dir.join("inbox.txt"), "good line\n\n# this is a comment\n").unwrap();
        let report = store.drain_inbox();
        assert_eq!(report.merged, 1);
        assert_eq!(report.skipped, 0);
        assert_eq!(store.tasks().len(), 2);
        assert!(store.tasks()[1].raw.contains("good line"));
    }

    #[cfg(unix)]
    #[test]
    fn drain_removes_lock_file_afterwards() {
        let (mut store, dir, _) = build_store_with_dir("a\n");
        std::fs::write(dir.join("inbox.txt"), "captured\n").unwrap();
        assert_eq!(store.drain_inbox().merged, 1);
        assert!(
            !dir.join(inbox::LOCK_FILENAME).exists(),
            "drain must not leave a lock file behind",
        );
    }

    #[test]
    fn drain_recovers_existing_staging_file() {
        let (mut store, dir, _) = build_store_with_dir("a\n");
        std::fs::write(dir.join("inbox.txt.tuxedo-staging"), "recovered task\n").unwrap();
        assert_eq!(store.drain_inbox().merged, 1);
        assert_eq!(store.tasks().len(), 2);
        assert!(store.tasks()[1].raw.contains("recovered task"));
        assert!(!dir.join("inbox.txt.tuxedo-staging").exists());
    }

    #[test]
    fn drain_is_undoable_as_single_batch() {
        let (mut store, dir, _) = build_store_with_dir("a\n");
        std::fs::write(dir.join("inbox.txt"), "one\ntwo\nthree\n").unwrap();
        assert_eq!(store.drain_inbox().merged, 3);
        assert_eq!(store.tasks().len(), 4);
        store.undo();
        assert_eq!(store.tasks().len(), 1);
        assert!(store.tasks()[0].raw.contains('a'));
    }

    #[test]
    fn drain_with_only_blank_and_comment_lines_does_not_record_undo() {
        let (mut store, dir, todo_path) = build_store_with_dir("(A) 2026-05-01 a\n");
        store.toggle_complete(0);
        let toggled = store.tasks()[0].done;
        let after_toggle_disk = std::fs::read_to_string(&todo_path).unwrap();
        std::fs::write(dir.join("inbox.txt"), "\n  \n# just a comment\n\n").unwrap();
        let report = store.drain_inbox();
        assert_eq!(report.merged, 0);
        assert_eq!(
            std::fs::read_to_string(&todo_path).unwrap(),
            after_toggle_disk,
        );
        assert!(!dir.join("inbox.txt.tuxedo-staging").exists());
        store.undo();
        assert_ne!(store.tasks()[0].done, toggled);
    }

    #[test]
    fn drain_write_failure_keeps_tasks_history_and_staging() {
        let (mut store, dir, todo_path) = build_store_with_dir("a\n");
        assert!(matches!(
            store.delete(0),
            crate::core::DeleteOutcome::Deleted { abs: 0 }
        ));
        std::fs::write(dir.join("inbox.txt"), "one\ntwo\n").unwrap();

        let block = block_persist(&store);
        let report = store.drain_inbox();
        drop(block);
        assert_eq!(report.merged, 0);
        assert!(
            report
                .error
                .is_some_and(|e| e.starts_with("inbox write failed"))
        );
        assert!(store.tasks().is_empty());
        assert_eq!(store.history.len(), 1);
        assert_eq!(std::fs::read_to_string(&todo_path).unwrap(), "");
        assert!(dir.join("inbox.txt.tuxedo-staging").exists());

        // The retry merges the staged lines as one more undo step.
        assert_eq!(store.drain_inbox().merged, 2);
        assert_eq!(store.history.len(), 2);
        assert!(!dir.join("inbox.txt.tuxedo-staging").exists());
    }

    #[test]
    fn drain_keeps_a_todo_change_made_after_the_store_last_looked() {
        let (mut store, dir, todo_path) = build_store_with_dir("a\n");
        // Another tuxedo (or an editor) writes after our last reconcile.
        std::fs::write(&todo_path, "a\nb\n").unwrap();
        std::fs::write(dir.join("inbox.txt"), "captured\n").unwrap();
        let report = store.drain_inbox();
        assert_eq!(report.merged, 1);
        assert!(report.reloaded);
        assert!(report.error.is_none());
        let on_disk = std::fs::read_to_string(&todo_path).unwrap();
        assert!(on_disk.starts_with("a\nb\n"), "{on_disk}");
        assert!(on_disk.contains("captured"), "{on_disk}");
        assert_eq!(store.tasks().len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn drain_veto_rejects_only_the_vetoed_capture() {
        let (mut store, dir, todo_path) = build_store_with_dir("a\n");
        let guard =
            crate::hooks::write_test_script(&dir, "if grep -q bad; then echo nope >&2; exit 1; fi");
        store.set_hooks(HookConfig {
            before_mutation: Some(guard),
            ..Default::default()
        });
        std::fs::write(dir.join("inbox.txt"), "good one\nbad one\n").unwrap();
        let report = store.drain_inbox();
        assert_eq!(report.merged, 1);
        let error = report.error.expect("veto reported");
        assert!(error.contains("nope"), "{error}");
        let on_disk = std::fs::read_to_string(&todo_path).unwrap();
        assert!(on_disk.contains("good one"), "{on_disk}");
        assert!(!on_disk.contains("bad one"), "{on_disk}");
        let rejected = std::fs::read_to_string(dir.join(inbox::REJECTED_FILENAME)).unwrap();
        assert!(rejected.contains("bad one"), "{rejected}");
        assert!(!rejected.contains("good one"), "{rejected}");
        assert!(!dir.join(inbox::STAGING_FILENAME).exists());
    }

    #[test]
    fn drain_keeps_staging_when_the_guard_cannot_run() {
        let (mut store, dir, todo_path) = build_store_with_dir("a\n");
        store.set_hooks(HookConfig {
            before_mutation: Some(dir.join("missing-hook")),
            ..Default::default()
        });
        std::fs::write(dir.join("inbox.txt"), "one\ntwo\n").unwrap();
        let report = store.drain_inbox();
        assert_eq!(report.merged, 0);
        let error = report.error.expect("failure reported");
        assert!(error.contains("kept for retry"), "{error}");
        assert_eq!(std::fs::read_to_string(&todo_path).unwrap(), "a\n");
        assert_eq!(
            std::fs::read_to_string(dir.join(inbox::STAGING_FILENAME)).unwrap(),
            "one\ntwo\n"
        );
        assert!(!dir.join(inbox::REJECTED_FILENAME).exists());

        // Once the hook can run again, the staged captures merge.
        store.set_hooks(HookConfig::default());
        assert_eq!(store.drain_inbox().merged, 2);
        assert!(!dir.join(inbox::STAGING_FILENAME).exists());
    }

    #[test]
    fn drain_backs_off_after_the_guard_cannot_run() {
        let (mut store, dir, todo_path) = build_store_with_dir("a\n");
        store.set_hooks(HookConfig {
            before_mutation: Some(dir.join("missing-hook")),
            ..Default::default()
        });
        std::fs::write(dir.join("inbox.txt"), "one\n").unwrap();
        let report = store.drain_inbox();
        assert!(report.error.is_some_and(|e| e.contains("kept for retry")));
        // Within the backoff nothing is retried: no hook run, no report.
        assert!(store.drain_inbox().is_noop());
        assert!(store.drain_inbox().is_noop());

        // A new capture is worth another try right away.
        std::fs::write(dir.join("inbox.txt"), "two\n").unwrap();
        let report = store.drain_inbox();
        assert!(report.error.is_some_and(|e| e.contains("kept for retry")));
        assert!(store.drain_inbox().is_noop());
        assert_eq!(std::fs::read_to_string(&todo_path).unwrap(), "a\n");

        // So is a changed hook; nothing staged was lost meanwhile.
        store.set_hooks(HookConfig::default());
        assert_eq!(store.drain_inbox().merged, 1);
        assert_eq!(store.drain_inbox().merged, 1);
        let on_disk = std::fs::read_to_string(&todo_path).unwrap();
        assert!(
            on_disk.contains("one") && on_disk.contains("two"),
            "{on_disk}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn guarded_drain_merges_at_most_cap_captures_per_pass() {
        let (mut store, dir, todo_path) = build_store_with_dir("a\n");
        let guard = crate::hooks::write_test_script(&dir, r#"echo run >> "$TUXEDO_ROOT/runs""#);
        store.set_hooks(HookConfig {
            before_mutation: Some(guard),
            ..Default::default()
        });
        std::fs::write(dir.join("inbox.txt"), "one\n\n# note\ntwo\nthree\n").unwrap();
        let report = store
            .with_write_lock_unverified(|s| Ok(s.drain_staged(2)))
            .unwrap();
        assert_eq!(report.merged, 2);
        assert_eq!(
            std::fs::read_to_string(dir.join(inbox::STAGING_FILENAME)).unwrap(),
            "three\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("runs"))
                .unwrap()
                .lines()
                .count(),
            2
        );

        assert_eq!(store.drain_inbox().merged, 1);
        assert!(!dir.join(inbox::STAGING_FILENAME).exists());
        let on_disk = std::fs::read_to_string(&todo_path).unwrap();
        assert_eq!(on_disk.lines().count(), 4, "{on_disk}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
