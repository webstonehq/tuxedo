//! App-level mutation wrappers. Each resolves the cursor to an absolute task
//! index, delegates to the headless [`Store`](crate::core::Store), then maps the
//! returned outcome to a flash message and refreshes the visible cache/cursor.
//! All task logic (recurrence, persistence, reconciliation) lives in the store.

use super::types::{AddOutcome, Mode, Sort, View};
use super::{App, Prefs};
use crate::core::AddOutcome as CoreAdd;
use crate::core::filter::status_slug;
use crate::core::{
    ArchiveDeleteOutcome, ArchiveOutcome, CompleteOutcome, DeleteOutcome, EditOutcome, MoveOutcome,
    PriorityOutcome, RenameOutcome, TagOutcome, UnarchiveOutcome, UndoOutcome,
};
use crate::link;
use crate::nl;
use crate::note;
use crate::todo::{self, Task};

fn same_sort_key(prefs: &Prefs, a: &Task, b: &Task) -> bool {
    match prefs.sort {
        Sort::Priority => a.priority == b.priority && a.due == b.due,
        Sort::Due => a.due == b.due && a.priority == b.priority,
        Sort::Status => prefs.statuses.of(a) == prefs.statuses.of(b) && a.priority == b.priority,
        Sort::File => true,
    }
}

impl App {
    pub fn toggle_complete(&mut self, abs: usize) {
        let status = self.done_status_sync(abs);
        let status = status.as_ref().map(Option::as_deref);
        match self.store.toggle_complete_with_status(abs, status) {
            CompleteOutcome::Completed { abs } => {
                self.flash("completed");
                self.after_mutation(abs);
            }
            CompleteOutcome::CompletedSpawned { next, .. } => {
                self.selection.insert_index(next);
                self.flash("completed +next");
                self.after_mutation(next);
            }
            CompleteOutcome::Uncompleted { abs } => {
                self.flash("uncompleted");
                self.after_mutation(abs);
            }
            CompleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            CompleteOutcome::OutOfRange => {}
            CompleteOutcome::Error(e) => self.flash(format!("complete failed: {e}")),
        }
    }

    /// Step the task at `abs` to the next priority in the configured ring.
    /// The pre-read of the current priority is safe because `set_priority_at`
    /// reconciles first and aborts if the file moved under us, so a stale
    /// read can never be written.
    pub fn cycle_priority(&mut self, abs: usize) {
        let Some(current) = self.store.tasks().get(abs).map(|t| t.priority) else {
            return;
        };
        let next = todo::next_in_cycle(current, &self.prefs.priority_presets);
        match self.store.set_priority_at(abs, next) {
            PriorityOutcome::Changed { abs, .. } => self.after_mutation(abs),
            PriorityOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            PriorityOutcome::OutOfRange => {}
            PriorityOutcome::Error(e) => self.flash(format!("priority failed: {e}")),
        }
    }

    pub fn move_tasks(&mut self, down: bool) {
        // Positions (into `visible_cache`) of the tasks on screen; tasks in a
        // collapsed group are neither moved nor swapped past.
        let shown: Vec<usize> = (0..self.visible_cache.len())
            .filter(|&pos| !self.is_collapsed(&self.visible_groups[pos]))
            .collect();
        let task = |pos: usize| &self.store.tasks()[self.visible_cache[pos]];
        // Neighbours may trade places only within one sort tie of one group.
        let same_slot = |a: usize, b: usize| {
            self.visible_groups[a] == self.visible_groups[b]
                && same_sort_key(&self.prefs, task(a), task(b))
        };
        let moving_selection = self.mode == Mode::Visual && !self.selection.is_empty();
        if moving_selection {
            let selected: Vec<usize> = shown
                .iter()
                .copied()
                .filter(|&pos| self.selection.is_selected(self.visible_cache[pos]))
                .collect();
            if selected.len() != self.selection.len() {
                self.flash("selection includes hidden tasks");
                return;
            }
            if selected.iter().any(|&pos| !same_slot(selected[0], pos)) {
                self.flash("selection spans sort groups");
                return;
            }
        }
        let current = self.cur_abs();
        let mut moving: Vec<bool> = shown
            .iter()
            .map(|&pos| {
                let abs = self.visible_cache[pos];
                if moving_selection {
                    self.selection.is_selected(abs)
                } else {
                    Some(abs) == current
                }
            })
            .collect();
        let mut swaps = Vec::new();
        if down {
            for i in (0..moving.len().saturating_sub(1)).rev() {
                if moving[i] && !moving[i + 1] && same_slot(shown[i], shown[i + 1]) {
                    swaps.push((
                        self.visible_cache[shown[i]],
                        self.visible_cache[shown[i + 1]],
                    ));
                    moving.swap(i, i + 1);
                }
            }
        } else {
            for i in 1..moving.len() {
                if moving[i] && !moving[i - 1] && same_slot(shown[i], shown[i - 1]) {
                    swaps.push((
                        self.visible_cache[shown[i]],
                        self.visible_cache[shown[i - 1]],
                    ));
                    moving.swap(i, i - 1);
                }
            }
        }
        if swaps.is_empty() {
            if moving.iter().any(|&selected| selected) {
                self.flash(match self.prefs.sort {
                    Sort::Priority => "edge of priority/due group",
                    Sort::Due => "edge of due/priority group",
                    Sort::Status => "edge of status/priority group",
                    Sort::File => "edge of list",
                });
            }
            return;
        }
        let follow = current.map(|mut follow_abs| {
            for &(abs, target) in &swaps {
                if follow_abs == abs {
                    follow_abs = target;
                } else if follow_abs == target {
                    follow_abs = abs;
                }
            }
            follow_abs
        });
        match self.store.move_tasks(&swaps) {
            MoveOutcome::Moved => {
                self.selection.remap_swaps(&swaps);
                match follow {
                    Some(abs) => self.after_mutation(abs),
                    None => self.recompute_visible(),
                }
            }
            MoveOutcome::Unchanged | MoveOutcome::OutOfRange => {}
            MoveOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            MoveOutcome::Error(e) => self.flash(format!("reorder failed: {e}")),
        }
    }

