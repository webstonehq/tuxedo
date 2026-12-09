use super::App;
use super::types::{Filter, Mode};
use crate::todo::Task;
use chrono::NaiveDate;

/// Which tag a project/context/status picker walks and filters on.
#[derive(Clone, Copy)]
enum PickDim {
    Project,
    Context,
    Status,
}

impl PickDim {
    fn of(mode: Mode) -> Option<Self> {
        match mode {
            Mode::PickProject => Some(Self::Project),
            Mode::PickContext => Some(Self::Context),
            Mode::PickStatus => Some(Self::Status),
            _ => None,
        }
    }

    fn sigil(self) -> &'static str {
        match self {
            Self::Project => "+",
            Self::Context => "@",
            Self::Status => "status:",
        }
    }

    /// The value the picker seeds from when nothing is selected yet.
    fn first_of(self, task: &Task) -> Option<&String> {
        match self {
            Self::Project => task.projects.first(),
            Self::Context => task.contexts.first(),
            Self::Status => task.status.as_ref(),
        }
    }
}

impl App {
    /// Enter project-picker mode. With no project filter active, seeds from
    /// the cursor task's first project (falling back to the alphabetical
    /// first) and previews it. With projects already selected, keeps them
    /// all and starts on the first. Inside the picker, j/k move the
    /// previewed project and `space` adds/removes it as an extra selection.
    pub fn enter_pick_project(&mut self) {
        self.enter_pick(PickDim::Project, Mode::PickProject);
    }

    /// Context counterpart of [`App::enter_pick_project`].
    pub fn enter_pick_context(&mut self) {
        self.enter_pick(PickDim::Context, Mode::PickContext);
    }

    /// `fm`: status counterpart of [`App::enter_pick_project`]. Filters by
    /// the literal `status:` tag; values step in board order.
    pub fn enter_pick_status(&mut self) {
        self.enter_pick(PickDim::Status, Mode::PickStatus);
    }

    fn enter_pick(&mut self, dim: PickDim, mode: Mode) {
        let all = self.pick_values(dim);
        if all.is_empty() {
            self.flash(match dim {
                PickDim::Project => "no projects",
                PickDim::Context => "no contexts",
                PickDim::Status => "no statuses",
            });
            return;
        }
        let selected = self.pick_selected(dim).clone();
        let current = if let Some(first) = selected.first() {
            first.clone()
        } else {
            self.cur_task()
                .and_then(|t| dim.first_of(t).cloned())
                .filter(|p| all.contains(p))
                .unwrap_or_else(|| all[0].clone())
        };
        self.pick_pinned = selected;
        self.pick_current = Some(current);
        self.mode = mode;
        self.sync_pick_filter(dim);
    }

    /// The values a picker dimension steps through, in sidebar order.
    fn pick_values(&self, dim: PickDim) -> Vec<String> {
        match dim {
            PickDim::Project => self.view_tag_values(|t| &t.projects),
            PickDim::Context => self.view_tag_values(|t| &t.contexts),
            PickDim::Status => self
                .view_status_counts()
                .into_iter()
                .map(|(s, _)| s.to_string())
                .collect(),
        }
    }

    /// The filter list a picker dimension edits.
    fn pick_selected(&mut self, dim: PickDim) -> &mut Vec<String> {
        match dim {
            PickDim::Project => &mut self.filter.projects,
            PickDim::Context => &mut self.filter.contexts,
            PickDim::Status => &mut self.filter.statuses,
        }
    }

    /// Rebuild the filter from the pinned values plus the previewed one,
    /// then refresh the list and the position flash.
    fn sync_pick_filter(&mut self, dim: PickDim) {
        let mut selected = self.pick_pinned.clone();
        if let Some(cur) = &self.pick_current
            && !selected.contains(cur)
        {
            selected.push(cur.clone());
        }
        *self.pick_selected(dim) = selected;
        self.cursor = 0;
        self.recompute_visible();
        self.flash_pick(dim);
    }

