//! `.` — vim's dot-repeat. The mutation wrappers record the last repeatable
//! change made from Normal/Visual mode; [`App::repeat_last`] replays it on
//! the cursor task, or, in Visual mode, runs the matching bulk operation on
//! the selection (with the same toggle rules as Visual `+`/`c`/`p`/`#`/`r`/
//! `>`/`<`/`m`).

use super::App;
use crate::core::BulkUpdateOutcome;
use crate::core::filter::Statuses;
use crate::link;
use crate::todo::{self, TagError, Task};

/// A change `.` can replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repeatable {
    Edit(TaskEdit),
    /// `p`: step to the next priority in the configured ring.
    CyclePriority,
    /// `x`: toggle the cursor task, or complete the Visual selection.
    ToggleComplete,
    /// `dd`
    Delete,
    /// `>` / `<` / `m`: a board-column move.
    Status(StatusMove),
}

/// A `status:` change: `>` / `<` step one board column from wherever each
/// task is, `m` sets one column (`None` clears the tag).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusMove {
    Next,
    Prev,
    Set(Option<String>),
}

impl StatusMove {
    /// The column `task` lands in, given the board's `columns` in display
    /// order, or the flash explaining why it stays put.
    pub(super) fn target(
        &self,
        statuses: &Statuses,
        columns: &[String],
        task: &Task,
    ) -> Result<Option<String>, &'static str> {
        let forward = match self {
            Self::Set(value) => return Ok(value.clone()),
            Self::Next => true,
            Self::Prev => false,
        };
        let current = statuses.of(task);
        let target = match current.and_then(|c| columns.iter().position(|x| x == c)) {
            None if forward => columns.first(),
            None => return Err("no status"),
            Some(i) if forward => columns.get(i + 1),
            Some(i) => i.checked_sub(1).and_then(|j| columns.get(j)),
        };
        target.map(|s| Some(s.clone())).ok_or("edge of statuses")
    }

    pub(super) fn label(&self) -> String {
        match self {
            Self::Next => "next status".into(),
            Self::Prev => "previous status".into(),
            Self::Set(Some(v)) => format!("status: {v}"),
            Self::Set(None) => "status cleared".into(),
        }
    }
}

/// A line edit applied in place, shared by the Visual bulk operations and
/// the single-task replay of `.`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEdit {
    /// `+` that added `+name`.
    AddProject(String),
    /// `+` that removed `+name`.
    RemoveProject(String),
    /// `c` that added `@name`.
    AddContext(String),
    /// `c` that removed `@name`.
    RemoveContext(String),
    /// `#`: append `github:<n>` unless already present.
    Github(String),
    /// Visual `r`: set (`None`: clear) `due:`. A plain date keeps the
    /// task's own `due:` time.
    SetDue(Option<String>),
}

impl TaskEdit {
    pub(super) fn label(&self) -> String {
        match self {
            Self::AddProject(name) => format!("+{name}"),
            Self::RemoveProject(name) => format!("removed +{name}"),
            Self::AddContext(name) => format!("@{name}"),
            Self::RemoveContext(name) => format!("removed @{name}"),
            Self::Github(n) => format!("{}:{n}", link::GITHUB_KEY),
            Self::SetDue(Some(d)) => format!("due:{d}"),
            Self::SetDue(None) => "cleared due".into(),
        }
    }

    /// Apply the edit to `task`. A no-op leaves the line as it was, which
    /// [`Store::update_many`](crate::core::Store::update_many) skips.
    pub(super) fn apply(&self, task: &mut Task) -> Result<(), TagError> {
        match self {
            Self::AddProject(name) => task.add_project(name).map(|_| ()),
            Self::RemoveProject(name) => task.remove_project(name).map(|_| ()),
            Self::AddContext(name) => task.add_context(name).map(|_| ()),
            Self::RemoveContext(name) => task.remove_context(name).map(|_| ()),
            Self::Github(n) => {
                let tag = format!("{}:{n}", link::GITHUB_KEY);
                if task.raw.split_whitespace().any(|t| t == tag) {
                    return Ok(());
                }
                *task = todo::parse_line(&format!("{} {tag}", task.raw.trim_end()))
                    .map_err(TagError::Parse)?;
                Ok(())
            }
            Self::SetDue(date) => {
                let value =
                    date.as_deref()
                        .map(|d| match (todo::split_due(d), task.due_time.as_deref()) {
                            ((_, None), Some(time)) => todo::join_due(d, Some(time)),
                            _ => d.to_string(),
                        });
                let raw = super::draft_overlay::with_kv(&task.raw, "due", value.as_deref());
                *task = todo::parse_line(&raw).map_err(TagError::Parse)?;
                Ok(())
            }
        }
    }
}

