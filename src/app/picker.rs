use super::App;
use super::types::Mode;
use crate::core::filter::unique_values;

impl App {
    /// Enter project-picker mode. Seeds the filter from the cursor task's
    /// first project (falling back to the current filter, then alphabetical
    /// first). Inside the picker, j/k cycle through projects.
    pub fn enter_pick_project(&mut self) {
        let all = unique_values(self.store.tasks(), |t| &t.projects);
        if all.is_empty() {
            self.flash("no projects");
            return;
        }
        let seed = self
            .cur_abs()
            .and_then(|i| self.store.tasks()[i].projects.first().cloned())
            .filter(|p| all.contains(p))
            .or_else(|| self.filter.project.clone())
            .filter(|p| all.contains(p))
            .unwrap_or_else(|| all[0].clone());
        self.filter.project = Some(seed);
        self.cursor = 0;
        self.mode = Mode::PickProject;
        self.recompute_visible();
        self.flash_pick_project();
    }

    pub fn enter_pick_context(&mut self) {
        let all = unique_values(self.store.tasks(), |t| &t.contexts);
        if all.is_empty() {
            self.flash("no contexts");
            return;
        }
        let seed = self
            .cur_abs()
            .and_then(|i| self.store.tasks()[i].contexts.first().cloned())
            .filter(|c| all.contains(c))
            .or_else(|| self.filter.context.clone())
            .filter(|c| all.contains(c))
            .unwrap_or_else(|| all[0].clone());
        self.filter.context = Some(seed);
        self.cursor = 0;
        self.mode = Mode::PickContext;
        self.recompute_visible();
        self.flash_pick_context();
    }

    /// `fm`: filter by a literal `status:` value. Seeds from the cursor
    /// task's tag, then the active status filter, then the first column.
    pub fn enter_pick_status(&mut self) {
        let all = self.status_values();
        if all.is_empty() {
            self.flash("no statuses");
            return;
        }
        let seed = self
            .cur_abs()
            .and_then(|i| self.store.tasks()[i].status.clone())
            .filter(|s| all.contains(s))
            .or_else(|| self.filter.status.clone())
            .filter(|s| all.contains(s))
            .unwrap_or_else(|| all[0].clone());
        self.filter.status = Some(seed);
        self.cursor = 0;
        self.mode = Mode::PickStatus;
        self.recompute_visible();
        self.flash_pick_status();
    }

    /// Status values the `fm` picker cycles through, in board order.
    fn status_values(&self) -> Vec<String> {
        self.prefs
            .statuses
            .counts(self.store.tasks())
            .into_iter()
            .map(|(s, _)| s.to_string())
            .collect()
    }

    pub fn begin_rename_context(&mut self) {
        let Some(name) = self.filter.context.clone() else {
            return;
        };
        self.draft_set(name);
        self.mode = Mode::PromptRenameContext;
    }

    pub fn begin_rename_project(&mut self) {
        let Some(name) = self.filter.project.clone() else {
            return;
        };
        self.draft_set(name);
        self.mode = Mode::PromptRenameProject;
    }

    /// Enter saved-filter picker mode. Seeds to the saved filter whose query
    /// equals the active search (so reopening highlights the current one),
    /// else the first. Stashes the pre-picker search so `pick_cancel` can
    /// revert. Inside the picker, j/k cycle through saved searches.
    pub fn enter_pick_saved(&mut self) {
        if self.saved_filters.is_empty() {
            self.flash("no saved filters");
            return;
        }
        self.saved_pick_restore = Some(self.filter.search.clone());
        // Highlight the saved filter matching the active search, else the
        // first; track the index so duplicate queries stay distinguishable.
        self.saved_pick_idx = self
            .saved_filters
            .iter()
            .position(|f| f.query == self.filter.search)
            .unwrap_or(0);
        self.filter.search = self.saved_filters[self.saved_pick_idx].query.clone();
        self.cursor = 0;
        self.mode = Mode::PickSavedFilter;
        self.recompute_visible();
        self.flash_pick_saved();
    }

    /// Commit an open picker (Enter): keep the previewed filter, return to
    /// Normal. For the saved-filter picker this also drops the revert
    /// snapshot so a later cancel elsewhere can't resurrect it.
    pub fn pick_accept(&mut self) {
        if self.mode == Mode::PickSavedFilter {
            self.saved_pick_restore = None;
        }
        self.mode = Mode::Normal;
    }

    /// Cancel an open picker. Clears only the filter that was being picked
    /// (so escaping the context picker doesn't drop a project filter that
    /// the user set independently). The saved-filter picker restores the
    /// search that was active before it opened.
    pub fn pick_cancel(&mut self) {
        match self.mode {
            Mode::PickProject => self.filter.project = None,
            Mode::PickContext => self.filter.context = None,
            Mode::PickStatus => self.filter.status = None,
            Mode::PickSavedFilter => {
                self.filter.search = self.saved_pick_restore.take().unwrap_or_default();
            }
            _ => {}
        }
        self.cursor = 0;
        self.mode = Mode::Normal;
        self.recompute_visible();
    }

