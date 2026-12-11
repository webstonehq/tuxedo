use std::cell::{Ref, RefCell};
use std::collections::{HashMap, HashSet};

use super::App;
use super::types::{Filter, FilterOrder, GroupBy, Mode, SavedFilter, View};
use crate::core::filter::{self, ListDueBucket};
use crate::todo::Task;

/// One entry per visible task, parallel to `visible_cache`. Renderers detect
/// group transitions by comparing successive entries; when the list is not
/// grouped every row is `None` so the renderer skips headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupKey {
    None,
    ArchiveDate(String),
    /// `Some('A'..='Z')` for a graded priority, `None` for unprioritized.
    ListPriority(Option<char>),
    ListDue(ListDueBucket),
    /// Board column (`status:` tag, else `default_status`); `None` is the
    /// trailing NO STATUS group. Column order comes from `Prefs.statuses`.
    ListStatus(Option<String>),
    /// Completed tasks (shown with `H`) in a grouped list, kept at the bottom.
    Done,
}

impl GroupKey {
    /// Group order in a grouped list. Members keep the active sort's order
    /// inside their group; unprioritized sorts after the graded priorities
    /// and DONE always comes last.
    fn rank(&self) -> (u8, u32) {
        match self {
            GroupKey::ListPriority(Some(c)) => (0, u32::from(*c)),
            GroupKey::ListPriority(None) => (1, 0),
            GroupKey::ListDue(bucket) => (0, *bucket as u32),
            // Columns order among themselves via `Statuses::rank_of`.
            GroupKey::ListStatus(Some(_)) => (0, 0),
            GroupKey::ListStatus(None) => (1, 0),
            GroupKey::Done => (2, 0),
            GroupKey::None | GroupKey::ArchiveDate(_) => (0, 0),
        }
    }
}

/// A cursor stop. Tasks are rows; a collapsed group is a single folded row
/// standing in for all of its tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Task(usize),
    Folded(GroupKey),
}

/// Where a list row sits in the subtask tree. A task carrying `p:N` nests
/// under the visible task with `id:N`; see [`nest_subtasks`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreePos {
    /// Task (index into `tasks()`) this row nests under; `None` at top level.
    pub parent: Option<usize>,
    /// 0 for a top-level row, 1 for its subtasks, and so on.
    pub depth: usize,
    /// Visible subtasks below this row at any depth, shown or folded.
    pub subtasks: usize,
    /// Whether `za` folded this row's subtasks away.
    pub folded: bool,
}

/// The left pane's project, context and saved-filter counts, cached between
/// frames because each is a scan over every task. `recompute_visible` (run
/// after every task change) drops it; the inputs that change without a
/// recompute — the date, saved filters, search mode and sidebar order — are
/// kept alongside and compared on read.
#[derive(Default)]
pub(crate) struct SidebarCounts(RefCell<Option<SidebarTally>>);

pub(crate) struct SidebarTally {
    /// `+project` counts in sidebar order; see [`App::view_tag_counts`].
    pub projects: Vec<(String, usize)>,
    /// `@context` counts in sidebar order.
    pub contexts: Vec<(String, usize)>,
    /// Open tasks matching each saved filter, parallel to `saved_filters`.
    /// Empty outside List view, which is the only view listing them.
    pub saved: Vec<usize>,
    view: View,
    today: String,
    search_mode: crate::search::SearchMode,
    order: FilterOrder,
    saved_filters: Vec<SavedFilter>,
}

impl SidebarTally {
    fn is_current(&self, app: &App) -> bool {
        self.view == app.view
            && self.today == app.today()
            && self.search_mode == app.prefs.search_mode
            && self.order == app.prefs.filter_order
            && self.saved_filters == app.saved_filters
    }
}

impl App {
    /// Indices into the active view's task source after filter + sort, in
    /// display order. The source is `archive().tasks()` in Archive view,
    /// `tasks()` otherwise. Reads the cache populated by `recompute_visible`.
    /// Includes tasks inside collapsed groups; see `rows` for cursor stops.
    pub fn visible_indices(&self) -> &[usize] {
        &self.visible_cache
    }

    /// Group key per task, parallel to `visible_indices()`.
    pub fn visible_groups(&self) -> &[GroupKey] {
        &self.visible_groups
    }