    /// `space` in the project/context/status picker: pin the previewed value so it
    /// stays selected after j/k moves on, or unpin it if already pinned. A
    /// task passes when it carries any selected value.
    pub fn pick_toggle(&mut self) {
        let Some(dim) = PickDim::of(self.mode) else {
            return;
        };
        let Some(cur) = self.pick_current.clone() else {
            return;
        };
        match self.pick_pinned.iter().position(|p| *p == cur) {
            Some(i) => {
                self.pick_pinned.remove(i);
            }
            None => self.pick_pinned.push(cur),
        }
        self.sync_pick_filter(dim);
    }

    /// Enter due-date picker mode (`fd`). Seeds from the cursor task's due
    /// date (the date part of a timed `due:`), else the active due filter,
    /// else today. Inside the picker `j`/`k` step one calendar day and
    /// `J`/`K` jump to the nearest date that would show tasks under the
    /// other active filters. Works on done.txt in the archive view.
    pub fn enter_pick_due(&mut self) {
        let seed = self
            .cur_task()
            .and_then(|t| t.due.clone())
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
        let tasks = self.view_tasks();
        let target = self
            .view_matches(&others)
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

    /// Filter to `date` and flash it the way the list shows dates.
    fn set_due_filter(&mut self, date: String) {
        self.flash(format!("due:{}", self.display_day(&date)));
        self.filter.due = Some(date);
        self.cursor = 0;
        self.recompute_visible();
    }

    pub fn begin_rename_context(&mut self) {
        self.begin_rename(Mode::PromptRenameContext);
    }

    pub fn begin_rename_project(&mut self) {
        self.begin_rename(Mode::PromptRenameProject);
    }

    /// Rename the value the picker is previewing.
    fn begin_rename(&mut self, mode: Mode) {
        let Some(name) = self.pick_current.clone() else {
            return;
        };
        self.draft_set(name);
        self.mode = mode;
    }

    /// The value a picker rename targets, ending that picker session.
    pub(super) fn take_pick_current(&mut self) -> Option<String> {
        self.pick_pinned.clear();
        self.pick_current.take()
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
        self.pick_pinned.clear();
        self.pick_current = None;
        self.mode = Mode::Normal;
    }

    /// Cancel an open picker. Clears only the filter that was being picked
    /// (so escaping the context picker doesn't drop a project filter that
    /// the user set independently). The saved-filter picker restores the
    /// search that was active before it opened.
    pub fn pick_cancel(&mut self) {
        match self.mode {
            Mode::PickProject => self.filter.projects.clear(),
            Mode::PickContext => self.filter.contexts.clear(),
            Mode::PickStatus => self.filter.statuses.clear(),
            Mode::PickDueDate => self.filter.due = None,
            Mode::PickSavedFilter => {
                self.filter.search = self.saved_pick_restore.take().unwrap_or_default();
            }
            _ => {}
        }
        self.pick_pinned.clear();
        self.pick_current = None;
        self.cursor = 0;
        self.mode = Mode::Normal;
        self.recompute_visible();
    }

    /// Step through projects/contexts within picker mode.
    pub fn pick_step(&mut self, forward: bool) {
        if let Some(dim) = PickDim::of(self.mode) {
            let all = self.pick_values(dim);
            if all.is_empty() {
                return;
            }
            self.pick_current = Some(step(&all, self.pick_current.as_deref(), forward));
            self.sync_pick_filter(dim);
            return;
        }
        if self.mode == Mode::PickDueDate {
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
            return;
        }
        if self.mode == Mode::PickSavedFilter {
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
    }

    /// `+work  (1/7)` for the previewed value, plus `· N selected` once
    /// more than one value filters the list.
    fn flash_pick(&mut self, dim: PickDim) {
        let all = self.pick_values(dim);
        let Some(cur) = self.pick_current.clone() else {
            return;
        };
        let pos = position_of(&all, &cur);
        let selected = self.pick_selected(dim).len();
        let mut msg = format!("{}{}  ({}/{})", dim.sigil(), cur, pos + 1, all.len());
        if selected > 1 {
            msg.push_str(&format!("  · {selected} selected"));
        }
        self.flash(msg);
    }

    fn flash_pick_saved(&mut self) {
        let len = self.saved_filters.len();
        if let Some(f) = self.saved_filters.get(self.saved_pick_idx) {
            let name = f.name.clone();
            self.flash(format!("{}  ({}/{})", name, self.saved_pick_idx + 1, len));
        }
    }

    /// Project or context names of the active view, in sidebar order.
    fn view_tag_values(&self, pick: fn(&Task) -> &Vec<String>) -> Vec<String> {
        self.view_tag_counts(pick)
            .into_iter()
            .map(|(n, _)| n)
            .collect()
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
    fn pick_status_seeds_from_cursor_and_cycles_in_board_order() {
        let mut app = build_app("(A) a status:in_review\nb status:todo\nc\n");
        app.enter_pick_status();
        assert_eq!(app.mode, Mode::PickStatus);
        assert_eq!(app.filter.statuses, ["in_review"]);
        assert_eq!(app.visible_indices(), [0]);
        assert_eq!(app.flash_active(), Some("status:in_review  (2/2)"));
        app.pick_step(true);
        assert_eq!(app.filter.statuses, ["todo"]);
        app.pick_cancel();
        assert!(app.filter.statuses.is_empty());
    }

    #[test]
    fn pick_status_space_pins_several_statuses() {
        let mut app = build_app("a status:in_review\nb status:todo\nc status:done\nd\n");
        app.enter_pick_status();
        // Board order: todo, in_review, done.
        assert_eq!(app.filter.statuses, ["in_review"]);
        app.pick_toggle();
        app.pick_step(false);
        assert_eq!(app.filter.statuses, ["in_review", "todo"]);
        let mut shown = app.visible_indices().to_vec();
        shown.sort_unstable();
        assert_eq!(shown, [0, 1]);
        app.pick_accept();
        assert_eq!(app.filter.statuses, ["in_review", "todo"]);
        assert_eq!(app.filter.tag_seed(), "status:in_review ");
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
        assert_eq!(app.filter.statuses, ["doing"]);
        assert_eq!(app.visible_indices(), [1]);
        app.toggle_filter_target(target);
        assert!(app.filter.statuses.is_empty());
    }

    #[test]
    fn pick_cancel_clears_only_relevant_filter() {
        let mut app = build_app(crate::sample::TODO_RAW);
        // Pretend the user already had a project filter set, then opened
        // the context picker. Cancelling the context picker must keep the
        // project filter intact.
        app.filter.projects = vec!["work".into()];
        app.enter_pick_context();
        assert!(!app.filter.contexts.is_empty());
        app.pick_cancel();
        assert_eq!(app.filter.projects, ["work"]);
        assert!(app.filter.contexts.is_empty());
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
        assert_eq!(app.filter.projects, ["work"]);
        // Forward: work → health
        app.pick_step(true);
        assert_eq!(app.filter.projects, ["health"]);
        // Forward: health → finance
        app.pick_step(true);
        assert_eq!(app.filter.projects, ["finance"]);
        // Backward from finance → health
        app.pick_step(false);
        assert_eq!(app.filter.projects, ["health"]);
    }

    #[test]
    fn space_pins_extra_projects_and_tasks_match_any() {
        let mut app = build_app(crate::sample::TODO_RAW);
        app.enter_pick_project(); // previews "work"
        app.pick_toggle(); // pin work
        app.pick_step(true); // preview health; work stays selected
        assert_eq!(app.filter.projects, ["work", "health"]);
        assert_eq!(app.flash_active(), Some("+health  (2/7)  · 2 selected"));
        // Every visible task carries work or health, and both are present.
        let visible: Vec<&Task> = app
            .visible_indices()
            .iter()
            .map(|&i| &app.tasks()[i])
            .collect();
        assert!(
            visible
                .iter()
                .all(|t| t.projects.iter().any(|p| p == "work" || p == "health"))
        );
        assert!(visible.iter().any(|t| t.projects.contains(&"work".into())));
        assert!(
            visible
                .iter()
                .any(|t| t.projects.contains(&"health".into()))
        );
        app.pick_accept();
        assert_eq!(app.filter.projects, ["work", "health"]);
        // Reopening keeps every selection; space on a pinned value unpins it.
        app.enter_pick_project();
        assert_eq!(app.filter.projects, ["work", "health"]);
        app.pick_toggle(); // unpin work (still previewed)
        app.pick_step(true);
        assert_eq!(app.filter.projects, ["health"]);
        app.pick_cancel();
        assert!(app.filter.projects.is_empty());
    }

    #[test]
    fn space_pins_extra_contexts() {
        let mut app = build_app(crate::sample::TODO_RAW);
        app.enter_pick_context();
        let first = app.filter.contexts.clone();
        app.pick_toggle();
        app.pick_step(true);
        assert_eq!(app.filter.contexts.len(), 2);
        assert_eq!(app.filter.contexts[0], first[0]);
    }

    #[test]
    fn picker_steps_in_configured_alpha_order() {
        let mut app = build_app("a +zeta\nb +zeta\nc +Beta\nd +alpha\n");
        app.prefs.filter_order = crate::app::FilterOrder::Alpha;
        app.enter_pick_project();
        // Cursor task's project seeds the picker; stepping follows the
        // same case-insensitive order the sidebar shows.
        assert_eq!(app.filter.projects, ["zeta"]);
        app.pick_step(true);
        assert_eq!(app.filter.projects, ["alpha"]);
        app.pick_step(true);
        assert_eq!(app.filter.projects, ["Beta"]);
        // Pinned values stay selected while stepping continues in order.
        app.pick_toggle();
        app.pick_step(true);
        assert_eq!(app.filter.projects, ["Beta", "zeta"]);
        assert_eq!(app.flash_active(), Some("+zeta  (3/3)  · 2 selected"));
        app.pick_step(true);
        assert_eq!(app.filter.projects, ["Beta", "alpha"]);
    }

    const DUE_RAW: &str = "a +work due:2026-04-28\nb +home due:2026-04-30\nc +work due:2026-05-03\nd +work @phone due:2026-05-03T09:30\ne +work due:2026-05-20\nno date +work\n";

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
        assert_eq!(app.flash_active(), Some("due:2026-04-30"));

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
        assert_eq!(app.flash_active(), Some("no later due dates"));
        app.pick_due_jump(false);
        app.pick_due_jump(false);
        assert_eq!(app.filter.due.as_deref(), Some("2026-04-30"));
    }

    #[test]
    fn pick_due_jump_honors_project_and_context_lists() {
        let mut app = due_app();
        app.filter.projects = vec!["work".into()];
        app.cursor = 0; // a, 2026-04-28 (first +work row)
        app.enter_pick_due();
        assert_eq!(app.filter.due.as_deref(), Some("2026-04-28"));
        // 2026-04-30 only has a +home task, so the jump skips it.
        app.pick_due_jump(true);
        assert_eq!(app.filter.due.as_deref(), Some("2026-05-03"));
        app.filter.contexts = vec!["phone".into()];
        app.recompute_visible();
        assert_eq!(
            visible_bodies(&app),
            vec!["d +work @phone due:2026-05-03T09:30"],
            "due, project, and context filters combine; a timed due matches its day"
        );
        // Either of several projects counts.
        app.filter.contexts.clear();
        app.filter.projects = vec!["work".into(), "home".into()];
        app.pick_due_jump(false);
        assert_eq!(app.filter.due.as_deref(), Some("2026-04-30"));
    }

    #[test]
    fn pick_due_flash_uses_the_date_display_rules() {
        let mut app = due_app();
        app.prefs.date_format = Some("%d.%m.%Y".into());
        app.cursor = 1;
        app.enter_pick_due();
        assert_eq!(app.flash_active(), Some("due:30.04.2026"));
        // Relative dates win inside their window (today is 2026-05-06).
        app.prefs.relative_dates = true;
        app.pick_due_jump(true);
        assert_eq!(app.flash_active(), Some("due:3d ago"));
        assert_eq!(app.display_day("2026-06-30"), "30.06.2026");
    }

    #[test]
    fn pick_due_cancel_clears_only_due_and_accept_keeps_it() {
        let mut app = due_app();
        app.filter.projects = vec!["work".into()];
        app.enter_pick_due();
        app.pick_cancel();
        assert!(app.filter.due.is_none());
        assert_eq!(app.filter.projects, ["work"]);
        assert_eq!(app.mode, Mode::Normal);

        app.enter_pick_due();
        app.pick_accept();
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.filter.due.is_some());
    }
}
