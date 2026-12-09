//! Month-grid calendar view (`C`): the selected day, its navigation, and the
//! per-day task lookup the renderer draws from.

use std::collections::BTreeMap;

use chrono::{Datelike, Days, Months, NaiveDate};

use super::types::{Filter, Mode, Sort, View};
use super::visibility::blocked_flags;
use super::{App, WeekStart};
use crate::core::filter;

/// Weeks of `month`'s month as rows of 7 cells, column 0 being `week_start`.
/// Cells outside the month are `None`; rows stop at the week holding the
/// last day, so a month spans 4 to 6 rows.
pub fn month_grid(month: NaiveDate, week_start: WeekStart) -> Vec<[Option<NaiveDate>; 7]> {
    let first = month.with_day(1).unwrap_or(month);
    let lead = match week_start {
        WeekStart::Sunday => first.weekday().num_days_from_sunday(),
        WeekStart::Monday => first.weekday().num_days_from_monday(),
    };
    let mut weeks = Vec::new();
    let Some(mut start) = first.checked_sub_days(Days::new(u64::from(lead))) else {
        return weeks;
    };
    while start <= last_of_month(first) {
        let mut row = [None; 7];
        for (col, cell) in row.iter_mut().enumerate() {
            *cell = start
                .checked_add_days(Days::new(col as u64))
                .filter(|d| d.month() == first.month() && d.year() == first.year());
        }
        weeks.push(row);
        match start.checked_add_days(Days::new(7)) {
            Some(next) => start = next,
            None => break,
        }
    }
    weeks
}

/// Last day of `date`'s month.
pub fn last_of_month(date: NaiveDate) -> NaiveDate {
    let first = date.with_day(1).unwrap_or(date);
    first
        .checked_add_months(Months::new(1))
        .and_then(|next| next.pred_opt())
        .unwrap_or(date)
}

impl App {
    /// Day highlighted in the calendar view.
    pub fn calendar_day(&self) -> NaiveDate {
        self.calendar_day
    }

    /// `C`: open the calendar, or go back to the list from it. A visual
    /// selection can't act on calendar cells, so Visual drops to Normal.
    pub fn toggle_calendar_view(&mut self) {
        if self.view == View::Calendar {
            self.set_view(View::List);
            return;
        }
        if self.mode == Mode::Visual {
            self.mode = Mode::Normal;
        }
        self.set_view(View::Calendar);
    }

    /// Move the selected day by `n` days (negative moves back).
    pub fn calendar_move_days(&mut self, n: i64) {
        let day = self.calendar_day;
        let moved = if n >= 0 {
            day.checked_add_days(Days::new(n.unsigned_abs()))
        } else {
            day.checked_sub_days(Days::new(n.unsigned_abs()))
        };
        if let Some(d) = moved {
            self.calendar_day = d;
        }
    }

    /// Move the selected day by `n` months, clamping to the target month's
    /// last day (Jan 31 + 1 month = Feb 28/29).
    pub fn calendar_move_months(&mut self, n: i32) {
        let day = self.calendar_day;
        let moved = if n >= 0 {
            day.checked_add_months(Months::new(n.unsigned_abs()))
        } else {
            day.checked_sub_months(Months::new(n.unsigned_abs()))
        };
        if let Some(d) = moved {
            self.calendar_day = d;
        }
    }

    /// Select today.
    pub fn calendar_go_today(&mut self) {
        if let Ok(d) = NaiveDate::parse_from_str(self.today(), "%Y-%m-%d") {
            self.calendar_day = d;
        }
    }

    /// Enter: switch to the list filtered to the selected day, through the
    /// same due-date filter `fd` sets (so a timed `due:` counts for its
    /// day). The `/`-search is dropped: the grid ignores it, and the list
    /// should show the tasks the day panel showed.
    pub fn calendar_filter_selected_day(&mut self) {
        let day = self.calendar_day.format("%Y-%m-%d").to_string();
        self.set_view(View::List);
        self.filter.due = Some(day);
        self.set_search(String::new());
    }