    pub fn delete(&mut self, abs: usize) {
        match self.store.delete(abs) {
            DeleteOutcome::Deleted { .. } => {
                self.selection.remove_indices(&[abs]);
                self.flash("deleted");
                self.recompute_visible();
                self.clamp_cursor();
            }
            DeleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            DeleteOutcome::OutOfRange => {}
            DeleteOutcome::Error(e) => self.flash(format!("write failed: {e}")),
        }
    }

    pub fn add_from_draft(&mut self) -> AddOutcome {
        let text = self.draft.text().trim().to_string();
        // A draft still holding nothing but the filter seed carries no task —
        // treat it as empty so `n` + Enter under a filter stays the silent
        // no-op it is without one. Inert when nothing is filtered: `tag_seed`
        // is empty and `text` is already known not to be.
        if text.is_empty() || text == self.filter.tag_seed().trim_end() {
            return AddOutcome::Empty;
        }

        // Natural-language pre-pass. If the buffer reads like prose and the
        // parser extracted anything structured, rewrite the draft to canonical
        // todo.txt and bail before saving — the user's *next* Enter saves the
        // now-canonical form through the store.
        if nl::looks_like_natural_language(&text)
            && let Ok(today) = chrono::NaiveDate::parse_from_str(self.store.today(), "%Y-%m-%d")
            && let Some(parsed) = nl::try_parse(&text, today)
        {
            let canonical = nl::format_as_todo_txt(&parsed);
            if canonical != text {
                let body_was_filled = !parsed.body.trim().is_empty();
                self.draft_set(canonical);
                if body_was_filled {
                    self.flash("parsed natural language; press Enter to save");
                } else {
                    self.flash("parsed; please edit the body, then Enter to save");
                }
                return AddOutcome::Parsed;
            }
        }

        match self.store.add_finalized(&text) {
            CoreAdd::Added { abs } => {
                self.flash("added");
                self.after_mutation(abs);
                AddOutcome::Saved
            }
            CoreAdd::Empty => AddOutcome::Empty,
            CoreAdd::Aborted(r) => {
                self.handle_reconcile_abort(r);
                AddOutcome::Invalid
            }
            CoreAdd::Error(e) => {
                self.flash(format!("invalid: {e}"));
                AddOutcome::Invalid
            }
        }
    }

    pub fn save_edit(&mut self) {
        let Some(idx) = self.selection.editing() else {
            return;
        };
        let text = self.draft.text().to_string();
        match self.store.edit_line(idx, &text) {
            EditOutcome::Saved { abs } => {
                self.flash("saved");
                self.after_mutation(abs);
            }
            // Empty draft / vanished index: quiet no-op, as before.
            EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => {}
            EditOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            EditOutcome::Error(e) => self.flash(format!("invalid: {e}")),
        }
    }