    /// Step through projects/contexts within picker mode.
    pub fn pick_step(&mut self, forward: bool) {
        match self.mode {
            Mode::PickProject => {
                let all = unique_values(self.store.tasks(), |t| &t.projects);
                if all.is_empty() {
                    return;
                }
                self.filter.project = Some(step(&all, self.filter.project.as_deref(), forward));
                self.cursor = 0;
                self.recompute_visible();
                self.flash_pick_project();
            }
            Mode::PickContext => {
                let all = unique_values(self.store.tasks(), |t| &t.contexts);
                if all.is_empty() {
                    return;
                }
                self.filter.context = Some(step(&all, self.filter.context.as_deref(), forward));
                self.cursor = 0;
                self.recompute_visible();
                self.flash_pick_context();
            }
            Mode::PickStatus => {
                let all = self.status_values();
                if all.is_empty() {
                    return;
                }
                self.filter.status = Some(step(&all, self.filter.status.as_deref(), forward));
                self.cursor = 0;
                self.recompute_visible();
                self.flash_pick_status();
            }
            Mode::PickSavedFilter => {
                let len = self.saved_filters.len();
                if len == 0 {
                    return;
                }
                self.saved_pick_idx = if forward {
                    (self.saved_pick_idx + 1) % len
                } else {
                    (self.saved_pick_idx + len - 1) % len
                };
                self.filter.search = self.saved_filters[self.saved_pick_idx].query.clone();
                self.cursor = 0;
                self.recompute_visible();
                self.flash_pick_saved();
            }
            _ => {}
        }
    }

    fn flash_pick_project(&mut self) {
        let all = unique_values(self.store.tasks(), |t| &t.projects);
        if let Some(cur) = self.filter.project.clone() {
            let pos = position_of(&all, &cur);
            self.flash(format!("+{}  ({}/{})", cur, pos + 1, all.len()));
        }
    }

    fn flash_pick_context(&mut self) {
        let all = unique_values(self.store.tasks(), |t| &t.contexts);
        if let Some(cur) = self.filter.context.clone() {
            let pos = position_of(&all, &cur);
            self.flash(format!("@{}  ({}/{})", cur, pos + 1, all.len()));
        }
    }

    fn flash_pick_status(&mut self) {
        let all = self.status_values();
        if let Some(cur) = self.filter.status.clone() {
            let pos = position_of(&all, &cur);
            self.flash(format!("status:{}  ({}/{})", cur, pos + 1, all.len()));
        }
    }

    fn flash_pick_saved(&mut self) {
        let len = self.saved_filters.len();
        if let Some(f) = self.saved_filters.get(self.saved_pick_idx) {
            let name = f.name.clone();
            self.flash(format!("{}  ({}/{})", name, self.saved_pick_idx + 1, len));
        }
    }
}

/// Wrap-around step through `all` in the requested direction.
fn step(all: &[String], current: Option<&str>, forward: bool) -> String {
    debug_assert!(!all.is_empty());
    let len = all.len();
    let cur_idx = current.and_then(|c| all.iter().position(|x| x == c));
    let next = match cur_idx {
        None => 0,
        Some(i) if forward => (i + 1) % len,
        Some(i) => (i + len - 1) % len,
    };
    all[next].clone()
}

