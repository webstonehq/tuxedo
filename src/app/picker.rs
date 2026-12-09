use super::App;
use super::types::{Filter, Mode};
use super::visibility::blocked_flags;
use crate::core::filter::unique_values;
use chrono::NaiveDate;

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

    /// Enter due-date picker mode (`fd`). Seeds from the cursor task's due
    /// date, else the active due filter, else today. Inside the picker `j`/`k`
    /// step one calendar day and `J`/`K` jump to the nearest date that
    /// would show tasks under the other active filters.
    pub fn enter_pick_due(&mut self) {
        let seed = self
            .cur_abs()
            .and_then(|i| self.store.tasks()[i].due.clone())
            .filter(|d| parse_iso(d).is_some())
            .or_else(|| self.filter.due.clone())
            .unwrap_or_else(|| self.store.today().to_string());
        self.set_due_filter(seed);
        self.mode = Mode::PickDueDate;
    }

    /// `J`/`K` in the due picker: move to the next (or previous) date carrying
    /// tasks that pass every other filter. Stays put, with a flash, when no
    /// such date exists in that direction.
    pub fn pick_due_jump(&mut self, forward: bool) {
        let Some(cur) = self.filter.due.clone() else {
            return;
        };
        let others = Filter {
            due: None,
            ..self.filter.clone()
        };
        let blocked = blocked_flags(self.store.tasks());
        let tasks = self.store.tasks();
        let target = self
            .list_matches(&others, &blocked)
            .into_iter()
            .filter_map(|i| tasks[i].due.as_deref())
            .filter(|d| parse_iso(d).is_some())
            .filter(|d| {
                if forward {
                    *d > cur.as_str()
                } else {
                    *d < cur.as_str()
                }
            })
            .reduce(|a, b| if (b < a) == forward { b } else { a })
            .map(str::to_string);
        match target {
            Some(d) => self.set_due_filter(d),
            None => self.flash(if forward {
                "no later due dates"
            } else {
                "no earlier due dates"
            }),
        }
    }

    fn set_due_filter(&mut self, date: String) {
        self.flash(format!("due:{date}"));
        self.filter.due = Some(date);
        self.cursor = 0;
        self.recompute_visible();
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
            Mode::PickDueDate => self.filter.due = None,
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
            Mode::PickDueDate => {
                let Some(date) = self.filter.due.as_deref().and_then(parse_iso) else {
                    return;
                };
                let next = if forward {
                    date.succ_opt()
                } else {
                    date.pred_opt()
                };
                if let Some(next) = next {
                    self.set_due_filter(next.format("%Y-%m-%d").to_string());
                }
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

fn parse_iso(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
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

    const DUE_RAW: &str = "a +work due:2026-04-28\nb +home due:2026-04-30\nc +work due:2026-05-03\nd +work @phone due:2026-05-03\ne +work due:2026-05-20\nno date +work\n";

    fn due_app() -> crate::app::App {
        let mut app = build_app(DUE_RAW);
        app.prefs.sort = crate::app::Sort::File;
        app.recompute_visible();
        app
    }

    fn visible_bodies(app: &crate::app::App) -> Vec<String> {
        app.visible_indices()
            .iter()
            .map(|&i| app.tasks()[i].raw.clone())
            .collect()
    }

    #[test]
    fn pick_due_seeds_from_cursor_task_else_today() {
        let mut app = due_app();
        app.cursor = 1; // b, due 2026-04-30
        app.enter_pick_due();
        assert_eq!(app.mode, Mode::PickDueDate);
        assert_eq!(app.filter.due.as_deref(), Some("2026-04-30"));
        assert_eq!(visible_bodies(&app), vec!["b +home due:2026-04-30"]);

        let mut app = due_app();
        app.cursor = 5; // "no date"
        app.enter_pick_due();
        assert_eq!(app.filter.due.as_deref(), Some("2026-05-06"));
        assert!(app.visible_indices().is_empty());
    }

    #[test]
    fn pick_due_step_crosses_month_boundaries() {
        let mut app = due_app();
        app.cursor = 1; // 2026-04-30
        app.enter_pick_due();
        app.pick_step(true);
        assert_eq!(app.filter.due.as_deref(), Some("2026-05-01"));
        app.pick_step(false);
        app.pick_step(false);
        assert_eq!(app.filter.due.as_deref(), Some("2026-04-29"));
    }

    #[test]
    fn pick_due_jump_skips_days_without_visible_tasks() {
        let mut app = due_app();
        app.cursor = 1; // 2026-04-30
        app.enter_pick_due();
        app.pick_due_jump(true);
        assert_eq!(app.filter.due.as_deref(), Some("2026-05-03"));
        assert_eq!(app.visible_indices().len(), 2);
        app.pick_due_jump(true);
        assert_eq!(app.filter.due.as_deref(), Some("2026-05-20"));
        // Nothing later: stays put.
        app.pick_due_jump(true);
        assert_eq!(app.filter.due.as_deref(), Some("2026-05-20"));
        app.pick_due_jump(false);
        app.pick_due_jump(false);
        assert_eq!(app.filter.due.as_deref(), Some("2026-04-30"));
    }

    #[test]
    fn pick_due_jump_honors_other_filters() {
        let mut app = due_app();
        app.filter.project = Some("work".into());
        app.cursor = 0; // a, 2026-04-28 (first +work row)
        app.enter_pick_due();
        assert_eq!(app.filter.due.as_deref(), Some("2026-04-28"));
        // 2026-04-30 only has a +home task, so the jump skips it.
        app.pick_due_jump(true);
        assert_eq!(app.filter.due.as_deref(), Some("2026-05-03"));
        app.filter.context = Some("phone".into());
        app.recompute_visible();
        assert_eq!(
            visible_bodies(&app),
            vec!["d +work @phone due:2026-05-03"],
            "due, project, and context filters combine"
        );
    }

    #[test]
    fn pick_due_cancel_clears_only_due_and_accept_keeps_it() {
        let mut app = due_app();
        app.filter.project = Some("work".into());
        app.enter_pick_due();
        app.pick_cancel();
        assert!(app.filter.due.is_none());
        assert_eq!(app.filter.project.as_deref(), Some("work"));
        assert_eq!(app.mode, Mode::Normal);

        app.enter_pick_due();
        app.pick_accept();
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.filter.due.is_some());
    }
}