    /// Tasks due in `from..=to`, keyed by due date (the date part of a timed
    /// `due:`), each day in time order with untimed tasks after, ties by
    /// priority. Applies what the list applies — the project/context lists,
    /// the `fd` due filter and the show-done / show-future / show-blocked
    /// toggles — except the `/`-search, so the grid stays a whole-month
    /// view. Tasks with an unparseable `due:` are skipped.
    pub fn calendar_tasks(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> BTreeMap<NaiveDate, Vec<usize>> {
        let tasks = self.store.tasks();
        let unsearched = Filter {
            search: String::new(),
            ..self.filter.clone()
        };
        let mut days: BTreeMap<NaiveDate, Vec<usize>> = BTreeMap::new();
        for i in self.list_matches(&unsearched, &blocked_flags(tasks)) {
            let Some(due) = tasks[i]
                .due
                .as_deref()
                .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            else {
                continue;
            };
            if (from..=to).contains(&due) {
                days.entry(due).or_default().push(i);
            }
        }
        for idxs in days.values_mut() {
            filter::sort_by_prefs(idxs, tasks, Sort::Due, &self.prefs.statuses);
        }
        days
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).expect("valid date")
    }

    fn days(grid: &[[Option<NaiveDate>; 7]]) -> Vec<NaiveDate> {
        grid.iter().flatten().flatten().copied().collect()
    }

    #[test]
    fn grid_places_first_day_under_its_weekday_for_each_week_start() {
        // May 2026 starts on a Friday.
        let sun = month_grid(d(2026, 5, 20), WeekStart::Sunday);
        assert_eq!(sun[0][5], Some(d(2026, 5, 1)));
        assert!(sun[0][..5].iter().all(Option::is_none));
        let mon = month_grid(d(2026, 5, 20), WeekStart::Monday);
        assert_eq!(mon[0][4], Some(d(2026, 5, 1)));
        assert!(mon[0][..4].iter().all(Option::is_none));
    }

    #[test]
    fn grid_covers_every_day_once_across_month_lengths() {
        for (y, m, len) in [(2026, 2, 28), (2028, 2, 29), (2026, 4, 30), (2026, 12, 31)] {
            for ws in [WeekStart::Sunday, WeekStart::Monday] {
                let grid = month_grid(d(y, m, 1), ws);
                let expected: Vec<NaiveDate> = (1..=len).map(|day| d(y, m, day)).collect();
                assert_eq!(days(&grid), expected, "{y}-{m} {ws}");
                // No trailing all-blank week.
                assert!(grid.last().is_some_and(|w| w.iter().any(Option::is_some)));
            }
        }
    }

    #[test]
    fn grid_row_count_depends_on_week_start() {
        // Feb 2026 starts on a Sunday: exactly four Sunday-led weeks, but a
        // Monday-led grid needs a fifth row for the leading Sunday.
        assert_eq!(month_grid(d(2026, 2, 1), WeekStart::Sunday).len(), 4);
        assert_eq!(month_grid(d(2026, 2, 1), WeekStart::Monday).len(), 5);
        // Aug 2026 starts on a Saturday and has 31 days: six Sunday-led rows.
        assert_eq!(month_grid(d(2026, 8, 1), WeekStart::Sunday).len(), 6);
        assert_eq!(month_grid(d(2026, 8, 1), WeekStart::Monday).len(), 6);
    }

    #[test]
    fn last_of_month_handles_leap_years_and_december() {
        assert_eq!(last_of_month(d(2028, 2, 10)), d(2028, 2, 29));
        assert_eq!(last_of_month(d(2026, 2, 10)), d(2026, 2, 28));
        assert_eq!(last_of_month(d(2026, 12, 1)), d(2026, 12, 31));
    }

    #[test]
    fn navigation_crosses_month_and_year_boundaries() {
        let mut app = build_app("");
        assert_eq!(app.calendar_day(), d(2026, 5, 6), "starts on today");
        app.calendar_day = d(2026, 12, 31);
        app.calendar_move_days(1);
        assert_eq!(app.calendar_day(), d(2027, 1, 1));
        app.calendar_move_days(-7);
        assert_eq!(app.calendar_day(), d(2026, 12, 25));
        app.calendar_day = d(2026, 1, 31);
        app.calendar_move_months(1);
        assert_eq!(app.calendar_day(), d(2026, 2, 28), "clamps to month end");
        app.calendar_move_months(-2);
        assert_eq!(app.calendar_day(), d(2025, 12, 28));
        app.calendar_go_today();
        assert_eq!(app.calendar_day(), d(2026, 5, 6));
    }

