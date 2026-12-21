//! App-level mutation wrappers. Each resolves the cursor to an absolute task
//! index, delegates to the headless [`Store`](crate::core::Store), then maps the
//! returned outcome to a flash message and refreshes the visible cache/cursor.
//! All task logic (recurrence, persistence, reconciliation) lives in the store.

use super::flash::store_error_message;
use super::repeat::{Repeatable, StatusMove, TaskEdit};
use super::types::{AddOutcome, Mode, Sort, View};
use super::{App, Prefs};
use crate::core::AddOutcome as CoreAdd;
use crate::core::filter::status_slug;
use crate::core::outcome::Reconcile;
use crate::core::{
    ArchiveDeleteOutcome, ArchiveOutcome, CompleteOutcome, DeleteOutcome, EditOutcome, MoveOutcome,
    PriorityOutcome, RenameOutcome, SubtaskOutcome, TagOutcome, UnarchiveOutcome, UndoOutcome,
};
use crate::link;
use crate::nl;
use crate::note;
use crate::todo::{self, Task};

fn same_sort_key(prefs: &Prefs, a: &Task, b: &Task) -> bool {
    match prefs.sort {
        Sort::Priority => a.priority == b.priority && a.due == b.due && a.due_time == b.due_time,
        Sort::Due => a.due == b.due && a.due_time == b.due_time && a.priority == b.priority,
        Sort::Status => prefs.statuses.of(a) == prefs.statuses.of(b) && a.priority == b.priority,
        Sort::File => true,
    }
}

/// Flash suffix for parents auto-completed by `complete_parent_with_subtasks`.
pub(super) fn parents_note(parents: usize) -> String {
    match parents {
        0 => String::new(),
        1 => " (+parent)".into(),
        n => format!(" (+{n} parents)"),
    }
}

/// Swap `from` for `to` in a filter's selected tag list.
fn rename_in(selected: &mut [String], from: &str, to: &str) {
    for s in selected.iter_mut().filter(|s| *s == from) {
        *s = to.to_string();
    }
}

impl App {
    pub fn toggle_complete(&mut self, abs: usize) {
        let status = self.done_status_sync(abs);
        let status = status.as_ref().map(Option::as_deref);
        match self.store.toggle_complete_with_status(abs, status) {
            CompleteOutcome::Completed { abs, parents } => {
                self.record_change(Repeatable::ToggleComplete);
                self.flash(format!("completed{}", parents_note(parents)));
                self.after_mutation(abs);
            }
            CompleteOutcome::CompletedSpawned { next, parents, .. } => {
                self.record_change(Repeatable::ToggleComplete);
                self.selection.insert_index(next);
                self.flash(format!("completed +next{}", parents_note(parents)));
                self.after_mutation(next);
            }
            CompleteOutcome::Uncompleted { abs } => {
                self.record_change(Repeatable::ToggleComplete);
                self.flash("uncompleted");
                self.after_mutation(abs);
            }
            CompleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            CompleteOutcome::OutOfRange => {}
            CompleteOutcome::Error(e) => self.flash_store_error("complete failed", e),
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
            PriorityOutcome::Changed { abs, .. } => {
                self.record_change(Repeatable::CyclePriority);
                self.after_mutation(abs);
            }
            PriorityOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            PriorityOutcome::OutOfRange => {}
            PriorityOutcome::TaskDone => self.flash("press x to reactivate first"),
            PriorityOutcome::Error(e) => self.flash_store_error("priority failed", e),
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
        let tree_parent = |pos: usize| self.visible_tree[pos].parent;
        let moving_selection = self.mode == Mode::Visual && !self.selection.is_empty();
        let current = self.cur_abs();
        // Tasks move among their siblings, carrying their subtasks along.
        let level = if moving_selection {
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
            if selected
                .iter()
                .any(|&pos| tree_parent(pos) != tree_parent(selected[0]))
            {
                self.flash("selection spans subtask levels");
                return;
            }
            tree_parent(selected[0])
        } else {
            shown
                .iter()
                .find(|&&pos| Some(self.visible_cache[pos]) == current)
                .and_then(|&pos| tree_parent(pos))
        };
        let shown: Vec<usize> = shown
            .into_iter()
            .filter(|&pos| tree_parent(pos) == level)
            .collect();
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
            MoveOutcome::Error(e) => self.flash_store_error("reorder failed", e),
        }
    }

