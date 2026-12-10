//! Pure filtering, sorting, and grouping helpers over `[Task]`.
//!
//! These take plain data (`&Task` / `&[Task]` + `Filter`/`Sort` + flags) and
//! return decisions or orderings. They hold no view state, so both the TUI's
//! `recompute_visible` (which owns the visible-index cache) and the CLI's
//! `list`/`listpri`/`listproj`/`listcon` commands reuse them.

use std::cmp::Ordering;

use chrono::{Datelike, Days, NaiveDate};

use crate::app::{Filter, FilterOrder, Sort, WeekStart};
use crate::due_filter;
use crate::search::{SearchMode, match_ci};
use crate::threshold;
use crate::todo::{self, Task};

/// Which canonical bucket a List-view row belongs to when the active sort is
/// `Sort::Due`. `NoDue` covers tasks with no `due:` tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListDueBucket {
    Overdue,
    Today,
    ThisWeek,
    NextWeek,
    Later,
    NoDue,
}

impl ListDueBucket {
    pub fn label(self) -> &'static str {
        match self {
            ListDueBucket::Overdue => "OVERDUE",
            ListDueBucket::Today => "TODAY",
            ListDueBucket::ThisWeek => "THIS WEEK",
            ListDueBucket::NextWeek => "NEXT WEEK",
            ListDueBucket::Later => "LATER",
            ListDueBucket::NoDue => "NO DUE DATE",
        }
    }
}

pub fn get_week_cutoff(today: &str, week_start: &WeekStart) -> Option<(String, String)> {
    let today = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok()?;
    let weekday = today.weekday();

    let days_from_start_week = match week_start {
        WeekStart::Sunday => weekday.num_days_from_sunday(),
        WeekStart::Monday => weekday.num_days_from_monday(),
    };

    let days_til_week_end = 6 - days_from_start_week;

    let end_this_week = today.checked_add_days(Days::new(days_til_week_end as u64))?;
    let end_next_week = today.checked_add_days(Days::new((days_til_week_end + 7) as u64))?;

    Some((end_this_week.to_string(), end_next_week.to_string()))
}

/// If the date cannot be parsed we assign to Later
pub fn due_bucket(task: &Task, today: &str, week_start: &WeekStart) -> ListDueBucket {
    match task.due.as_deref() {
        None => ListDueBucket::NoDue,
        Some(d) => {
            let Some((this_week, next_week)) = get_week_cutoff(today, week_start) else {
                return ListDueBucket::Later;
            };

            match d.cmp(today) {
                Ordering::Less => ListDueBucket::Overdue,
                Ordering::Equal => ListDueBucket::Today,
                Ordering::Greater if d <= this_week.as_str() => ListDueBucket::ThisWeek,
                Ordering::Greater if d <= next_week.as_str() => ListDueBucket::NextWeek,
                Ordering::Greater => ListDueBucket::Later,
            }
        }
    }
}

/// Board columns for the `status:` tag: the configured column order plus
/// the column untagged tasks display under. Values found in the file but
/// missing from `order` are still columns; they follow the configured ones
/// alphabetically.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Statuses {
    /// Configured column order.
    pub order: Vec<String>,
    /// Column for tasks with no `status:` tag. Display-only.
    pub default: Option<String>,
}

impl Statuses {
    /// The column `task` displays under: its tag, else the default column.
    pub fn of<'a>(&'a self, task: &'a Task) -> Option<&'a str> {
        task.status.as_deref().or(self.default.as_deref())
    }

