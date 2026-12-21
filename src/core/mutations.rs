use super::Store;
use super::outcome::{
    AddOutcome, BulkCompleteOutcome, BulkDeleteOutcome, BulkUpdateOutcome, CompleteOutcome,
    DeleteOutcome, EditOutcome, MoveOutcome, PriorityOutcome, Reconcile, ReplaceOutcome,
    StoreError, SubtaskOutcome, TagOutcome,
};
use crate::core::outcome::RenameOutcome;
use crate::hooks::HookEvent;
use crate::recurrence::{self, RecSpec};
use crate::todo::{self, TagError, Task};

impl Store {
    pub fn toggle_complete(&mut self, abs: usize) -> CompleteOutcome {
        self.toggle_complete_with_status(abs, None)
    }

    /// [`Store::toggle_complete`] that also rewrites the `status:` tag in the
    /// same edit (one undo step): `Some(Some(v))` sets `status:v`,
    /// `Some(None)` removes it, `None` leaves it alone. Keeps a configured
    /// `done_status` column and completion in sync.
    pub fn toggle_complete_with_status(
        &mut self,
        abs: usize,
        status: Option<Option<&str>>,
    ) -> CompleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return CompleteOutcome::Aborted(other),
        }
        let Some(t) = self.tasks.get(abs) else {
            return CompleteOutcome::OutOfRange;
        };
        let was_done = t.done;
        // The recurring successor, decided up front so the parent cascade
        // (and the before hook) know about it.
        let successor = if was_done {
            None
        } else {
            self.next_successor(abs, &[abs], &[]).map(|(_, task)| task)
        };
        // A recurring subtask's successor still counts as an open subtask.
        let parents = if was_done {
            Vec::new()
        } else {
            let spawning: Vec<&[String]> = successor.iter().map(|s| &s.parents[..]).collect();
            self.cascading_parents(&[abs], &spawning)
        };

        let event = if was_done {
            HookEvent::Uncomplete
        } else {
            HookEvent::Complete
        };
        let affected = std::iter::once(abs)
            .chain(parents.iter().copied())
            .map(|i| self.tasks[i].raw.as_str());
        if let Err(e) = self.pre_commit(event, affected) {
            return CompleteOutcome::Error(e);
        }
        let committed = self.commit(event, |store| {
            if was_done {
                store.tasks[abs].unmark_done()
            } else {
                store.tasks[abs].mark_done(&store.today)
            }
            .map_err(StoreError::Parse)?;
            if let Some(value) = status {
                let raw = todo::set_kv(&store.tasks[abs].raw, "status", value);
                store.tasks[abs] =
                    todo::parse_line(&todo::single_line(&raw)).map_err(StoreError::Parse)?;
            }
            store.mark_rewritten(abs);
            let spawned = successor.map(|task| {
                store.tasks.insert(abs + 1, task);
                abs + 1
            });
            let shift = usize::from(spawned.is_some());
            // Parents completed by the cascade land in the same column
            // the completed task was moved to (the `done_status`).
            let parent_status = if was_done { None } else { status.flatten() };
            let parents = store.complete_parents(
                parents.iter().map(|&p| p + shift * usize::from(p > abs)),
                parent_status,
            );
            Ok((spawned, parents))
        });
        match committed {
            Ok((_, _)) if was_done => CompleteOutcome::Uncompleted { abs },
            Ok((Some(next), parents)) => CompleteOutcome::CompletedSpawned { abs, next, parents },
            Ok((None, parents)) => CompleteOutcome::Completed { abs, parents },
            Err(StoreError::Stale(r)) => CompleteOutcome::Aborted(r),
            Err(e) => CompleteOutcome::Error(e),
        }
    }

    /// Set (`Some`) or remove (`None`) a task's `status:` tag in place.
    pub fn set_status_at(&mut self, abs: usize, status: Option<&str>) -> EditOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        let new_raw = todo::set_kv(&self.tasks[abs].raw, "status", status);
        self.rewrite_raw(abs, &new_raw)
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
        if self.tasks[abs].done {
            return PriorityOutcome::TaskDone;
        }
        if let Err(e) = self.pre_commit(HookEvent::Update, [self.tasks[abs].raw.as_str()]) {
            return PriorityOutcome::Error(e);
        }
        let committed = self.commit(HookEvent::Update, |store| {
            store.tasks[abs]
                .set_priority(priority)
                .map_err(StoreError::Parse)?;
            store.mark_rewritten(abs);
            Ok(())
        });
        match committed {
            Ok(()) => PriorityOutcome::Changed { abs, priority },
            Err(StoreError::Stale(r)) => PriorityOutcome::Aborted(r),
            Err(e) => PriorityOutcome::Error(e),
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
        let moved = swaps.iter().map(|&(abs, _)| self.tasks[abs].raw.as_str());
        if let Err(e) = self.pre_commit(HookEvent::Update, moved) {
            return MoveOutcome::Error(e);
        }
        let committed = self.commit(HookEvent::Update, |store| {
            for &(abs, target) in swaps {
                store.tasks.swap(abs, target);
            }
            Ok(())
        });
        match committed {
            Ok(()) => MoveOutcome::Moved,
            Err(StoreError::Stale(r)) => MoveOutcome::Aborted(r),
            Err(e) => MoveOutcome::Error(e),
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
        if let Err(e) = self.pre_commit(HookEvent::Delete, [self.tasks[abs].raw.as_str()]) {
            return DeleteOutcome::Error(e);
        }
        let committed = self.commit(HookEvent::Delete, |store| {
            store.tasks.remove(abs);
            Ok(())
        });
        match committed {
            Ok(()) => DeleteOutcome::Deleted { abs },
            Err(StoreError::Stale(r)) => DeleteOutcome::Aborted(r),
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
        let text = todo::single_line(text);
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
                if let Err(e) = self.pre_commit(HookEvent::Create, [task.raw.as_str()]) {
                    return AddOutcome::Error(e);
                }
                let committed = self.commit(HookEvent::Create, |store| {
                    store.tasks.push(task);
                    Ok(store.tasks.len() - 1)
                });
                match committed {
                    Ok(abs) => AddOutcome::Added { abs },
                    Err(StoreError::Stale(r)) => AddOutcome::Aborted(r),
                    Err(e) => AddOutcome::Error(e),
                }
            }
            Err(e) => AddOutcome::Error(StoreError::Parse(e)),
        }
    }

    /// Replace an entire task line (CLI `replace`, TUI edit save).
    pub fn edit_line(&mut self, abs: usize, text: &str) -> EditOutcome {
        let text = todo::single_line(text);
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
        let text = todo::single_line(text);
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
        let text = todo::single_line(text);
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

    /// Parse `new_raw` and replace the task at `abs` with it as one undo
    /// step. Caller is responsible for reconcile + bounds checks. Control
    /// characters in `new_raw` become spaces, so the task stays one line.
    fn rewrite_raw(&mut self, abs: usize, new_raw: &str) -> EditOutcome {
        match todo::parse_line(&todo::single_line(new_raw)) {
            Ok(task) => {
                if let Err(e) = self.pre_commit(HookEvent::Update, [self.tasks[abs].raw.as_str()]) {
                    return EditOutcome::Error(e);
                }
                let committed = self.commit(HookEvent::Update, |store| {
                    store.tasks[abs] = task;
                    store.mark_rewritten(abs);
                    Ok(())
                });
                match committed {
                    Ok(()) => EditOutcome::Saved { abs },
                    Err(StoreError::Stale(r)) => EditOutcome::Aborted(r),
                    Err(e) => EditOutcome::Error(e),
                }
            }
            Err(e) => EditOutcome::Error(StoreError::Parse(e)),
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
        let affected = to_rename.iter().map(|&i| self.tasks[i].raw.as_str());
        if let Err(e) = self.pre_commit(HookEvent::Update, affected) {
            return RenameOutcome::Error(e);
        }
        let committed = self.commit(HookEvent::Update, |store| {
            let mut renamed = 0;
            for abs in to_rename {
                if store.tasks[abs]
                    .rename_project(name, new_name)
                    .map_err(StoreError::Tag)?
                {
                    renamed += 1;
                    store.mark_rewritten(abs);
                }
            }
            Ok(renamed)
        });
        match committed {
            Ok(renamed) => RenameOutcome::Done { renamed },
            Err(StoreError::Stale(r)) => RenameOutcome::Aborted(r),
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
        let affected = to_rename.iter().map(|&i| self.tasks[i].raw.as_str());
        if let Err(e) = self.pre_commit(HookEvent::Update, affected) {
            return RenameOutcome::Error(e);
        }
        let committed = self.commit(HookEvent::Update, |store| {
            let mut renamed = 0;
            for abs in to_rename {
                if store.tasks[abs]
                    .rename_context(name, new_name)
                    .map_err(StoreError::Tag)?
                {
                    renamed += 1;
                    store.mark_rewritten(abs);
                }
            }
            Ok(renamed)
        });
        match committed {
            Ok(renamed) => RenameOutcome::Done { renamed },
            Err(StoreError::Stale(r)) => RenameOutcome::Aborted(r),
            Err(e) => RenameOutcome::Error(e),
        }
    }

    /// Add `+name` to the task, or remove it when already present.
    pub fn toggle_project(&mut self, abs: usize, name: &str) -> TagOutcome {
        self.toggle_tag(abs, name, true)
    }

    /// Add `@name` to the task, or remove it when already present.
    pub fn toggle_context(&mut self, abs: usize, name: &str) -> TagOutcome {
        self.toggle_tag(abs, name, false)
    }

    fn toggle_tag(&mut self, abs: usize, name: &str, project: bool) -> TagOutcome {
        let name = name.trim();
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return TagOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return TagOutcome::OutOfRange;
        }
        let tags = if project {
            &self.tasks[abs].projects
        } else {
            &self.tasks[abs].contexts
        };
        let has = tags.iter().any(|t| t == name);
        let mut task = self.tasks[abs].clone();
        let result = match (project, has) {
            (true, true) => task.remove_project(name),
            (true, false) => task.add_project(name),
            (false, true) => task.remove_context(name),
            (false, false) => task.add_context(name),
        };
        match result {
            Ok(_) => {
                if let Err(e) = self.pre_commit(HookEvent::Update, [self.tasks[abs].raw.as_str()]) {
                    return TagOutcome::Error(e);
                }
                let committed = self.commit(HookEvent::Update, |store| {
                    store.tasks[abs] = task;
                    store.mark_rewritten(abs);
                    Ok(())
                });
                match committed {
                    Ok(()) if has => TagOutcome::Removed {
                        abs,
                        name: name.to_string(),
                    },
                    Ok(()) => TagOutcome::Added {
                        abs,
                        name: name.to_string(),
                    },
                    Err(StoreError::Stale(r)) => TagOutcome::Aborted(r),
                    Err(e) => TagOutcome::Error(e),
                }
            }
            Err(TagError::Invalid) => TagOutcome::InvalidName,
            Err(TagError::Parse(e)) => TagOutcome::Error(StoreError::Parse(e)),
        }
    }

    /// Bulk-complete the given task indices, spawning recurring successors.
    /// Indices that are out of range or already done are skipped. With a
    /// `done_status`, each completed task also gets `status:<done_status>`.
    pub fn complete_many(
        &mut self,
        indices: &[usize],
        done_status: Option<&str>,
    ) -> BulkCompleteOutcome {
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
        // Decide every line the completion touches before the before hook
        // runs: the recurring successors and the parent cascade. Like
        // `toggle_complete`, a successor already live (or already spawned
        // by another task of this batch) isn't spawned again. When two
        // tasks of the batch would spawn the same successor (an occurrence
        // and its live successor), the newest occurrence claims it, as
        // completing them one at a time would: so go latest due first.
        let mut newest_first = to_complete.clone();
        newest_first.sort_by(|&a, &b| {
            let key = |i: usize| {
                let t = &self.tasks[i];
                (t.due.as_deref(), t.due_time.as_deref(), i)
            };
            key(b).cmp(&key(a))
        });
        let mut spawns: Vec<(usize, todo::Task)> = Vec::new();
        let mut spawned_ids: Vec<String> = Vec::new();
        for abs in newest_first {
            if let Some((identity, task)) = self.next_successor(abs, &to_complete, &spawned_ids) {
                spawned_ids.push(identity);
                spawns.push((abs, task));
            }
        }
        let spawning: Vec<&[String]> = spawns.iter().map(|(_, s)| &s.parents[..]).collect();
        let parents = self.cascading_parents(&to_complete, &spawning);
        let affected = to_complete
            .iter()
            .chain(&parents)
            .map(|&i| self.tasks[i].raw.as_str());
        if let Err(e) = self.pre_commit(HookEvent::Complete, affected) {
            return BulkCompleteOutcome::Error(e);
        }
        let committed = self.commit(HookEvent::Complete, |store| {
            for &abs in &to_complete {
                // `mark_done` only fails if the rewritten line won't parse;
                // the task is then left as-is, like before.
                if store.tasks[abs].mark_done(&store.today).is_ok() {
                    set_done_status(&mut store.tasks[abs], done_status);
                    store.mark_rewritten(abs);
                }
            }
            // Where each parent sits once the spawns are in: shifted by one
            // for every successor inserted above it.
            let shifted: Vec<usize> = parents
                .iter()
                .map(|&p| p + spawns.iter().filter(|(s, _)| *s < p).count())
                .collect();
            // Insert spawns at original_abs+1, descending, so later inserts
            // can't shift earlier indices.
            let mut spawns = spawns;
            spawns.sort_by_key(|s| std::cmp::Reverse(s.0));
            let spawned = spawns.len();
            for (abs, parsed) in spawns {
                store.tasks.insert(abs + 1, parsed);
            }
            let parents = store.complete_parents(shifted, done_status);
            Ok((spawned, parents))
        });
        match committed {
            Ok((spawned, parents)) => BulkCompleteOutcome::Done {
                completed: to_complete.len(),
                spawned,
                parents,
            },
            Err(StoreError::Stale(r)) => BulkCompleteOutcome::Aborted(r),
            Err(e) => BulkCompleteOutcome::Error(e),
        }
    }

    /// The successor that completing the recurring task at `abs` spawns,
    /// with its recurrence identity. `None` when the task doesn't recur, the
    /// next date overflows, or that occurrence is already live: a single
    /// occurrence yields at most one live successor. `completing` are the
    /// tasks this mutation marks done (no longer live), `spawning` the
    /// identities of successors it already inserts.
    fn next_successor(
        &self,
        abs: usize,
        completing: &[usize],
        spawning: &[String],
    ) -> Option<(String, Task)> {
        let t = &self.tasks[abs];
        let spec = t.rec.as_deref().and_then(recurrence::parse_rec_spec)?;
        let next_raw = build_next_instance(
            &t.raw,
            t.due.as_deref(),
            t.due_time.as_deref(),
            &spec,
            &self.today,
        )?;
        let identity = recurrence_identity(&next_raw);
        let already_live = spawning.contains(&identity)
            || self.tasks.iter().enumerate().any(|(i, t)| {
                !t.done && !completing.contains(&i) && recurrence_identity(&t.raw) == identity
            });
        if already_live {
            return None;
        }
        let task = todo::parse_line(&next_raw).ok()?;
        Some((identity, task))
    }

    /// `complete_parent_with_subtasks`: the open tasks that completing
    /// `completing` finishes, walking up the tree: a parent is finished once
    /// no open task points at its `id:` with `p:`. `spawning` holds the `p:`
    /// lists of the recurring successors about to be inserted, which count as
    /// open subtasks. Indices are into the current task list, in cascade
    /// order. Empty when the setting is off.
    fn cascading_parents(&self, completing: &[usize], spawning: &[&[String]]) -> Vec<usize> {
        if !self.complete_parent_with_subtasks {
            return Vec::new();
        }
        let mut done: Vec<bool> = self.tasks.iter().map(|t| t.done).collect();
        for &abs in completing {
            done[abs] = true;
        }
        let mut parents = Vec::new();
        let mut queue = completing.to_vec();
        while let Some(abs) = queue.pop() {
            for id in &self.tasks[abs].parents {
                let open_subtask = spawning.iter().any(|p| p.contains(id))
                    || self
                        .tasks
                        .iter()
                        .zip(&done)
                        .any(|(t, &d)| !d && t.parents.contains(id));
                if open_subtask {
                    continue;
                }
                for (parent, task) in self.tasks.iter().enumerate() {
                    if !done[parent] && task.id.as_deref() == Some(id.as_str()) {
                        done[parent] = true;
                        parents.push(parent);
                        queue.push(parent);
                    }
                }
            }
        }
        parents
    }

    /// Mark done the parents `cascading_parents` picked (already shifted past
    /// any inserted successors), inside the caller's undo step, moving each
    /// to `done_status` when one is given. Auto-completed parents don't spawn
    /// a recurring successor. Returns how many it completed.
    fn complete_parents(
        &mut self,
        parents: impl IntoIterator<Item = usize>,
        done_status: Option<&str>,
    ) -> usize {
        let mut count = 0;
        for abs in parents {
            if self.tasks[abs].mark_done(&self.today).is_ok() {
                set_done_status(&mut self.tasks[abs], done_status);
                self.mark_rewritten(abs);
                count += 1;
            }
        }
        count
    }

    /// Append `text` as a subtask of `parent`: a new task carrying
    /// `p:<id>`, where `<id>` is the parent's `id:`. A parent without one
    /// first gets the smallest positive integer no task uses as an `id:` or
    /// `p:`. Both lines change in one undo step.
    pub fn add_subtask(&mut self, parent: usize, text: &str) -> SubtaskOutcome {
        let text = todo::single_line(text);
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
        let assigned = new_parent.is_some();
        let touched_parent = assigned.then_some(self.tasks[parent].raw.as_str());
        let affected = std::iter::once(child.raw.as_str()).chain(touched_parent);
        if let Err(e) = self.pre_commit(HookEvent::Create, affected) {
            return SubtaskOutcome::Error(e);
        }
        let committed = self.commit(HookEvent::Create, |store| {
            if let Some(task) = new_parent {
                store.tasks[parent] = task;
                store.mark_rewritten(parent);
            }
            store.tasks.push(child);
            Ok(store.tasks.len() - 1)
        });
        match committed {
            Ok(abs) => SubtaskOutcome::Added { abs, id, assigned },
            Err(StoreError::Stale(r)) => SubtaskOutcome::Aborted(r),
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
        let affected = indices.iter().map(|&i| self.tasks[i].raw.as_str());
        if let Err(e) = self.pre_commit(HookEvent::Delete, affected) {
            return BulkDeleteOutcome::Error(e);
        }
        let deleted = indices.len();
        let committed = self.commit(HookEvent::Delete, |store| {
            for abs in indices {
                store.tasks.remove(abs);
            }
            Ok(())
        });
        match committed {
            Ok(()) => BulkDeleteOutcome::Done { deleted },
            Err(StoreError::Stale(r)) => BulkDeleteOutcome::Aborted(r),
            Err(e) => BulkDeleteOutcome::Error(e),
        }
    }

    /// Replace the whole live list in one atomic write (CLI `sync-vdir`), as
    /// one undo step. The `before_mutation` hook sees the lines that change
    /// (each removed or rewritten line, then each new one) and can veto the
    /// whole replacement, leaving memory and disk untouched. Imported lines
    /// are written as given: no `updated:` stamp, so a synced line keeps
    /// matching its counterpart on the other side.
    pub fn replace_all(&mut self, tasks: Vec<Task>) -> ReplaceOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return ReplaceOutcome::Aborted(other),
        }
        // Imported lines stay single lines too.
        let tasks = match tasks
            .into_iter()
            .map(|t| match todo::single_line(&t.raw) {
                std::borrow::Cow::Borrowed(_) => Ok(t),
                std::borrow::Cow::Owned(raw) => todo::parse_line(&raw),
            })
            .collect::<Result<Vec<Task>, _>>()
        {
            Ok(tasks) => tasks,
            Err(e) => return ReplaceOutcome::Error(StoreError::Parse(e)),
        };
        let old: std::collections::HashSet<&str> =
            self.tasks.iter().map(|t| t.raw.as_str()).collect();
        let new: std::collections::HashSet<&str> = tasks.iter().map(|t| t.raw.as_str()).collect();
        let affected = self
            .tasks
            .iter()
            .map(|t| t.raw.as_str())
            .filter(|r| !new.contains(r))
            .chain(
                tasks
                    .iter()
                    .map(|t| t.raw.as_str())
                    .filter(|r| !old.contains(r)),
            );
        if let Err(e) = self.pre_commit(HookEvent::Update, affected) {
            return ReplaceOutcome::Error(e);
        }
        let committed = self.commit(HookEvent::Update, |store| {
            store.tasks = tasks;
            Ok(())
        });
        match committed {
            Ok(()) => ReplaceOutcome::Replaced,
            Err(StoreError::Stale(r)) => ReplaceOutcome::Aborted(r),
            Err(e) => ReplaceOutcome::Error(e),
        }
    }

    /// Apply `edit` to each task in `indices` as one undo step (Visual-mode
    /// `+`, `c`, `p`, `r`, `#`). Edits run on copies: if any is rejected,
    /// nothing is written. Tasks whose line comes out unchanged don't count;
    /// when none change, no history entry is recorded.
    pub fn update_many<F>(&mut self, indices: &[usize], mut edit: F) -> BulkUpdateOutcome
    where
        F: FnMut(&mut todo::Task) -> Result<(), TagError>,
    {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return BulkUpdateOutcome::Aborted(other),
        }
        let mut updated = Vec::new();
        for &abs in indices.iter().filter(|&&i| i < self.tasks.len()) {
            let mut task = self.tasks[abs].clone();
            match edit(&mut task) {
                Ok(()) if task.raw != self.tasks[abs].raw => updated.push((abs, task)),
                Ok(()) => {}
                Err(TagError::Invalid) => return BulkUpdateOutcome::InvalidName,
                Err(TagError::Parse(e)) => return BulkUpdateOutcome::Error(StoreError::Parse(e)),
            }
        }
        if updated.is_empty() {
            return BulkUpdateOutcome::Unchanged;
        }
        let before = updated.iter().map(|(abs, _)| self.tasks[*abs].raw.as_str());
        if let Err(e) = self.pre_commit(HookEvent::Update, before) {
            return BulkUpdateOutcome::Error(e);
        }
        let changed = updated.len();
        let committed = self.commit(HookEvent::Update, |store| {
            for (abs, task) in updated {
                store.tasks[abs] = task;
                store.mark_rewritten(abs);
            }
            Ok(())
        });
        match committed {
            Ok(()) => BulkUpdateOutcome::Done { changed },
            Err(StoreError::Stale(r)) => BulkUpdateOutcome::Aborted(r),
            Err(e) => BulkUpdateOutcome::Error(e),
        }
    }

    /// Stamp the existing line at `abs` as just rewritten. With
    /// `track_updated` on, its `updated:` tags collapse into one
    /// `updated:<today>` (the first one is replaced in place, otherwise the
    /// tag is appended). Every mutation that rewrites an existing line calls
    /// this after the undo snapshot is taken, so undo restores the line
    /// byte-for-byte; creation and archive moves never do.
    pub(crate) fn mark_rewritten(&mut self, abs: usize) {
        if !self.track_updated {
            return;
        }
        let stamped = stamp_updated(&self.tasks[abs].raw, &self.today);
        if let Ok(task) = todo::parse_line(&stamped) {
            self.tasks[abs] = task;
        }
    }
}

