use super::App;
use super::types::{GroupBy, Mode, View};
use crate::core::filter::{self, ListDueBucket};

/// Stable presentation identity, independent of member order and row offset.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GroupKey {
    None,
    ArchiveDate(String),
    /// `Some('A'..='Z')` for a graded priority, `None` for unprioritized.
    ListPriority(Option<char>),
    ListDue(ListDueBucket),
    Done,
}

/// Focusable rows carry task identity only for real tasks. Archive headers
/// retain their existing nonfocusable rendering and are not represented here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayRow {
    Header { key: GroupKey, count: usize },
    Task(usize),
}

impl App {
    /// Matching task members currently reachable by list navigation.
    pub fn navigable_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.display_rows.iter().filter_map(|row| match row {
            DisplayRow::Task(abs) => Some(*abs),
            _ => None,
        })
    }

    pub fn hidden_by_collapse(&self) -> usize {
        self.visible_cache
            .len()
            .saturating_sub(self.navigable_indices().count())
    }

    pub fn group_collapsed(&self, key: &GroupKey) -> bool {
        self.view == View::List && self.collapsed_groups.contains(key)
    }

    pub fn toggle_group(&mut self) {
        let Some(key) = self.focused_header().cloned() else {
            self.flash("choose a group header to collapse or expand");
            return;
        };
        if !self.collapsed_groups.remove(&key) {
            self.collapsed_groups.insert(key);
        }
        self.recompute_visible();
    }

    pub fn enter_pick_grouping(&mut self) {
        self.grouping_pick_idx = GroupBy::ALL
            .iter()
            .position(|g| *g == self.prefs.group_by)
            .unwrap_or(0);
        self.grouping_pick_prior = self.mode;
        self.mode = Mode::PickGrouping;
    }

    pub fn pick_grouping_step(&mut self, forward: bool) {
        self.grouping_pick_idx =
            (self.grouping_pick_idx + if forward { 1 } else { 3 }) % GroupBy::ALL.len();
    }

    pub fn pick_grouping_accept(&mut self) {
        self.prefs.group_by = GroupBy::ALL[self.grouping_pick_idx];
        self.mode = self.grouping_pick_prior;
        self.recompute_visible();
        self.save_prefs();
    }

    pub fn pick_grouping_cancel(&mut self) {
        self.mode = self.grouping_pick_prior;
    }

    pub fn display_rows(&self) -> &[DisplayRow] {
        &self.display_rows
    }

    pub fn focused_header(&self) -> Option<&GroupKey> {
        match self.display_rows.get(self.cursor) {
            Some(DisplayRow::Header { key, .. }) => Some(key),
            _ => None,
        }
    }

    pub fn task_action_on_header(&mut self) -> bool {
        if self.focused_header().is_some() {
            self.flash("group header — choose a task");
            true
        } else {
            false
        }
    }

    /// Indices into the active view's task source after filter + sort, in
    /// display order. The source is `archive().tasks()` in Archive view,
    /// `tasks()` otherwise. Reads the cache populated by `recompute_visible`.
    pub fn visible_indices(&self) -> &[usize] {
        &self.visible_cache
    }

    /// Group key per matching task, parallel to `visible_indices()`.
    pub fn visible_groups(&self) -> &[GroupKey] {
        &self.visible_groups
    }

    /// Recompute the cached visible-index list and parallel group keys. Call
    /// after any mutation that affects filter/sort/view/tasks/archive.
    pub fn recompute_visible(&mut self) {
        let focused = self.display_rows.get(self.cursor).cloned();
        match self.view {
            View::List => self.rebuild_list_cache(),
            View::Archive => self.rebuild_archive_cache(),
        }
        if let Some(pos) = self
            .display_rows
            .iter()
            .position(|row| match (row, &focused) {
                (DisplayRow::Task(a), Some(DisplayRow::Task(b))) => a == b,
                (DisplayRow::Header { key: a, .. }, Some(DisplayRow::Header { key: b, .. })) => {
                    a == b
                }
                _ => false,
            })
        {
            self.cursor = pos;
        }
        self.clamp_cursor();
        if self.view == View::List {
            let reachable: std::collections::HashSet<_> = self.navigable_indices().collect();
            // Keep the existing filter-hidden selection contract: bulk actions
            // reject it. Collapse clears only matching members it hides.
            let hidden: std::collections::HashSet<_> = self
                .visible_cache
                .iter()
                .copied()
                .filter(|i| !reachable.contains(i))
                .collect();
            let cleared = self.selection.retain(|i| !hidden.contains(&i));
            if cleared > 0 {
                self.flash(format!(
                    "cleared {cleared} hidden selected task{}",
                    if cleared == 1 { "" } else { "s" }
                ));
            }
        }
    }

    fn rebuild_list_cache(&mut self) {
        let effective = self.prefs.group_by.effective(self.prefs.sort);
        let grouping_state = (self.prefs.group_by, effective);
        if self.grouping_state != grouping_state {
            self.collapsed_groups.clear();
            self.grouping_state = grouping_state;
        }
        let tasks = self.store.tasks();
        let today = self.store.today();
        // Resolved once, not per task — a `due:` term can drive a
        // business-day walk in `threshold::shift`.
        let needle = (!self.filter.search.is_empty())
            .then(|| filter::resolve_needle(&self.filter.search, today));

        let mut idxs: Vec<usize> = (0..tasks.len())
            .filter(|&i| {
                filter::list_predicate(
                    &tasks[i],
                    self.prefs.show_done,
                    self.prefs.show_future,
                    today,
                    &self.filter,
                    needle.as_ref(),
                )
            })
            .collect();

        filter::sort_by_prefs(&mut idxs, tasks, self.prefs.sort);

        let grouping = self.prefs.group_by.effective(self.prefs.sort);
        let key = |i: usize| {
            if grouping == GroupBy::None {
                GroupKey::None
            } else if tasks[i].done {
                GroupKey::Done
            } else {
                match grouping {
                    GroupBy::Priority => GroupKey::ListPriority(tasks[i].priority),
                    GroupBy::Due => {
                        GroupKey::ListDue(filter::due_bucket(&tasks[i], today, &self.prefs.week_start))
                    }
                    _ => GroupKey::None,
                }
            }
        };
        // Stable grouping preserves the chosen sort and its existing ties.
        // Option<char> orders None first, so rank unprioritized explicitly last.
        idxs.sort_by_key(|&i| match key(i) {
            GroupKey::ListPriority(Some(c)) => (0, c as u32),
            GroupKey::ListPriority(None) => (1, 0),
            GroupKey::ListDue(b) => (0, b as u32),
            GroupKey::Done => (2, 0),
            _ => (0, 0),
        });
        self.visible_groups = idxs.iter().map(|&i| key(i)).collect();
        self.visible_cache = idxs;
        self.display_rows.clear();
        for (pos, &abs) in self.visible_cache.iter().enumerate() {
            let group = &self.visible_groups[pos];
            if *group != GroupKey::None && (pos == 0 || self.visible_groups[pos - 1] != *group) {
                let count = self.visible_groups[pos..]
                    .iter()
                    .take_while(|g| *g == group)
                    .count();
                self.display_rows.push(DisplayRow::Header {
                    key: group.clone(),
                    count,
                });
            }
            if !self.collapsed_groups.contains(group) {
                self.display_rows.push(DisplayRow::Task(abs));
            }
        }
    }

    fn rebuild_archive_cache(&mut self) {
        let archive = self.store.archive().tasks();
        let mut idxs: Vec<usize> = (0..archive.len()).collect();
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
        self.display_rows = idxs.iter().copied().map(DisplayRow::Task).collect();
        self.visible_cache = idxs;
        self.visible_groups = groups;
    }

    pub fn cur_abs(&self) -> Option<usize> {
        match self.display_rows.get(self.cursor) {
            Some(DisplayRow::Task(abs)) => Some(*abs),
            _ => None,
        }
    }

    pub fn clamp_cursor(&mut self) {
        let len = self.display_rows.len();
        if len == 0 {
            self.cursor = 0;
        } else if self.cursor >= len {
            self.cursor = len - 1;
        }
    }

    /// Move the cursor to wherever `abs` lives in the current visible list.
    /// Falls back to clamping if `abs` was filtered out.
    pub(super) fn follow_cursor(&mut self, abs: usize) {
        if let Some(pos) = self
            .display_rows
            .iter()
            .position(|row| *row == DisplayRow::Task(abs))
        {
            self.cursor = pos;
        } else if let Some(group_pos) = self.visible_cache.iter().position(|i| *i == abs)
            && let Some(header_pos) = self.display_rows.iter().position(|row| matches!(row, DisplayRow::Header { key, .. } if *key == self.visible_groups[group_pos])) {
            self.cursor = header_pos;
        } else {
            self.clamp_cursor();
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
}
