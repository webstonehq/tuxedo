use super::App;
use super::repeat::{Repeatable, StatusMove, TaskEdit};
use super::types::Mode;
use crate::core::{BulkCompleteOutcome, BulkDeleteOutcome, BulkUpdateOutcome};
use crate::link;
use crate::todo::{self, TagError, Task};

impl App {
    /// True when a key should act on the Visual selection rather than the
    /// cursor task.
    pub fn bulk_active(&self) -> bool {
        self.mode == Mode::Visual && !self.selection.is_empty()
    }

    /// Open a `+` / `c` / `#` text prompt, remembering the mode to return to
    /// so a prompt opened from Visual applies to the whole selection.
    pub fn open_prompt(&mut self, prompt: Mode) {
        self.prompt_prior = self.mode;
        self.mode = prompt;
        self.draft_clear();
    }

    /// Leave a text prompt (Enter or Esc): back to the mode it was opened
    /// from (Normal for prompts not opened via [`App::open_prompt`]).
    pub fn close_prompt(&mut self) {
        self.mode = std::mem::replace(&mut self.prompt_prior, Mode::Normal);
        self.draft_clear();
    }

    /// Apply `edit` to every selected task as one undo step. The selection
    /// and Visual mode stay so further edits can follow; `label` names the
    /// change in the flash. True when the edit went through (including when
    /// every task already had the requested state).
    fn update_selected<F>(&mut self, label: &str, edit: F) -> bool
    where
        F: FnMut(&mut Task) -> Result<(), TagError>,
    {
        let indices: Vec<usize> = self.selection.iter().collect();
        match self.store.update_many(&indices, edit) {
            BulkUpdateOutcome::Done { changed } => {
                self.flash(format!("{label}  ({changed} tasks)"));
                self.recompute_visible();
                self.clamp_cursor();
                true
            }
            BulkUpdateOutcome::Unchanged => {
                self.flash(format!("{label}  (no changes)"));
                true
            }
            BulkUpdateOutcome::InvalidName => {
                self.flash("invalid name");
                false
            }
            BulkUpdateOutcome::Aborted(r) => {
                self.handle_reconcile_abort(r);
                false
            }
            BulkUpdateOutcome::Error(e) => {
                self.flash_store_error("write failed", e);
                false
            }
        }
    }

    /// [`App::update_selected`] for a [`TaskEdit`], recorded for `.`.
    fn edit_selected(&mut self, edit: TaskEdit) {
        if self.update_selected(&edit.label(), |t| edit.apply(t)) {
            self.record_change(Repeatable::Edit(edit));
        }
    }

    /// Visual `+`: when every selected task already has `+name`, remove it
    /// from all of them; otherwise add it to those missing it. Same rule as
    /// Visual `c`, and on a single task the same as the `+` toggle.
    pub fn toggle_project_on_selected(&mut self, name: &str) {
        self.toggle_tag_on_selected(name, true);
    }

    /// Visual `c`: when every selected task already has `@name`, remove it
    /// from all of them; otherwise add it to those missing it.
    pub fn toggle_context_on_selected(&mut self, name: &str) {
        self.toggle_tag_on_selected(name, false);
    }

    fn toggle_tag_on_selected(&mut self, name: &str, project: bool) {
        let name = name.trim();
        let has = |t: &Task| {
            let list = if project { &t.projects } else { &t.contexts };
            list.iter().any(|c| c == name)
        };
        let all_have = self
            .selection
            .iter()
            .filter_map(|i| self.store.tasks().get(i))
            .all(has);
        let name = name.to_string();
        self.edit_selected(match (project, all_have) {
            (true, true) => TaskEdit::RemoveProject(name),
            (true, false) => TaskEdit::AddProject(name),
            (false, true) => TaskEdit::RemoveContext(name),
            (false, false) => TaskEdit::AddContext(name),
        });
    }