    /// Cursor stops in display order; `cursor` indexes this.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Whether `key` is folded in the list view.
    pub fn is_collapsed(&self, key: &GroupKey) -> bool {
        self.view == View::List && self.collapsed.contains(key)
    }

    /// Blocked flag per row, parallel to `visible_indices()`.
    pub fn visible_blocked(&self) -> &[bool] {
        &self.visible_blocked
    }

    /// Subtask-tree position per row, parallel to `visible_indices()`.
    pub fn visible_tree(&self) -> &[TreePos] {
        &self.visible_tree
    }

    /// Recompute the cached visible-index list and parallel group keys. Call
    /// after any mutation that affects filter/sort/view/tasks/archive.
    pub fn recompute_visible(&mut self) {
        *self.sidebar_counts.0.get_mut() = None;
        match self.view {
            View::List | View::Calendar => self.rebuild_list_cache(),
            View::Archive => self.rebuild_archive_cache(),
        }
    }

    /// The left pane's counts, rebuilt only when tasks or the inputs they
    /// depend on changed since the last call; see [`SidebarCounts`].
    pub(crate) fn sidebar_tally(&self) -> Ref<'_, SidebarTally> {
        let cache = &self.sidebar_counts.0;
        let current = cache.borrow().as_ref().is_some_and(|t| t.is_current(self));
        if !current {
            let tally = self.tally_sidebar();
            *cache.borrow_mut() = Some(tally);
        }
        Ref::map(cache.borrow(), |c| {
            c.as_ref().expect("invariant: sidebar tally filled above")
        })
    }

    fn tally_sidebar(&self) -> SidebarTally {
        let today = self.store.today();
        let saved = if self.view == View::List {
            let tasks = self.store.tasks();
            let default_filter = Filter::default();
            self.saved_filters
                .iter()
                .map(|f| {
                    // Same predicate the list view uses, so a saved `due:`
                    // query counts by date range instead of its literal text.
                    let needle = filter::resolve_needle(&f.query, today, self.prefs.search_mode);
                    tasks
                        .iter()
                        .filter(|t| {
                            !t.done && filter::passes_user_filter(t, &default_filter, Some(&needle))
                        })
                        .count()
                })
                .collect()
        } else {
            Vec::new()
        };
        SidebarTally {
            projects: self.view_tag_counts(|t| &t.projects),
            contexts: self.view_tag_counts(|t| &t.contexts),
            saved,
            view: self.view,
            today: today.to_string(),
            search_mode: self.prefs.search_mode,
            order: self.prefs.filter_order,
            saved_filters: self.saved_filters.clone(),
        }
    }

    /// Indices of list-view tasks passing `user_filter` plus the view
    /// toggles (done / future / blocked), unsorted. Shared with the `fd`
    /// picker so its `J`/`K` jumps land only on dates that would show tasks.
    pub(super) fn list_matches(&self, user_filter: &Filter, blocked: &[bool]) -> Vec<usize> {
        let tasks = self.store.tasks();
        let today = self.store.today();
        // Resolved once, not per task — a `due:` term can drive a
        // business-day walk in `threshold::shift`.
        let needle = (!user_filter.search.is_empty())
            .then(|| filter::resolve_needle(&user_filter.search, today, self.prefs.search_mode));

        (0..tasks.len())
            .filter(|&i| {
                if !self.prefs.show_blocked && blocked[i] {
                    return false;
                }
                filter::list_predicate(
                    &tasks[i],
                    self.prefs.show_done,
                    self.prefs.show_future,
                    today,
                    user_filter,
                    needle.as_ref(),
                )
            })
            .collect()
    }

    fn rebuild_list_cache(&mut self) {
        let tasks = self.store.tasks();
        let today = self.store.today();
        let blocked = blocked_flags(tasks);
        let mut idxs = self.list_matches(&self.filter, &blocked);

        let statuses = &self.prefs.statuses;
        filter::sort_by_prefs(&mut idxs, tasks, self.prefs.sort, statuses);

        let grouping = self.prefs.group_by.effective(self.prefs.sort);
        if grouping != self.collapsed_under {
            self.collapsed.clear();
            self.collapsed_under = grouping;
        }
        let week_start = &self.prefs.week_start;
        let key = |i: usize| match grouping {
            GroupBy::None | GroupBy::Auto => GroupKey::None,
            _ if tasks[i].done => GroupKey::Done,
            GroupBy::Priority => GroupKey::ListPriority(tasks[i].priority),
            GroupBy::Due => GroupKey::ListDue(filter::due_bucket(&tasks[i], today, week_start)),
            GroupBy::Status => GroupKey::ListStatus(statuses.of(&tasks[i]).map(String::from)),
        };
        let mut keyed: Vec<(usize, GroupKey)> = idxs.iter().map(|&i| (i, key(i))).collect();
        if grouping != GroupBy::None {
            // Stable: the sort's order (and its ties) survives inside each
            // group, which matters when grouping differs from the sort.
            keyed.sort_by(|(_, a), (_, b)| {
                a.rank().cmp(&b.rank()).then_with(|| match (a, b) {
                    (GroupKey::ListStatus(x), GroupKey::ListStatus(y)) => statuses
                        .rank_of(x.as_deref())
                        .cmp(&statuses.rank_of(y.as_deref())),
                    _ => std::cmp::Ordering::Equal,
                })
            });
        }
        let nested = nest_subtasks(tasks, &idxs, keyed, &self.collapsed_parents);
        let mut idxs = Vec::with_capacity(nested.len());
        let mut groups = Vec::with_capacity(nested.len());
        let mut tree = Vec::with_capacity(nested.len());
        for (abs, group, pos) in nested {
            idxs.push(abs);
            groups.push(group);
            tree.push(pos);
        }

        self.rows.clear();
        for (pos, (&abs, group)) in idxs.iter().zip(&groups).enumerate() {
            if !self.collapsed.contains(group) {
                self.rows.push(Row::Task(abs));
            } else if pos == 0 || groups[pos - 1] != *group {
                self.rows.push(Row::Folded(group.clone()));
            }
        }
        self.visible_blocked = idxs.iter().map(|&i| blocked[i]).collect();
        self.visible_tree = tree;
        self.visible_groups = groups;
        self.visible_cache = idxs;
    }

    /// Indices of the active view's tasks passing `user_filter` (unsorted):
    /// [`App::list_matches`] in List view, done.txt in Archive view.
    pub(super) fn view_matches(&self, user_filter: &Filter) -> Vec<usize> {
        match self.view {
            View::List | View::Calendar => {
                self.list_matches(user_filter, &blocked_flags(self.store.tasks()))
            }
            View::Archive => self.archive_matches(user_filter),
        }
    }

    /// Archived tasks passing `user_filter`. The archive has its own filter
    /// (see `set_view`): project/context lists, due date and search narrow
    /// done.txt the same way they narrow the list.
    fn archive_matches(&self, user_filter: &Filter) -> Vec<usize> {
        let archive = self.store.archive().tasks();
        let needle = (!user_filter.search.is_empty()).then(|| {
            filter::resolve_needle(
                &user_filter.search,
                self.store.today(),
                self.prefs.search_mode,
            )
        });
        (0..archive.len())
            .filter(|&i| filter::passes_user_filter(&archive[i], user_filter, needle.as_ref()))
            .collect()
    }

    fn rebuild_archive_cache(&mut self) {
        let mut idxs = self.archive_matches(&self.filter);
        let archive = self.store.archive().tasks();
        idxs.sort_by(|&a, &b| {
            archive[b]
                .done_date
                .as_deref()
                .unwrap_or("")
                .cmp(archive[a].done_date.as_deref().unwrap_or(""))
        });
        let groups: Vec<GroupKey> = idxs
            .iter()
            .map(|&i| {
                let date = archive[i]
                    .done_date
                    .clone()
                    .unwrap_or_else(|| "unknown".into());
                GroupKey::ArchiveDate(date)
            })
            .collect();
        self.rows = idxs.iter().map(|&i| Row::Task(i)).collect();
        self.visible_blocked = vec![false; idxs.len()];
        self.visible_tree = vec![TreePos::default(); idxs.len()];
        self.visible_cache = idxs;
        self.visible_groups = groups;
    }

    pub fn cur_abs(&self) -> Option<usize> {
        match self.rows.get(self.cursor) {
            Some(Row::Task(abs)) => Some(*abs),
            _ => None,
        }
    }

    pub fn clamp_cursor(&mut self) {
        let len = self.rows.len();
        if len == 0 {
            self.cursor = 0;
        } else if self.cursor >= len {
            self.cursor = len - 1;
        }
    }

    /// Move the cursor to wherever `abs` lives in the current rows: its own
    /// row, or its group's folded row when that group is collapsed. Falls
    /// back to clamping if `abs` was filtered out.
    pub(super) fn follow_cursor(&mut self, abs: usize) {
        let folded = || {
            let pos = self.visible_cache.iter().position(|&i| i == abs)?;
            let group = &self.visible_groups[pos];
            self.rows
                .iter()
                .position(|row| matches!(row, Row::Folded(g) if g == group))
        };
        if let Some(pos) = self
            .rows
            .iter()
            .position(|row| *row == Row::Task(abs))
            .or_else(folded)
        {
            self.cursor = pos;
        } else {
            self.clamp_cursor();
        }
    }

    /// The group the cursor is in: the task's group, or the folded group.
    fn cursor_group(&self) -> Option<&GroupKey> {
        match self.rows.get(self.cursor)? {
            Row::Folded(group) => Some(group),
            Row::Task(abs) => {
                let pos = self.visible_cache.iter().position(|i| i == abs)?;
                Some(&self.visible_groups[pos])
            }
        }
    }

    /// `za`: fold or unfold subtasks when the cursor is in a subtask tree,
    /// otherwise collapse the cursor's group to a single folded row, or
    /// expand the folded group under the cursor. Collapsing parks the cursor
    /// on the folded row and drops the hidden tasks from a visual selection,
    /// so bulk actions never touch tasks you can't see; expanding moves the
    /// cursor to the group's first task.
    pub fn toggle_group(&mut self) {
        if let Some(parent) = self.cursor_fold_parent() {
            self.toggle_subtasks(parent);
            return;
        }
        let Some(group) = self.cursor_group().cloned() else {
            return;
        };
        if group == GroupKey::None {
            self.flash("list isn't grouped");
            return;
        }
        if let Some(i) = self.collapsed.iter().position(|g| *g == group) {
            self.collapsed.swap_remove(i);
            self.recompute_visible();
            if let Some(pos) = self.visible_groups.iter().position(|g| *g == group) {
                let first = self.visible_cache[pos];
                self.follow_cursor(first);
            }
            return;
        }
        let hidden: Vec<usize> = self
            .visible_cache
            .iter()
            .zip(&self.visible_groups)
            .filter(|(_, g)| **g == group)
            .map(|(&abs, _)| abs)
            .collect();
        let deselected = self.selection.deselect(&hidden);
        self.collapsed.push(group.clone());
        self.recompute_visible();
        if let Some(pos) = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Folded(g) if *g == group))
        {
            self.cursor = pos;
        }
        self.flash_deselected(deselected);
    }

    /// The parent whose subtasks `za` toggles: the cursor task when it has
    /// subtasks, else the task it nests under. `None` outside a subtask tree.
    fn cursor_fold_parent(&self) -> Option<usize> {
        if self.view != View::List {
            return None;
        }
        let Some(Row::Task(abs)) = self.rows.get(self.cursor) else {
            return None;
        };
        let pos = self.visible_cache.iter().position(|i| i == abs)?;
        let tree = self.visible_tree[pos];
        if tree.subtasks > 0 {
            Some(*abs)
        } else {
            tree.parent
        }
    }

    /// Fold or unfold the subtasks of `parent`, leaving the cursor on it.
    /// Folding drops the hidden subtasks from a visual selection.
    fn toggle_subtasks(&mut self, parent: usize) {
        let Some(id) = self.store.tasks()[parent].id.clone() else {
            return;
        };
        if let Some(i) = self.collapsed_parents.iter().position(|c| *c == id) {
            self.collapsed_parents.swap_remove(i);
            self.recompute_visible();
            self.follow_cursor(parent);
            return;
        }
        let Some(pos) = self.visible_cache.iter().position(|&i| i == parent) else {
            return;
        };
        let depth = self.visible_tree[pos].depth;
        let hidden: Vec<usize> = self.visible_cache[pos + 1..]
            .iter()
            .zip(&self.visible_tree[pos + 1..])
            .take_while(|(_, t)| t.depth > depth)
            .map(|(&abs, _)| abs)
            .collect();
        let deselected = self.selection.deselect(&hidden);
        self.collapsed_parents.push(id);
        self.recompute_visible();
        self.follow_cursor(parent);
        self.flash_deselected(deselected);
    }

    fn flash_deselected(&mut self, deselected: usize) {
        if deselected > 0 {
            self.flash(format!(
                "deselected {deselected} hidden task{}",
                if deselected == 1 { "" } else { "s" }
            ));
        }
    }

    /// Unfold `id`'s subtasks, e.g. so a freshly added one is on screen.
    pub(super) fn unfold_subtasks(&mut self, id: &str) {
        self.collapsed_parents.retain(|c| c != id);
    }

    /// `fg`: open the grouping picker on the current choice. Returns to
    /// `self.mode` (Normal or Settings) when it closes.
    pub fn enter_pick_grouping(&mut self) {
        self.grouping_pick_idx = GroupBy::ALL
            .iter()
            .position(|g| *g == self.prefs.group_by)
            .unwrap_or(0);
        self.grouping_pick_prior = self.mode;
        self.mode = Mode::PickGrouping;
    }

    pub fn pick_grouping_step(&mut self, forward: bool) {
        let n = GroupBy::ALL.len();
        self.grouping_pick_idx = if forward {
            (self.grouping_pick_idx + 1) % n
        } else {
            (self.grouping_pick_idx + n - 1) % n
        };
    }

    /// Apply and persist the highlighted grouping, keeping the cursor on
    /// the same task.
    pub fn pick_grouping_accept(&mut self) {
        self.mode = self.grouping_pick_prior;
        let choice = GroupBy::ALL[self.grouping_pick_idx];
        if choice == self.prefs.group_by {
            return;
        }
        let focus = self.cur_abs();
        self.prefs.group_by = choice;
        self.recompute_visible();
        match focus {
            Some(abs) => self.follow_cursor(abs),
            None => self.clamp_cursor(),
        }
        self.flash(format!("group by: {}", choice.label()));
        self.save_prefs();
    }

    pub fn pick_grouping_cancel(&mut self) {
        self.mode = self.grouping_pick_prior;
    }
}