    pub fn delete(&mut self, abs: usize) {
        match self.store.delete(abs) {
            DeleteOutcome::Deleted { .. } => {
                self.record_change(Repeatable::Delete);
                self.selection.remove_indices(&[abs]);
                self.flash("deleted");
                self.recompute_visible();
                self.clamp_cursor();
            }
            DeleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            DeleteOutcome::OutOfRange => {}
            DeleteOutcome::Error(e) => self.flash_store_error("write failed", e),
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
        if let Ok(today) = chrono::NaiveDate::parse_from_str(self.store.today(), "%Y-%m-%d")
            && nl::looks_like_natural_language(&text, today)
            && let Some(parsed) =
                nl::try_parse_with_priorities(&text, today, &self.prefs.priority_presets)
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

        if let Some(parent) = self.selection.subtask_of() {
            return self.add_subtask_from_draft(parent, &text);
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
                self.flash_store_error("invalid", e);
                AddOutcome::Invalid
            }
        }
    }

    /// Save the add dialog's text as a subtask of `parent` (`N`).
    fn add_subtask_from_draft(&mut self, parent: usize, text: &str) -> AddOutcome {
        if self.selection.edit_stale() {
            self.flash_stale_draft();
            return AddOutcome::Invalid;
        }
        match self.store.add_subtask(parent, text) {
            SubtaskOutcome::Added { abs, id, assigned } => {
                self.unfold_subtasks(&id);
                self.flash(if assigned {
                    format!("added subtask (parent id:{id})")
                } else {
                    "added subtask".into()
                });
                self.after_mutation(abs);
                AddOutcome::Saved
            }
            SubtaskOutcome::Empty => AddOutcome::Empty,
            SubtaskOutcome::OutOfRange => {
                self.flash("task unavailable; draft kept — cancel and reopen task");
                AddOutcome::Invalid
            }
            SubtaskOutcome::Aborted(r) => {
                self.handle_reconcile_abort(r);
                AddOutcome::Invalid
            }
            SubtaskOutcome::Error(e) => {
                self.flash_store_error("save failed", e);
                AddOutcome::Invalid
            }
        }
    }

    /// Save the edit dialog's text over its task. When the store finds the
    /// file changed on disk, the reload retargets the dialog (or marks it
    /// stale) but this call saves nothing: like any key that triggers a
    /// reload, the Enter is consumed, so the user sees the reloaded list
    /// before the next Enter writes to the task's new line.
    pub fn save_edit(&mut self) -> AddOutcome {
        let Some(idx) = self.selection.editing() else {
            return AddOutcome::Invalid;
        };
        if self.selection.edit_stale() {
            self.flash_stale_draft();
            return AddOutcome::Invalid;
        }
        let text = self.draft.text().to_string();
        match self.store.edit_line(idx, &text) {
            EditOutcome::Saved { abs } => {
                self.flash("saved");
                self.after_mutation(abs);
                AddOutcome::Saved
            }
            EditOutcome::Empty => AddOutcome::Empty,
            EditOutcome::OutOfRange | EditOutcome::TermNotFound => {
                self.flash("task unavailable; draft kept — cancel and reopen task");
                AddOutcome::Invalid
            }
            EditOutcome::Aborted(r) => {
                self.handle_reconcile_abort(r);
                AddOutcome::Invalid
            }
            EditOutcome::Error(e) => {
                self.flash_store_error("save failed", e);
                AddOutcome::Invalid
            }
        }
    }