    /// Visual `p`: step the cursor task's priority to the next in the ring
    /// and give every selected task that priority, so they move in lockstep.
    /// Done tasks are skipped: a priority in front of `x` would turn the
    /// line into an open task (the single-task `p` refuses them too).
    pub fn cycle_priority_selected(&mut self) {
        let tasks = self.store.tasks();
        let open = |i: usize| tasks.get(i).filter(|t| !t.done);
        if self.selection.iter().all(|i| open(i).is_none()) {
            self.flash("selection is all done: press x to reactivate first");
            return;
        }
        let current = self
            .cur_abs()
            .filter(|i| self.selection.is_selected(*i))
            .and_then(open)
            .or_else(|| self.selection.iter().find_map(open))
            .and_then(|t| t.priority);
        let next = todo::next_in_cycle(current, &self.prefs.priority_presets);
        let label = next.map_or_else(|| "no priority".to_string(), |p| format!("({p})"));
        if self.update_selected(&label, |t| {
            if t.done {
                return Ok(());
            }
            t.set_priority(next).map_err(TagError::Parse)
        }) {
            self.record_change(Repeatable::CyclePriority);
        }
    }

    /// Visual `r`: set (or with `None` clear) `due:` on every selected task.
    /// A plain date keeps each task's own `due:` time, like the single-task
    /// calendar does.
    pub fn set_due_on_selected(&mut self, date: Option<&str>) {
        self.edit_selected(TaskEdit::SetDue(date.map(str::to_string)));
    }

    /// Visual `#`: append `github:<n>` to every selected task lacking it.
    pub fn add_github_issue_to_selected(&mut self, input: &str) {
        let Some(n) = link::issue_number(input) else {
            self.flash("issue must be a number, e.g. 123 or #123");
            return;
        };
        self.edit_selected(TaskEdit::Github(n.to_string()));
    }

    /// Visual `>` / `<` / `m`: move every selected task one board column
    /// (each from its own column; tasks at an edge stay put) or into one
    /// column, as one undo step. With a `done_status`, a move that would
    /// complete or reopen a selected task is refused: `x` completes a
    /// selection with its recurrence and parent cascade. True when the move
    /// went through (including when every task already had its column).
    pub(super) fn move_status_selected(&mut self, mv: StatusMove) -> bool {
        let columns = self.status_columns();
        let statuses = self.prefs.statuses.clone();
        let flips = self
            .selection
            .iter()
            .filter_map(|i| self.store.tasks().get(i))
            .any(|t| {
                mv.target(&statuses, &columns, t)
                    .is_ok_and(|v| self.status_flips_completion(t, v.as_deref()))
            });
        if flips {
            self.flash("selection would complete or reopen tasks: use x");
            return false;
        }
        let edited = self.update_selected(&mv.label(), |t| {
            let Ok(value) = mv.target(&statuses, &columns, t) else {
                return Ok(());
            };
            let raw = todo::set_kv(&t.raw, "status", value.as_deref());
            *t = todo::parse_line(&raw).map_err(TagError::Parse)?;
            Ok(())
        });
        if edited {
            self.record_change(Repeatable::Status(mv));
        }
        edited
    }

    /// Bulk-complete every task in the selection that isn't already done.
    /// Clears the selection and exits Visual mode on success. Recurring tasks
    /// also spawn their next instance (handled by the store).
    pub fn complete_selected(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let indices: Vec<usize> = self.selection.iter().collect();
        let done_status = self.prefs.done_status.as_deref();
        match self.store.complete_many(&indices, done_status) {
            BulkCompleteOutcome::Done {
                completed,
                spawned,
                parents,
            } => {
                self.record_change(Repeatable::ToggleComplete);
                self.selection.clear();
                self.mode = Mode::Normal;
                let recurring = if spawned > 0 {
                    format!(" (+{spawned} recurring)")
                } else {
                    String::new()
                };
                self.flash(format!(
                    "completed {completed}{recurring}{}",
                    super::mutations::parents_note(parents)
                ));
                self.recompute_visible();
                self.clamp_cursor();
            }
            BulkCompleteOutcome::NothingToComplete => {
                self.flash("nothing to complete");
                self.selection.clear();
                self.mode = Mode::Normal;
            }
            BulkCompleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            BulkCompleteOutcome::Error(e) => self.flash_store_error("complete failed", e),
        }
    }