/// `raw` with exactly one `updated:<today>` tag. Spacing elsewhere is kept.
fn stamp_updated(raw: &str, today: &str) -> String {
    let tag = format!("updated:{today}");
    let mut stamped = false;
    let parts: Vec<&str> = raw
        .split(' ')
        .filter_map(|part| {
            if !part.starts_with("updated:") {
                Some(part)
            } else if stamped {
                None
            } else {
                stamped = true;
                Some(tag.as_str())
            }
        })
        .collect();
    let mut out = parts.join(" ");
    if !stamped {
        out.truncate(out.trim_end().len());
        out.push(' ');
        out.push_str(&tag);
    }
    out
}

/// Set `status:<done_status>` on a just-completed task; no-op without one.
fn set_done_status(task: &mut todo::Task, done_status: Option<&str>) {
    let Some(status) = done_status else {
        return;
    };
    let raw = todo::set_kv(&task.raw, "status", Some(status));
    if let Ok(parsed) = todo::parse_line(&todo::single_line(&raw)) {
        *task = parsed;
    }
}

/// Identity of a recurring task for duplicate-spawn detection: the body with
/// the `due:`, `t:`, `status:` and `updated:` tokens removed and whitespace
/// normalized. Two occurrences of the same recurrence share this identity
/// regardless of their due and threshold dates, the board column the live
/// one sits in, or when it was last rewritten (successors are spawned
/// without `status:` and `updated:`).
fn recurrence_identity(raw: &str) -> String {
    todo::body_after_priority(raw)
        .split_whitespace()
        .filter(|tok| {
            !["due:", "t:", "status:", "updated:"]
                .iter()
                .any(|key| tok.starts_with(key))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Build the raw line for the next occurrence of a recurring task.
///
/// Inputs are the pre-completion `raw`, the pre-completion `due:` value
/// (strict-mode anchor) and its time, the parsed `RecSpec`, and `today`.
/// Strict mode anchors on the previous due date when present and parseable,
/// else today + interval. A `due:` time carries over to the next instance.
///
/// An absolute `t:YYYY-MM-DD` threshold moves with the task: with a parseable
/// `due:` it keeps its gap to the due date; without one it advances by the
/// interval itself, from the old threshold (strict) or from today. Relative
/// thresholds (`t:-3d`) already follow `due:` and are copied verbatim.
/// Date overflow returns `None` so the caller skips spawning.
fn build_next_instance(
    raw: &str,
    due: Option<&str>,
    due_time: Option<&str>,
    spec: &RecSpec,
    today: &str,
) -> Option<String> {
    use chrono::NaiveDate;
    let today_date = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok()?;
    let due_date = due.and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
    let anchor = if spec.strict {
        due_date.unwrap_or(today_date)
    } else {
        today_date
    };
    let next_due = recurrence::advance(anchor, spec)?;
    let next_due_str = todo::join_due(&next_due.format("%Y-%m-%d").to_string(), due_time);

    let body = todo::body_after_priority(raw);

    // The task's threshold is its first `t:` value; only an absolute one moves.
    let threshold = body
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("t:").filter(|v| !v.is_empty()));
    let next_threshold = match threshold.and_then(|v| NaiveDate::parse_from_str(v, "%Y-%m-%d").ok())
    {
        Some(t) => Some(match due_date {
            Some(d) => next_due.checked_add_signed(t.signed_duration_since(d))?,
            None => recurrence::advance(if spec.strict { t } else { today_date }, spec)?,
        }),
        None => None,
    };

    // Substitute the first `due:` with the new value, drop later `due:` dups,
    // and replace the threshold token when it moved. The successor is a new
    // task, so it doesn't inherit `updated:`. The `status:` tag is dropped
    // too: the next instance starts like a new task (default column), never
    // in the column the finished one left from.
    let mut out_tokens: Vec<String> = Vec::new();
    let mut due_seen = false;
    let mut threshold_seen = false;
    for tok in body.split_whitespace() {
        if tok
            .strip_prefix("status:")
            .is_some_and(|v| !v.is_empty() && !v.starts_with('"'))
        {
            continue;
        }
        if let Some(rest) = tok.strip_prefix("due:")
            && !rest.is_empty()
        {
            if !due_seen {
                out_tokens.push(format!("due:{next_due_str}"));
                due_seen = true;
            }
            continue;
        }
        if tok.starts_with("updated:") {
            continue;
        }
        if let Some(next) = next_threshold
            && !threshold_seen
            && tok.strip_prefix("t:").is_some_and(|v| !v.is_empty())
        {
            out_tokens.push(format!("t:{}", next.format("%Y-%m-%d")));
            threshold_seen = true;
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
    use crate::core::UndoOutcome;
    use crate::core::outcome::CompleteOutcome;
    use crate::core::test_support::{block_persist, build_store};
    use crate::hooks::{HookConfig, HookEvent, HookExecution};

    #[test]
    fn generic_hook_covers_all_live_mutations() {
        // An absolute path that does not exist, so the hook fails to spawn on
        // every platform (a POSIX-only path is not absolute on Windows).
        let generic = std::env::temp_dir().join("tuxedo-definitely-not-a-generic-hook");
        let mut store = build_store("first\nsecond\n");
        store.set_hooks(HookConfig {
            after_mutation: Some(generic.clone()),
            ..Default::default()
        });

        store.add_finalized("third");
        let report = store.run_pending_hook().expect("create report").report;
        assert_eq!(report.event, HookEvent::Create);
        assert_eq!(report.script, generic);
        assert_eq!(report.execution, HookExecution::SpawnFailed);

        store.append_at(0, "updated");
        let report = store.run_pending_hook().expect("update report").report;
        assert_eq!(report.event, HookEvent::Update);

        store.complete_many(&[0, 1], None);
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
        assert!(!store.tasks()[1].raw.contains("pri:"));
        assert!(store.tasks()[0].raw.ends_with(" pri:A"));
    }

    #[test]
    fn recurrence_keeps_due_time_on_next_instance() {
        let mut store = build_store("Standup due:2026-05-11T09:30 rec:+1d\n");
        store.toggle_complete(0);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-05-12"));
        assert_eq!(store.tasks()[1].due_time.as_deref(), Some("09:30"));
        assert!(store.tasks()[1].raw.contains("due:2026-05-12T09:30"));

        // Non-strict recurrence re-anchors on today but keeps the time too.
        let mut store = build_store("Review due:2026-05-01T16:00 rec:1w\n");
        store.set_today("2026-05-09".to_string());
        store.complete_many(&[0], None);
        assert!(store.tasks()[1].raw.contains("due:2026-05-16T16:00"));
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

    fn spawned_raw(line: &str, today: &str) -> String {
        let mut store = build_store(&format!("{line}\n"));
        store.set_today(today.to_string());
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::CompletedSpawned { .. }
        ));
        store.tasks()[1].raw.clone()
    }

    #[test]
    fn spawn_shifts_absolute_threshold_with_due_strict() {
        let raw = spawned_raw("test due:2026-09-02 t:2026-09-01 rec:+1y", "2026-09-05");
        assert_eq!(raw, "2026-09-05 test due:2027-09-02 t:2027-09-01 rec:+1y");
    }

    #[test]
    fn spawn_keeps_threshold_gap_to_due_non_strict() {
        // Completed late: the new due is today + 1y; t: stays one day before it.
        let raw = spawned_raw("test due:2026-09-02 t:2026-09-01 rec:1y", "2026-09-05");
        assert_eq!(raw, "2026-09-05 test due:2027-09-05 t:2027-09-04 rec:1y");
    }

    #[test]
    fn spawn_keeps_threshold_gap_across_month_end_clamp() {
        let raw = spawned_raw("Pay t:2026-01-21 due:2026-01-31 rec:+1m", "2026-01-31");
        assert_eq!(raw, "2026-01-31 Pay t:2026-02-18 due:2026-02-28 rec:+1m");
    }

    #[test]
    fn spawn_advances_threshold_without_due_strict_from_old_threshold() {
        let raw = spawned_raw("Review t:2026-05-01 rec:+1m", "2026-05-20");
        assert_eq!(raw, "2026-05-20 Review t:2026-06-01 rec:+1m due:2026-06-20");
    }

    #[test]
    fn spawn_advances_threshold_without_due_non_strict_from_today() {
        let raw = spawned_raw("Review t:2026-05-01 rec:1w", "2026-05-20");
        assert_eq!(raw, "2026-05-20 Review t:2026-05-27 rec:1w due:2026-05-27");
    }

    #[test]
    fn spawn_leaves_relative_threshold_untouched() {
        let raw = spawned_raw("Rent due:2026-06-01 t:-3d rec:+1m", "2026-05-30");
        assert_eq!(raw, "2026-05-30 Rent due:2026-07-01 t:-3d rec:+1m");
    }

    #[test]
    fn complete_many_shifts_absolute_threshold() {
        let mut store = build_store("test due:2026-09-02 t:2026-09-01 rec:+1y\n");
        store.complete_many(&[0], None);
        assert_eq!(store.tasks()[1].threshold.as_deref(), Some("2027-09-01"));
    }

    #[test]
    fn completing_prioritized_recurrence_stashes_pri_shifts_threshold_once() {
        let line = "(B) 2026-09-01 test due:2026-09-02 t:2026-09-01 rec:1y";
        let mut store = build_store(&format!("{line}\n"));
        store.set_today("2026-09-05".to_string());
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::CompletedSpawned { .. }
        ));
        assert!(store.tasks()[0].raw.ends_with(" pri:B"));
        assert_eq!(
            store.tasks()[1].raw,
            "(B) 2026-09-05 test due:2027-09-05 t:2027-09-04 rec:1y"
        );
        // Reopen and complete again: the live successor (different `t:` and
        // `due:` from what this pass would build) blocks a second spawn.
        store.toggle_complete(0);
        assert_eq!(store.tasks()[0].raw, line);
        store.set_today("2026-09-10".to_string());
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert_eq!(store.tasks().len(), 2);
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
    fn set_priority_refuses_done_task() {
        let raw = "x 2026-05-05 2026-05-01 report pri:A";
        let mut store = build_store(&format!("{raw}\n"));
        assert!(matches!(
            store.set_priority_at(0, Some('B')),
            PriorityOutcome::TaskDone
        ));
        assert!(matches!(
            store.set_priority_at(0, None),
            PriorityOutcome::TaskDone
        ));
        assert_eq!(store.tasks()[0].raw, raw);
    }

    #[test]
    fn complete_stashes_priority_and_uncomplete_restores_it() {
        let mut store = build_store("(A) 2026-05-01 report @work\n");
        store.toggle_complete(0);
        let t = &store.tasks()[0];
        assert!(t.done);
        assert_eq!(t.priority, None);
        assert!(t.raw.starts_with("x "));
        assert!(
            t.raw.ends_with(" 2026-05-01 report @work pri:A"),
            "{}",
            t.raw
        );
        store.toggle_complete(0);
        assert_eq!(store.tasks()[0].raw, "(A) 2026-05-01 report @work");
        assert_eq!(store.tasks()[0].priority, Some('A'));
    }

    #[test]
    fn complete_without_priority_adds_no_tag() {
        let mut store = build_store("2026-05-01 report\n");
        store.toggle_complete(0);
        assert!(!store.tasks()[0].raw.contains("pri:"));
        store.toggle_complete(0);
        assert_eq!(store.tasks()[0].raw, "2026-05-01 report");
    }

    #[test]
    fn undo_of_prioritized_completion_is_exact() {
        let mut store = build_store("(B) 2026-05-01 report\n");
        store.toggle_complete(0);
        store.undo();
        assert_eq!(store.tasks()[0].raw, "(B) 2026-05-01 report");
    }

    #[test]
    fn complete_many_stashes_priority_and_spawn_keeps_it() {
        let mut store = build_store("(C) 2026-05-01 water rec:1w\n");
        store.complete_many(&[0], None);
        assert!(store.tasks()[0].raw.ends_with(" pri:C"));
        assert_eq!(store.tasks()[1].priority, Some('C'));
        assert!(!store.tasks()[1].raw.contains("pri:"));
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

    /// Each todo.txt mutator, made to fail at the write: the task list, both
    /// undo stacks and the file are exactly as before, and a retry commits.
    #[test]
    fn failed_persist_leaves_tasks_and_history_unchanged() {
        const RAW: &str = "(B) plan +proj @desk id:1\n\
                           pack p:1\n\
                           water due:2026-05-06 rec:1d\n\
                           x 2026-05-01 filed\n";
        type Mutation = fn(&mut Store) -> bool;
        let cases: &[(&str, Mutation)] = &[
            ("priority", |s| {
                matches!(
                    s.set_priority_at(0, Some('A')),
                    PriorityOutcome::Error(StoreError::Write(_))
                )
            }),
            ("complete recurring", |s| {
                matches!(
                    s.toggle_complete(2),
                    CompleteOutcome::Error(StoreError::Write(_))
                )
            }),
            ("complete with status and parent", |s| {
                matches!(
                    s.toggle_complete_with_status(1, Some(Some("done"))),
                    CompleteOutcome::Error(StoreError::Write(_))
                )
            }),
            ("uncomplete", |s| {
                matches!(
                    s.toggle_complete(3),
                    CompleteOutcome::Error(StoreError::Write(_))
                )
            }),
            ("complete many", |s| {
                matches!(
                    s.complete_many(&[1, 2], Some("done")),
                    BulkCompleteOutcome::Error(StoreError::Write(_))
                )
            }),
            ("delete", |s| {
                matches!(s.delete(0), DeleteOutcome::Error(StoreError::Write(_)))
            }),
            ("delete many", |s| {
                matches!(
                    s.delete_many(&[0, 2]),
                    BulkDeleteOutcome::Error(StoreError::Write(_))
                )
            }),
            ("update many", |s| {
                matches!(
                    s.update_many(&[0, 1], |t| t.add_project("work").map(|_| ())),
                    BulkUpdateOutcome::Error(StoreError::Write(_))
                )
            }),
            ("status", |s| {
                matches!(
                    s.set_status_at(0, Some("doing")),
                    EditOutcome::Error(StoreError::Write(_))
                )
            }),
            ("toggle project", |s| {
                matches!(
                    s.toggle_project(1, "new"),
                    TagOutcome::Error(StoreError::Write(_))
                )
            }),
            ("toggle context", |s| {
                matches!(
                    s.toggle_context(0, "desk"),
                    TagOutcome::Error(StoreError::Write(_))
                )
            }),
            ("rename project", |s| {
                matches!(
                    s.rename_project("proj", "renamed"),
                    RenameOutcome::Error(StoreError::Write(_))
                )
            }),
            ("rename context", |s| {
                matches!(
                    s.rename_context("desk", "home"),
                    RenameOutcome::Error(StoreError::Write(_))
                )
            }),
            ("move", |s| {
                matches!(
                    s.move_tasks(&[(0, 1)]),
                    MoveOutcome::Error(StoreError::Write(_))
                )
            }),
            ("add", |s| {
                matches!(
                    s.add_line("call mom"),
                    AddOutcome::Error(StoreError::Write(_))
                )
            }),
            ("add subtask", |s| {
                matches!(
                    s.add_subtask(1, "label"),
                    SubtaskOutcome::Error(StoreError::Write(_))
                )
            }),
            ("replace all", |s| {
                matches!(
                    s.replace_all(Vec::new()),
                    ReplaceOutcome::Error(StoreError::Write(_))
                )
            }),
        ];
        let raws = |s: &Store| -> Vec<String> { s.tasks().iter().map(|t| t.raw.clone()).collect() };
        for &(name, mutate) in cases {
            let mut store = build_store(RAW);
            store.set_track_updated(true);
            store.set_complete_parent_with_subtasks(true);
            // One step on each stack, so a stray push or clear shows up.
            assert!(matches!(store.add_line("seed"), AddOutcome::Added { .. }));
            assert!(matches!(
                store.add_line("redo me"),
                AddOutcome::Added { .. }
            ));
            assert!(matches!(store.undo(), UndoOutcome::Undone));
            let before = raws(&store);
            let disk = std::fs::read_to_string(&store.file_path).expect("read todo.txt");

            let block = block_persist(&store);
            assert!(mutate(&mut store), "{name}: expected a write error");
            drop(block);
            assert_eq!(raws(&store), before, "{name}: tasks");
            assert_eq!(store.history.len(), 1, "{name}: undo stack");
            assert_eq!(store.history.redo_len(), 1, "{name}: redo stack");
            assert_eq!(
                std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
                disk,
                "{name}: todo.txt"
            );

            assert!(!mutate(&mut store), "{name}: retry");
            assert_eq!(store.history.len(), 2, "{name}: retry undo step");
            assert_eq!(store.history.redo_len(), 0, "{name}: retry clears redo");
            assert!(matches!(store.undo(), UndoOutcome::Undone));
            assert_eq!(raws(&store), before, "{name}: undo of retry");
        }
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
    fn toggle_project_adds_removes_and_rejects_invalid() {
        let mut store = build_store("a\n");
        assert!(matches!(
            store.toggle_project(0, "health"),
            TagOutcome::Added { .. }
        ));
        assert_eq!(store.tasks()[0].projects, vec!["health"]);
        assert!(matches!(
            store.toggle_project(0, "two words"),
            TagOutcome::InvalidName
        ));
        assert!(matches!(
            store.toggle_project(0, "health"),
            TagOutcome::Removed { .. }
        ));
        assert!(store.tasks()[0].projects.is_empty());
        assert_eq!(store.tasks()[0].raw, "a");
    }

    #[test]
    fn complete_many_marks_and_spawns() {
        let mut store = build_store("a\nPay rent due:2026-04-15 rec:+1m\nb\nWater plants rec:1w\n");
        store.set_today("2026-05-09".to_string());
        let out = store.complete_many(&[1, 3], None);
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
        store.complete_many(&[0, 1, 2], None);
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
        let out = store.complete_many(&[0, 2, 3], None);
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

    fn tracking_store(raw: &str) -> Store {
        let mut store = build_store(raw);
        store.set_track_updated(true);
        store
    }

    #[test]
    fn stamp_updated_appends_or_replaces_a_single_tag() {
        assert_eq!(stamp_updated("a b", "2026-05-06"), "a b updated:2026-05-06");
        assert_eq!(
            stamp_updated("a updated:2020-01-01 b updated:2021-01-01", "2026-05-06"),
            "a updated:2026-05-06 b"
        );
    }

    #[test]
    fn track_updated_off_leaves_rewrites_untouched() {
        let mut store = build_store("a\n");
        store.append_at(0, "b");
        store.set_priority_at(0, Some('A'));
        store.toggle_complete(0);
        assert!(!store.tasks()[0].raw.contains("updated:"));
    }

    #[test]
    fn track_updated_stamps_subtask_parents_and_bulk_cascade() {
        let mut store = tracking_store("ship\n");
        store.add_subtask(0, "pack");
        assert_eq!(store.tasks()[0].raw, "ship id:1 updated:2026-05-06");
        assert!(!store.tasks()[1].raw.contains("updated:"), "creation");

        let mut store = tracking_store("water rec:1w\nroot id:1\nleaf p:1\n");
        store.set_complete_parent_with_subtasks(true);
        store.complete_many(&[0, 2], None);
        let raws: Vec<&str> = store.tasks().iter().map(|t| t.raw.as_str()).collect();
        assert_eq!(
            raws,
            [
                "x 2026-05-06 2026-05-06 water rec:1w updated:2026-05-06",
                "2026-05-06 water rec:1w due:2026-05-13",
                "x 2026-05-06 2026-05-06 root id:1 updated:2026-05-06",
                "x 2026-05-06 2026-05-06 leaf p:1 updated:2026-05-06",
            ]
        );
        store.undo();
        assert_eq!(store.tasks()[1].raw, "root id:1");
        store.redo();
        assert_eq!(
            store.tasks()[2].raw,
            "x 2026-05-06 2026-05-06 root id:1 updated:2026-05-06"
        );
    }

    #[test]
    fn track_updated_skips_creation() {
        let mut store = tracking_store("");
        store.add_finalized("new task");
        store.add_line("other task");
        assert!(store.tasks().iter().all(|t| !t.raw.contains("updated:")));
    }

    #[test]
    fn track_updated_stamps_every_kind_of_rewrite() {
        let mut store = tracking_store("a +p @c\nb\nc\n");
        store.edit_line(0, "a2 +p @c updated:2020-01-01");
        assert_eq!(store.tasks()[0].raw, "a2 +p @c updated:2026-05-06");
        store.set_priority_at(1, Some('B'));
        assert_eq!(store.tasks()[1].raw, "(B) b updated:2026-05-06");
        store.toggle_context(2, "home");
        assert!(store.tasks()[2].raw.ends_with(" updated:2026-05-06"));

        let mut store = tracking_store("a +p\nb\n");
        store.rename_project("p", "q");
        assert_eq!(store.tasks()[0].raw, "a +q updated:2026-05-06");
        assert_eq!(store.tasks()[1].raw, "b", "untouched lines stay put");
        store.toggle_project(1, "q");
        assert_eq!(store.tasks()[1].raw, "b +q updated:2026-05-06");

        let mut store = tracking_store("a\nb\n");
        store.complete_many(&[0, 1], None);
        assert!(
            store
                .tasks()
                .iter()
                .all(|t| t.done && t.raw.ends_with(" updated:2026-05-06"))
        );
        store.toggle_complete(0);
        assert!(!store.tasks()[0].done);
        assert_eq!(
            store
                .tasks()
                .iter()
                .map(|t| t.raw.matches("updated:").count())
                .collect::<Vec<_>>(),
            vec![1, 1],
            "re-stamping keeps a single tag"
        );
    }

    #[test]
    fn track_updated_recurring_successor_starts_without_the_tag() {
        let mut store = tracking_store("2026-04-01 water plants updated:2026-04-01 rec:1w\n");
        store.toggle_complete(0);
        assert!(store.tasks()[0].raw.ends_with("updated:2026-05-06 rec:1w"));
        assert!(!store.tasks()[1].raw.contains("updated:"));
    }

    #[test]
    fn track_updated_stamp_on_successor_does_not_allow_a_second_spawn() {
        let mut store = tracking_store("water plants due:2026-05-06 rec:1d\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::CompletedSpawned { .. }
        ));
        // Moving the successor to a board column stamps it `updated:`.
        assert!(matches!(
            store.set_status_at(1, Some("doing")),
            EditOutcome::Saved { abs: 1 }
        ));
        assert!(store.tasks()[1].raw.contains("updated:2026-05-06"));
        store.toggle_complete(0);
        assert!(!store.tasks()[0].done);
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert_eq!(store.tasks().len(), 2);
    }

    #[test]
    fn track_updated_undo_restores_the_exact_old_line() {
        let old = "(A) 2026-05-01 call  mom updated:2026-01-01";
        let mut store = tracking_store(&format!("{old}\n"));
        store.set_priority_at(0, Some('B'));
        assert!(store.tasks()[0].raw.ends_with(" updated:2026-05-06"));
        store.undo();
        assert_eq!(store.tasks()[0].raw, old);
        // Redo puts back the stamped line exactly, without stamping again.
        let stamped = "(B) 2026-05-01 call  mom updated:2026-05-06";
        store.redo();
        assert_eq!(store.tasks()[0].raw, stamped);
        store.undo();
        assert_eq!(store.tasks()[0].raw, old);
    }

    #[test]
    fn track_updated_stamps_bulk_updates_and_undo_redo_are_exact() {
        let mut store = tracking_store("a +work\nb updated:2020-01-01\nc\n");
        let out = store.update_many(&[0, 1, 2], |t| t.add_project("work").map(|_| ()));
        assert!(matches!(out, BulkUpdateOutcome::Done { changed: 2 }));
        let after: Vec<String> = store.tasks().iter().map(|t| t.raw.clone()).collect();
        assert_eq!(
            after,
            [
                "a +work",
                "b updated:2026-05-06 +work",
                "c +work updated:2026-05-06"
            ],
            "only changed lines are stamped"
        );
        store.undo();
        assert_eq!(store.tasks()[1].raw, "b updated:2020-01-01");
        assert_eq!(store.tasks()[2].raw, "c");
        store.redo();
        let redone: Vec<String> = store.tasks().iter().map(|t| t.raw.clone()).collect();
        assert_eq!(redone, after);
    }

    #[test]
    fn update_many_is_one_undo_step_and_skips_unchanged() {
        let mut store = build_store("a +work\nb\nc\n");
        let out = store.update_many(&[0, 1], |t| t.add_project("work").map(|_| ()));
        assert!(matches!(out, BulkUpdateOutcome::Done { changed: 1 }));
        assert_eq!(store.tasks()[1].raw, "b +work");
        assert!(matches!(
            store.update_many(&[0, 1], |t| t.add_project("work").map(|_| ())),
            BulkUpdateOutcome::Unchanged
        ));
        store.update_many(&[0, 1, 2], |t| t.add_context("home").map(|_| ()));
        assert!(store.tasks().iter().all(|t| t.contexts == ["home"]));
        store.undo();
        assert_eq!(store.tasks()[0].raw, "a +work");
        assert_eq!(store.tasks()[1].raw, "b +work");
        assert_eq!(store.tasks()[2].raw, "c");
    }

    #[test]
    fn update_many_rejects_invalid_without_writing() {
        let mut store = build_store("a\nb\n");
        assert!(matches!(
            store.update_many(&[0, 1], |t| t.add_project("two words").map(|_| ())),
            BulkUpdateOutcome::InvalidName
        ));
        assert_eq!(store.tasks()[0].raw, "a");
        assert!(matches!(store.undo(), crate::core::UndoOutcome::Nothing));
    }

    fn raw_lines(store: &Store) -> Vec<&str> {
        store.tasks().iter().map(|t| t.raw.as_str()).collect()
    }

    #[test]
    fn bulk_complete_does_not_spawn_a_second_live_successor() {
        let mut store = build_store("2026-05-01 Pay rent due:2026-05-15 rec:+1m\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::CompletedSpawned { next: 1, .. }
        ));
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Uncompleted { .. }
        ));
        assert!(matches!(
            store.complete_many(&[0], None),
            BulkCompleteOutcome::Done {
                completed: 1,
                spawned: 0,
                ..
            }
        ));
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.tasks().iter().filter(|t| !t.done).count(), 1);
    }

    #[test]
    fn bulk_complete_spawns_one_successor_per_occurrence_in_a_batch() {
        let line = "2026-05-01 Water plants due:2026-05-15 rec:+1w";
        let mut store = build_store(&format!("{line}\n{line}\n"));
        assert!(matches!(
            store.complete_many(&[0, 1], None),
            BulkCompleteOutcome::Done {
                completed: 2,
                spawned: 1,
                ..
            }
        ));
        assert_eq!(store.tasks().iter().filter(|t| !t.done).count(), 1);
    }

    #[test]
    fn text_entry_points_keep_each_task_on_one_line() {
        let mut store = build_store("");
        assert!(matches!(
            store.add_line("buy milk\ncall mom"),
            AddOutcome::Added { abs: 0 }
        ));
        assert_eq!(raw_lines(&store), ["2026-05-06 buy milk call mom"]);
        assert!(matches!(
            store.edit_line(0, "p\rq"),
            EditOutcome::Saved { abs: 0 }
        ));
        assert!(matches!(
            store.append_at(0, "z\u{1b}[2J"),
            EditOutcome::Saved { abs: 0 }
        ));
        assert!(matches!(
            store.prepend_at(0, "a\nb"),
            EditOutcome::Saved { abs: 0 }
        ));
        assert!(matches!(
            store.add_subtask(0, "kid\nmore"),
            SubtaskOutcome::Added { abs: 1, .. }
        ));
        assert!(matches!(store.add_line("\n\r"), AddOutcome::Empty));
        assert_eq!(
            raw_lines(&store),
            ["a b p q z [2J id:1", "2026-05-06 kid more p:1"]
        );
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            "a b p q z [2J id:1\n2026-05-06 kid more p:1\n"
        );
    }

    #[test]
    fn a_crlf_file_stays_crlf() {
        let mut store = build_store("a\r\nb\r\n");
        assert!(matches!(store.delete(0), DeleteOutcome::Deleted { .. }));
        assert!(matches!(store.add_finalized("c"), AddOutcome::Added { .. }));
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            "b\r\n2026-05-06 c\r\n"
        );
        assert_eq!(store.reconcile(), Reconcile::Unchanged);
    }

    #[test]
    fn emptying_a_crlf_file_keeps_crlf_for_the_next_write() {
        let mut store = build_store("a\r\n");
        assert!(matches!(store.delete(0), DeleteOutcome::Deleted { .. }));
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            ""
        );
        assert!(matches!(store.add_finalized("b"), AddOutcome::Added { .. }));
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            "2026-05-06 b\r\n"
        );
    }

    #[test]
    fn an_external_single_line_rewrite_keeps_crlf() {
        let mut store = build_store("a\r\nb\r\n");
        std::fs::write(&store.file_path, "call mom").expect("rewrite todo.txt");
        assert_eq!(store.reconcile(), Reconcile::Reloaded);
        assert!(matches!(store.add_finalized("c"), AddOutcome::Added { .. }));
        assert_eq!(
            std::fs::read_to_string(&store.file_path).expect("read todo.txt"),
            "call mom\r\n2026-05-06 c\r\n"
        );
    }

    fn open_dues(store: &Store) -> Vec<&str> {
        store
            .tasks()
            .iter()
            .filter(|t| !t.done)
            .filter_map(|t| t.due.as_deref())
            .collect()
    }

    #[test]
    fn bulk_completing_an_occurrence_with_its_successor_spawns_the_next_one() {
        let x = "2026-05-01 Pay rent due:2026-05-15 rec:+1m";
        let y = "2026-05-01 Pay rent due:2026-06-15 rec:+1m";
        let mut store = build_store(&format!("{x}\n{y}\n"));
        assert!(matches!(
            store.complete_many(&[0, 1], None),
            BulkCompleteOutcome::Done {
                completed: 2,
                spawned: 1,
                ..
            }
        ));
        assert_eq!(open_dues(&store), ["2026-07-15"]);
        // The successor sits right below the occurrence that spawned it.
        assert_eq!(store.tasks()[2].due.as_deref(), Some("2026-07-15"));

        // Same with the newer occurrence listed first.
        let mut store = build_store(&format!("{y}\n{x}\n"));
        store.complete_many(&[0, 1], None);
        assert_eq!(open_dues(&store), ["2026-07-15"]);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-07-15"));
    }

    #[test]
    fn bulk_completing_one_occurrence_of_a_pair_keeps_the_other_live() {
        let x = "2026-05-01 Pay rent due:2026-05-15 rec:+1m";
        let y = "2026-05-01 Pay rent due:2026-06-15 rec:+1m";
        // X alone: Y is its live successor, so nothing spawns.
        let mut store = build_store(&format!("{x}\n{y}\n"));
        assert!(matches!(
            store.complete_many(&[0], None),
            BulkCompleteOutcome::Done { spawned: 0, .. }
        ));
        assert_eq!(open_dues(&store), ["2026-06-15"]);
        // Y alone: open X keeps the series live, so nothing spawns either.
        let mut store = build_store(&format!("{x}\n{y}\n"));
        assert!(matches!(
            store.complete_many(&[1], None),
            BulkCompleteOutcome::Done { spawned: 0, .. }
        ));
        assert_eq!(open_dues(&store), ["2026-05-15"]);
    }
}
