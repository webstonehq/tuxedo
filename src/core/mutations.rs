use super::Store;
use super::outcome::{
    AddOutcome, BulkCompleteOutcome, BulkDeleteOutcome, CompleteOutcome, DeleteOutcome,
    EditOutcome, MoveOutcome, PriorityOutcome, Reconcile, StoreError, SubtaskOutcome, TagOutcome,
};
use crate::core::outcome::RenameOutcome;
use crate::hooks::HookEvent;
use crate::recurrence::{self, RecSpec};
use crate::todo::{self, TagError};

impl Store {
    pub fn toggle_complete(&mut self, abs: usize) -> CompleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return CompleteOutcome::Aborted(other),
        }
        let Some(t) = self.tasks.get(abs) else {
            return CompleteOutcome::OutOfRange;
        };
        let was_done = t.done;
        // Capture rec/due/raw of the pre-completion task — `mark_done` rewrites
        // `raw` (and strips priority), so the next-instance build must read
        // these before the mutation lands.
        let rec_spec = if was_done {
            None
        } else {
            t.rec.as_deref().and_then(recurrence::parse_rec_spec)
        };
        let raw_before = t.raw.clone();
        let due_before = t.due.clone();

        self.push_history();
        let result = if was_done {
            self.tasks[abs].unmark_done()
        } else {
            self.tasks[abs].mark_done(&self.today)
        };
        match result {
            Ok(()) => {
                let spawned = rec_spec.and_then(|spec| {
                    let next_raw = build_next_instance(
                        &raw_before,
                        due_before.as_deref(),
                        &spec,
                        &self.today,
                    )?;
                    // A single occurrence yields at most one live successor.
                    let identity = recurrence_identity(&next_raw);
                    let already_live = self.tasks.iter().enumerate().any(|(i, t)| {
                        i != abs && !t.done && recurrence_identity(&t.raw) == identity
                    });
                    if already_live {
                        return None;
                    }
                    let parsed = todo::parse_line(&next_raw).ok()?;
                    self.tasks.insert(abs + 1, parsed);
                    Some(abs + 1)
                });
                // After the successor lands, so a recurring subtask's next
                // instance still counts as an open subtask.
                let parents = if was_done {
                    0
                } else {
                    self.complete_finished_parents(vec![abs])
                };
                let event = if was_done {
                    HookEvent::Uncomplete
                } else {
                    HookEvent::Complete
                };
                if let Err(e) = self.persist_with_hook(event) {
                    return CompleteOutcome::Error(e);
                }
                match (was_done, spawned) {
                    (true, _) => CompleteOutcome::Uncompleted { abs },
                    (false, Some(next)) => CompleteOutcome::CompletedSpawned { abs, next, parents },
                    (false, None) => CompleteOutcome::Completed { abs, parents },
                }
            }
            Err(e) => CompleteOutcome::Error(StoreError::Parse(e)),
        }
    }

    /// Set or clear a task's priority outright (CLI `pri` / `depri`).
    pub fn set_priority_at(&mut self, abs: usize, priority: Option<char>) -> PriorityOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return PriorityOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return PriorityOutcome::OutOfRange;
        }
        self.push_history();
        match self.tasks[abs].set_priority(priority) {
            Ok(()) => match self.persist_with_hook(HookEvent::Update) {
                Ok(()) => PriorityOutcome::Changed { abs, priority },
                Err(e) => PriorityOutcome::Error(e),
            },
            Err(e) => PriorityOutcome::Error(StoreError::Parse(e)),
        }
    }

    pub fn move_tasks(&mut self, swaps: &[(usize, usize)]) -> MoveOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return MoveOutcome::Aborted(other),
        }
        if swaps
            .iter()
            .any(|&(abs, target)| abs >= self.tasks.len() || target >= self.tasks.len())
        {
            return MoveOutcome::OutOfRange;
        }
        if swaps.is_empty() || swaps.iter().all(|(abs, target)| abs == target) {
            return MoveOutcome::Unchanged;
        }
        let previous = self.tasks.clone();
        for &(abs, target) in swaps {
            self.tasks.swap(abs, target);
        }
        match self.persist_with_hook(HookEvent::Update) {
            Ok(()) => {
                self.history.push(previous);
                MoveOutcome::Moved
            }
            Err(e) => {
                self.tasks = previous;
                MoveOutcome::Error(e)
            }
        }
    }

    pub fn delete(&mut self, abs: usize) -> DeleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return DeleteOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return DeleteOutcome::OutOfRange;
        }
        self.push_history();
        self.tasks.remove(abs);
        match self.persist_with_hook(HookEvent::Delete) {
            Ok(()) => DeleteOutcome::Deleted { abs },
            Err(e) => DeleteOutcome::Error(e),
        }
    }

    /// Add a task from free text, running the full natural-language pipeline
    /// (`inbox::canonicalize_line`). Used by the CLI `add` command.
    pub fn add_line(&mut self, text: &str) -> AddOutcome {
        self.add_with(text, true)
    }

    /// Add a task from text that is already canonical todo.txt (no NL pass,
    /// just creation-date prefix + validation). Used by the TUI add-prompt's
    /// save path, where the draft was already rewritten to canonical form.
    pub fn add_finalized(&mut self, text: &str) -> AddOutcome {
        self.add_with(text, false)
    }

    fn add_with(&mut self, text: &str, natural_language: bool) -> AddOutcome {
        let text = text.trim();
        if text.is_empty() {
            return AddOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return AddOutcome::Aborted(other),
        }
        let parsed = if natural_language {
            match chrono::NaiveDate::parse_from_str(&self.today, "%Y-%m-%d") {
                Ok(d) => crate::inbox::canonicalize_line(text, d),
                // Defensive fallback (only a test sets a bad today): skip NL.
                Err(_) => crate::inbox::finalize_line(text, &self.today),
            }
        } else {
            crate::inbox::finalize_line(text, &self.today)
        };
        match parsed {
            Ok(task) => {
                self.push_history();
                self.tasks.push(task);
                let abs = self.tasks.len() - 1;
                match self.persist_with_hook(HookEvent::Create) {
                    Ok(()) => AddOutcome::Added { abs },
                    Err(e) => AddOutcome::Error(e),
                }
            }
            Err(e) => AddOutcome::Error(StoreError::Parse(e)),
        }
    }

    /// Replace an entire task line (CLI `replace`, TUI edit save).
    pub fn edit_line(&mut self, abs: usize, text: &str) -> EditOutcome {
        let text = text.trim();
        if text.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        self.rewrite_raw(abs, text)
    }

    /// Append text to the end of a task line (CLI `append`).
    pub fn append_at(&mut self, abs: usize, text: &str) -> EditOutcome {
        let text = text.trim();
        if text.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        let new_raw = format!("{} {}", self.tasks[abs].raw.trim_end(), text);
        self.rewrite_raw(abs, &new_raw)
    }

    /// Prepend text to the start of a task's body — after any leading
    /// priority/dates so the line stays well-formed (CLI `prepend`).
    pub fn prepend_at(&mut self, abs: usize, text: &str) -> EditOutcome {
        let text = text.trim();
        if text.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        let raw = &self.tasks[abs].raw;
        let body = todo::body_after_priority(raw);
        let prefix = &raw[..raw.len() - body.len()];
        let new_raw = if body.is_empty() {
            format!("{prefix}{text}")
        } else {
            format!("{prefix}{text} {body}")
        };
        self.rewrite_raw(abs, &new_raw)
    }

    /// Remove a single whitespace-delimited term from a task line (CLI
    /// `del N TERM`). Returns `TermNotFound` when the term isn't present.
    pub fn remove_term_at(&mut self, abs: usize, term: &str) -> EditOutcome {
        let term = term.trim();
        if term.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        let raw = &self.tasks[abs].raw;
        if !raw.split_whitespace().any(|t| t == term) {
            return EditOutcome::TermNotFound;
        }
        let new_raw = raw
            .split_whitespace()
            .filter(|t| *t != term)
            .collect::<Vec<_>>()
            .join(" ");
        self.rewrite_raw(abs, &new_raw)
    }

    /// Parse `new_raw`, snapshot for undo, replace the task at `abs`, persist.
    /// Caller is responsible for reconcile + bounds checks.
    fn rewrite_raw(&mut self, abs: usize, new_raw: &str) -> EditOutcome {
        match todo::parse_line(new_raw) {
            Ok(task) => {
                self.push_history();
                self.tasks[abs] = task;
                match self.persist_with_hook(HookEvent::Update) {
                    Ok(()) => EditOutcome::Saved { abs },
                    Err(e) => EditOutcome::Error(e),
                }
            }
            Err(e) => EditOutcome::Error(StoreError::Parse(e)),
        }
    }

    pub fn add_project(&mut self, abs: usize, name: &str) -> TagOutcome {
        let name = name.trim();
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return TagOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return TagOutcome::OutOfRange;
        }
        let mut task = self.tasks[abs].clone();
        match task.add_project(name) {
            Ok(true) => {
                self.push_history();
                self.tasks[abs] = task;
                match self.persist_with_hook(HookEvent::Update) {
                    Ok(()) => TagOutcome::Added {
                        abs,
                        name: name.to_string(),
                    },
                    Err(e) => TagOutcome::Error(e),
                }
            }
            Ok(false) => TagOutcome::Unchanged,
            Err(TagError::Invalid) => TagOutcome::InvalidName,
            Err(TagError::Parse(e)) => TagOutcome::Error(StoreError::Parse(e)),
        }
    }

    pub fn rename_project(&mut self, name: &str, new_name: &str) -> RenameOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return RenameOutcome::Aborted(other),
        }
        if !todo::is_valid_tag_name(new_name) {
            return RenameOutcome::InvalidName;
        }

        let to_rename: Vec<usize> = self
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.projects.iter().any(|p| p == name))
            .map(|(i, _)| i)
            .collect();
        if to_rename.is_empty() {
            return RenameOutcome::NothingToRename;
        }
        self.push_history();

        let mut renamed = 0;
        for abs in to_rename {
            match self.tasks[abs].rename_project(name, new_name) {
                Ok(true) => renamed += 1,
                Ok(false) => {}
                Err(e) => return RenameOutcome::Error(StoreError::Tag(e)),
            }
        }

        match self.persist_with_hook(HookEvent::Update) {
            Ok(()) => RenameOutcome::Done { renamed },
            Err(e) => RenameOutcome::Error(e),
        }
    }

    pub fn rename_context(&mut self, name: &str, new_name: &str) -> RenameOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return RenameOutcome::Aborted(other),
        }
        if !todo::is_valid_tag_name(new_name) {
            return RenameOutcome::InvalidName;
        }

        let to_rename: Vec<usize> = self
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.contexts.iter().any(|c| c == name))
            .map(|(i, _)| i)
            .collect();
        if to_rename.is_empty() {
            return RenameOutcome::NothingToRename;
        }
        self.push_history();

        let mut renamed = 0;
        for abs in to_rename {
            match self.tasks[abs].rename_context(name, new_name) {
                Ok(true) => renamed += 1,
                Ok(false) => {}
                Err(e) => return RenameOutcome::Error(StoreError::Tag(e)),
            }
        }

        match self.persist_with_hook(HookEvent::Update) {
            Ok(()) => RenameOutcome::Done { renamed },
            Err(e) => RenameOutcome::Error(e),
        }
    }

    pub fn toggle_context(&mut self, abs: usize, name: &str) -> TagOutcome {
        let name = name.trim();
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return TagOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return TagOutcome::OutOfRange;
        }
        let has = self.tasks[abs].contexts.iter().any(|c| c == name);
        let mut task = self.tasks[abs].clone();
        let result = if has {
            task.remove_context(name).map(|_| ())
        } else {
            task.add_context(name).map(|_| ())
        };
        match result {
            Ok(()) => {
                self.push_history();
                self.tasks[abs] = task;
                if let Err(e) = self.persist_with_hook(HookEvent::Update) {
                    return TagOutcome::Error(e);
                }
                if has {
                    TagOutcome::Removed {
                        abs,
                        name: name.to_string(),
                    }
                } else {
                    TagOutcome::Added {
                        abs,
                        name: name.to_string(),
                    }
                }
            }
            Err(TagError::Invalid) => TagOutcome::InvalidName,
            Err(TagError::Parse(e)) => TagOutcome::Error(StoreError::Parse(e)),
        }
    }

    /// Bulk-complete the given task indices, spawning recurring successors.
    /// Indices that are out of range or already done are skipped.
    pub fn complete_many(&mut self, indices: &[usize]) -> BulkCompleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return BulkCompleteOutcome::Aborted(other),
        }
        let to_complete: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| i < self.tasks.len() && !self.tasks[i].done)
            .collect();
        if to_complete.is_empty() {
            return BulkCompleteOutcome::NothingToComplete;
        }
        self.push_history();
        // Pass 1: complete in place, collecting spawn lines by original index.
        let mut spawns: Vec<(usize, todo::Task)> = Vec::new();
        for abs in to_complete.iter().copied() {
            let t = &self.tasks[abs];
            let raw = t.raw.clone();
            let due = t.due.clone();
            let rec_spec = t.rec.as_deref().and_then(recurrence::parse_rec_spec);
            let created = t.created_date.clone().unwrap_or_else(|| self.today.clone());
            let body = todo::body_after_priority(&raw).to_string();
            let new_raw = format!("x {} {} {}", self.today, created, body);
            if let Ok(parsed) = todo::parse_line(&new_raw) {
                self.tasks[abs] = parsed;
            }
            if let Some(spec) = rec_spec
                && let Some(next_raw) =
                    build_next_instance(&raw, due.as_deref(), &spec, &self.today)
                && let Ok(next) = todo::parse_line(&next_raw)
            {
                spawns.push((abs, next));
            }
        }
        // Pass 2: insert spawns at original_abs+1, descending, so later inserts
        // can't shift earlier indices.
        spawns.sort_by_key(|s| std::cmp::Reverse(s.0));
        let spawned = spawns.len();
        // Where each completed task sits once the spawns are in: shifted by
        // one for every successor inserted above it.
        let completed_now: Vec<usize> = to_complete
            .iter()
            .map(|&abs| abs + spawns.iter().filter(|(s, _)| *s < abs).count())
            .collect();
        for (abs, parsed) in spawns {
            self.tasks.insert(abs + 1, parsed);
        }
        let completed = to_complete.len();
        let parents = self.complete_finished_parents(completed_now);
        match self.persist_with_hook(HookEvent::Complete) {
            Ok(()) => BulkCompleteOutcome::Done {
                completed,
                spawned,
                parents,
            },
            Err(e) => BulkCompleteOutcome::Error(e),
        }
    }

    /// `complete_parent_with_subtasks`: mark done every open task whose
    /// `id:` no open task points at with `p:` any more, starting from the
    /// parents of `completed` and walking up the tree. Runs inside the
    /// caller's undo step. Auto-completed parents don't spawn a recurring
    /// successor. Returns how many tasks it completed.
    fn complete_finished_parents(&mut self, mut completed: Vec<usize>) -> usize {
        if !self.complete_parent_with_subtasks {
            return 0;
        }
        let mut count = 0;
        while let Some(abs) = completed.pop() {
            for id in self.tasks[abs].parents.clone() {
                let open_subtask = self
                    .tasks
                    .iter()
                    .any(|t| !t.done && t.parents.contains(&id));
                if open_subtask {
                    continue;
                }
                for parent in 0..self.tasks.len() {
                    let task = &mut self.tasks[parent];
                    if !task.done
                        && task.id.as_deref() == Some(id.as_str())
                        && task.mark_done(&self.today).is_ok()
                    {
                        count += 1;
                        completed.push(parent);
                    }
                }
            }
        }
        count
    }

    /// Append `text` as a subtask of `parent`: a new task carrying
    /// `p:<id>`, where `<id>` is the parent's `id:`. A parent without one
    /// first gets the smallest positive integer no task uses as an `id:` or
    /// `p:`. Both lines change in one undo step.
    pub fn add_subtask(&mut self, parent: usize, text: &str) -> SubtaskOutcome {
        let text = text.trim();
        if text.is_empty() {
            return SubtaskOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return SubtaskOutcome::Aborted(other),
        }
        let Some(parent_task) = self.tasks.get(parent) else {
            return SubtaskOutcome::OutOfRange;
        };
        let (id, new_parent) = match &parent_task.id {
            Some(id) => (id.clone(), None),
            None => {
                let id = self.unused_id().to_string();
                let raw = format!("{} id:{id}", parent_task.raw.trim_end());
                match todo::parse_line(&raw) {
                    Ok(task) => (id, Some(task)),
                    Err(e) => return SubtaskOutcome::Error(StoreError::Parse(e)),
                }
            }
        };
        let link = format!("p:{id}");
        let child_raw = if text.split_whitespace().any(|tok| tok == link) {
            text.to_string()
        } else {
            format!("{text} {link}")
        };
        let child = match crate::inbox::finalize_line(&child_raw, &self.today) {
            Ok(task) => task,
            Err(e) => return SubtaskOutcome::Error(StoreError::Parse(e)),
        };
        self.push_history();
        let assigned = new_parent.is_some();
        if let Some(task) = new_parent {
            self.tasks[parent] = task;
        }
        self.tasks.push(child);
        let abs = self.tasks.len() - 1;
        match self.persist_with_hook(HookEvent::Create) {
            Ok(()) => SubtaskOutcome::Added { abs, id, assigned },
            Err(e) => SubtaskOutcome::Error(e),
        }
    }

    /// Smallest positive integer that no live task uses as an `id:` or a
    /// `p:`, so a fresh id never adopts an existing orphan `p:` task.
    fn unused_id(&self) -> usize {
        let used: std::collections::HashSet<&str> = self
            .tasks
            .iter()
            .flat_map(|t| t.id.iter().chain(&t.parents))
            .map(String::as_str)
            .collect();
        (1..)
            .find(|n: &usize| !used.contains(n.to_string().as_str()))
            .expect("unbounded range always yields an unused id")
    }

    /// Bulk-delete the given task indices.
    pub fn delete_many(&mut self, indices: &[usize]) -> BulkDeleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return BulkDeleteOutcome::Aborted(other),
        }
        let mut indices: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| i < self.tasks.len())
            .collect();
        if indices.is_empty() {
            return BulkDeleteOutcome::Nothing;
        }
        indices.sort_by(|a, b| b.cmp(a));
        self.push_history();
        let deleted = indices.len();
        for abs in indices {
            self.tasks.remove(abs);
        }
        match self.persist_with_hook(HookEvent::Delete) {
            Ok(()) => BulkDeleteOutcome::Done { deleted },
            Err(e) => BulkDeleteOutcome::Error(e),
        }
    }
}