    /// Apply the result of an external `E` edit to task `idx`. Editor
    /// failures (no editor, spawn error, non-zero exit, multi-line or empty
    /// result) leave the file untouched and are flashed.
    pub fn finish_editor_edit(&mut self, idx: usize, result: anyhow::Result<Option<String>>) {
        match result {
            Ok(Some(new_raw)) => match self.store.edit_line(idx, &new_raw) {
                EditOutcome::Saved { abs } => {
                    self.flash("saved");
                    self.after_mutation(abs);
                }
                EditOutcome::Empty => self.flash("task text cannot be empty"),
                EditOutcome::OutOfRange | EditOutcome::TermNotFound => {}
                EditOutcome::Aborted(r) => self.handle_reconcile_abort(r),
                EditOutcome::Error(e) => self.flash(format!("invalid: {e}")),
            },
            Ok(None) => self.flash("no changes"),
            Err(e) => self.flash(format!("{e:#}")),
        }
    }

    /// The `status:` rewrite that keeps `done_status` in step with `x` on
    /// task `abs`: completing sets the done column; reopening a task in the
    /// done column moves it to the column before it (dropping the tag when
    /// the done column is first). `None` leaves the tag alone, which is
    /// always the case without a `done_status`.
    fn done_status_sync(&self, abs: usize) -> Option<Option<String>> {
        let done = self.prefs.done_status.as_deref()?;
        let task = self.store.tasks().get(abs)?;
        if !task.done {
            return Some(Some(done.to_string()));
        }
        if task.status.as_deref() != Some(done) {
            return None;
        }
        let columns = self.prefs.statuses.columns(self.store.tasks());
        let pos = columns.iter().position(|c| *c == done)?;
        Some(pos.checked_sub(1).map(|i| columns[i].to_string()))
    }

    /// `>` / `<`: move the cursor task to the next / previous board column,
    /// in the order the status sort shows them. Ends don't wrap.
    pub fn step_status(&mut self, forward: bool) {
        let Some(abs) = self.cur_abs() else {
            return;
        };
        let tasks = self.store.tasks();
        let statuses = &self.prefs.statuses;
        let columns = statuses.columns(tasks);
        let current = statuses.of(&tasks[abs]);
        let target = match current.and_then(|c| columns.iter().position(|x| *x == c)) {
            None if forward => columns.first(),
            None => {
                self.flash("no status");
                return;
            }
            Some(i) if forward => columns.get(i + 1),
            Some(i) => i.checked_sub(1).and_then(|j| columns.get(j)),
        };
        let Some(target) = target.map(|s| s.to_string()) else {
            self.flash("edge of statuses");
            return;
        };
        self.apply_status(abs, Some(target));
    }

    /// `m` prompt submit: set the cursor task's status to `input` (slugged),
    /// or remove the tag when `input` is blank. A value the board doesn't
    /// know yet becomes its last column and is saved to the config.
    pub fn set_status_on_current(&mut self, input: &str) {
        let Some(abs) = self.cur_abs() else {
            return;
        };
        let value = status_slug(input);
        let value = (!value.is_empty()).then_some(value);
        if let Some(v) = &value
            && self.prefs.add_status(v)
        {
            self.save_prefs();
        }
        self.apply_status(abs, value);
    }

    /// Rewrite task `abs`'s `status:` tag. With a `done_status`, moving into
    /// that column completes the task and moving a done task out reopens
    /// it, in the same single-line edit.
    fn apply_status(&mut self, abs: usize, value: Option<String>) {
        let Some(task) = self.store.tasks().get(abs) else {
            return;
        };
        let flash = match &value {
            Some(v) => format!("status: {v}"),
            None => "status cleared".to_string(),
        };
        let flips = self
            .prefs
            .done_status
            .as_ref()
            .is_some_and(|done| (value.as_ref() == Some(done)) != task.done);
        if !flips {
            match self.store.set_status_at(abs, value.as_deref()) {
                EditOutcome::Saved { abs } => {
                    self.flash(flash);
                    self.after_mutation(abs);
                }
                EditOutcome::Aborted(r) => self.handle_reconcile_abort(r),
                EditOutcome::Error(e) => self.flash(format!("status failed: {e}")),
                EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => {}
            }
            return;
        }
        match self
            .store
            .toggle_complete_with_status(abs, Some(value.as_deref()))
        {
            CompleteOutcome::Completed { abs } | CompleteOutcome::Uncompleted { abs } => {
                self.flash(flash);
                self.after_mutation(abs);
            }
            CompleteOutcome::CompletedSpawned { abs, next } => {
                self.selection.insert_index(next);
                self.flash(flash);
                self.after_mutation(abs);
            }
            CompleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            CompleteOutcome::OutOfRange => {}
            CompleteOutcome::Error(e) => self.flash(format!("status failed: {e}")),
        }
    }