fn position_of(all: &[String], needle: &str) -> usize {
    all.iter().position(|x| x == needle).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;

    #[test]
    fn step_forward_wraps() {
        let all = vec![
            "finance".to_string(),
            "health".to_string(),
            "work".to_string(),
        ];
        assert_eq!(step(&all, None, true), "finance".to_string());
        assert_eq!(step(&all, Some("finance"), true), "health".to_string());
        assert_eq!(step(&all, Some("health"), true), "work".to_string());
        assert_eq!(step(&all, Some("work"), true), "finance".to_string());
    }

    #[test]
    fn step_backward_wraps() {
        let all = vec![
            "finance".to_string(),
            "health".to_string(),
            "work".to_string(),
        ];
        assert_eq!(step(&all, Some("finance"), false), "work".to_string());
        assert_eq!(step(&all, Some("work"), false), "health".to_string());
        assert_eq!(step(&all, Some("health"), false), "finance".to_string());
    }

    #[test]
    fn pick_status_seeds_from_cursor_and_cycles_in_board_order() {
        let mut app = build_app("(A) a status:in_review\nb status:todo\nc\n");
        app.enter_pick_status();
        assert_eq!(app.mode, Mode::PickStatus);
        assert_eq!(app.filter.status.as_deref(), Some("in_review"));
        assert_eq!(app.visible_indices(), [0]);
        app.pick_step(true);
        assert_eq!(app.filter.status.as_deref(), Some("todo"));
        app.pick_cancel();
        assert_eq!(app.filter.status, None);
    }

    #[test]
    fn clicking_a_sidebar_status_row_toggles_the_status_filter() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = build_app("a status:todo\nb status:doing\n");
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).expect("terminal");
        terminal.draw(|f| crate::ui::draw(f, &app)).expect("draw");
        let buf = terminal.backend().buffer().clone();
        let row = (0..buf.area.height)
            .find(|&y| {
                (0..20)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .contains("doing")
            })
            .expect("doing row in sidebar");
        let target = app
            .filter_target_at(4, row)
            .expect("status row is clickable");
        assert_eq!(target, crate::app::FilterTarget::Status("doing".into()));
        app.toggle_filter_target(target.clone());
        assert_eq!(app.filter.status.as_deref(), Some("doing"));
        assert_eq!(app.visible_indices(), [1]);
        app.toggle_filter_target(target);
        assert_eq!(app.filter.status, None);
    }

    #[test]
    fn pick_cancel_clears_only_relevant_filter() {
        let mut app = build_app(crate::sample::TODO_RAW);
        // Pretend the user already had a project filter set, then opened
        // the context picker. Cancelling the context picker must keep the
        // project filter intact.
        app.filter.project = Some("work".into());
        app.enter_pick_context();
        assert!(app.filter.context.is_some());
        app.pick_cancel();
        assert_eq!(app.filter.project.as_deref(), Some("work"));
        assert!(app.filter.context.is_none());
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn pick_saved_seeds_first_steps_and_cancel_reverts() {
        use crate::app::SavedFilter;
        let mut app = build_app(crate::sample::TODO_RAW);
        app.saved_filters = vec![
            SavedFilter {
                name: "a".into(),
                query: "alpha".into(),
            },
            SavedFilter {
                name: "b".into(),
                query: "beta".into(),
            },
        ];
        app.set_search("pre".into()); // an unrelated search active beforehand
        app.enter_pick_saved();
        assert_eq!(app.mode, Mode::PickSavedFilter);
        // No saved query equals "pre", so it seeds to the first filter.
        assert_eq!(app.filter().search, "alpha");
        app.pick_step(true);
        assert_eq!(app.filter().search, "beta");
        app.pick_step(true); // wraps
        assert_eq!(app.filter().search, "alpha");
        app.pick_cancel();
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.filter().search, "pre"); // reverted to pre-picker search
    }

    #[test]
    fn pick_saved_seeds_from_active_query_and_commit_keeps() {
        use crate::app::SavedFilter;
        let mut app = build_app(crate::sample::TODO_RAW);
        app.saved_filters = vec![
            SavedFilter {
                name: "a".into(),
                query: "alpha".into(),
            },
            SavedFilter {
                name: "b".into(),
                query: "beta".into(),
            },
        ];
        app.set_search("beta".into());
        app.enter_pick_saved();
        // The active search matches filter "b", so it seeds there.
        assert_eq!(app.filter().search, "beta");
        app.pick_step(true); // wraps to "a"
        assert_eq!(app.filter().search, "alpha");
        app.pick_accept();
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.filter().search, "alpha"); // commit keeps the preview
    }

    #[test]
    fn enter_pick_saved_empty_flashes_and_stays_normal() {
        let mut app = build_app(crate::sample::TODO_RAW);
        app.enter_pick_saved();
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.flash_active(), Some("no saved filters"));
    }

    #[test]
    fn pick_saved_steps_by_index_through_duplicate_queries() {
        // Two filters share a query; selection must track the index, not
        // be re-derived from `filter.search` (which can't tell them apart
        // and would strand j/k on the first match).
        use crate::app::SavedFilter;
        let mut app = build_app(crate::sample::TODO_RAW);
        app.saved_filters = vec![
            SavedFilter {
                name: "a".into(),
                query: "dup".into(),
            },
            SavedFilter {
                name: "b".into(),
                query: "dup".into(),
            },
            SavedFilter {
                name: "c".into(),
                query: "other".into(),
            },
        ];
        app.enter_pick_saved();
        assert_eq!(app.flash_active(), Some("a  (1/3)"));
        app.pick_step(true);
        assert_eq!(app.flash_active(), Some("b  (2/3)"));
        assert_eq!(app.filter().search, "dup");
        app.pick_step(true);
        assert_eq!(app.flash_active(), Some("c  (3/3)"));
        assert_eq!(app.filter().search, "other");
        app.pick_step(true); // wraps
        assert_eq!(app.flash_active(), Some("a  (1/3)"));
        assert_eq!(app.filter().search, "dup");
        app.pick_step(false); // back-wrap to "c"
        assert_eq!(app.flash_active(), Some("c  (3/3)"));
    }

    #[test]
    fn picker_seeds_from_cursor_task_and_steps() {
        let mut app = build_app(crate::sample::TODO_RAW);
        // Cursor task's first project is "work". Sidebar order is by count
        // desc, name asc: [work(4), health(3), finance(1), home(1),
        // learning(1), personal(1), travel(1)].
        app.enter_pick_project();
        assert!(matches!(app.mode, Mode::PickProject));
        assert_eq!(app.filter.project.as_deref(), Some("work"));
        // Forward: work → health
        app.pick_step(true);
        assert_eq!(app.filter.project.as_deref(), Some("health"));
        // Forward: health → finance
        app.pick_step(true);
        assert_eq!(app.filter.project.as_deref(), Some("finance"));
        // Backward from finance → health
        app.pick_step(false);
        assert_eq!(app.filter.project.as_deref(), Some("health"));
    }
}