/// Per-task blocked flag, indexed like `tasks`. Topydo convention: a task with
/// `id:X` is blocked while any undone task carries `p:X`. Tasks in a `p:`
/// cycle block each other, so they all stay blocked until one is completed.
pub(super) fn blocked_flags(tasks: &[Task]) -> Vec<bool> {
    let waited_on: HashSet<&str> = tasks
        .iter()
        .filter(|t| !t.done)
        .flat_map(|t| t.parents.iter().map(String::as_str))
        .collect();
    tasks
        .iter()
        .map(|t| t.id.as_deref().is_some_and(|id| waited_on.contains(id)))
        .collect()
}

/// Order the filtered, sorted, grouped rows (`placed`) as a subtask tree. A
/// task nests under the visible task owning the `id:` of its first `p:` that
/// matches one (the lowest line wins when several share an id), directly
/// below it, keeping the top-level task's place in `placed` and its group.
/// Subtasks of one parent keep their order in `sorted` (the active sort,
/// ignoring grouping). Tasks whose parent isn't visible, and tasks in a
/// `p:` cycle, stay top-level. Subtrees of parents whose id is in `folded`
/// are left out.
fn nest_subtasks(
    tasks: &[Task],
    sorted: &[usize],
    placed: Vec<(usize, GroupKey)>,
    folded: &[String],
) -> Vec<(usize, GroupKey, TreePos)> {
    if sorted.iter().all(|&i| tasks[i].parents.is_empty()) {
        return placed
            .into_iter()
            .map(|(abs, group)| (abs, group, TreePos::default()))
            .collect();
    }
    // `k` below is a task's slot in `sorted`.
    let mut slot = vec![usize::MAX; tasks.len()];
    let mut owner: HashMap<&str, usize> = HashMap::new();
    for (k, &abs) in sorted.iter().enumerate() {
        slot[abs] = k;
        if let Some(id) = tasks[abs].id.as_deref() {
            owner
                .entry(id)
                .and_modify(|o| {
                    if abs < sorted[*o] {
                        *o = k;
                    }
                })
                .or_insert(k);
        }
    }
    let mut parent: Vec<Option<usize>> = sorted
        .iter()
        .enumerate()
        .map(|(k, &abs)| {
            tasks[abs]
                .parents
                .iter()
                .find_map(|p| owner.get(p.as_str()).copied().filter(|&o| o != k))
        })
        .collect();
    break_cycles(&mut parent);
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); sorted.len()];
    for (k, p) in parent.iter().enumerate() {
        if let Some(p) = *p {
            children[p].push(k);
        }
    }
    // Pre-order walk from each top-level row: (slot, depth, index in placed).
    let mut order: Vec<(usize, usize, usize)> = Vec::with_capacity(sorted.len());
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for (r, (abs, _)) in placed.iter().enumerate() {
        let root = slot[*abs];
        if parent[root].is_some() {
            continue;
        }
        stack.push((root, 0));
        while let Some((k, depth)) = stack.pop() {
            order.push((k, depth, r));
            stack.extend(children[k].iter().rev().map(|&c| (c, depth + 1)));
        }
    }
    let mut subtasks = vec![0usize; sorted.len()];
    for &(k, _, _) in order.iter().rev() {
        if let Some(p) = parent[k] {
            subtasks[p] += subtasks[k] + 1;
        }
    }
    let mut out = Vec::with_capacity(order.len());
    let mut hide_below: Option<usize> = None;
    for (k, depth, r) in order {
        if let Some(d) = hide_below {
            if depth > d {
                continue;
            }
            hide_below = None;
        }
        let abs = sorted[k];
        let is_folded =
            subtasks[k] > 0 && tasks[abs].id.as_ref().is_some_and(|id| folded.contains(id));
        if is_folded {
            hide_below = Some(depth);
        }
        out.push((
            abs,
            placed[r].1.clone(),
            TreePos {
                parent: parent[k].map(|p| sorted[p]),
                depth,
                subtasks: subtasks[k],
                folded: is_folded,
            },
        ));
    }
    out
}