    /// Sort key agreeing with [`Statuses::columns`]: configured columns in
    /// order, then unknown values alphabetically, then no status at all.
    pub fn rank<'a>(&'a self, task: &'a Task) -> (usize, Option<&'a str>) {
        self.rank_of(self.of(task))
    }

    pub fn rank_of<'a>(&self, status: Option<&'a str>) -> (usize, Option<&'a str>) {
        match status {
            Some(s) => match self.order.iter().position(|o| o == s) {
                Some(i) => (i, None),
                None => (self.order.len(), Some(s)),
            },
            None => (self.order.len() + 1, None),
        }
    }

    /// Every column in display order: the configured ones, then values
    /// found in `tasks` (tag or default) but missing from the config,
    /// alphabetically.
    pub fn columns<'a>(&'a self, tasks: &'a [Task]) -> Vec<&'a str> {
        let mut extra: Vec<&str> = tasks
            .iter()
            .filter_map(|t| self.of(t))
            .filter(|s| !self.order.iter().any(|o| o == s))
            .collect();
        extra.sort_unstable();
        extra.dedup();
        self.order.iter().map(String::as_str).chain(extra).collect()
    }

    /// Literal `status:` values on `tasks` with their counts, in board
    /// order. Feeds the `fm` picker and the STATUSES sidebar, which match
    /// the raw tag only (never `default`); callers pick the tasks (open ones
    /// in the list, done.txt in the archive).
    pub fn counts<'a>(&self, tasks: impl IntoIterator<Item = &'a Task>) -> Vec<(&'a str, usize)> {
        let mut out: Vec<(&str, usize)> = Vec::new();
        for s in tasks.into_iter().filter_map(|t| t.status.as_deref()) {
            match out.iter_mut().find(|(n, _)| *n == s) {
                Some((_, c)) => *c += 1,
                None => out.push((s, 1)),
            }
        }
        out.sort_by_key(|(s, _)| self.rank_of(Some(s)));
        out
    }
}

/// Turn user input into a single todo.txt token: trimmed, with inner
/// whitespace runs collapsed to `_` (`in dev` → `in_dev`).
pub fn status_slug(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join("_")
}

/// Group-header label for a status value: uppercased, `_`/`-` as spaces.
pub fn status_label(s: &str) -> String {
    s.replace(['_', '-'], " ").to_uppercase()
}

pub fn sort_by_prefs(idxs: &mut [usize], tasks: &[Task], sort: Sort, statuses: &Statuses) {
    match sort {
        Sort::Priority => idxs.sort_by(cmp_priority(tasks)),
        Sort::Due => idxs.sort_by(cmp_due(tasks)),
        Sort::Status => {
            // Stable: priority inside a column (unprioritized after `(Z)`),
            // file order on ties.
            idxs.sort_by(|&a, &b| {
                let (ta, tb) = (&tasks[a], &tasks[b]);
                statuses
                    .rank(ta)
                    .cmp(&statuses.rank(tb))
                    .then_with(|| cmp_prio(ta.priority, tb.priority))
            });
        }
        Sort::File => { /* preserve order */ }
    }
}

/// A search string resolved once per query: the literal text to match
/// (per [`SearchMode`]), plus an inclusive `due:` range if the query had a
/// parseable `due:` term. Building this is not free — a `due:` value can
/// drive a business-day walk in [`crate::threshold`] — so callers resolve it
/// once per search change via [`resolve_needle`] and reuse it across every
/// task, rather than re-parsing per task inside [`passes_user_filter`].
pub struct ResolvedNeedle {
    /// Remaining free text to match against the task body — the
    /// original search with any parsed `due:` term removed. Equal to the
    /// original search string when no `due:` term parsed.
    pub text: String,
    due_range: Option<(String, String)>,
    mode: SearchMode,
}

/// Resolve `needle` against `today`: pull the first parseable `due:` term out
/// (if any) and compute its inclusive range, leaving the rest as literal
/// search text. An unparseable `due:` term, or a second `due:` term, is left
/// in place as literal text — only the first parseable one is honored.
pub fn resolve_needle(needle: &str, today: &str, mode: SearchMode) -> ResolvedNeedle {
    match extract_due_range(needle, today) {
        Some((rest, range)) => ResolvedNeedle {
            text: rest,
            due_range: Some(range),
            mode,
        },
        None => ResolvedNeedle {
            text: needle.to_string(),
            due_range: None,
            mode,
        },
    }
}