    #[test]
    fn calendar_tasks_apply_filters_and_show_done_but_not_search() {
        let mut app = build_app(
            "(B) Write report +work due:2026-05-08\n\
             (A) Ship +work due:2026-05-08\n\
             Groceries +home due:2026-05-08\n\
             x 2026-05-01 Old +work due:2026-05-08\n\
             Next month +work due:2026-06-01\n\
             Bad date +work due:soon\n",
        );
        let may = |app: &App| app.calendar_tasks(d(2026, 5, 1), d(2026, 5, 31));
        assert_eq!(may(&app)[&d(2026, 5, 8)], vec![1, 0, 2], "priority order");
        app.set_project_filter(Some("work".into()));
        app.set_search("zzz".into());
        assert_eq!(may(&app)[&d(2026, 5, 8)], vec![1, 0]);
        app.prefs.show_done = true;
        assert_eq!(may(&app)[&d(2026, 5, 8)], vec![1, 0, 3]);
        assert_eq!(may(&app).len(), 1, "other months and bad dates excluded");
    }

    #[test]
    fn calendar_tasks_honour_filter_lists_due_filter_and_times() {
        let mut app = build_app(
            "Lunch +home due:2026-05-08T12:30\n\
             (A) Standup +work due:2026-05-08T09:00\n\
             (B) Untimed +work due:2026-05-08\n\
             Gym +health due:2026-05-08T07:00\n\
             Later +work due:2026-05-12T08:00\n",
        );
        let may = |app: &App| app.calendar_tasks(d(2026, 5, 1), d(2026, 5, 31));
        // Timed tasks in time order (by the date part of a timed `due:`),
        // then untimed ones.
        assert_eq!(may(&app)[&d(2026, 5, 8)], vec![3, 1, 0, 2]);
        // Several projects: a task with either one shows.
        app.filter.projects = vec!["work".into(), "home".into()];
        app.recompute_visible();
        assert_eq!(may(&app)[&d(2026, 5, 8)], vec![1, 0, 2]);
        // An `fd` due filter narrows the grid to that day.
        app.filter.due = Some("2026-05-12".into());
        let days = may(&app);
        assert_eq!(days.keys().copied().collect::<Vec<_>>(), [d(2026, 5, 12)]);
    }

    #[test]
    fn enter_filters_list_to_selected_day() {
        let mut app = build_app(
            "Report due:2026-05-08\nDentist due:2026-05-09\nNo due date\nAlso report due:2026-05-08T10:00\n",
        );
        app.set_search("report".into());
        app.toggle_calendar_view();
        assert_eq!(app.view(), View::Calendar);
        app.calendar_move_days(2);
        app.calendar_filter_selected_day();
        assert_eq!(app.view(), View::List);
        assert_eq!(app.filter().due.as_deref(), Some("2026-05-08"));
        assert_eq!(app.filter().search, "", "the grid ignored the search");
        // The timed task sorts first; both match the day.
        assert_eq!(app.visible_indices(), &[3, 0]);
    }

    #[test]
    fn list_and_calendar_share_a_filter_apart_from_the_archive() {
        let mut app = build_app("a +work due:2026-05-08\nb +home due:2026-05-08\n");
        app.set_project_filter(Some("work".into()));
        app.toggle_calendar_view();
        assert_eq!(app.filter().projects, ["work"]);
        app.set_view(View::Archive);
        assert!(app.filter().projects.is_empty());
        app.set_view(View::Calendar);
        assert_eq!(app.filter().projects, ["work"]);
    }

    #[test]
    fn toggle_returns_to_list_and_leaves_visual() {
        let mut app = build_app("a due:2026-05-08\n");
        app.mode = Mode::Visual;
        app.toggle_calendar_view();
        assert_eq!((app.view(), app.mode), (View::Calendar, Mode::Normal));
        app.toggle_calendar_view();
        assert_eq!(app.view(), View::List);
    }
}