    /// Apply the result of an external `E` edit of task `idx`, whose line
    /// was `raw` when the editor opened. Editor failures (no editor, spawn
    /// error, non-zero exit, multi-line or empty result) leave the file
    /// untouched and are flashed. When the edited text can't be saved (file
    /// changed on disk, hook veto, write error, task gone) it is never
    /// dropped: it reopens in the in-app edit dialog, which follows the task
    /// across a reload like a dialog that was open all along.
    pub fn finish_editor_edit(
        &mut self,
        idx: usize,
        raw: String,
        result: anyhow::Result<Option<String>>,
    ) {
        let new_raw = match result {
            Ok(Some(new_raw)) => new_raw,
            Ok(None) => return self.flash("no changes"),
            Err(e) => return self.flash(format!("{e:#}")),
        };
        match self.store.edit_line(idx, &new_raw) {
            EditOutcome::Saved { abs } => {
                self.flash("saved");
                self.after_mutation(abs);
            }
            EditOutcome::Empty => self.flash("task text cannot be empty"),
            EditOutcome::OutOfRange | EditOutcome::TermNotFound => {
                self.reopen_editor_text(None, new_raw);
                self.flash("task no longer exists; edit kept as a new task");
            }
            EditOutcome::Aborted(Reconcile::Reloaded) => {
                self.on_reload();
                self.reopen_editor_text(Some((idx, raw)), new_raw);
                if self.selection.retarget(self.store.tasks()) {
                    self.flash("file changed on disk — reloaded; edit kept, Enter saves it");
                } else {
                    self.flash_stale_draft();
                }
            }
            EditOutcome::Aborted(_) => {
                self.reopen_editor_text(Some((idx, raw)), new_raw);
                self.flash("read failed; draft kept");
            }
            EditOutcome::Error(e) => {
                self.reopen_editor_text(Some((idx, raw)), new_raw);
                self.flash(format!(
                    "{}; edit kept",
                    store_error_message("save failed", e)
                ));
            }
        }
    }

