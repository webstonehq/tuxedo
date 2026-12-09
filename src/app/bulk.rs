use super::App;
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
    /// change in the flash.
    fn update_selected<F>(&mut self, label: &str, edit: F)
    where
        F: FnMut(&mut Task) -> Result<(), TagError>,
    {
        let indices: Vec<usize> = self.selection.iter().collect();
        match self.store.update_many(&indices, edit) {
            BulkUpdateOutcome::Done { changed } => {
                self.flash(format!("{label}  ({changed} tasks)"));
                self.recompute_visible();
                self.clamp_cursor();
            }
            BulkUpdateOutcome::Unchanged => self.flash(format!("{label}  (no changes)")),
            BulkUpdateOutcome::InvalidName => self.flash("invalid name"),
            BulkUpdateOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            BulkUpdateOutcome::Error(e) => self.flash_store_error("write failed", e),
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
        match (project, all_have) {
            (true, true) => self.update_selected(&format!("removed +{name}"), |t| {
                t.remove_project(name).map(|_| ())
            }),
            (true, false) => {
                self.update_selected(&format!("+{name}"), |t| t.add_project(name).map(|_| ()))
            }
            (false, true) => self.update_selected(&format!("removed @{name}"), |t| {
                t.remove_context(name).map(|_| ())
            }),
            (false, false) => {
                self.update_selected(&format!("@{name}"), |t| t.add_context(name).map(|_| ()))
            }
        }
    }

    /// Visual `p`: step the cursor task's priority to the next in the ring
    /// and give every selected task that priority, so they move in lockstep.
    pub fn cycle_priority_selected(&mut self) {
        let current = self
            .cur_abs()
            .filter(|i| self.selection.is_selected(*i))
            .or_else(|| self.selection.iter().next())
            .and_then(|i| self.store.tasks().get(i))
            .and_then(|t| t.priority);
        let next = todo::next_in_cycle(current, &self.prefs.priority_presets);
        let label = next.map_or_else(|| "no priority".to_string(), |p| format!("({p})"));
        self.update_selected(&label, |t| t.set_priority(next).map_err(TagError::Parse));
    }

    /// Visual `r`: set (or with `None` clear) `due:` on every selected task.
    /// A plain date keeps each task's own `due:` time, like the single-task
    /// calendar does.
    pub fn set_due_on_selected(&mut self, date: Option<&str>) {
        let label = date.map_or_else(|| "cleared due".to_string(), |d| format!("due:{d}"));
        self.update_selected(&label, |t| {
            let value = date.map(|d| match (todo::split_due(d), t.due_time.as_deref()) {
                ((_, None), Some(time)) => todo::join_due(d, Some(time)),
                _ => d.to_string(),
            });
            let raw = super::draft_overlay::with_kv(&t.raw, "due", value.as_deref());
            *t = todo::parse_line(&raw).map_err(TagError::Parse)?;
            Ok(())
        });
    }

    /// Visual `#`: append `github:<n>` to every selected task lacking it.
    pub fn add_github_issue_to_selected(&mut self, input: &str) {
        let Some(n) = link::issue_number(input) else {
            self.flash("issue must be a number, e.g. 123 or #123");
            return;
        };
        let tag = format!("{}:{n}", link::GITHUB_KEY);
        self.update_selected(&tag, |t| {
            if t.raw.split_whitespace().any(|tok| tok == tag) {
                return Ok(());
            }
            let raw = format!("{} {tag}", t.raw.trim_end());
            *t = todo::parse_line(&raw).map_err(TagError::Parse)?;
            Ok(())
        });
    }

    /// Bulk-complete every task in the selection that isn't already done.
    /// Clears the selection and exits Visual mode on success. Recurring tasks
    /// also spawn their next instance (handled by the store).
    pub fn complete_selected(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let indices: Vec<usize> = self.selection.iter().collect();
        match self.store.complete_many(&indices) {
            BulkCompleteOutcome::Done { completed, spawned } => {
                self.selection.clear();
                self.mode = Mode::Normal;
                self.flash(if spawned > 0 {
                    format!("completed {completed} (+{spawned} recurring)")
                } else {
                    format!("completed {completed}")
                });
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
}