/// Project / context / status / due / search predicate, shared by every
/// view that honors user filters. A task must carry ANY selected project,
/// ANY selected context and ANY selected `status:` value (each check skipped
/// when nothing is selected). `needle` matches the task body
/// case-insensitively, as a subsequence or contiguous substring per its
/// [`SearchMode`]. When it carries a resolved `due:` range, that's matched
/// against `t.due` instead; see [`resolve_needle`].
pub fn passes_user_filter(t: &Task, filter: &Filter, needle: Option<&ResolvedNeedle>) -> bool {
    if !filter.projects.is_empty() && !t.projects.iter().any(|x| filter.projects.contains(x)) {
        return false;
    }
    if !filter.contexts.is_empty() && !t.contexts.iter().any(|x| filter.contexts.contains(x)) {
        return false;
    }
    if let Some(d) = &filter.due
        && t.due.as_deref() != Some(d.as_str())
    {
        return false;
    }
    if !filter.statuses.is_empty()
        && !t
            .status
            .as_ref()
            .is_some_and(|s| filter.statuses.contains(s))
    {
        return false;
    }
    if let Some(needle) = needle {
        if let Some((from, to)) = &needle.due_range {
            match t.due.as_deref() {
                Some(d) if d >= from.as_str() && d <= to.as_str() => {}
                _ => return false,
            }
        }
        if !needle.text.is_empty() {
            let body = todo::body_after_priority(&t.raw);
            if match_ci(body, &needle.text, needle.mode).is_none() {
                return false;
            }
        }
    }
    true
}

/// Pull the first parseable `due:` term out of `needle`, if any, returning
/// the remaining text plus the resolved `(from, to)` range. An unparseable
/// `due:` term is left in place as literal text. `None` when nothing parses,
/// so callers with no `due:` usage see unchanged matching behavior.
fn extract_due_range(needle: &str, today: &str) -> Option<(String, (String, String))> {
    let today_date = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok()?;
    let mut found = None;
    let mut rest: Vec<&str> = Vec::new();
    for term in needle.split_whitespace() {
        if found.is_none()
            && let Some(value) = term.strip_prefix("due:")
            && let Some(range) = due_filter::parse_due_range(value, today_date)
        {
            found = Some(range);
            continue;
        }
        rest.push(term);
    }
    found.map(|range| (rest.join(" "), range))
}

pub fn list_predicate(
    t: &Task,
    show_done: bool,
    show_future: bool,
    today: &str,
    filter: &Filter,
    needle: Option<&ResolvedNeedle>,
) -> bool {
    if t.done && !show_done {
        return false;
    }
    if !show_future && is_future_threshold(t, today) {
        return false;
    }
    passes_user_filter(t, filter, needle)
}

/// True when the task carries a `t:` value that resolves to a date strictly
/// after `today`. Malformed values, missing anchors for relative offsets,
/// and arithmetic overflow all leave the task visible — better to surface a
/// task the user might miss than to hide it because of a bad threshold.
pub fn is_future_threshold(t: &Task, today: &str) -> bool {
    let Some(raw) = t.threshold.as_deref() else {
        return false;
    };
    let Some(spec) = threshold::parse_threshold(raw) else {
        return false;
    };
    let Some(date) = threshold::resolve(&spec, t.due.as_deref(), t.created_date.as_deref()) else {
        return false;
    };
    date.format("%Y-%m-%d").to_string().as_str() > today
}

/// Priority order: `(A)` first through `(Z)`, unprioritized after every
/// letter so it never ties with `(Z)`.
fn cmp_prio(a: Option<char>, b: Option<char>) -> Ordering {
    (a.is_none(), a).cmp(&(b.is_none(), b))
}

/// Sort by priority asc (None last), tie-broken by due-date asc.
fn cmp_priority(tasks: &[Task]) -> impl Fn(&usize, &usize) -> Ordering + '_ {
    |&a, &b| {
        let ta = &tasks[a];
        let tb = &tasks[b];
        cmp_prio(ta.priority, tb.priority).then_with(|| due_sort_key(ta).cmp(&due_sort_key(tb)))
    }
}

/// Sort by due-date asc (None last).
fn cmp_due(tasks: &[Task]) -> impl Fn(&usize, &usize) -> Ordering + '_ {
    |&a, &b| {
        let ta = &tasks[a];
        let tb = &tasks[b];
        due_sort_key(ta)
            .cmp(&due_sort_key(tb))
            .then_with(|| cmp_prio(ta.priority, tb.priority))
    }
}

/// `(date, time)` ordering key: undated tasks sort last (`"z"`), and within
/// a day timed tasks order by time ahead of date-only ones (`"~"` sorts
/// after any digit).
fn due_sort_key(t: &Task) -> (&str, &str) {
    (
        t.due.as_deref().unwrap_or("z"),
        t.due_time.as_deref().unwrap_or("~"),
    )
}

