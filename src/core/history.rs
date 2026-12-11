use std::collections::VecDeque;

use super::Store;
use super::outcome::{Reconcile, StoreError, UndoOutcome};
use crate::app::UNDO_LIMIT;
use crate::hooks::HookEvent;
use crate::todo::{self, Task};

/// One undo step: the `todo.txt` tasks before a mutation, plus `done.txt`
/// for the mutations that also rewrite it (archive, unarchive).
#[derive(Debug, Clone)]
pub struct Step {
    tasks: Vec<Task>,
    done: Option<DoneUndo>,
}

/// `done.txt` around a mutation: `before` is restored on undo, `after` is
/// what the mutation wrote, so undo can tell whether `done.txt` was edited
/// on disk since.
#[derive(Debug, Clone)]
pub(crate) struct DoneUndo {
    pub(crate) before: String,
    pub(crate) after: String,
}

#[derive(Debug, Default, Clone)]
pub struct History {
    stack: VecDeque<Step>,
    /// Steps taken back by undo, newest last. Any new mutation clears it.
    redo: VecDeque<Step>,
}

/// Which stack a step is taken from: undo replays `History::stack` and
/// records the inverse on `redo`; redo does the opposite.
#[derive(Debug, Clone, Copy)]
enum Direction {
    Undo,
    Redo,
}

fn push_bounded(stack: &mut VecDeque<Step>, step: Step) {
    if stack.len() >= UNDO_LIMIT {
        stack.pop_front();
    }
    stack.push_back(step);
}

impl History {
    /// Record a new mutation; it invalidates anything that could be redone.
    fn push_step(&mut self, step: Step) {
        self.redo.clear();
        push_bounded(&mut self.stack, step);
    }

    pub fn clear(&mut self) {
        self.stack.clear();
        self.redo.clear();
    }

    fn source(&mut self, dir: Direction) -> &mut VecDeque<Step> {
        match dir {
            Direction::Undo => &mut self.stack,
            Direction::Redo => &mut self.redo,
        }
    }

    fn target(&mut self, dir: Direction) -> &mut VecDeque<Step> {
        match dir {
            Direction::Undo => &mut self.redo,
            Direction::Redo => &mut self.stack,
        }
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }

    /// A hook rewrote `done.txt` from `from` (what we last wrote) to `to`.
    /// The newest `done.txt` step on each stack — the one undo or redo checks
    /// against the disk next — that expects `from` now expects `to`, so the
    /// rewrite is taken back along with the step rather than reported as an
    /// external edit.
    pub(crate) fn retarget_done(&mut self, from: &str, to: &str) {
        for stack in [&mut self.stack, &mut self.redo] {
            if let Some(d) = stack.iter_mut().rev().find_map(|s| s.done.as_mut())
                && d.after == from
            {
                d.after = to.to_string();
            }
        }
    }
}

impl Store {
    /// Apply `mutate` to the live list and write `todo.txt` as one undo
    /// step. Callers run [`Store::pre_commit`] first, so a veto changes
    /// nothing. When `mutate` or the write fails, `self.tasks` is restored
    /// to its state before the call and no undo step is recorded (the redo
    /// stack is kept); on success the pre-mutation tasks become the undo
    /// step, redo is cleared and `event` is queued for the after hook.
    pub(crate) fn commit<T>(
        &mut self,
        event: HookEvent,
        mutate: impl FnOnce(&mut Self) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        self.commit_step(event, None, mutate)
    }

    /// [`Store::commit`] for a mutation that also rewrites `done.txt` from
    /// `done.before` to `done.after` (archive, unarchive), with the same
    /// all-or-nothing guarantee for memory and history. On disk, the file
    /// that gains tasks is written first and rolled back if the other write
    /// fails; should that rollback fail too, a moved task is left in both
    /// files, never in neither.
    pub(crate) fn commit_with_done<T>(
        &mut self,
        event: HookEvent,
        done: DoneUndo,
        mutate: impl FnOnce(&mut Self) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        self.commit_step(event, Some(done), mutate)
    }

    fn commit_step<T>(
        &mut self,
        event: HookEvent,
        done: Option<DoneUndo>,
        mutate: impl FnOnce(&mut Self) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        self.with_write_lock(|store| {
            let previous = store.tasks.clone();
            let written = mutate(store).and_then(|value| {
                match &done {
                    None => store.persist()?,
                    Some(d) => store.write_pair(&d.after, &d.before, &previous)?,
                }
                Ok(value)
            });
            match written {
                Ok(value) => {
                    store.history.push_step(Step {
                        tasks: previous,
                        done,
                    });
                    store.post_commit(event);
                    Ok(value)
                }
                Err(e) => {
                    store.tasks = previous;
                    Err(e)
                }
            }
        })
    }

