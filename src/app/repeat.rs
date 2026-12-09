//! `.` — vim's dot-repeat. The mutation wrappers record the last repeatable
//! change made from Normal/Visual mode; [`App::repeat_last`] replays it on
//! the cursor task, or on every task of an active Visual selection, as one
//! undo step.

use super::App;
use super::types::Mode;
use crate::core::BulkEditOutcome;
use crate::link;
use crate::todo::{self, TagError, Task};

/// A change `.` can replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repeatable {
    Edit(TaskEdit),
    /// `x`: toggle the cursor task, or complete the Visual selection.
    ToggleComplete,
    /// `dd`
    Delete,
}

/// A line edit replayed in place on each target task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEdit {
    /// `+`: add `+name`.
    AddProject(String),
    /// `c` that added `@name`.
    AddContext(String),
    /// `c` that removed `@name`.
    RemoveContext(String),
    /// `#`: append `github:<n>`.
    Github(String),
    /// `p`: step to the next priority in the configured ring.
    CyclePriority,
}

impl TaskEdit {
    fn label(&self) -> String {
        match self {
            Self::AddProject(name) => format!("+{name}"),
            Self::AddContext(name) => format!("@{name}"),
            Self::RemoveContext(name) => format!("removed @{name}"),
            Self::Github(n) => format!("{}:{n}", link::GITHUB_KEY),
            Self::CyclePriority => "cycled priority".into(),
        }
    }

    /// Apply the edit to `task`; `Ok(true)` when the line changed.
    fn apply(&self, task: &mut Task, priority_presets: &[char]) -> Result<bool, TagError> {
        match self {
            Self::AddProject(name) => task.add_project(name),
            Self::AddContext(name) => task.add_context(name),
            Self::RemoveContext(name) => task.remove_context(name),
            Self::Github(n) => {
                let tag = format!("{}:{n}", link::GITHUB_KEY);
                if task.raw.split_whitespace().any(|t| t == tag) {
                    return Ok(false);
                }
                *task = todo::parse_line(&format!("{} {tag}", task.raw.trim_end()))
                    .map_err(TagError::Parse)?;
                Ok(true)
            }
            Self::CyclePriority => {
                let next = todo::next_in_cycle(task.priority, priority_presets);
                if next == task.priority {
                    return Ok(false);
                }
                task.set_priority(next).map_err(TagError::Parse)?;
                Ok(true)
            }
        }
    }
}

impl App {
    pub(super) fn record_change(&mut self, change: Repeatable) {
        self.last_change = Some(change);
    }

    /// `.`: replay the last recorded change on the cursor task, or on every
    /// selected task in Visual mode.
    pub fn repeat_last(&mut self) {
        let Some(change) = self.last_change.clone() else {
            self.flash("nothing to repeat");
            return;
        };
        let bulk = self.mode == Mode::Visual && !self.selection.is_empty();
        match change {
            Repeatable::ToggleComplete if bulk => self.complete_selected(),
            Repeatable::Delete if bulk => self.delete_selected(),
            Repeatable::Edit(edit) if bulk => {
                let indices: Vec<usize> = self.selection.iter().collect();
                self.repeat_edit(&edit, &indices, true);
            }
            _ => {
                let Some(abs) = self.cur_abs() else {
                    return;
                };
                match change {
                    Repeatable::ToggleComplete => self.toggle_complete(abs),
                    Repeatable::Delete => self.delete(abs),
                    Repeatable::Edit(edit) => self.repeat_edit(&edit, &[abs], false),
                }
            }
        }
    }

    fn repeat_edit(&mut self, edit: &TaskEdit, indices: &[usize], bulk: bool) {
        let presets = &self.prefs.priority_presets;
        let outcome = self
            .store
            .edit_many(indices, |task| edit.apply(task, presets));
        if bulk
            && matches!(
                outcome,
                BulkEditOutcome::Done { .. } | BulkEditOutcome::Unchanged
            )
        {
            self.selection.clear();
            self.mode = Mode::Normal;
        }
        match outcome {
            BulkEditOutcome::Done { changed } if bulk => {
                self.flash(format!("{} on {changed}", edit.label()));
                self.recompute_visible();
                self.clamp_cursor();
            }
            BulkEditOutcome::Done { .. } => {
                self.flash(edit.label());
                self.after_mutation(indices[0]);
            }
            BulkEditOutcome::Unchanged => self.flash("nothing changed"),
            BulkEditOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            BulkEditOutcome::Error(e) => self.flash(format!("repeat failed: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;

    fn raws(app: &App) -> Vec<&str> {
        app.tasks().iter().map(|t| t.raw.as_str()).collect()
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
        app.add_project_to_current("work");
        app.cursor = 1;
        app.repeat_last();
        assert_eq!(raws(&app), ["a +work", "b +work"]);
        assert_eq!(app.flash_active(), Some("+work"));
        let disk = std::fs::read_to_string(&app.file_path).expect("read todo file");
        assert_eq!(disk, "a +work\nb +work\n");
    }

    #[test]
    fn project_already_present_still_records_the_change() {
        let mut app = build_app("a +work\nb\n");
        app.add_project_to_current("work");
        app.cursor = 1;
        app.repeat_last();
        assert_eq!(raws(&app), ["a +work", "b +work"]);
    }

    #[test]
    fn repeats_context_addition_and_removal_as_recorded() {
        let mut app = build_app("a\nb @phone\nc\n");
        app.toggle_context_on_current("phone");
        // An add never removes: `b` already has it, so nothing changes.
        app.cursor = 1;
        app.repeat_last();
        assert_eq!(raws(&app), ["a @phone", "b @phone", "c"]);
        assert_eq!(app.flash_active(), Some("nothing changed"));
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
    fn repeats_across_visual_selection_and_exits_visual() {
        let mut app = build_app("a\nb\nc\n");
        app.add_project_to_current("work");
        app.mode = Mode::Visual;
        app.selection.toggle(1);
        app.selection.toggle(2);
        app.repeat_last();
        assert_eq!(raws(&app), ["a +work", "b +work", "c +work"]);
        assert_eq!(app.flash_active(), Some("+work on 2"));
        assert!(app.selection.is_empty());
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn repeat_complete_over_selection_completes_each() {
        let mut app = build_app("a\nb\nc\n");
        app.toggle_complete(0);
        app.mode = Mode::Visual;
        app.selection.toggle(1);
        app.selection.toggle(2);
        app.repeat_last();
        assert!(app.tasks().iter().all(|t| t.done));
    }

    #[test]
    fn undo_reverts_a_selection_repeat_in_one_step() {
        let mut app = build_app("a\nb\nc\n");
        app.add_project_to_current("work");
        app.mode = Mode::Visual;
        app.selection.toggle(1);
        app.selection.toggle(2);
        app.repeat_last();
        app.undo();
        assert_eq!(raws(&app), ["a +work", "b", "c"]);
        let disk = std::fs::read_to_string(&app.file_path).expect("read todo file");
        assert_eq!(disk, "a +work\nb\nc\n");
        app.undo();
        assert_eq!(raws(&app), ["a", "b", "c"]);
    }
}