/// Order projects/contexts the same way the filter sidebar does:
/// count descending, then name ascending. Used by both the picker and
/// the sidebar so j/k advances visibly down the list.
pub fn ordered_unique<F>(tasks: &[Task], order: FilterOrder, pick: F) -> Vec<(String, usize)>
where
    F: Fn(&Task) -> &Vec<String>,
{
    count_ordered(tasks.iter().filter(|t| !t.done), order, pick)
}

/// [`ordered_unique`] over an arbitrary task set, counting every task given
/// (the archive view counts done.txt, where every task is done).
pub fn count_ordered<'a, I, F>(tasks: I, order: FilterOrder, pick: F) -> Vec<(String, usize)>
where
    I: IntoIterator<Item = &'a Task>,
    F: Fn(&Task) -> &Vec<String>,
{
    use std::collections::BTreeMap;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for t in tasks {
        for v in pick(t) {
            *counts.entry(v.clone()).or_insert(0) += 1;
        }
    }
    let mut out: Vec<(String, usize)> = counts.into_iter().collect();
    match order {
        FilterOrder::Count => out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0))),
        // Case-insensitive; the raw name breaks ties so `Work`/`work` stay stable.
        FilterOrder::Alpha => out.sort_by_cached_key(|(n, _)| (n.to_lowercase(), n.clone())),
    }
    out
}