/// Identity of a recurring task for duplicate-spawn detection: the body with
/// the `due:` token removed and whitespace normalized. Two occurrences of the
/// same recurrence share this identity regardless of due date.
fn recurrence_identity(raw: &str) -> String {
    todo::body_after_priority(raw)
        .split_whitespace()
        .filter(|tok| !tok.starts_with("due:"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Build the raw line for the next occurrence of a recurring task.
///
/// Inputs are the pre-completion `raw`, the pre-completion `due:` value
/// (strict-mode anchor), the parsed `RecSpec`, and `today`. Strict mode anchors
/// on the previous due date when present and parseable, else today + interval.
/// Date overflow returns `None` so the caller skips spawning.
fn build_next_instance(
    raw: &str,
    due: Option<&str>,
    spec: &RecSpec,
    today: &str,
) -> Option<String> {
    use chrono::NaiveDate;
    let today_date = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok()?;
    let anchor = if spec.strict {
        due.and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            .unwrap_or(today_date)
    } else {
        today_date
    };
    let next_due = recurrence::advance(anchor, spec)?;
    let next_due_str = next_due.format("%Y-%m-%d").to_string();

    let body = todo::body_after_priority(raw);

    // Substitute the first `due:` with the new value, drop later `due:` dups.
    let mut out_tokens: Vec<String> = Vec::new();
    let mut due_seen = false;
    for tok in body.split_whitespace() {
        if let Some(rest) = tok.strip_prefix("due:")
            && !rest.is_empty()
        {
            if !due_seen {
                out_tokens.push(format!("due:{next_due_str}"));
                due_seen = true;
            }
            continue;
        }
        out_tokens.push(tok.to_string());
    }
    if !due_seen {
        out_tokens.push(format!("due:{next_due_str}"));
    }

    let prefix = match todo::parse_line(raw).ok().and_then(|t| t.priority) {
        Some(p) => format!("({p}) {today} "),
        None => format!("{today} "),
    };
    Some(format!("{prefix}{}", out_tokens.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::outcome::CompleteOutcome;
    use crate::core::test_support::build_store;
    use crate::hooks::{HookConfig, HookEvent, HookExecution};

    #[test]
    fn generic_hook_covers_all_live_mutations() {
        let generic = std::path::PathBuf::from("/definitely/not/a/generic-hook");
        let mut store = build_store("first\nsecond\n");
        store.set_hooks(HookConfig {
            after_mutation: Some(generic.clone()),
        });

        store.add_finalized("third");
        let report = store.run_pending_hook().expect("create report").report;
        assert_eq!(report.event, HookEvent::Create);
        assert_eq!(report.script, generic);
        assert_eq!(report.execution, HookExecution::SpawnFailed);

        store.append_at(0, "updated");
        let report = store.run_pending_hook().expect("update report").report;
        assert_eq!(report.event, HookEvent::Update);

        store.complete_many(&[0, 1]);
        let report = store.run_pending_hook().expect("complete report").report;
        assert_eq!(report.event, HookEvent::Complete);

        store.toggle_complete(0);
        let report = store.run_pending_hook().expect("uncomplete report").report;
        assert_eq!(report.event, HookEvent::Uncomplete);

        store.delete_many(&[0, 1]);
        let report = store.run_pending_hook().expect("hook run").report;
        assert_eq!(report.event, HookEvent::Delete);
        assert!(store.run_pending_hook().is_none(), "hook runs once");

        store.undo();
        let report = store.run_pending_hook().expect("undo report").report;
        assert_eq!(report.event, HookEvent::Undo);
    }

    #[test]
    fn toggle_complete_marks_pending_task_done() {
        let mut store = build_store("a\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert!(store.tasks()[0].done);
    }

    #[test]
    fn toggle_complete_undoes_done_task() {
        let mut store = build_store("x 2026-05-05 2026-05-01 finish report\n");
        assert!(store.tasks()[0].done);
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Uncompleted { .. }
        ));
        assert!(!store.tasks()[0].done);
        assert_eq!(store.tasks()[0].raw, "2026-05-01 finish report");
    }

    #[test]
    fn toggle_complete_spawns_next_for_strict_monthly() {
        let mut store = build_store("(A) 2026-04-15 Pay rent due:2026-04-15 rec:+1m\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::CompletedSpawned { .. }
        ));
        assert_eq!(store.tasks().len(), 2);
        assert!(store.tasks()[0].done);
        assert!(!store.tasks()[1].done);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-05-15"));
        assert_eq!(store.tasks()[1].rec.as_deref(), Some("+1m"));
        assert_eq!(store.tasks()[1].priority, Some('A'));
    }

    #[test]
    fn toggle_complete_spawns_next_for_normal_weekly_no_due() {
        let mut store = build_store("Water plants rec:1w\n");
        store.set_today("2026-05-09".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-05-16"));
        assert_eq!(store.tasks()[1].rec.as_deref(), Some("1w"));
    }

    #[test]
    fn toggle_complete_clamps_month_end() {
        let mut store = build_store("Pay bill due:2026-01-31 rec:+1m\n");
        store.set_today("2026-01-31".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-02-28"));
    }

    #[test]
    fn toggle_complete_no_rec_does_not_spawn() {
        let mut store = build_store("a\n");
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 1);
    }

    #[test]
    fn toggle_complete_invalid_rec_completes_without_spawn() {
        let mut store = build_store("a rec:bogus\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert_eq!(store.tasks().len(), 1);
        assert!(store.tasks()[0].done);
    }

    #[test]
    fn toggle_complete_strict_with_bad_due_falls_back_to_today() {
        let mut store = build_store("Stretch due:tomorrow rec:+2d\n");
        store.set_today("2026-05-09".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-05-11"));
    }

    #[test]
    fn toggle_complete_undo_rolls_back_completion_and_spawn() {
        let mut store = build_store("Do thing due:2026-05-15 rec:+1w\n");
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        store.undo();
        assert_eq!(store.tasks().len(), 1);
        assert!(!store.tasks()[0].done);
    }

    #[test]
    fn toggle_complete_does_not_respawn_when_live_successor_exists() {
        let mut store = build_store("Water plants due:2026-05-15 rec:1d\n");
        store.set_today("2026-05-15".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        assert!(!store.tasks()[0].done);
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert_eq!(store.tasks().len(), 2);
    }

    #[test]
    fn toggle_complete_drops_duplicate_due_tokens_in_spawn() {
        let mut store = build_store("Bug due:2026-05-15 due:2026-09-09 rec:+1d\n");
        store.toggle_complete(0);
        let next_raw = &store.tasks()[1].raw;
        assert_eq!(next_raw.matches("due:").count(), 1);
        assert!(next_raw.contains("due:2026-05-16"));
    }

    #[test]
    fn add_line_runs_natural_language() {
        let mut store = build_store("");
        assert!(matches!(
            store.add_line("Buy milk tomorrow"),
            AddOutcome::Added { .. }
        ));
        assert_eq!(store.tasks().len(), 1);
        assert!(store.tasks()[0].raw.contains("Buy milk"));
        // build_store today = 2026-05-06.
        assert_eq!(store.tasks()[0].due.as_deref(), Some("2026-05-07"));
    }

    #[test]
    fn add_finalized_does_not_reinterpret_prose() {
        let mut store = build_store("");
        store.add_finalized("Buy milk tomorrow");
        assert_eq!(store.tasks().len(), 1);
        // No NL pass: "tomorrow" stays literal, no due assigned.
        assert!(store.tasks()[0].due.is_none());
    }

    #[test]
    fn set_priority_and_depri() {
        let mut store = build_store("buy milk\n");
        assert!(matches!(
            store.set_priority_at(0, Some('A')),
            PriorityOutcome::Changed {
                priority: Some('A'),
                ..
            }
        ));
        assert_eq!(store.tasks()[0].priority, Some('A'));
        store.set_priority_at(0, None);
        assert_eq!(store.tasks()[0].priority, None);
    }

    #[test]
    fn move_task_persists_and_undoes() {
        let mut store = build_store("first\nsecond\nthird\n");
        assert!(matches!(
            store.move_tasks(&[(1, 2), (0, 1)]),
            MoveOutcome::Moved
        ));
        assert_eq!(
            store
                .tasks()
                .iter()
                .map(|task| task.raw.as_str())
                .collect::<Vec<_>>(),
            ["third", "first", "second"]
        );
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            "third\nfirst\nsecond\n"
        );
        store.undo();
        assert_eq!(
            store
                .tasks()
                .iter()
                .map(|task| task.raw.as_str())
                .collect::<Vec<_>>(),
            ["first", "second", "third"]
        );
    }

    #[test]
    fn move_tasks_rolls_back_when_persist_fails() {
        let mut store = build_store("first\nsecond\n");
        let tmp_path = store.file_path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp_path);
        let _ = std::fs::remove_dir_all(&tmp_path);
        std::fs::create_dir(&tmp_path).expect("create blocking temp directory");
        let history_len = store.history.len();

        assert!(matches!(store.move_tasks(&[(0, 1)]), MoveOutcome::Error(_)));
        assert_eq!(
            store
                .tasks()
                .iter()
                .map(|task| task.raw.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert_eq!(store.history.len(), history_len);
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            "first\nsecond\n"
        );

        std::fs::remove_dir(&tmp_path).expect("remove blocking temp directory");
    }

    #[test]
    fn move_tasks_aborts_after_external_edit() {
        let mut store = build_store("first\nsecond\n");
        std::fs::write(&store.file_path, "external\nfirst\nsecond\n")
            .expect("write external change");

        assert!(matches!(
            store.move_tasks(&[(0, 1)]),
            MoveOutcome::Aborted(Reconcile::Reloaded)
        ));
        assert_eq!(
            store
                .tasks()
                .iter()
                .map(|task| task.raw.as_str())
                .collect::<Vec<_>>(),
            ["external", "first", "second"]
        );
    }

    #[test]
    fn append_and_prepend_and_replace() {
        let mut store = build_store("(A) 2026-05-01 do thing\n");
        store.append_at(0, "+work");
        assert!(store.tasks()[0].projects.contains(&"work".to_string()));
        store.prepend_at(0, "URGENT");
        // Prepend lands after the priority + creation date.
        assert!(store.tasks()[0].raw.starts_with("(A) 2026-05-01 URGENT"));
        store.edit_line(0, "completely new");
        assert_eq!(store.tasks()[0].raw, "completely new");
    }

    #[test]
    fn remove_term_removes_token_or_reports_missing() {
        let mut store = build_store("call mom +family @phone\n");
        assert!(matches!(
            store.remove_term_at(0, "+family"),
            EditOutcome::Saved { .. }
        ));
        assert!(!store.tasks()[0].projects.contains(&"family".to_string()));
        assert!(matches!(
            store.remove_term_at(0, "+nope"),
            EditOutcome::TermNotFound
        ));
    }

    #[test]
    fn add_project_clean_and_invalid() {
        let mut store = build_store("a\n");
        assert!(matches!(
            store.add_project(0, "health"),
            TagOutcome::Added { .. }
        ));
        assert_eq!(store.tasks()[0].projects, vec!["health"]);
        assert!(matches!(
            store.add_project(0, "two words"),
            TagOutcome::InvalidName
        ));
        assert!(matches!(
            store.add_project(0, "health"),
            TagOutcome::Unchanged
        ));
    }

    #[test]
    fn complete_many_marks_and_spawns() {
        let mut store = build_store("a\nPay rent due:2026-04-15 rec:+1m\nb\nWater plants rec:1w\n");
        store.set_today("2026-05-09".to_string());
        let out = store.complete_many(&[1, 3]);
        assert!(matches!(
            out,
            BulkCompleteOutcome::Done {
                completed: 2,
                spawned: 2,
                parents: 0
            }
        ));
        assert_eq!(store.tasks().len(), 6);
        assert!(store.tasks()[1].done);
        assert_eq!(store.tasks()[2].due.as_deref(), Some("2026-05-15"));
        assert_eq!(store.tasks()[3].raw, "b");
        assert!(store.tasks()[4].done);
        assert_eq!(store.tasks()[5].due.as_deref(), Some("2026-05-16"));
    }

    #[test]
    fn complete_many_skips_already_done() {
        let mut store = build_store("a\nx 2026-05-05 2026-05-01 b\nc\n");
        store.complete_many(&[0, 1, 2]);
        assert!(store.tasks()[0].done);
        assert_eq!(store.tasks()[1].done_date.as_deref(), Some("2026-05-05"));
        assert!(store.tasks()[2].done);
    }

    #[test]
    fn add_subtask_assigns_smallest_unused_id_and_links_child() {
        // 1 is taken by an `id:`, 2 only by an orphan `p:`; 3 is free.
        let mut store = build_store("ship id:1\nwrite docs p:2\nplan trip\n");
        let out = store.add_subtask(2, "book hotel");
        let SubtaskOutcome::Added { abs, id, assigned } = out else {
            panic!("expected Added, got {out:?}");
        };
        assert_eq!((abs, id.as_str(), assigned), (3, "3", true));
        assert_eq!(store.tasks()[2].raw, "plan trip id:3");
        assert_eq!(store.tasks()[3].raw, "2026-05-06 book hotel p:3");
        assert_eq!(store.tasks()[3].parents, ["3"]);
    }

    #[test]
    fn add_subtask_reuses_existing_id_and_is_one_undo_step() {
        let mut store = build_store("ship id:rel\nplan trip\n");
        let out = store.add_subtask(0, "tag build p:rel");
        assert!(matches!(
            out,
            SubtaskOutcome::Added {
                assigned: false,
                ..
            }
        ));
        // An explicit `p:<id>` in the text isn't doubled.
        assert_eq!(store.tasks()[2].raw, "2026-05-06 tag build p:rel");

        store.add_subtask(1, "book hotel");
        assert_eq!(store.tasks()[1].raw, "plan trip id:1");
        assert_eq!(store.tasks().len(), 4);
        store.undo();
        assert_eq!(store.tasks()[1].raw, "plan trip");
        assert_eq!(store.tasks().len(), 3);
    }

    #[test]
    fn add_subtask_rejects_empty_text_and_bad_parent() {
        let mut store = build_store("ship\n");
        assert!(matches!(store.add_subtask(0, "  "), SubtaskOutcome::Empty));
        assert!(matches!(
            store.add_subtask(5, "child"),
            SubtaskOutcome::OutOfRange
        ));
        assert_eq!(store.tasks()[0].raw, "ship");
    }

    #[test]
    fn completing_last_subtask_leaves_parent_open_by_default() {
        let mut store = build_store("ship id:1\ndocs p:1\n");
        assert!(matches!(
            store.toggle_complete(1),
            CompleteOutcome::Completed { parents: 0, .. }
        ));
        assert!(!store.tasks()[0].done);
    }

    #[test]
    fn completing_last_subtask_completes_parent_chain_in_one_undo_step() {
        let mut store = build_store("root id:1\nship id:2 p:1\ndocs p:2\ntag p:2\n");
        store.set_complete_parent_with_subtasks(true);
        store.toggle_complete(2);
        assert!(!store.tasks()[1].done, "tag is still open");
        assert!(matches!(
            store.toggle_complete(3),
            CompleteOutcome::Completed { parents: 2, .. }
        ));
        assert!(store.tasks()[1].done && store.tasks()[0].done);
        store.undo();
        assert!(store.tasks()[2].done, "only the last x is undone");
        assert!(!store.tasks()[3].done && !store.tasks()[1].done && !store.tasks()[0].done);
    }

    #[test]
    fn recurring_subtask_successor_keeps_parent_open() {
        let mut store = build_store("ship id:1\nwater rec:1w p:1\n");
        store.set_complete_parent_with_subtasks(true);
        store.toggle_complete(1);
        assert!(!store.tasks()[0].done);
    }

    #[test]
    fn bulk_complete_cascades_after_spawn_shift() {
        let mut store = build_store("water rec:1w\nship id:1\ndocs p:1\ntag p:1\n");
        store.set_complete_parent_with_subtasks(true);
        let out = store.complete_many(&[0, 2, 3]);
        assert!(matches!(
            out,
            BulkCompleteOutcome::Done {
                completed: 3,
                spawned: 1,
                parents: 1
            }
        ));
        assert!(store.tasks()[2].done, "ship moved down by the spawn");
    }

    #[test]
    fn parent_cascade_survives_a_cycle() {
        let mut store = build_store("a id:1 p:2\nb id:2 p:1\n");
        store.set_complete_parent_with_subtasks(true);
        store.toggle_complete(0);
        assert!(store.tasks()[0].done && store.tasks()[1].done);
    }

    #[test]
    fn delete_many_removes_all() {
        let mut store = build_store("a\nb\nc\nd\n");
        assert!(matches!(
            store.delete_many(&[1, 3]),
            BulkDeleteOutcome::Done { deleted: 2 }
        ));
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.tasks()[0].raw, "a");
        assert_eq!(store.tasks()[1].raw, "c");
    }
}