    pub fn undo(&mut self) -> UndoOutcome {
        self.replay(Direction::Undo)
    }

    /// Re-apply the step most recently taken back by [`Store::undo`].
    /// Same reconcile and `done.txt` policy as undo.
    pub fn redo(&mut self) -> UndoOutcome {
        self.replay(Direction::Redo)
    }

    /// Pop a step from `dir`'s stack, restore it, and record its inverse
    /// (the tasks it replaced, `done.txt` before/after swapped) on the
    /// opposite stack.
    fn replay(&mut self, dir: Direction) -> UndoOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return UndoOutcome::Aborted(other),
        }
        let Some(Step { tasks, done }) = self.history.source(dir).pop_back() else {
            return UndoOutcome::Nothing;
        };
        if let Some(d) = &done {
            match self.read_archive_body() {
                Ok(body) if body == d.after => {}
                Ok(body) => {
                    // Edited on disk since: restoring `before` would clobber
                    // that edit. Same policy as an external todo.txt edit.
                    self.reload_done(body);
                    self.history.clear();
                    return UndoOutcome::DoneChanged;
                }
                Err(e) => {
                    self.history.source(dir).push_back(Step { tasks, done });
                    return UndoOutcome::Error(StoreError::ArchiveIo(e));
                }
            }
        }
        let event = match dir {
            Direction::Undo => HookEvent::Undo,
            Direction::Redo => HookEvent::Redo,
        };
        // The lines the replay removes or rewrites, as they are now.
        let changed = self
            .tasks
            .iter()
            .filter(|t| !tasks.iter().any(|s| s.raw == t.raw))
            .map(|t| t.raw.as_str());
        if let Err(e) = self.pre_commit(event, changed) {
            // Vetoed: the step goes back where it came from, so neither the
            // undo nor the redo stack changes.
            self.history.source(dir).push_back(Step { tasks, done });
            return UndoOutcome::Error(e);
        }
        let outermost = match self.begin_write(true) {
            Ok(outermost) => outermost,
            // todo.txt changed while the hook ran or we waited for the
            // lock: it was reloaded and history cleared, step included.
            Err(StoreError::Stale(Reconcile::Reloaded)) => {
                return UndoOutcome::Aborted(Reconcile::Reloaded);
            }
            Err(e) => {
                self.history.source(dir).push_back(Step { tasks, done });
                return match e {
                    StoreError::Stale(r) => UndoOutcome::Aborted(r),
                    e => UndoOutcome::Error(e),
                };
            }
        };
        let current = std::mem::replace(&mut self.tasks, tasks);
        let written = self.write_undo(done.as_ref(), &current);
        if written.is_ok() {
            self.post_commit(event);
        }
        self.end_write(outermost);
        if let Err(e) = written {
            let tasks = std::mem::replace(&mut self.tasks, current);
            if matches!(e, StoreError::DoneChanged) {
                // done.txt was edited on disk after the check above.
                self.history.clear();
                return UndoOutcome::DoneChanged;
            }
            self.history.source(dir).push_back(Step { tasks, done });
            return UndoOutcome::Error(e);
        }
        let inverse = Step {
            tasks: current,
            done: done.map(|d| DoneUndo {
                before: d.after,
                after: d.before,
            }),
        };
        push_bounded(self.history.target(dir), inverse);
        UndoOutcome::Undone
    }

    /// Persist the restored `self.tasks`, and `done.txt` when the step
    /// touched it, rolling back to `current` / `done.after` on failure.
    fn write_undo(&mut self, done: Option<&DoneUndo>, current: &[Task]) -> Result<(), StoreError> {
        match done {
            None => self.persist(),
            Some(d) => self.write_pair(&d.before, &d.after, current),
        }
    }

    /// Write `self.tasks` to `todo.txt` and `done` to `done.txt`, provided
    /// `done.txt` still holds `done_rollback` (what the mutation was computed
    /// from); otherwise the archive is reloaded from disk and nothing is
    /// written ([`StoreError::DoneChanged`]). The file that gains tasks is
    /// written first, so a failure part-way leaves a task in both files,
    /// never in neither. When the second write fails, the first is rolled
    /// back (best effort) to `done_rollback` / `todo_rollback`.
    fn write_pair(
        &mut self,
        done: &str,
        done_rollback: &str,
        todo_rollback: &[Task],
    ) -> Result<(), StoreError> {
        let on_disk = self.read_archive_body().map_err(StoreError::ArchiveIo)?;
        if on_disk != done_rollback {
            self.reload_done(on_disk);
            return Err(StoreError::DoneChanged);
        }
        if done.lines().count() > done_rollback.lines().count() {
            self.write_done(done)?;
            if let Err(e) = self.persist() {
                let _ = self.write_done(done_rollback);
                return Err(e);
            }
        } else {
            // `persist` moves the baseline to the new body; keep the old one
            // in case the rollback can't put the file back.
            let previous_disk = std::mem::take(&mut self.last_disk);
            if let Err(e) = self.persist() {
                self.last_disk = previous_disk;
                return Err(e);
            }
            if let Err(e) = self.write_done(done) {
                self.roll_back_todo(todo_rollback, previous_disk);
                return Err(e);
            }
        }
        Ok(())
    }

    /// Best effort: put `todo.txt` back to `tasks` after the paired
    /// `done.txt` write failed. Should that write fail too, the file keeps
    /// the new body while the caller restores `tasks` in memory; going back
    /// to `previous_disk` as the baseline makes the next `reconcile` reload
    /// the file instead of taking it for ours and overwriting it.
    fn roll_back_todo(&mut self, tasks: &[Task], previous_disk: String) {
        let body = todo::serialize_eol(tasks, self.eol);
        self.last_disk = match todo::write_atomic(&self.file_path, &body) {
            Ok(()) => body,
            Err(_) => previous_disk,
        };
    }

    /// Write `body` to `done.txt` and make it the in-memory archive.
    fn write_done(&mut self, body: &str) -> Result<(), StoreError> {
        todo::write_atomic(&self.archive.path, body).map_err(StoreError::ArchiveIo)?;
        self.archive.tasks = todo::parse_file(body);
        super::archive::adopt_eol(&mut self.archive.eol, body);
        self.archive.last_disk = body.to_string();
        self.archive.loader = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_support::{block_persist, build_store};

    #[test]
    fn history_evicts_fifo_at_undo_limit() {
        let mut store = build_store("a\n");
        for _ in 0..(UNDO_LIMIT + 5) {
            store.history.push_step(Step {
                tasks: Vec::new(),
                done: None,
            });
        }
        assert_eq!(store.history.len(), UNDO_LIMIT);
    }

    fn raws(store: &Store) -> Vec<&str> {
        store.tasks().iter().map(|t| t.raw.as_str()).collect()
    }

    #[test]
    fn failed_todo_rollback_leaves_the_new_body_for_reconcile_to_reload() {
        let mut store = build_store("a\n");
        let previous = store.tasks.clone();
        // As in `write_pair`: todo.txt gains a task, then done.txt fails.
        let previous_disk = std::mem::take(&mut store.last_disk);
        store.tasks.push(todo::parse_line("b").expect("parse"));
        store.persist().expect("persist");
        {
            let _blocked = block_persist(&store);
            store.roll_back_todo(&previous, previous_disk);
        }
        store.tasks = previous;
        // The rollback failed, so todo.txt still has "b": reconcile must
        // load it rather than let the next write drop it.
        assert_eq!(store.reconcile(), Reconcile::Reloaded);
        assert_eq!(raws(&store), ["a", "b"]);
    }

    #[test]
    fn redo_reapplies_undone_steps_in_order() {
        let mut store = build_store("a\n");
        store.add_line("b");
        store.add_line("c");
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a"]);
        assert!(matches!(store.redo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a", "2026-05-06 b"]);
        assert!(matches!(store.redo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a", "2026-05-06 b", "2026-05-06 c"]);
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            "a\n2026-05-06 b\n2026-05-06 c\n"
        );
        assert!(matches!(store.redo(), UndoOutcome::Nothing));
        assert!(matches!(store.undo(), UndoOutcome::Undone));
        assert_eq!(raws(&store), ["a", "2026-05-06 b"]);
    }

    #[test]
    fn new_mutation_clears_redo() {
        let mut store = build_store("a\n");
        store.add_line("b");
        store.undo();
        assert_eq!(store.history.redo_len(), 1);
        store.add_line("c");
        assert!(matches!(store.redo(), UndoOutcome::Nothing));
        assert_eq!(raws(&store), ["a", "2026-05-06 c"]);
    }

    #[test]
    fn failed_undo_restores_tasks_and_history() {
        let mut store = build_store("first\nsecond\n");
        assert!(matches!(
            store.move_tasks(&[(0, 1)]),
            crate::core::MoveOutcome::Moved
        ));
        let block = block_persist(&store);

        assert!(matches!(store.undo(), UndoOutcome::Error(_)));
        assert_eq!(
            store
                .tasks()
                .iter()
                .map(|task| task.raw.as_str())
                .collect::<Vec<_>>(),
            ["second", "first"]
        );
        assert_eq!(store.history.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            "second\nfirst\n"
        );
        drop(block);
    }
}