/// Detach every task on a `p:` cycle from its parent so it renders
/// top-level; tasks hanging off the cycle still nest under it.
fn break_cycles(parent: &mut [Option<usize>]) {
    // 0 = unvisited, 1 = on the current walk, 2 = resolved.
    let mut state = vec![0u8; parent.len()];
    let mut path = Vec::new();
    for start in 0..parent.len() {
        path.clear();
        let mut cur = Some(start);
        while let Some(k) = cur {
            if state[k] != 0 {
                break;
            }
            state[k] = 1;
            path.push(k);
            cur = parent[k];
        }
        if let Some(k) = cur
            && state[k] == 1
            && let Some(from) = path.iter().position(|&p| p == k)
        {
            for &on_cycle in &path[from..] {
                parent[on_cycle] = None;
            }
        }
        for &k in &path {
            state[k] = 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Sort;
    use crate::app::test_support::build_app;
    use crate::core::filter::ListDueBucket;

    #[test]
    fn search_matches_subsequence() {
        let mut app = build_app("2026-05-01 Call dentist\n2026-05-01 buy milk\n");
        app.filter.search = "cade".into();
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 1);
    }

    #[test]
    fn search_matches_body_not_dates() {
        let mut app = build_app("2026-05-01 buy milk\n2026-04-01 something else\n");
        app.filter.search = "2026".into();
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 0);
    }

    #[test]
    fn search_due_range_matches_by_due_field_not_literal_text() {
        let mut app =
            build_app("in range due:2026-05-10\nout of range due:2026-05-20\nno due date here\n");
        app.filter.search = "due:+1w".into();
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 1);
    }

    #[test]
    fn visible_cache_updates_after_mutation() {
        let mut app = build_app("a\nb\nc\n");
        assert_eq!(app.visible_indices().len(), 3);
        app.draft_set("d".into());
        app.add_from_draft();
        assert_eq!(app.visible_indices().len(), 4);
    }

    #[test]
    fn sidebar_tally_follows_task_and_saved_filter_changes() {
        let mut app = build_app("a +x\nb +x @home\n");
        assert_eq!(app.sidebar_tally().projects, vec![("x".to_string(), 2)]);
        // Cached: a task added through the app shows up on the next read.
        app.draft_set("c +x +y".into());
        app.add_from_draft();
        assert_eq!(
            app.sidebar_tally().projects,
            vec![("x".to_string(), 3), ("y".to_string(), 1)]
        );
        assert!(app.sidebar_tally().saved.is_empty());
        // A saved filter added without a recompute is still counted.
        app.saved_filters.push(SavedFilter {
            name: "home".into(),
            query: "@home".into(),
        });
        assert_eq!(app.sidebar_tally().saved, vec![1]);
    }

    #[test]
    fn list_cursor_survives_archive_roundtrip() {
        let mut app = build_app("a\nb\nc\nd\ne\n");
        app.cursor = 3;
        app.set_view(View::Archive);
        app.set_view(View::List);
        assert_eq!(app.cursor, 3, "cursor lost on List → Archive → List");
    }

    #[test]
    fn archive_indices_point_into_archive_tasks() {
        let mut app = build_app("a\n");
        let path = app.archive().path().to_path_buf();
        app.store.archive = crate::app::Archive::for_test(
            crate::todo::parse_file(
                "x 2026-05-01 2026-04-01 first\nx 2026-05-02 2026-04-02 second\n",
            ),
            String::new(),
            path,
        );
        app.set_view(View::Archive);
        let idxs = app.visible_indices();
        assert_eq!(idxs.len(), 2);
        for &i in idxs {
            assert!(app.archive().tasks().get(i).is_some());
        }
    }

    #[test]
    fn list_groups_are_none_under_sort_file() {
        let mut app = build_app("(A) a\n(B) b\nc\n");
        app.prefs.sort = Sort::File;
        app.recompute_visible();
        let groups = app.visible_groups();
        assert_eq!(groups.len(), 3);
        for g in groups {
            assert!(matches!(g, GroupKey::None));
        }
    }

    #[test]
    fn list_groups_track_priority_under_sort_priority() {
        let mut app = build_app("(A) a\n(B) b\nc\n(A) a2\n");
        app.prefs.sort = Sort::Priority;
        app.recompute_visible();
        let groups = app.visible_groups();
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0], GroupKey::ListPriority(Some('A')));
        assert_eq!(groups[1], GroupKey::ListPriority(Some('A')));
        assert_eq!(groups[2], GroupKey::ListPriority(Some('B')));
        assert_eq!(groups[3], GroupKey::ListPriority(None));
    }

    #[test]
    fn sort_priority_keeps_z_apart_from_unprioritized() {
        let raw = "x\n(Z) z1\ny\n(Z) z2\n";
        for group_by in [GroupBy::None, GroupBy::Priority] {
            let mut app = build_app(raw);
            app.prefs.sort = Sort::Priority;
            app.prefs.group_by = group_by;
            app.recompute_visible();
            let order: Vec<&str> = app
                .visible_indices()
                .iter()
                .map(|&i| app.tasks()[i].raw.as_str())
                .collect();
            assert_eq!(order, ["(Z) z1", "(Z) z2", "x", "y"], "{group_by:?}");
        }
    }

    #[test]
    fn list_groups_bucket_due_dates_under_sort_due() {
        let raw = "a due:2026-05-04\n\
                   b due:2026-05-06\n\
                   c due:2026-05-08\n\
                   d due:2026-05-15\n\
                   e due:2026-05-25\n\
                   f\n";
        let mut app = build_app(raw);
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        let groups = app.visible_groups();
        assert_eq!(groups.len(), 6);
        assert_eq!(groups[0], GroupKey::ListDue(ListDueBucket::Overdue));
        assert_eq!(groups[1], GroupKey::ListDue(ListDueBucket::Today));
        assert_eq!(groups[2], GroupKey::ListDue(ListDueBucket::ThisWeek));
        assert_eq!(groups[3], GroupKey::ListDue(ListDueBucket::NextWeek));
        assert_eq!(groups[4], GroupKey::ListDue(ListDueBucket::Later));
        assert_eq!(groups[5], GroupKey::ListDue(ListDueBucket::NoDue));
    }

    #[test]
    fn list_groups_follow_board_columns_under_sort_status() {
        let mut app = build_app("none\nq status:qa\nd status:done\nt status:todo\n");
        app.prefs.sort = Sort::Status;
        app.recompute_visible();
        let col = |s: &str| GroupKey::ListStatus(Some(s.to_string()));
        assert_eq!(
            app.visible_groups(),
            [
                col("todo"),
                col("done"),
                col("qa"),
                GroupKey::ListStatus(None)
            ]
        );
    }

    #[test]
    fn future_absolute_threshold_hidden_by_default() {
        let mut app = build_app("future task t:2030-01-01\nvisible task\n");
        assert_eq!(app.visible_indices().len(), 1);
        assert_eq!(app.tasks()[app.visible_indices()[0]].raw, "visible task");
        app.prefs.show_future = true;
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 2);
    }

    #[test]
    fn relative_threshold_anchors_on_due() {
        let mut app = build_app("Pay rent due:2026-05-15 t:-3d\n");
        assert_eq!(app.visible_indices().len(), 0);
        app.prefs.show_future = true;
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 1);
    }

    #[test]
    fn refresh_today_unhides_tasks_when_date_advances() {
        let mut app = build_app("future task t:2026-05-07\nvisible task\n");
        assert_eq!(app.visible_indices().len(), 1);
        let changed = app.refresh_today("2026-05-07".into());
        assert!(changed);
        assert_eq!(app.today(), "2026-05-07");
        assert_eq!(app.visible_indices().len(), 2);
    }

    #[test]
    fn refresh_today_is_noop_when_date_unchanged() {
        let mut app = build_app("a\n");
        let changed = app.refresh_today("2026-05-06".into());
        assert!(!changed);
        assert_eq!(app.today(), "2026-05-06");
    }

    #[test]
    fn archive_visible_groups_are_done_date_desc() {
        let mut app = build_app("a\n");
        let path = app.archive().path().to_path_buf();
        app.store.archive = crate::app::Archive::for_test(
            crate::todo::parse_file(
                "x 2026-04-01 2026-03-01 older\nx 2026-05-02 2026-04-02 newer\n",
            ),
            String::new(),
            path,
        );
        app.set_view(View::Archive);
        let groups = app.visible_groups();
        assert_eq!(groups.len(), 2);
        let first = match &groups[0] {
            GroupKey::ArchiveDate(d) => d.as_str(),
            _ => panic!("expected ArchiveDate"),
        };
        let second = match &groups[1] {
            GroupKey::ArchiveDate(d) => d.as_str(),
            _ => panic!("expected ArchiveDate"),
        };
        assert_eq!(first, "2026-05-02");
        assert_eq!(second, "2026-04-01");
    }

    fn visible_raws(app: &App) -> Vec<&str> {
        app.visible_indices()
            .iter()
            .map(|&i| app.tasks()[i].raw.as_str())
            .collect()
    }

    fn hide_blocked(app: &mut App) {
        app.prefs.show_blocked = false;
        app.recompute_visible();
    }

    #[test]
    fn task_with_undone_p_child_is_blocked() {
        let mut app = build_app("ship id:1\nwrite docs p:1\nunrelated id:2\n");
        assert_eq!(app.visible_blocked(), &[true, false, false]);
        hide_blocked(&mut app);
        assert_eq!(visible_raws(&app), ["write docs p:1", "unrelated id:2"]);
        assert_eq!(app.visible_blocked(), &[false, false]);
    }

    #[test]
    fn task_unblocks_only_when_every_p_child_is_done() {
        let mut app = build_app("ship id:1\nx 2026-05-01 docs p:1\ntag p:1\n");
        hide_blocked(&mut app);
        assert_eq!(visible_raws(&app), ["tag p:1"]);

        let mut app = build_app("ship id:1\nx 2026-05-01 docs p:1\nx 2026-05-02 tag p:1\n");
        hide_blocked(&mut app);
        assert_eq!(visible_raws(&app), ["ship id:1"]);
    }

    #[test]
    fn every_p_value_on_a_task_blocks_its_target() {
        let mut app = build_app("ship id:1\npublish id:2\ntag p:1 p:2\nfree id:3\n");
        hide_blocked(&mut app);
        assert_eq!(visible_raws(&app), ["tag p:1 p:2", "free id:3"]);
    }

    #[test]
    fn dependency_cycle_hides_every_task_in_it() {
        let mut app = build_app("a id:1 p:2\nb id:2 p:1\nfree\n");
        hide_blocked(&mut app);
        assert_eq!(visible_raws(&app), ["free"]);

        // Completing one member breaks the cycle for the other.
        let mut app = build_app("x 2026-05-01 a id:1 p:2\nb id:2 p:1\nfree\n");
        hide_blocked(&mut app);
        assert_eq!(visible_raws(&app), ["b id:2 p:1", "free"]);
    }
}