    /// Open the in-app dialog in Insert mode on `text`: an edit of task
    /// `target.0` (whose line was `target.1`), or with no target a new task.
    fn reopen_editor_text(&mut self, target: Option<(usize, String)>, text: String) {
        match target {
            Some((idx, raw)) => self.selection.enter_edit(idx, raw),
            None => self.selection.exit_edit(),
        }
        self.draft_set_insert(text);
        self.mode = Mode::Insert;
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

    /// `>` / `<`: move the cursor task (or, in Visual mode, every selected
    /// task) to the next / previous board column, in the order the status
    /// sort shows them. Ends don't wrap.
    pub fn step_status(&mut self, forward: bool) {
        self.status_move(if forward {
            StatusMove::Next
        } else {
            StatusMove::Prev
        });
    }

    /// `m` prompt submit: set the status to `input` (slugged), or remove the
    /// tag when `input` is blank, on the cursor task or the Visual
    /// selection. A value the board doesn't know yet becomes its last
    /// column and is saved to the config, once the move went through.
    pub fn set_status_from_prompt(&mut self, input: &str) {
        let value = status_slug(input);
        let value = (!value.is_empty()).then_some(value);
        if self.status_move(StatusMove::Set(value.clone()))
            && let Some(v) = &value
            && self.prefs.add_status(v)
        {
            self.save_prefs();
        }
    }

    /// True when the move went through.
    fn status_move(&mut self, mv: StatusMove) -> bool {
        if self.bulk_active() {
            return self.move_status_selected(mv);
        }
        let Some(abs) = self.cur_abs() else {
            return false;
        };
        self.move_status(abs, mv)
    }

    /// Apply `mv` to task `abs` and record it for `.`. True when the line
    /// was written.
    pub(super) fn move_status(&mut self, abs: usize, mv: StatusMove) -> bool {
        let Some(task) = self.store.tasks().get(abs) else {
            return false;
        };
        let columns = self.status_columns();
        match mv.target(&self.prefs.statuses, &columns, task) {
            Ok(value) => {
                let written = self.apply_status(abs, value);
                if written {
                    self.record_change(Repeatable::Status(mv));
                }
                written
            }
            Err(msg) => {
                self.flash(msg);
                false
            }
        }
    }

    /// Every board column in display order (see
    /// [`Statuses::columns`](crate::core::filter::Statuses::columns)).
    pub(super) fn status_columns(&self) -> Vec<String> {
        self.prefs
            .statuses
            .columns(self.store.tasks())
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// True when moving `task` to `value` completes or reopens it: with a
    /// `done_status`, the done column and completion stay in sync.
    pub(super) fn status_flips_completion(&self, task: &Task, value: Option<&str>) -> bool {
        self.prefs
            .done_status
            .as_deref()
            .is_some_and(|done| (value == Some(done)) != task.done)
    }

    /// Rewrite task `abs`'s `status:` tag. With a `done_status`, moving into
    /// that column completes the task and moving a done task out reopens
    /// it, in the same single-line edit. True when the line was written.
    fn apply_status(&mut self, abs: usize, value: Option<String>) -> bool {
        let Some(task) = self.store.tasks().get(abs) else {
            return false;
        };
        let flash = match &value {
            Some(v) => format!("status: {v}"),
            None => "status cleared".to_string(),
        };
        if !self.status_flips_completion(task, value.as_deref()) {
            return match self.store.set_status_at(abs, value.as_deref()) {
                EditOutcome::Saved { abs } => {
                    self.flash(flash);
                    self.after_mutation(abs);
                    true
                }
                EditOutcome::Aborted(r) => {
                    self.handle_reconcile_abort(r);
                    false
                }
                EditOutcome::Error(e) => {
                    self.flash_store_error("status failed", e);
                    false
                }
                EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => false,
            };
        }
        match self
            .store
            .toggle_complete_with_status(abs, Some(value.as_deref()))
        {
            CompleteOutcome::Completed { abs, parents } => {
                self.flash(format!("{flash}{}", parents_note(parents)));
                self.after_mutation(abs);
                true
            }
            CompleteOutcome::Uncompleted { abs } => {
                self.flash(flash);
                self.after_mutation(abs);
                true
            }
            CompleteOutcome::CompletedSpawned { abs, next, parents } => {
                self.selection.insert_index(next);
                self.flash(format!("{flash}{}", parents_note(parents)));
                self.after_mutation(abs);
                true
            }
            CompleteOutcome::Aborted(r) => {
                self.handle_reconcile_abort(r);
                false
            }
            CompleteOutcome::OutOfRange => false,
            CompleteOutcome::Error(e) => {
                self.flash_store_error("status failed", e);
                false
            }
        }
    }

    pub fn toggle_project_on_current(&mut self, name: &str) {
        let Some(abs) = self.cur_abs() else {
            return;
        };
        match self.store.toggle_project(abs, name) {
            TagOutcome::Added { abs, name } => {
                self.record_change(Repeatable::Edit(TaskEdit::AddProject(name.clone())));
                self.flash(format!("+{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Removed { abs, name } => {
                self.record_change(Repeatable::Edit(TaskEdit::RemoveProject(name.clone())));
                self.flash(format!("removed +{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Unchanged | TagOutcome::OutOfRange => {}
            TagOutcome::InvalidName => self.flash("invalid project name"),
            TagOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            TagOutcome::Error(e) => self.flash_store_error("invalid", e),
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
                self.record_change(Repeatable::Edit(TaskEdit::Github(n.to_string())));
                self.flash(tag);
                self.after_mutation(abs);
            }
            EditOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            EditOutcome::Error(e) => self.flash_store_error("write failed", e),
            EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => {}
        }
    }

    /// Rename the project the `fp` picker was previewing when `r` was
    /// pressed, keeping it selected in the filter under its new name.
    pub fn rename_current_project_as(&mut self, new_name: &str) {
        let Some(name) = self.take_pick_current() else {
            return;
        };
        match self.store.rename_project(&name, new_name) {
            RenameOutcome::Done { renamed } => {
                self.flash(format!("+{name} → +{new_name}  ({renamed})"));
                rename_in(&mut self.filter.projects, &name, new_name);
                self.recompute_visible();
                self.clamp_cursor();
            }
            RenameOutcome::NothingToRename | RenameOutcome::Unchanged => {}
            RenameOutcome::InvalidName => self.flash("invalid project name"),
            RenameOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            RenameOutcome::Error(e) => self.flash_store_error("rename failed", e),
        }
    }

    /// Context counterpart of [`App::rename_current_project_as`].
    pub fn rename_current_context_as(&mut self, new_name: &str) {
        let Some(name) = self.take_pick_current() else {
            return;
        };
        match self.store.rename_context(&name, new_name) {
            RenameOutcome::Done { renamed } => {
                self.flash(format!("@{name} → @{new_name}  ({renamed})"));
                rename_in(&mut self.filter.contexts, &name, new_name);
                self.recompute_visible();
                self.clamp_cursor();
            }
            RenameOutcome::NothingToRename | RenameOutcome::Unchanged => {}
            RenameOutcome::InvalidName => self.flash("invalid context name"),
            RenameOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            RenameOutcome::Error(e) => self.flash_store_error("rename failed", e),
        }
    }

    pub fn toggle_context_on_current(&mut self, name: &str) {
        let Some(abs) = self.cur_abs() else {
            return;
        };
        match self.store.toggle_context(abs, name) {
            TagOutcome::Added { abs, name } => {
                self.record_change(Repeatable::Edit(TaskEdit::AddContext(name.clone())));
                self.flash(format!("@{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Removed { abs, name } => {
                self.record_change(Repeatable::Edit(TaskEdit::RemoveContext(name.clone())));
                self.flash(format!("removed @{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Unchanged | TagOutcome::OutOfRange => {}
            TagOutcome::InvalidName => self.flash("invalid context name"),
            TagOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            TagOutcome::Error(e) => self.flash_store_error("invalid", e),
        }
    }

    /// Open the current task's note in the editor, creating the file (and
    /// appending `note:<path>` to the task) when it doesn't exist yet.
    pub fn open_note_for_current(&mut self) {
        let Some(task) = self.cur_task().cloned() else {
            return;
        };
        let target = note::target_for_task(&task, self.notes_dir());

        if !target.existed_in_task {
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
                    self.flash_store_error("note link failed", e);
                    return;
                }
                EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => return,
            }
        }

        if target.path.exists() {
            self.queue_editor_path(target.path);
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

    /// `Ctrl-O`: queue the current task's link (see [`crate::link`]) for the
    /// system opener. Several links open the link picker instead. A `github:`
    /// tag without a `link.github` template flashes how to configure one.
    pub fn open_link_for_current(&mut self) {
        let Some(task) = self.cur_task() else {
            return;
        };
        let templates = self.prefs.link_templates_for(&self.file_path);
        let mut links = link::all(&task.raw, &templates);
        if links.len() > 1 {
            self.link_pick = links;
            self.link_pick_idx = 0;
            self.link_pick_prior = self.mode;
            self.mode = Mode::PickLink;
        } else if let Some(l) = links.pop() {
            self.open_url(l.url);
        } else if let Some(msg) = link::refusal(&task.raw, &templates) {
            self.flash(msg);
        } else if link::has_tag(&task.raw, link::GITHUB_KEY) {
            self.flash(format!(
                "add link.{} = https://github.com/OWNER/REPO/issues/{{}} to config.toml",
                link::GITHUB_KEY
            ));
        } else {
            self.flash("no link on this task");
        }
    }

    fn open_url(&mut self, url: String) {
        self.flash(format!("opening {url}"));
        self.queue_link(url);
    }

    pub fn pick_link_step(&mut self, forward: bool) {
        let n = self.link_pick.len();
        if n == 0 {
            return;
        }
        self.link_pick_idx = if forward {
            (self.link_pick_idx + 1) % n
        } else {
            (self.link_pick_idx + n - 1) % n
        };
    }

    /// Open the highlighted link and close the picker.
    pub fn pick_link_accept(&mut self) {
        self.pick_link_open(self.link_pick_idx);
    }

    /// Open the link at row `idx` (0-based) and close the picker. Out of
    /// range is ignored so a stray digit keeps the picker open.
    pub fn pick_link_open(&mut self, idx: usize) {
        if idx >= self.link_pick.len() {
            return;
        }
        let url = std::mem::take(&mut self.link_pick).swap_remove(idx).url;
        self.mode = self.link_pick_prior;
        self.open_url(url);
    }

    pub fn pick_link_cancel(&mut self) {
        self.link_pick.clear();
        self.mode = self.link_pick_prior;
    }

    pub fn undo(&mut self) {
        let outcome = self.store.undo();
        self.apply_history_outcome(outcome, "undo", None);
    }

    pub fn redo(&mut self) {
        let outcome = self.store.redo();
        self.apply_history_outcome(outcome, "redo", Some("nothing to redo"));
    }

    fn apply_history_outcome(
        &mut self,
        outcome: UndoOutcome,
        done_msg: &'static str,
        nothing_msg: Option<&'static str>,
    ) {
        match outcome {
            UndoOutcome::Undone => {
                self.selection.clear();
                if self.mode == Mode::Visual {
                    self.mode = Mode::Normal;
                }
                self.flash(done_msg);
                self.recompute_visible();
                self.clamp_cursor();
            }
            UndoOutcome::Nothing => {
                if let Some(msg) = nothing_msg {
                    self.flash(msg);
                }
            }
            UndoOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            UndoOutcome::DoneChanged => {
                self.recompute_visible();
                self.flash("done.txt changed on disk — reloaded, undo history cleared");
            }
            UndoOutcome::Error(e) => self.flash_store_error("write failed", e),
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
            ArchiveOutcome::Error(e) => self.flash_store_error("archive failed", e),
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
            UnarchiveOutcome::Error(e) => self.flash_store_error("unarchive failed", e),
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
            ArchiveDeleteOutcome::Error(e) => self.flash_store_error("delete failed", e),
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
        App, Mode, WeekStart,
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
    fn refused_status_move_leaves_config_columns_alone() {
        let mut app = build_app_with_config(
            "a\nx 2026-05-01 2026-05-01 b\n",
            board(&["todo", "done"], Some("done")),
        );
        app.prefs.show_done = true;
        app.recompute_visible();
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(1);
        // Moving the done task out of the done column would reopen it.
        app.set_status_from_prompt("later");
        assert_eq!(
            app.flash_active(),
            Some("selection would complete or reopen tasks: use x")
        );
        assert_eq!(app.prefs.statuses.order, ["todo", "done"]);
        let config = app.config_path.clone().expect("config path");
        assert!(!config.exists(), "nothing saved for a refused move");

        // No cursor task to move: nothing written, nothing saved.
        let mut app = build_app_with_config("", board(&["todo"], None));
        app.set_status_from_prompt("later");
        assert_eq!(app.prefs.statuses.order, ["todo"]);
        assert!(!app.config_path.clone().expect("config path").exists());
    }

    #[test]
    fn status_prompt_slugs_input_and_appends_new_columns_to_config() {
        let mut app = build_app_with_config("a\n", board(&["todo"], None));
        app.set_status_from_prompt("  in   dev ");
        assert_eq!(app.tasks()[0].raw, "a status:in_dev");
        assert_eq!(app.prefs.statuses.order, ["todo", "in_dev"]);
        let saved = Config::load_from(app.config_path.as_ref().expect("config path"));
        assert_eq!(saved.statuses, ["todo", "in_dev"]);
        app.set_status_from_prompt("");
        assert_eq!(app.tasks()[0].raw, "a");
        assert_eq!(app.flash_active(), Some("status cleared"));
    }

    #[test]
    fn parent_completed_by_cascade_lands_in_done_status() {
        let cfg = Config {
            complete_parent_with_subtasks: Some(true),
            ..Config::default()
        };
        let raw = "root id:1 status:in_progress\nleaf p:1 status:in_review\n";
        let mut app = build_app_with_config(raw, cfg.clone());
        app.toggle_complete(1);
        assert_eq!(
            app.tasks()[0].raw,
            "x 2026-05-06 2026-05-06 root id:1 status:done"
        );
        assert_eq!(app.flash_active(), Some("completed (+parent)"));
        // Moving the last subtask into the done column cascades the same way.
        let mut app = build_app_with_config(raw, cfg.clone());
        app.cursor = app
            .visible_indices()
            .iter()
            .position(|&i| i == 1)
            .expect("leaf visible");
        app.step_status(true);
        assert!(app.tasks()[1].done);
        assert_eq!(
            app.tasks()[0].raw,
            "x 2026-05-06 2026-05-06 root id:1 status:done"
        );
        // Bulk completion too.
        let mut app = build_app_with_config(raw, cfg);
        app.selection.toggle(1);
        app.complete_selected();
        assert_eq!(
            app.tasks()[0].raw,
            "x 2026-05-06 2026-05-06 root id:1 status:done"
        );
    }

    #[test]
    fn visual_status_moves_are_one_undo_step_and_repeat_with_dot() {
        use crate::app::Mode;
        let mut app = build_app("a status:todo\nb\nc status:in_review\nd\n");
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(1);
        app.step_status(true);
        let raws: Vec<&str> = app.tasks().iter().map(|t| t.raw.as_str()).collect();
        assert_eq!(
            raws,
            [
                "a status:in_progress",
                "b status:backlog",
                "c status:in_review",
                "d"
            ]
        );
        assert_eq!(app.flash_active(), Some("next status  (2 tasks)"));
        // `.` on the selection steps each task again.
        app.repeat_last();
        assert_eq!(app.tasks()[0].raw, "a status:in_review");
        assert_eq!(app.tasks()[1].raw, "b status:todo");
        // Into the done column would complete tasks: refused for a selection.
        app.set_status_from_prompt("done");
        assert_eq!(app.tasks()[0].raw, "a status:in_review");
        assert_eq!(
            app.flash_active(),
            Some("selection would complete or reopen tasks: use x")
        );
        app.undo();
        assert_eq!(app.tasks()[0].raw, "a status:in_progress");
        // `.` outside Visual replays the recorded step on the cursor task.
        app.selection.clear();
        app.mode = Mode::Normal;
        app.cursor = app
            .visible_indices()
            .iter()
            .position(|&i| i == 3)
            .expect("d visible");
        app.repeat_last();
        assert_eq!(app.tasks()[3].raw, "d status:backlog");
    }

    #[test]
    fn toggle_project_rejects_whitespace_in_name() {
        let mut app = build_app("a +health\n");
        app.toggle_project_on_current("two words");
        assert_eq!(app.tasks()[0].projects, vec!["health"]);
        assert_eq!(app.tasks()[0].raw, "a +health");
        assert_eq!(app.flash_active(), Some("invalid project name"));
    }

    #[test]
    fn toggle_project_removes_existing_project() {
        let mut app = build_app("a +health +work\n");
        app.toggle_project_on_current("health");
        assert_eq!(app.tasks()[0].projects, vec!["work"]);
        assert_eq!(app.tasks()[0].raw, "a +work");
        assert_eq!(app.flash_active(), Some("removed +health"));
        let disk = std::fs::read_to_string(&app.file_path).expect("read todo file");
        assert_eq!(disk, "a +work\n");
        app.toggle_project_on_current("health");
        assert_eq!(app.tasks()[0].projects, vec!["work", "health"]);
        assert_eq!(app.flash_active(), Some("+health"));
    }

    #[test]
    fn toggle_project_accepts_dashes_underscores_unicode() {
        let mut app = build_app("a\n");
        app.toggle_project_on_current("life-admin_2026");
        assert_eq!(app.tasks()[0].projects, vec!["life-admin_2026"]);
        app.toggle_project_on_current("café");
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
        let mut app = build_app_with_config("fix crash github:123\n", cfg);
        app.open_link_for_current();
        assert_eq!(
            app.take_pending_link().as_deref(),
            Some("https://github.com/webstonehq/tuxedo/issues/123")
        );
    }

    #[test]
    fn open_link_uses_the_dir_entry_covering_the_todo_file() {
        let dir = |path: String, url: &str| crate::config::DirConfig {
            path,
            link_templates: vec![("github".into(), url.into())],
        };
        // Test todo files live directly in the temp dir.
        let cfg = Config {
            link_templates: vec![("github".into(), "https://g/global/{}".into())],
            dirs: vec![
                dir(
                    std::env::temp_dir().to_string_lossy().into_owned(),
                    "https://g/tmp/{}",
                ),
                dir("/nonexistent-tuxedo-dir".into(), "https://g/other/{}"),
            ],
            ..Config::default()
        };
        let mut app = build_app_with_config("fix crash github:123\n", cfg);
        app.open_link_for_current();
        assert_eq!(
            app.take_pending_link().as_deref(),
            Some("https://g/tmp/123")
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
    fn open_link_flashes_why_a_link_is_refused() {
        let mut app = build_app("open link:/Applications/Calculator.app\n");
        app.open_link_for_current();
        assert_eq!(app.take_pending_link(), None);
        let flash = app.flash_active().expect("flash");
        assert!(flash.starts_with("refusing"), "{flash}");
    }

    fn picker_app() -> App {
        let cfg = Config {
            link_templates: vec![
                ("github".into(), "https://gh.example/issues/{}".into()),
                ("jira".into(), "https://jira.example/browse/{}".into()),
            ],
            ..Config::default()
        };
        build_app_with_config("ship it github:7 jira:OPS-1 https://c.example\n", cfg)
    }

    #[test]
    fn open_link_with_several_links_opens_picker_instead() {
        let mut app = picker_app();
        app.open_link_for_current();
        assert_eq!(app.mode, Mode::PickLink);
        assert_eq!(app.take_pending_link(), None, "nothing opens before a pick");
        let labels: Vec<&str> = app.link_pick.iter().map(|l| l.label.as_str()).collect();
        assert_eq!(labels, ["github:7", "jira:OPS-1", "https://c.example"]);
    }

    #[test]
    fn link_picker_steps_with_wraparound_and_opens_highlighted() {
        let mut app = picker_app();
        app.open_link_for_current();
        app.pick_link_step(false);
        assert_eq!(app.link_pick_idx, 2, "k from the top wraps to the bottom");
        app.pick_link_step(true);
        app.pick_link_step(true);
        app.pick_link_accept();
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(
            app.take_pending_link().as_deref(),
            Some("https://jira.example/browse/OPS-1")
        );
        assert!(app.link_pick.is_empty());
    }

    #[test]
    fn link_picker_opens_by_index_and_ignores_out_of_range() {
        let mut app = picker_app();
        app.open_link_for_current();
        app.pick_link_open(3);
        assert_eq!(app.mode, Mode::PickLink, "row 4 doesn't exist");
        assert_eq!(app.take_pending_link(), None);
        app.pick_link_open(2);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(
            app.take_pending_link().as_deref(),
            Some("https://c.example")
        );
    }

    #[test]
    fn link_picker_cancel_returns_to_prior_mode_without_opening() {
        let mut app = picker_app();
        app.mode = Mode::Visual;
        app.open_link_for_current();
        app.pick_link_cancel();
        assert_eq!(app.mode, Mode::Visual);
        assert_eq!(app.take_pending_link(), None);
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
    fn open_note_without_token_appends_link_creates_file_and_queues_editor() {
        let dir = test_path().with_extension("notes");
        let cfg = Config {
            notes_dir: Some(dir.to_string_lossy().into_owned()),
            ..Config::default()
        };
        let mut app = build_app_with_config("Write PR summary +work @desk\n", cfg);

        app.open_note_for_current();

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
    fn open_note_with_token_but_missing_file_creates_it() {
        let dir = test_path().with_extension("notes");
        let cfg = Config {
            notes_dir: Some(dir.to_string_lossy().into_owned()),
            ..Config::default()
        };
        let raw = "Write PR summary note:projects/gone.md\n";
        let mut app = build_app_with_config(raw, cfg);

        app.open_note_for_current();

        assert_eq!(app.tasks()[0].raw, raw.trim());
        let expected = dir.join("projects/gone.md");
        assert_eq!(app.take_pending_editor_path(), Some(expected.clone()));
        assert!(expected.exists());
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