    /// Bulk-delete every task in the selection.
    pub fn delete_selected(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let indices: Vec<usize> = self.selection.iter().collect();
        match self.store.delete_many(&indices) {
            BulkDeleteOutcome::Done { deleted } => {
                self.record_change(Repeatable::Delete);
                self.selection.clear();
                self.mode = Mode::Normal;
                self.flash(format!("deleted {deleted}"));
                self.recompute_visible();
                self.clamp_cursor();
            }
            BulkDeleteOutcome::Nothing => {
                self.selection.clear();
                self.mode = Mode::Normal;
            }
            BulkDeleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            BulkDeleteOutcome::Error(e) => self.flash_store_error("write failed", e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;

    #[test]
    fn complete_selected_clears_selection_and_flashes() {
        let mut app = build_app("a\nb\nc\n");
        app.selection.toggle(0);
        app.selection.toggle(2);
        app.mode = Mode::Visual;
        app.complete_selected();
        assert!(app.tasks()[0].done);
        assert!(!app.tasks()[1].done);
        assert!(app.tasks()[2].done);
        assert!(app.selection.is_empty());
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.flash_active(), Some("completed 2"));
    }

    #[test]
    fn complete_selected_reports_recurring_spawns() {
        let mut app = build_app("a\nPay rent due:2026-04-15 rec:+1m\nb\nWater plants rec:1w\n");
        app.refresh_today("2026-05-09".into());
        app.selection.toggle(1);
        app.selection.toggle(3);
        app.mode = Mode::Visual;
        app.complete_selected();
        assert_eq!(app.tasks().len(), 6);
        assert_eq!(app.flash_active(), Some("completed 2 (+2 recurring)"));
    }

    #[test]
    fn delete_selected_removes_all_in_selection() {
        let mut app = build_app("a\nb\nc\nd\n");
        app.selection.toggle(1);
        app.selection.toggle(3);
        app.mode = Mode::Visual;
        app.delete_selected();
        assert_eq!(app.tasks().len(), 2);
        assert_eq!(app.tasks()[0].raw, "a");
        assert_eq!(app.tasks()[1].raw, "c");
        assert!(app.selection.is_empty());
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn bulk_due_keeps_each_tasks_time() {
        let mut app = build_app("a due:2026-05-01T09:30\nb due:2026-05-02\nc\n");
        for i in 0..3 {
            app.selection.toggle(i);
        }
        app.mode = Mode::Visual;
        app.set_due_on_selected(Some("2026-06-01"));
        let raws: Vec<&str> = app.tasks().iter().map(|t| t.raw.as_str()).collect();
        assert_eq!(
            raws,
            [
                "a due:2026-06-01T09:30",
                "b due:2026-06-01",
                "c due:2026-06-01"
            ]
        );
        // An explicit time replaces the stored one.
        app.set_due_on_selected(Some("2026-06-02T08:00"));
        assert_eq!(app.tasks()[0].raw, "a due:2026-06-02T08:00");
    }

    const DONE: &str = "x 2026-05-06 2026-05-01 foo";

    #[test]
    fn bulk_priority_skips_done_tasks_and_dot_replay_too() {
        let mut app = build_app(&format!("a\n{DONE}\nc\n"));
        for i in 0..3 {
            app.selection.toggle(i);
        }
        app.mode = Mode::Visual;
        app.cycle_priority_selected();
        let first = app.tasks()[0].priority;
        assert!(first.is_some());
        assert_eq!(app.tasks()[2].priority, first);
        assert_eq!(app.tasks()[1].raw, DONE);
        assert!(app.tasks()[1].done);
        app.repeat_last();
        assert_ne!(app.tasks()[0].priority, first);
        assert_eq!(app.tasks()[1].raw, DONE);
        assert!(app.tasks()[1].done);
        let disk = std::fs::read_to_string(&app.file_path).expect("read todo file");
        assert!(disk.lines().any(|l| l == DONE), "{disk}");
    }

    #[test]
    fn bulk_priority_on_all_done_selection_flashes() {
        let mut app = build_app(&format!("a\n{DONE}\n"));
        app.selection.toggle(1);
        app.mode = Mode::Visual;
        app.cycle_priority_selected();
        assert_eq!(app.tasks()[1].raw, DONE);
        assert_eq!(
            app.flash_active(),
            Some("selection is all done: press x to reactivate first")
        );
        app.repeat_last();
        assert_eq!(app.flash_active(), Some("nothing to repeat"));
    }
}