pub fn unique_values<F>(tasks: &[Task], order: FilterOrder, pick: F) -> Vec<String>
where
    F: Fn(&Task) -> &Vec<String>,
{
    ordered_unique(tasks, order, pick)
        .into_iter()
        .map(|(n, _)| n)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmp_due_breaks_date_ties_by_priority_with_undated_last() {
        let raw = "c due:2026-06-01\n(B) b due:2026-06-01\n(A) none\n(A) a due:2026-06-01\n(C) early due:2026-05-01\n";
        let tasks = crate::todo::parse_file(raw);
        let mut idxs: Vec<usize> = (0..tasks.len()).collect();
        idxs.sort_by(cmp_due(&tasks));
        let order: Vec<&str> = idxs.iter().map(|&i| tasks[i].raw.as_str()).collect();
        assert_eq!(
            order,
            [
                "(C) early due:2026-05-01",
                "(A) a due:2026-06-01",
                "(B) b due:2026-06-01",
                "c due:2026-06-01",
                "(A) none",
            ]
        );
    }

    #[test]
    fn cmp_priority_ranks_unprioritized_after_z() {
        let raw = "none a\n(Z) z1\n(A) a\nnone b\n(Z) z2\n";
        let tasks = crate::todo::parse_file(raw);
        let mut idxs: Vec<usize> = (0..tasks.len()).collect();
        idxs.sort_by(cmp_priority(&tasks));
        let order: Vec<&str> = idxs.iter().map(|&i| tasks[i].raw.as_str()).collect();
        assert_eq!(order, ["(A) a", "(Z) z1", "(Z) z2", "none a", "none b"]);
    }

    #[test]
    fn cmp_due_breaks_date_ties_with_z_before_unprioritized() {
        let raw = "none due:2026-06-01\n(Z) z due:2026-06-01\nnone2 due:2026-06-01\n";
        let tasks = crate::todo::parse_file(raw);
        let mut idxs: Vec<usize> = (0..tasks.len()).collect();
        idxs.sort_by(cmp_due(&tasks));
        let order: Vec<&str> = idxs.iter().map(|&i| tasks[i].raw.as_str()).collect();
        assert_eq!(
            order,
            [
                "(Z) z due:2026-06-01",
                "none due:2026-06-01",
                "none2 due:2026-06-01"
            ]
        );
    }

    #[test]
    fn cmp_due_orders_timed_tasks_by_time_ahead_of_date_only() {
        let raw = "(A) all day due:2026-06-01\n(C) late due:2026-06-01T17:00\nnext day due:2026-06-02T08:00\n(B) early due:2026-06-01T09:30\n";
        let tasks = crate::todo::parse_file(raw);
        let mut idxs: Vec<usize> = (0..tasks.len()).collect();
        idxs.sort_by(cmp_due(&tasks));
        let order: Vec<&str> = idxs.iter().map(|&i| tasks[i].raw.as_str()).collect();
        assert_eq!(
            order,
            [
                "(B) early due:2026-06-01T09:30",
                "(C) late due:2026-06-01T17:00",
                "(A) all day due:2026-06-01",
                "next day due:2026-06-02T08:00",
            ]
        );
    }

    #[test]
    fn due_range_search_matches_timed_tasks_by_date() {
        let raw = "timed due:2026-08-04T23:59\nout due:2026-08-05T00:00\n";
        let tasks = crate::todo::parse_file(raw);
        let needle = resolved("due:+1w", "2026-07-28");
        let hits: Vec<bool> = tasks
            .iter()
            .map(|t| passes_user_filter(t, &Filter::default(), Some(&needle)))
            .collect();
        assert_eq!(hits, [true, false]);
    }

    #[test]
    fn due_bucket_uses_date_part_of_timed_due() {
        let tasks = crate::todo::parse_file("a due:2026-07-28T08:00\n");
        assert_eq!(
            due_bucket(&tasks[0], "2026-07-28", &WeekStart::Monday),
            ListDueBucket::Today
        );
    }

    #[test]
    fn unique_values_dedups_and_sorts() {
        let raw = "(A) 2026-05-01 a +work +health\n2026-05-01 b +work\n2026-05-01 c +health\n";
        let tasks = crate::todo::parse_file(raw);
        let projects = unique_values(&tasks, FilterOrder::Count, |t| &t.projects);
        assert_eq!(projects, vec!["health".to_string(), "work".to_string()]);
    }

    #[test]
    fn ordered_unique_count_vs_alpha() {
        let raw = "a +zeta\nb +zeta\nc +Beta\nd +alpha\ne +beta\nx done +omega\n";
        let tasks = crate::todo::parse_file(raw);
        let names = |order| -> Vec<String> {
            ordered_unique(&tasks, order, |t| &t.projects)
                .into_iter()
                .map(|(n, _)| n)
                .collect()
        };
        assert_eq!(names(FilterOrder::Count), ["zeta", "Beta", "alpha", "beta"]);
        // Case-insensitive: `Beta` and `beta` sit together, not split by ASCII case.
        assert_eq!(names(FilterOrder::Alpha), ["alpha", "Beta", "beta", "zeta"]);
    }

    fn resolved(needle: &str, today: &str) -> ResolvedNeedle {
        resolve_needle(needle, today, SearchMode::Fuzzy)
    }

    #[test]
    fn due_exact_date_matches_structurally() {
        let raw = "buy milk due:2026-08-01\nbuy eggs due:2026-08-02\n";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let needle = resolved("due:2026-08-01", "2026-07-28");
        assert!(passes_user_filter(&tasks[0], &filter, Some(&needle)));
        assert!(!passes_user_filter(&tasks[1], &filter, Some(&needle)));
    }

    #[test]
    fn due_plus_range_matches_within_window() {
        let raw = "today due:2026-07-28\nin range due:2026-08-04\nout of range due:2026-08-05\n";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let needle = resolved("due:+1w", "2026-07-28");
        for t in &tasks[..2] {
            assert!(passes_user_filter(t, &filter, Some(&needle)));
        }
        assert!(!passes_user_filter(&tasks[2], &filter, Some(&needle)));
    }

    #[test]
    fn due_minus_range_matches_past_window() {
        let raw = "recent due:2026-07-25\ntoday due:2026-07-28\ntoo old due:2026-07-24\n";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let needle = resolved("due:-3d", "2026-07-28");
        for t in &tasks[..2] {
            assert!(passes_user_filter(t, &filter, Some(&needle)));
        }
        assert!(!passes_user_filter(&tasks[2], &filter, Some(&needle)));
    }

    #[test]
    fn due_term_with_no_task_due_date_never_matches() {
        let raw = "no due date at all\n";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let needle = resolved("due:+1w", "2026-07-28");
        assert!(!passes_user_filter(&tasks[0], &filter, Some(&needle)));
    }

    #[test]
    fn invalid_due_term_falls_back_to_literal_search() {
        let raw = "note due:xyz reminder\nunrelated task\n";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let needle = resolved("due:xyz", "2026-07-28");
        assert!(passes_user_filter(&tasks[0], &filter, Some(&needle)));
        assert!(!passes_user_filter(&tasks[1], &filter, Some(&needle)));
    }

    #[test]
    fn second_due_term_falls_back_to_literal_text() {
        // Only the first `due:` term is honored; the second is literal text,
        // so a match here only happens to work because "2026-07-31 do"
        // spells out a `due:-3d` subsequence.
        let raw = "due:2026-07-31 do it\ndue:2026-08-01 other task\n";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let needle = resolved("due:+1w due:-3d", "2026-07-28");
        assert!(passes_user_filter(&tasks[0], &filter, Some(&needle)));
        assert!(!passes_user_filter(&tasks[1], &filter, Some(&needle)));
    }

    #[test]
    fn malformed_task_due_value_compares_lexicographically() {
        // `due:` isn't validated as a real date — the range check is a plain
        // string compare, same as `due_bucket`/`cmp_due`.
        let raw = "garbage due:tbd\nin range due:2026-08-01\n";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let needle = resolved("due:+1w", "2026-07-28");
        assert!(!passes_user_filter(&tasks[0], &filter, Some(&needle)));
        assert!(passes_user_filter(&tasks[1], &filter, Some(&needle)));
    }

    #[test]
    fn due_term_combined_with_free_text() {
        let raw = "buy groceries due:2026-08-01\nbuy stamps due:2026-08-01\n";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let needle = resolved("due:+1w groceries", "2026-07-28");
        assert!(passes_user_filter(&tasks[0], &filter, Some(&needle)));
        assert!(!passes_user_filter(&tasks[1], &filter, Some(&needle)));
    }

    #[test]
    fn search_mode_applies_on_top_of_multi_value_tag_filters() {
        let raw = "weekly sync +work @office
write weekend plan +home @office
weekly review +garden @office
weekly call +work @phone
";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter {
            projects: vec!["work".into(), "home".into()],
            contexts: vec!["office".into()],
            ..Filter::default()
        };
        let hits = |needle: &str, mode| {
            let needle = resolve_needle(needle, "2026-07-28", mode);
            tasks
                .iter()
                .map(|t| passes_user_filter(t, &filter, Some(&needle)))
                .collect::<Vec<_>>()
        };
        // Either mode: the tag lists still drop +garden and @phone.
        assert_eq!(hits("week", SearchMode::Fuzzy), [true, true, false, false]);
        assert_eq!(
            hits("week", SearchMode::Substring),
            [true, true, false, false]
        );
        // Only fuzzy finds the gappy "wkly"; substring needs a contiguous run.
        assert_eq!(hits("wkly", SearchMode::Fuzzy), [true, false, false, false]);
        assert_eq!(hits("wkly", SearchMode::Substring), [false; 4]);
    }

    #[test]
    fn substring_mode_requires_contiguous_free_text() {
        let raw = "Write Ledger-CLI Booking Script
Weekly Meeting
";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        let sub = resolve_needle("week", "2026-07-28", SearchMode::Substring);
        assert!(!passes_user_filter(&tasks[0], &filter, Some(&sub)));
        assert!(passes_user_filter(&tasks[1], &filter, Some(&sub)));
        let fuzzy = resolve_needle("week", "2026-07-28", SearchMode::Fuzzy);
        assert!(passes_user_filter(&tasks[0], &filter, Some(&fuzzy)));
        assert!(passes_user_filter(&tasks[1], &filter, Some(&fuzzy)));
    }

    #[test]
    fn due_range_with_free_text_works_in_both_modes() {
        let raw = "buy groceries due:2026-08-01
buy groceries due:2026-09-01
big rocks due:2026-08-01
";
        let tasks = crate::todo::parse_file(raw);
        let filter = Filter::default();
        for mode in [SearchMode::Fuzzy, SearchMode::Substring] {
            let needle = resolve_needle("due:+1w groc", "2026-07-28", mode);
            assert!(passes_user_filter(&tasks[0], &filter, Some(&needle)));
            assert!(!passes_user_filter(&tasks[1], &filter, Some(&needle)));
        }
        // "groc" is a subsequence of "big rocks" but not a substring.
        let fuzzy = resolve_needle("due:+1w groc", "2026-07-28", SearchMode::Fuzzy);
        assert!(passes_user_filter(&tasks[2], &filter, Some(&fuzzy)));
        let sub = resolve_needle("due:+1w groc", "2026-07-28", SearchMode::Substring);
        assert!(!passes_user_filter(&tasks[2], &filter, Some(&sub)));
    }

    #[test]
    fn priority_sort_keeps_due_fallback_and_file_order_for_ties() {
        let tasks = crate::todo::parse_file(
            "(A) later due:2026-06-20\n(B) middle\n(A) same first due:2026-06-01\n(A) sooner due:2026-05-01\n(A) same second due:2026-06-01\nnone\n",
        );
        let mut indices = vec![0, 1, 2, 3, 4, 5];
        sort_by_prefs(&mut indices, &tasks, Sort::Priority, &Statuses::default());
        assert_eq!(indices, [3, 2, 4, 0, 1, 5]);
    }

    fn board() -> Statuses {
        Statuses {
            order: vec!["todo".into(), "doing".into(), "done".into()],
            default: None,
        }
    }

    #[test]
    fn status_sort_orders_configured_then_unknown_then_none() {
        let tasks = crate::todo::parse_file(
            "none\n(B) b status:doing\nz status:zzz\n(A) a status:doing\nt status:todo\nq status:qa\n",
        );
        let mut indices: Vec<usize> = (0..tasks.len()).collect();
        sort_by_prefs(&mut indices, &tasks, Sort::Status, &board());
        assert_eq!(indices, [4, 3, 1, 5, 2, 0]);
    }

    #[test]
    fn status_sort_ranks_unprioritized_after_z_within_a_column() {
        let tasks = crate::todo::parse_file(
            "none status:todo\n(Z) z status:todo\n(A) a status:todo\nnone2 status:todo\n",
        );
        let mut indices: Vec<usize> = (0..tasks.len()).collect();
        sort_by_prefs(&mut indices, &tasks, Sort::Status, &board());
        assert_eq!(indices, [2, 1, 0, 3]);
    }

    #[test]
    fn status_columns_follow_config_then_file_values_alphabetically() {
        let tasks = crate::todo::parse_file("a status:zzz\nb status:qa\nc status:todo\nd\n");
        assert_eq!(
            board().columns(&tasks),
            ["todo", "doing", "done", "qa", "zzz"]
        );
    }

    #[test]
    fn status_counts_cover_literal_tags_in_board_order() {
        let statuses = Statuses {
            default: Some("todo".into()),
            ..board()
        };
        let tasks = crate::todo::parse_file(
            "a status:qa\nb status:doing\nc\nx 2026-01-01 d status:todo\ne status:doing\n",
        );
        let open = tasks.iter().filter(|t| !t.done);
        assert_eq!(statuses.counts(open), [("doing", 2), ("qa", 1)]);
    }

    #[test]
    fn default_status_places_untagged_tasks() {
        let statuses = Statuses {
            default: Some("doing".into()),
            ..board()
        };
        let tasks = crate::todo::parse_file("untagged\nt status:todo\n");
        let mut indices = vec![0, 1];
        sort_by_prefs(&mut indices, &tasks, Sort::Status, &statuses);
        assert_eq!(indices, [1, 0]);
        assert_eq!(statuses.of(&tasks[0]), Some("doing"));
    }

    #[test]
    fn status_filter_matches_the_literal_tag_only() {
        let tasks = crate::todo::parse_file("a status:todo\nb status:todo_later\nc\n");
        let filter = Filter {
            statuses: vec!["todo".into()],
            ..Filter::default()
        };
        let hits: Vec<bool> = tasks
            .iter()
            .map(|t| passes_user_filter(t, &filter, None))
            .collect();
        assert_eq!(hits, [true, false, false]);
    }

    #[test]
    fn status_slug_and_label() {
        assert_eq!(status_slug("  in   dev "), "in_dev");
        assert_eq!(status_label("in_dev-ops"), "IN DEV OPS");
    }

    #[test]
    fn get_week_cutoffs_for_all_configs() {
        let (end_this_week, end_next_week) = get_week_cutoff("2026-06-18", &WeekStart::Sunday)
            .expect("unable to get the week cutoff date");
        assert_eq!(end_this_week, "2026-06-20");
        assert_eq!(end_next_week, "2026-06-27");

        let (end_this_week, end_next_week) = get_week_cutoff("2026-06-18", &WeekStart::Monday)
            .expect("unable to get the week cutoff date");
        assert_eq!(end_this_week, "2026-06-21");
        assert_eq!(end_next_week, "2026-06-28");
    }
}