impl App {
    pub(super) fn record_change(&mut self, change: Repeatable) {
        self.last_change = Some(change);
    }

    /// `.`: replay the last recorded change on the cursor task, or on the
    /// selection in Visual mode through the same bulk operation the key
    /// itself runs there.
    pub fn repeat_last(&mut self) {
        let Some(change) = self.last_change.clone() else {
            self.flash("nothing to repeat");
            return;
        };
        if self.bulk_active() {
            match change {
                Repeatable::Edit(TaskEdit::AddProject(name) | TaskEdit::RemoveProject(name)) => {
                    self.toggle_project_on_selected(&name)
                }
                Repeatable::Edit(TaskEdit::AddContext(name) | TaskEdit::RemoveContext(name)) => {
                    self.toggle_context_on_selected(&name)
                }
                Repeatable::Edit(TaskEdit::Github(n)) => self.add_github_issue_to_selected(&n),
                Repeatable::Edit(TaskEdit::SetDue(date)) => {
                    self.set_due_on_selected(date.as_deref())
                }
                Repeatable::CyclePriority => self.cycle_priority_selected(),
                Repeatable::ToggleComplete => self.complete_selected(),
                Repeatable::Delete => self.delete_selected(),
                Repeatable::Status(mv) => {
                    self.move_status_selected(mv);
                }
            }
            return;
        }
        let Some(abs) = self.cur_abs() else {
            return;
        };
        match change {
            Repeatable::Edit(edit) => self.repeat_edit(abs, &edit),
            Repeatable::CyclePriority => self.cycle_priority(abs),
            Repeatable::ToggleComplete => self.toggle_complete(abs),
            Repeatable::Delete => self.delete(abs),
            Repeatable::Status(mv) => {
                self.move_status(abs, mv);
            }
        }
    }

