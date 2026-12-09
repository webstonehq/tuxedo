use std::collections::HashSet;

#[derive(Debug, Default, Clone)]
pub struct Selection {
    selected: HashSet<usize>,
    editing: Option<usize>,
    edit_stale: bool,
    /// Parent of the task the add dialog is creating (`N`); `None` for a
    /// plain add.
    subtask_of: Option<usize>,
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
    pub fn enter_edit(&mut self, abs: usize) {
        self.editing = Some(abs);
        self.edit_stale = false;
        self.subtask_of = None;
        self.selected.clear();
    }

    /// A disk reload invalidates row identity while the draft stays recoverable.
    pub fn invalidate_edit(&mut self) {
        self.edit_stale = self.editing.is_some() || self.subtask_of.is_some();
    }

    pub fn edit_stale(&self) -> bool {
        self.edit_stale
    }

    pub fn exit_edit(&mut self) {
        self.editing = None;
        self.edit_stale = false;
        self.subtask_of = None;
    }

    pub fn subtask_of(&self) -> Option<usize> {
        self.subtask_of
    }

    /// Start adding a subtask of `parent`. Like [`Self::enter_edit`], drops
    /// the multi-select set.
    pub fn enter_add_subtask(&mut self, parent: usize) {
        self.editing = None;
        self.edit_stale = false;
        self.subtask_of = Some(parent);
        self.selected.clear();
    }
}
