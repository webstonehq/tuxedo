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

impl DoneUndo {
    /// True when undoing puts tasks back into `done.txt` (undoing an
    /// unarchive) rather than taking them out (undoing an archive).
    fn done_grows(&self) -> bool {
        self.before.lines().count() > self.after.lines().count()
    }
}

#[derive(Debug, Default, Clone)]
pub struct History {
    stack: VecDeque<Step>,
}

impl History {
    pub fn push(&mut self, tasks: Vec<Task>) {
        self.push_step(Step { tasks, done: None });
    }

    fn push_step(&mut self, step: Step) {
        if self.stack.len() >= UNDO_LIMIT {
            self.stack.pop_front();
        }
        self.stack.push_back(step);
    }

    pub fn pop(&mut self) -> Option<Step> {
        self.stack.pop_back()
    }

    pub fn clear(&mut self) {
        self.stack.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }
}

impl Store {
    pub(crate) fn push_history(&mut self) {
        self.history.push(self.tasks.clone());
    }

    /// Snapshot `self.tasks` together with `done.txt` before and after a
    /// mutation that rewrote both files.
    pub(crate) fn push_history_with_done(&mut self, done: DoneUndo) {
        self.history.push_step(Step {
            tasks: self.tasks.clone(),
            done: Some(done),
        });
    }

    pub fn undo(&mut self) -> UndoOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return UndoOutcome::Aborted(other),
        }
        let Some(Step { tasks, done }) = self.history.pop() else {
            return UndoOutcome::Nothing;
        };
        if let Some(d) = &done {
            match self.read_archive_body() {
                Ok(body) if body == d.after => {}
                Ok(body) => {
                    // Edited on disk since: restoring `before` would clobber
                    // that edit. Same policy as an external todo.txt edit.
                    self.archive.tasks = todo::parse_file(&body);
                    self.archive.last_disk = body;
                    self.archive.loader = None;
                    self.history.clear();
                    return UndoOutcome::DoneChanged;
                }
                Err(e) => {
                    self.history.push_step(Step { tasks, done });
                    return UndoOutcome::Error(StoreError::ArchiveIo(e));
                }
            }
        }
        // The lines undo removes or rewrites, as they are now.
        let changed = self
            .tasks
            .iter()
            .filter(|t| !tasks.iter().any(|s| s.raw == t.raw))
            .map(|t| t.raw.as_str());
        if let Err(e) = self.pre_commit(HookEvent::Undo, changed) {
            self.history.push_step(Step { tasks, done });
            return UndoOutcome::Error(e);
        }
        let current = std::mem::replace(&mut self.tasks, tasks);
        if let Err(e) = self.write_undo(done.as_ref(), &current) {
            let tasks = std::mem::replace(&mut self.tasks, current);
            self.history.push_step(Step { tasks, done });
            return UndoOutcome::Error(e);
        }
        self.post_commit(HookEvent::Undo);
        UndoOutcome::Undone
    }

    /// Persist the restored `self.tasks`, and `done.txt` when the step
    /// touched it. The file that gains tasks is written first, so a failure
    /// part-way leaves a task in both files, never in neither; on failure
    /// whatever was written is rolled back to `current` / `done.after`.
    fn write_undo(&mut self, done: Option<&DoneUndo>, current: &[Task]) -> Result<(), StoreError> {
        let Some(d) = done else {
            return self.persist();
        };
        if d.done_grows() {
            self.write_done(&d.before)?;
            if let Err(e) = self.persist() {
                let _ = self.write_done(&d.after);
                return Err(e);
            }
        } else {
            self.persist()?;
            if let Err(e) = self.write_done(&d.before) {
                let body = todo::serialize(current);
                if todo::write_atomic(&self.file_path, &body).is_ok() {
                    self.last_disk = body;
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// Write `body` to `done.txt` and make it the in-memory archive.
    fn write_done(&mut self, body: &str) -> Result<(), StoreError> {
        todo::write_atomic(&self.archive.path, body).map_err(StoreError::ArchiveIo)?;
        self.archive.tasks = todo::parse_file(body);
        self.archive.last_disk = body.to_string();
        self.archive.loader = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_support::build_store;

    #[test]
    fn history_evicts_fifo_at_undo_limit() {
        let mut store = build_store("a\n");
        for _ in 0..(UNDO_LIMIT + 5) {
            store.push_history();
        }
        assert_eq!(store.history.len(), UNDO_LIMIT);
    }

    #[test]
    fn failed_undo_restores_tasks_and_history() {
        let mut store = build_store("first\nsecond\n");
        assert!(matches!(
            store.move_tasks(&[(0, 1)]),
            crate::core::MoveOutcome::Moved
        ));
        let tmp_path = store.file_path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp_path);
        let _ = std::fs::remove_dir_all(&tmp_path);
        std::fs::create_dir(&tmp_path).expect("create blocking temp directory");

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

        std::fs::remove_dir(&tmp_path).expect("remove blocking temp directory");
    }
}