    pub fn add_project_to_current(&mut self, name: &str) {
        let Some(abs) = self.cur_abs() else {
            return;
        };
        match self.store.add_project(abs, name) {
            TagOutcome::Added { abs, name } => {
                self.flash(format!("+{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Removed { .. } | TagOutcome::Unchanged | TagOutcome::OutOfRange => {}
            TagOutcome::InvalidName => self.flash("invalid project name"),
            TagOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            TagOutcome::Error(e) => self.flash(format!("invalid: {e}")),
        }
    }

    /// Append `github:<n>` from the `#` prompt. Accepts `123` or `#123`;
    /// anything else (empty, spaces, non-digits) is rejected with a flash so
    /// a stray `github:` or extra body text never reaches the file.
    pub fn add_github_issue_to_current(&mut self, input: &str) {
        let Some(n) = link::issue_number(input) else {
            self.flash("issue must be a number, e.g. 123 or #123");
            return;
        };
        let Some(abs) = self.cur_task_index_in_tasks() else {
            return;
        };
        let tag = format!("{}:{n}", link::GITHUB_KEY);
        match self.store.append_at(abs, &tag) {
            EditOutcome::Saved { abs } => {
                self.flash(tag);
                self.after_mutation(abs);
            }
            EditOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            EditOutcome::Error(e) => self.flash(format!("write failed: {e}")),
            EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => {}
        }
    }

    pub fn rename_current_project_as(&mut self, new_name: &str) {
        let Some(name) = self.filter.project.clone() else {
            return;
        };
        match self.store.rename_project(&name, new_name) {
            RenameOutcome::Done { renamed } => {
                self.flash(format!("+{name} → +{new_name}  ({renamed})"));
                self.filter.project = Some(new_name.to_string());
                self.recompute_visible();
                self.clamp_cursor();
            }
            RenameOutcome::NothingToRename | RenameOutcome::Unchanged => {}
            RenameOutcome::InvalidName => self.flash("invalid project name"),
            RenameOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            RenameOutcome::Error(e) => self.flash(format!("rename failed: {e}")),
        }
    }

    pub fn rename_current_context_as(&mut self, new_name: &str) {
        let Some(name) = self.filter.context.clone() else {
            return;
        };
        match self.store.rename_context(&name, new_name) {
            RenameOutcome::Done { renamed } => {
                self.flash(format!("@{name} → @{new_name}  ({renamed})"));
                self.filter.context = Some(new_name.to_string());
                self.recompute_visible();
                self.clamp_cursor();
            }
            RenameOutcome::NothingToRename | RenameOutcome::Unchanged => {}
            RenameOutcome::InvalidName => self.flash("invalid context name"),
            RenameOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            RenameOutcome::Error(e) => self.flash(format!("rename failed: {e}")),
        }
    }

    pub fn toggle_context_on_current(&mut self, name: &str) {
        let Some(abs) = self.cur_abs() else {
            return;
        };
        match self.store.toggle_context(abs, name) {
            TagOutcome::Added { abs, name } => {
                self.flash(format!("@{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Removed { abs, name } => {
                self.flash(format!("removed @{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Unchanged | TagOutcome::OutOfRange => {}
            TagOutcome::InvalidName => self.flash("invalid context name"),
            TagOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            TagOutcome::Error(e) => self.flash(format!("invalid: {e}")),
        }
    }

    pub fn open_note_for_current(&mut self) {
        self.open_note_for_current_with_create(false);
    }

    pub fn create_or_open_note_for_current(&mut self) {
        self.open_note_for_current_with_create(true);
    }

    fn open_note_for_current_with_create(&mut self, create: bool) {
        let Some(task) = self.cur_task().cloned() else {
            return;
        };
        let target = note::target_for_task(&task, self.notes_dir());

        if !target.existed_in_task {
            if !create {
                self.flash("no note; press O to create");
                return;
            }
            if matches!(self.view(), View::Archive) {
                self.flash("archived task has no note");
                return;
            }
            let Some(abs) = self.cur_task_index_in_tasks() else {
                return;
            };
            match self.store.append_at(abs, &format!("note:{}", target.rel)) {
                EditOutcome::Saved { abs } => self.after_mutation(abs),
                EditOutcome::Aborted(r) => {
                    self.handle_reconcile_abort(r);
                    return;
                }
                EditOutcome::Error(e) => {
                    self.flash(format!("note link failed: {e}"));
                    return;
                }
                EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => return,
            }
        }

        if target.path.exists() {
            self.queue_editor_path(target.path);
            return;
        }
        if !create {
            self.flash("note missing; press O to create");
            return;
        }
        if let Some(parent) = target.path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            self.flash(format!("note mkdir failed: {e}"));
            return;
        }
        if let Err(e) = std::fs::write(&target.path, note::note_template(&task)) {
            self.flash(format!("note create failed: {e}"));
            return;
        }
        self.queue_editor_path(target.path);
    }

    /// `Ctrl-O`: queue the current task's first link (see [`crate::link`])
    /// for the system opener. A `github:` tag without a `link.github`
    /// template flashes how to configure one instead.
    pub fn open_link_for_current(&mut self) {
        let Some(task) = self.cur_task() else {
            return;
        };
        if let Some(url) = link::find(&task.raw, &self.prefs.link_templates) {
            self.flash(format!("opening {url}"));
            self.queue_link(url);
        } else if link::has_tag(&task.raw, link::GITHUB_KEY) {
            self.flash(format!(
                "add link.{} = https://github.com/OWNER/REPO/issues/{{}} to config.toml",
                link::GITHUB_KEY
            ));
        } else {
            self.flash("no link on this task");
        }
    }

    pub fn undo(&mut self) {
        match self.store.undo() {
            UndoOutcome::Undone => {
                self.selection.clear();
                if self.mode == Mode::Visual {
                    self.mode = Mode::Normal;
                }
                self.flash("undo");
                self.recompute_visible();
                self.clamp_cursor();
            }
            UndoOutcome::Nothing => {}
            UndoOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            UndoOutcome::DoneChanged => {
                self.recompute_visible();
                self.flash("done.txt changed on disk — reloaded, undo history cleared");
            }
            UndoOutcome::Error(e) => self.flash(format!("write failed: {e}")),
        }
    }

    pub fn archive_completed(&mut self) {
        let done: Vec<usize> = self
            .tasks()
            .iter()
            .enumerate()
            .filter_map(|(i, task)| task.done.then_some(i))
            .collect();
        match self.store.archive_completed() {
            ArchiveOutcome::Archived { count } => {
                self.selection.remove_indices(&done);
                self.flash(format!("archived {count}"));
                self.recompute_visible();
                self.clamp_cursor();
            }
            ArchiveOutcome::Nothing => self.flash("nothing to archive"),
            ArchiveOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            ArchiveOutcome::Error(e) => self.flash(format!("archive failed: {e}")),
        }
    }

    /// Move an archived task back into the live list. `archive_idx` indexes
    /// `archive().tasks()` (the cursor source in Archive view).
    pub fn unarchive(&mut self, archive_idx: usize) {
        match self.store.unarchive(archive_idx) {
            UnarchiveOutcome::Unarchived => {
                self.flash("unarchived");
                self.recompute_visible();
                self.clamp_cursor();
            }
            UnarchiveOutcome::OutOfRange => {}
            UnarchiveOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            UnarchiveOutcome::DoneReloaded => {
                self.flash("done.txt changed on disk — reloaded");
                self.recompute_visible();
                self.clamp_cursor();
            }
            UnarchiveOutcome::Error(e) => self.flash(format!("unarchive failed: {e}")),
        }
    }

    /// Permanently remove an archived task from `done.txt`.
    pub fn archive_delete(&mut self, archive_idx: usize) {
        match self.store.archive_delete(archive_idx) {
            ArchiveDeleteOutcome::Deleted => {
                self.flash("deleted from archive");
                self.recompute_visible();
                self.clamp_cursor();
            }
            ArchiveDeleteOutcome::OutOfRange => {}
            ArchiveDeleteOutcome::DoneReloaded => {
                self.flash("done.txt changed on disk — reloaded");
                self.recompute_visible();
                self.clamp_cursor();
            }
            ArchiveDeleteOutcome::Error(e) => self.flash(format!("delete failed: {e}")),
        }
    }

    /// Flip the calendar's first weekday, flash the new value, and persist
    /// it like every other in-app preference toggle.
    pub fn toggle_week_start_date(&mut self) {
        let msg = self.prefs.cycle_week_start();
        self.flash(msg);
        self.save_prefs();
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{
        WeekStart,
        test_support::{build_app, build_app_with_config, test_path},
    };
    use crate::config::Config;

    #[test]
    fn open_file_rebinds_path_body_and_resets_cursor() {
        let mut app = build_app("old one\nold two\nold three\n");
        app.cursor = 2;
        let new_path = test_path();
        let done = new_path.parent().expect("temp parent").join("done.txt");

        app.open_file(new_path.clone(), done, "fresh task\n".into());

        assert_eq!(
            app.file_path, new_path,
            "file_path must point at the new file"
        );
        assert_eq!(app.tasks().len(), 1, "tasks must reflect the new body");
        assert_eq!(app.tasks()[0].raw, "fresh task");
        assert_eq!(
            app.visible_indices().len(),
            1,
            "visible cache must be recomputed"
        );
        assert_eq!(app.cursor, 0, "cursor must reset for the new file");
    }

    fn board(statuses: &[&str], done: Option<&str>) -> Config {
        Config {
            statuses: statuses.iter().map(|s| s.to_string()).collect(),
            done_status: done.map(String::from),
            ..Config::default()
        }
    }

    #[test]
    fn x_sets_done_status_and_reopen_moves_to_previous_column() {
        let mut app = build_app("fix it status:in_review\n");
        app.toggle_complete(0);
        assert_eq!(
            app.tasks()[0].raw,
            "x 2026-05-06 2026-05-06 fix it status:done"
        );
        app.toggle_complete(0);
        assert_eq!(app.tasks()[0].raw, "2026-05-06 fix it status:in_review");
        assert!(!app.tasks()[0].done);
    }

    #[test]
    fn recurring_spawn_drops_status_on_x_and_on_move_into_done() {
        let mut app = build_app("a rec:1d due:2026-05-06 status:in_review\n");
        app.toggle_complete(0);
        assert_eq!(app.tasks()[1].raw, "2026-05-06 a rec:1d due:2026-05-07");
        let mut app = build_app("a rec:1d due:2026-05-06 status:in_review\n");
        app.step_status(true);
        assert!(app.tasks()[0].done);
        assert_eq!(app.tasks()[1].raw, "2026-05-06 a rec:1d due:2026-05-07");
    }

    #[test]
    fn bulk_complete_sets_done_status_and_spawn_drops_status() {
        let mut app = build_app("a rec:1d due:2026-05-06 status:todo\nb status:todo\n");
        app.selection.toggle(0);
        app.selection.toggle(1);
        app.complete_selected();
        let raws: Vec<&str> = app.tasks().iter().map(|t| t.raw.as_str()).collect();
        assert_eq!(
            raws,
            [
                "x 2026-05-06 2026-05-06 a rec:1d due:2026-05-06 status:done",
                "2026-05-06 a rec:1d due:2026-05-07",
                "x 2026-05-06 2026-05-06 b status:done",
            ]
        );
    }

    #[test]
    fn x_reopen_keeps_a_status_other_than_done_status() {
        let mut app = build_app("x 2026-05-01 2026-05-01 old status:todo\n");
        app.prefs.show_done = true;
        app.recompute_visible();
        app.toggle_complete(0);
        assert_eq!(app.tasks()[0].raw, "2026-05-01 old status:todo");
    }

    #[test]
    fn without_done_status_x_and_moves_leave_each_other_alone() {
        let mut app = build_app_with_config("a status:b\n", board(&["b", "done"], None));
        app.toggle_complete(0);
        assert_eq!(app.tasks()[0].raw, "x 2026-05-06 2026-05-06 a status:b");
        let mut app = build_app_with_config("a status:b\n", board(&["b", "done"], None));
        app.step_status(true);
        assert_eq!(app.tasks()[0].raw, "a status:done");
        assert!(!app.tasks()[0].done);
    }

    #[test]
    fn moving_into_done_status_completes_and_out_reopens() {
        let mut app =
            build_app_with_config("a status:qa\n", board(&["qa", "shipped"], Some("shipped")));
        app.prefs.show_done = true;
        app.recompute_visible();
        app.step_status(true);
        assert_eq!(
            app.tasks()[0].raw,
            "x 2026-05-06 2026-05-06 a status:shipped"
        );
        assert_eq!(app.flash_active(), Some("status: shipped"));
        app.step_status(false);
        assert_eq!(app.tasks()[0].raw, "2026-05-06 a status:qa");
        // One undo step per move.
        app.undo();
        assert_eq!(
            app.tasks()[0].raw,
            "x 2026-05-06 2026-05-06 a status:shipped"
        );
    }

    #[test]
    fn step_status_walks_columns_without_wrapping() {
        let mut app = build_app_with_config("a\n", board(&["one", "two"], None));
        app.step_status(false);
        assert_eq!(app.flash_active(), Some("no status"));
        app.step_status(true);
        assert_eq!(app.tasks()[0].raw, "a status:one");
        app.step_status(true);
        assert_eq!(app.tasks()[0].raw, "a status:two");
        app.step_status(true);
        assert_eq!(app.flash_active(), Some("edge of statuses"));
        assert_eq!(app.tasks()[0].raw, "a status:two");
    }

    #[test]
    fn step_status_reaches_file_only_values() {
        let mut app =
            build_app_with_config("a status:two\nb status:zz\n", board(&["one", "two"], None));
        app.step_status(true);
        assert_eq!(app.tasks()[0].raw, "a status:zz");
    }

    #[test]
    fn status_prompt_slugs_input_and_appends_new_columns_to_config() {
        let mut app = build_app_with_config("a\n", board(&["todo"], None));
        app.set_status_on_current("  in   dev ");
        assert_eq!(app.tasks()[0].raw, "a status:in_dev");
        assert_eq!(app.prefs.statuses.order, ["todo", "in_dev"]);
        let saved = Config::load_from(app.config_path.as_ref().expect("config path"));
        assert_eq!(saved.statuses, ["todo", "in_dev"]);
        app.set_status_on_current("");
        assert_eq!(app.tasks()[0].raw, "a");
        assert_eq!(app.flash_active(), Some("status cleared"));
    }

    #[test]
    fn add_project_rejects_whitespace_in_name() {
        let mut app = build_app("a +health\n");
        app.add_project_to_current("two words");
        assert_eq!(app.tasks()[0].projects, vec!["health"]);
        assert_eq!(app.tasks()[0].raw, "a +health");
        assert_eq!(app.flash_active(), Some("invalid project name"));
    }

    #[test]
    fn add_project_accepts_dashes_underscores_unicode() {
        let mut app = build_app("a\n");
        app.add_project_to_current("life-admin_2026");
        assert_eq!(app.tasks()[0].projects, vec!["life-admin_2026"]);
        app.add_project_to_current("café");
        assert_eq!(app.tasks()[0].projects, vec!["life-admin_2026", "café"]);
    }

    #[test]
    fn github_prompt_strips_hash_and_saves_tag() {
        let mut app = build_app("fix crash\n");
        app.add_github_issue_to_current(" #42 ");
        assert_eq!(app.tasks()[0].raw, "fix crash github:42");
        let disk = std::fs::read_to_string(&app.file_path).expect("read todo file");
        assert_eq!(disk, "fix crash github:42\n");
    }

    #[test]
    fn github_prompt_rejects_empty_and_non_numeric_input() {
        let mut app = build_app("fix crash\n");
        for bad in ["", "   ", "#", "1 2", "abc", "#12x"] {
            app.clear_flash();
            app.add_github_issue_to_current(bad);
            assert_eq!(app.tasks()[0].raw, "fix crash", "{bad:?} must not edit");
            assert_eq!(
                app.flash_active(),
                Some("issue must be a number, e.g. 123 or #123"),
                "{bad:?} must flash"
            );
        }
    }

    #[test]
    fn open_link_expands_configured_template() {
        let cfg = Config {
            link_templates: vec![(
                "github".into(),
                "https://github.com/webstonehq/tuxedo/issues/{}".into(),
            )],
            ..Config::default()
        };
        let mut app = build_app_with_config("fix crash github:123 https://other.example\n", cfg);
        app.open_link_for_current();
        assert_eq!(
            app.take_pending_link().as_deref(),
            Some("https://github.com/webstonehq/tuxedo/issues/123")
        );
    }

    #[test]
    fn open_link_without_github_template_hints_at_config() {
        let mut app = build_app("fix crash github:123\n");
        app.open_link_for_current();
        assert_eq!(app.take_pending_link(), None);
        assert_eq!(
            app.flash_active(),
            Some("add link.github = https://github.com/OWNER/REPO/issues/{} to config.toml")
        );

        let mut app = build_app("plain task\n");
        app.open_link_for_current();
        assert_eq!(app.take_pending_link(), None);
        assert_eq!(app.flash_active(), Some("no link on this task"));
    }

    #[test]
    fn toggle_complete_flashes_completed_then_spawned() {
        let mut app = build_app("a\n");
        app.toggle_complete(0);
        assert!(app.tasks()[0].done);
        assert_eq!(app.flash_active(), Some("completed"));

        let mut app = build_app("(A) 2026-04-15 Pay rent due:2026-04-15 rec:+1m\n");
        app.toggle_complete(0);
        assert_eq!(app.tasks().len(), 2);
        assert_eq!(app.flash_active(), Some("completed +next"));
    }

    #[test]
    fn toggle_context_rejects_whitespace_in_name() {
        let mut app = build_app("a @home\n");
        app.toggle_context_on_current("two words");
        assert_eq!(app.tasks()[0].contexts, vec!["home"]);
        assert_eq!(app.tasks()[0].raw, "a @home");
        assert_eq!(app.flash_active(), Some("invalid context name"));
    }

    #[test]
    fn create_or_open_note_appends_link_creates_file_and_queues_editor() {
        let dir = test_path().with_extension("notes");
        let cfg = Config {
            notes_dir: Some(dir.to_string_lossy().into_owned()),
            ..Config::default()
        };
        let mut app = build_app_with_config("Write PR summary +work @desk\n", cfg);

        app.create_or_open_note_for_current();

        let raw = &app.tasks()[0].raw;
        assert!(
            raw.contains("note:projects/tuxedo-tasks/write-pr-summary.md"),
            "task should get stable generated note token: {raw}"
        );
        let expected = dir.join("projects/tuxedo-tasks/write-pr-summary.md");
        assert_eq!(app.take_pending_editor_path(), Some(expected.clone()));
        let body = std::fs::read_to_string(expected).expect("created note exists");
        assert!(body.starts_with("# Write PR summary\n"));
        assert!(body.contains("## My notes\n\n"));
    }

    #[test]
    fn open_note_without_existing_token_does_not_create_or_mutate_task() {
        let dir = test_path().with_extension("notes");
        let cfg = Config {
            notes_dir: Some(dir.to_string_lossy().into_owned()),
            ..Config::default()
        };
        let mut app = build_app_with_config("Write PR summary +work @desk\n", cfg);

        app.open_note_for_current();

        assert_eq!(app.tasks()[0].raw, "Write PR summary +work @desk");
        assert_eq!(app.flash_active(), Some("no note; press O to create"));
        assert!(app.take_pending_editor_path().is_none());
        assert!(!dir.exists());
    }

    #[test]
    fn open_note_with_existing_file_queues_editor_without_rewriting_task() {
        let dir = test_path().with_extension("notes");
        let note = dir.join("projects/example.md");
        std::fs::create_dir_all(note.parent().expect("note parent")).expect("create note parent");
        std::fs::write(&note, "# Existing\n").expect("write existing note");
        let cfg = Config {
            notes_dir: Some(dir.to_string_lossy().into_owned()),
            ..Config::default()
        };
        let raw = "Write PR summary +work note:projects/example.md\n";
        let mut app = build_app_with_config(raw, cfg);

        app.open_note_for_current();

        assert_eq!(app.tasks()[0].raw, raw.trim());
        assert_eq!(app.take_pending_editor_path(), Some(note));
    }

    #[test]
    fn add_from_draft_rewrites_nl_prose_into_canonical_draft() {
        let mut app = build_app("");
        app.draft_set(
            "Pay rent monthly on the first of the month, show the todo 3 days before the due date. \
             It's part of project home and context bank"
                .into(),
        );
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Parsed);
        assert_eq!(app.tasks().len(), 0);
        assert_eq!(
            app.draft.text(),
            "Pay rent +home @bank due:2026-06-01 rec:+1m t:-3d"
        );
        assert_eq!(
            app.flash_active(),
            Some("parsed natural language; press Enter to save")
        );
    }

    #[test]
    fn add_from_draft_second_call_saves_canonical_form() {
        let mut app = build_app("");
        app.draft_set("Buy milk tomorrow".into());
        assert_eq!(app.add_from_draft(), crate::app::AddOutcome::Parsed);
        assert_eq!(app.tasks().len(), 0);
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Saved);
        assert_eq!(app.tasks().len(), 1);
        assert!(app.tasks()[0].raw.contains("Buy milk"));
        assert_eq!(app.tasks()[0].due.as_deref(), Some("2026-05-07"));
    }

    #[test]
    fn add_from_draft_plain_words_save_on_first_enter() {
        let mut app = build_app("");
        app.draft_set("Buy milk".into());
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Saved);
        assert_eq!(app.tasks().len(), 1);
        assert!(app.tasks()[0].raw.ends_with("Buy milk"));
        assert_eq!(app.flash_active(), Some("added"));
    }

    #[test]
    fn add_from_draft_ignores_untouched_filter_seed() {
        let mut app = build_app("a +work\n");
        app.set_project_filter(Some("work".to_string()));
        app.draft_set(app.filter().tag_seed());
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Empty);
        assert_eq!(app.tasks().len(), 1, "no bodyless +work task may be saved");
        assert_eq!(app.flash_active(), None, "the no-op must stay silent");
    }

    #[test]
    fn add_from_draft_saves_a_body_typed_after_the_seed() {
        let mut app = build_app("a +work\n");
        app.set_project_filter(Some("work".to_string()));
        app.draft_set(format!("{}Buy milk", app.filter().tag_seed()));
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Saved);
        assert_eq!(app.tasks().len(), 2);
        assert_eq!(app.tasks()[1].projects, vec!["work"]);
        assert!(app.tasks()[1].raw.ends_with("+work Buy milk"));
    }

    #[test]
    fn test_toggling_week_start() {
        let mut app = build_app("");
        app.toggle_week_start_date();
        assert_eq!(app.prefs.week_start, WeekStart::Monday);
        app.toggle_week_start_date();
        assert_eq!(app.prefs.week_start, WeekStart::Sunday);
    }

    #[test]
    fn week_start_from_config_applies_at_startup() {
        let cfg = Config {
            week_start: Some(WeekStart::Monday),
            ..Config::default()
        };
        let app = build_app_with_config("", cfg);
        assert_eq!(app.prefs.week_start, WeekStart::Monday);
    }
}