    /// Replay `edit` on the task at `abs` as its own undo step. The change
    /// stays recorded, so `.` keeps applying it.
    fn repeat_edit(&mut self, abs: usize, edit: &TaskEdit) {
        let label = edit.label();
        match self.store.update_many(&[abs], |t| edit.apply(t)) {
            BulkUpdateOutcome::Done { .. } => {
                self.flash(label);
                self.after_mutation(abs);
            }
            BulkUpdateOutcome::Unchanged => self.flash(format!("{label}  (no changes)")),
            BulkUpdateOutcome::InvalidName => self.flash("invalid name"),
            BulkUpdateOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            BulkUpdateOutcome::Error(e) => self.flash_store_error("write failed", e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;
    use crate::app::types::Mode;

    fn raws(app: &App) -> Vec<&str> {
        app.tasks().iter().map(|t| t.raw.as_str()).collect()
    }

    fn select(app: &mut App, indices: &[usize]) {
        app.mode = Mode::Visual;
        for &i in indices {
            app.selection.toggle(i);
        }
    }

    #[test]
    fn nothing_recorded_flashes_and_leaves_tasks_alone() {
        let mut app = build_app("a\nb\n");
        app.repeat_last();
        assert_eq!(app.flash_active(), Some("nothing to repeat"));
        assert_eq!(raws(&app), ["a", "b"]);
    }

    #[test]
    fn repeats_project_on_another_task() {
        let mut app = build_app("a\nb\n");
        app.toggle_project_on_current("work");
        app.cursor = 1;
        app.repeat_last();
        assert_eq!(raws(&app), ["a +work", "b +work"]);
        assert_eq!(app.flash_active(), Some("+work"));
        let disk = std::fs::read_to_string(&app.file_path).expect("read todo file");
        assert_eq!(disk, "a +work\nb +work\n");
    }

    #[test]
    fn repeats_context_addition_and_removal_as_recorded() {
        let mut app = build_app("a\nb @phone\nc\n");
        app.toggle_context_on_current("phone");
        // An add never removes: `b` already has it, so nothing changes.
        app.cursor = 1;
        app.repeat_last();
        assert_eq!(raws(&app), ["a @phone", "b @phone", "c"]);
        assert_eq!(app.flash_active(), Some("@phone  (no changes)"));
        app.cursor = 2;
        app.repeat_last();
        assert_eq!(raws(&app), ["a @phone", "b @phone", "c @phone"]);

        app.toggle_context_on_current("phone");
        app.cursor = 0;
        app.repeat_last();
        assert_eq!(raws(&app), ["a", "b @phone", "c"]);
        assert_eq!(app.flash_active(), Some("removed @phone"));
    }

    #[test]
    fn repeats_project_removal_without_toggling_back() {
        let mut app = build_app("a +work\nb +work\nc\n");
        app.toggle_project_on_current("work");
        app.cursor = 1;
        app.repeat_last();
        app.cursor = 2;
        app.repeat_last();
        assert_eq!(raws(&app), ["a", "b", "c"]);
    }

    #[test]
    fn repeats_github_issue_once_per_task() {
        let mut app = build_app("a\nb\n");
        app.add_github_issue_to_current("#7");
        app.cursor = 1;
        app.repeat_last();
        app.repeat_last();
        assert_eq!(raws(&app), ["a github:7", "b github:7"]);
    }

    #[test]
    fn repeats_priority_step_from_each_tasks_own_priority() {
        let mut app = build_app("a\n(A) b\n");
        app.cycle_priority(0);
        app.cursor = 1;
        app.repeat_last();
        assert_eq!(raws(&app), ["(A) a", "(B) b"]);
    }

    #[test]
    fn repeats_delete_on_cursor_task() {
        let mut app = build_app("a\nb\nc\n");
        app.delete(0);
        app.repeat_last();
        assert_eq!(raws(&app), ["c"]);
    }

    #[test]
    fn visual_repeat_uses_the_bulk_toggle_rule_and_keeps_visual() {
        let mut app = build_app("a\nb +work\nc\n");
        app.toggle_project_on_current("work");
        // Not every selected task has it: add it to the one missing it.
        select(&mut app, &[1, 2]);
        app.repeat_last();
        assert_eq!(raws(&app), ["a +work", "b +work", "c +work"]);
        assert_eq!(app.flash_active(), Some("+work  (1 tasks)"));
        assert_eq!(app.mode, Mode::Visual);
        assert_eq!(app.selection.len(), 2);
        // Now all of them have it: the same `.` removes it, like Visual `+`.
        app.repeat_last();
        assert_eq!(raws(&app), ["a +work", "b", "c"]);
    }

    #[test]
    fn visual_priority_repeat_moves_the_selection_in_lockstep() {
        let mut app = build_app("a\n(A) b\nc\n");
        app.cycle_priority(0);
        select(&mut app, &[1, 2]);
        app.cursor = 1;
        app.repeat_last();
        assert_eq!(raws(&app), ["(A) a", "(B) b", "(B) c"]);
    }

    #[test]
    fn bulk_reschedule_is_repeated_on_the_cursor_task_keeping_its_time() {
        let mut app = build_app("a\nb due:2026-05-01T09:30\nc\n");
        select(&mut app, &[0]);
        app.set_due_on_selected(Some("2026-06-01"));
        app.selection.clear();
        app.mode = Mode::Normal;
        // Point the cursor at `b` wherever the sort placed it.
        app.cursor = app
            .visible_indices()
            .iter()
            .position(|&i| i == 1)
            .expect("b is visible");
        app.repeat_last();
        assert_eq!(
            raws(&app),
            ["a due:2026-06-01", "b due:2026-06-01T09:30", "c"]
        );
        assert_eq!(app.flash_active(), Some("due:2026-06-01"));
    }

    #[test]
    fn repeat_complete_over_selection_completes_each() {
        let mut app = build_app("a\nb\nc\n");
        app.toggle_complete(0);
        select(&mut app, &[1, 2]);
        app.repeat_last();
        assert!(app.tasks().iter().all(|t| t.done));
    }

    #[test]
    fn single_task_repeat_honours_redo_and_track_updated() {
        let mut app = build_app("a\nb\n");
        app.store.set_track_updated(true);
        app.toggle_project_on_current("work");
        app.cursor = 1;
        app.repeat_last();
        let stamp = format!("updated:{}", app.today());
        assert_eq!(app.tasks()[1].raw, format!("b +work {stamp}"));
        app.undo();
        assert_eq!(app.tasks()[1].raw, "b");
        app.redo();
        assert_eq!(app.tasks()[1].raw, format!("b +work {stamp}"));
    }

    #[test]
    fn undo_reverts_a_selection_repeat_in_one_step() {
        let mut app = build_app("a\nb\nc\n");
        app.toggle_project_on_current("work");
        select(&mut app, &[1, 2]);
        app.repeat_last();
        app.undo();
        assert_eq!(raws(&app), ["a +work", "b", "c"]);
        let disk = std::fs::read_to_string(&app.file_path).expect("read todo file");
        assert_eq!(disk, "a +work\nb\nc\n");
        app.undo();
        assert_eq!(raws(&app), ["a", "b", "c"]);
    }
}
