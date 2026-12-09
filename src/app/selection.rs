use std::collections::HashSet;

use crate::todo::Task;

#[derive(Debug, Default, Clone)]
pub struct Selection {
    selected: HashSet<usize>,
    editing: Option<usize>,
    edit_stale: bool,
    /// Parent of the task the add dialog is creating (`N`); `None` for a
    /// plain add.
    subtask_of: Option<usize>,
    /// Raw line of the edit target (or subtask parent) when the dialog
    /// opened; a disk reload finds the task again by it.
    target_raw: Option<String>,
}

impl Selection {
    pub fn is_selected(&self, abs: usize) -> bool {
        self.selected.contains(&abs)
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.selected.iter().copied()
    }

    pub fn toggle(&mut self, abs: usize) {
        if !self.selected.insert(abs) {
            self.selected.remove(&abs);
        }
    }

    pub fn clear(&mut self) {
        self.selected.clear();
    }

    /// Drop `indices` from the multi-select set; returns how many were
    /// selected.
    pub fn deselect(&mut self, indices: &[usize]) -> usize {
        indices.iter().filter(|i| self.selected.remove(i)).count()
    }

    /// Keep selection and edit target on the same tasks after storage
    /// removed the lines at `removed` (delete, archive): removed tasks drop
    /// out and later indices shift down.
    pub fn remove_indices(&mut self, removed: &[usize]) {
        let remap = |i: usize| {
            (!removed.contains(&i)).then(|| i - removed.iter().filter(|&&r| r < i).count())
        };
        self.selected = self.selected.iter().filter_map(|&i| remap(i)).collect();
        self.editing = self.editing.and_then(remap);
        self.subtask_of = self.subtask_of.and_then(remap);
    }

    /// Keep selection and edit target on the same tasks after storage
    /// inserted a line at `at` (a recurring task's successor).
    pub fn insert_index(&mut self, at: usize) {
        let shift = |i: usize| if i >= at { i + 1 } else { i };
        self.selected = self.selected.iter().map(|&i| shift(i)).collect();
        self.editing = self.editing.map(shift);
        self.subtask_of = self.subtask_of.map(shift);
    }

    pub fn remap_swaps(&mut self, swaps: &[(usize, usize)]) {
        for &(a, b) in swaps {
            let a_selected = self.selected.remove(&a);
            let b_selected = self.selected.remove(&b);
            if a_selected {
                self.selected.insert(b);
            }
            if b_selected {
                self.selected.insert(a);
            }
        }
    }

    pub fn editing(&self) -> Option<usize> {
        self.editing
    }

    /// Enter edit mode on `abs`. Drops the multi-select set — editing one task
    /// while it's also flagged for bulk operations is structurally incoherent
    /// (`complete_selected` would double-handle the editing index).
    pub fn enter_edit(&mut self, abs: usize, raw: String) {
        self.editing = Some(abs);
        self.edit_stale = false;
        self.subtask_of = None;
        self.target_raw = Some(raw);
        self.selected.clear();
    }

    /// After a disk reload, point the edit (or subtask parent) at the one
    /// task in `tasks` whose line still equals the line the dialog opened on.
    /// When the line is gone, changed, or appears more than once, the session
    /// is marked stale instead. Returns `true` when the session was
    /// retargeted.
    pub fn retarget(&mut self, tasks: &[Task]) -> bool {
        let found = self.target_raw.as_deref().and_then(|raw| {
            let mut matches = tasks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.raw == raw)
                .map(|(i, _)| i);
            match (matches.next(), matches.next()) {
                (Some(i), None) => Some(i),
                _ => None,
            }
        });
        let slot = if self.editing.is_some() {
            &mut self.editing
        } else {
            &mut self.subtask_of
        };
        match (slot.as_mut(), found) {
            (Some(target), Some(i)) => {
                *target = i;
                self.edit_stale = false;
                true
            }
            (target, _) => {
                self.edit_stale = target.is_some();
                false
            }
        }
    }

    pub fn edit_stale(&self) -> bool {
        self.edit_stale
    }

    pub fn exit_edit(&mut self) {
        self.editing = None;
        self.edit_stale = false;
        self.subtask_of = None;
        self.target_raw = None;
    }

    pub fn subtask_of(&self) -> Option<usize> {
        self.subtask_of
    }

    /// Start adding a subtask of `parent`. Like [`Self::enter_edit`], drops
    /// the multi-select set.
    pub fn enter_add_subtask(&mut self, parent: usize, parent_raw: String) {
        self.editing = None;
        self.edit_stale = false;
        self.subtask_of = Some(parent);
        self.target_raw = Some(parent_raw);
        self.selected.clear();
    }
}
