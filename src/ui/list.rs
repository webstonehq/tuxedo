use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, GroupKey, ListDueBucket, Mode, View};
use crate::core::filter;
use crate::theme::{Ink, InkStyle, Theme};
use crate::ui::{header, keep_cursor_visible, task_row};

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.bg.color));

    let [header_area, _spacer, body_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);

    let filter_label = header::filter_label(&app.filter, |d| app.display_day(d));
    header::render(
        frame,
        header_area,
        theme,
        header::HeaderProps {
            title: Some(&display_path(&app.file_path)),
            // title: None,
            // file: &display_path(&app.file_path),
            count: app.visible_indices().len(),
            sort: app.sort_label(),
            filter: filter_label.as_deref(),
        },
    );

    app.view_body_rect[View::List.idx()].set(body_area);

    if app.tasks().is_empty() {
        app.view_row_index[View::List.idx()].replace(Vec::new());
        // The welcome overlay covers the same ground on first run; drawing the
        // empty-state card underneath stacks two boxes on top of each other.
        if app.mode != Mode::Welcome {
            crate::ui::empty::render(frame, body_area, app);
        }
        return;
    }

    let visible = app.visible_indices();
    let groups = app.visible_groups();
    let scroll_cell = &app.view_scroll[View::List.idx()];

    if visible.is_empty() {
        scroll_cell.set(0);
        app.view_row_index[View::List.idx()].replace(Vec::new());
        let para = Paragraph::new(Line::from(Span::styled(
            "   no tasks match",
            Style::default().ink(theme.dim),
        )))
        .style(Style::default().bg(theme.bg.color).ink(theme.fg));
        frame.render_widget(para, body_area);
        return;
    }

    // Pass 1: lay out every line without building any of it, so the scroll
    // offset is known before the (costly) row styling runs.
    let blank = super::density_blank_lines(app.prefs.density);
    let last = visible.len() - 1;
    let cursor_active = app.mode != Mode::Help && app.mode != Mode::Settings;
    let mut slots: Vec<Slot> = Vec::with_capacity(visible.len() * (1 + blank));
    let mut cursor_line: Option<usize> = None;
    // Header line of the cursor task's group when the cursor is on that
    // group's first task, so scrolling up reveals the header too.
    let mut cursor_header_line: Option<usize> = None;
    let mut row_index: Vec<(usize, usize)> = Vec::new();
    let mut last_group: Option<&GroupKey> = None;
    // Index into `app.rows()`: tasks of a collapsed group share one row,
    // its folded header.
    let mut row = 0;

    for (i, (&abs, gk)) in visible.iter().zip(groups.iter()).enumerate() {
        let collapsed = app.is_collapsed(gk);
        // Emit a section header on group transitions. `GroupKey::None`
        // means the list is not grouped; we never render a header for
        // it, so the layout is identical to the pre-grouping version.
        let mut header_line = None;
        if !matches!(gk, GroupKey::None) && last_group != Some(gk) {
            if !slots.is_empty() {
                slots.extend(std::iter::repeat_n(Slot::Blank(" "), blank));
            }
            header_line = Some(slots.len());
            let on_fold = collapsed && row == app.cursor;
            if on_fold {
                cursor_line = Some(slots.len());
            }
            slots.push(Slot::Header {
                gk,
                collapsed,
                focused: on_fold && cursor_active,
            });
            last_group = Some(gk);
            if collapsed {
                // The folded header is a row of its own; clicking it
                // lands the cursor there like `j`/`k` do.
                row_index.push((slots.len() - 1, row));
                row += 1;
            }
        }
        if collapsed {
            continue;
        }
        if row == app.cursor {
            cursor_line = Some(slots.len());
            cursor_header_line = header_line;
        }
        row_index.push((slots.len(), row));
        slots.push(Slot::Task { i, abs, row });
        row += 1;
        if matches!(gk, GroupKey::None) && i != last {
            slots.extend(std::iter::repeat_n(Slot::Blank(""), blank));
        }
    }

    let scroll = keep_cursor_visible(
        scroll_cell.get(),
        cursor_line,
        cursor_header_line,
        body_area.height,
        slots.len(),
    );
    scroll_cell.set(scroll);
    app.view_row_index[View::List.idx()].replace(row_index);

    // Pass 2: build only the lines on screen.
    let start = usize::from(scroll).min(slots.len());
    let end = (start + usize::from(body_area.height)).min(slots.len());
    let window = &slots[start..end];

    // Highlight only the free-text part — a `due:` term filters by date and
    // never appears verbatim in the body.
    let resolved_needle = (!app.filter.search.is_empty())
        .then(|| filter::resolve_needle(&app.filter.search, app.today(), app.prefs.search_mode));
    let match_term: Option<&str> = resolved_needle
        .as_ref()
        .and_then(|n| (!n.text.is_empty()).then_some(n.text.as_str()));
    let counts = window
        .iter()
        .any(|s| matches!(s, Slot::Header { .. }))
        .then(|| group_counts(groups));

    let lines: Vec<Line> = window
        .iter()
        .map(|slot| match *slot {
            Slot::Blank(text) => Line::raw(text),
            Slot::Header {
                gk,
                collapsed,
                focused,
            } => group_header(
                theme,
                gk,
                counts.as_ref().map_or(0, |c| c.lookup(gk)),
                collapsed,
                focused,
                app,
            ),
            Slot::Task { i, abs, row } => {
                let opts = task_row::RowOpts {
                    idx_label: i,
                    cursor: row == app.cursor && cursor_active,
                    multi_mode: app.effective_mode() == Mode::Visual,
                    multi_checked: app.selection.is_selected(abs),
                    selected: app.selection.is_selected(abs),
                    show_line_num: app.prefs.layout.line_num,
                    match_term,
                    search_mode: app.prefs.search_mode,
                    today: app.today(),
                    now: app.now_time(),
                    hidden_keys: &app.prefs.hidden_keys,
                    status_markers: app.prefs.status_markers,
                    date_format: app.prefs.date_format.as_deref(),
                    blocked: app.visible_blocked()[i],
                    tree: app.visible_tree()[i],
                    relative_dates: app.prefs.relative_dates,
                };
                task_row::ellipsize(
                    task_row::build_line(&app.tasks()[abs], opts, theme),
                    body_area.width,
                )
            }
        })
        .collect();

    let para = Paragraph::new(lines).style(Style::default().bg(theme.bg.color).ink(theme.fg));
    frame.render_widget(para, body_area);
}

/// One line of the list body, laid out before any of it is styled.
#[derive(Clone, Copy)]
enum Slot<'a> {
    /// Spacing between rows or groups; the text is what the line holds.
    Blank(&'static str),
    Header {
        gk: &'a GroupKey,
        collapsed: bool,
        focused: bool,
    },
    /// `i` indexes `visible_indices()`, `abs` is the task, `row` its cursor stop.
    Task { i: usize, abs: usize, row: usize },
}

fn display_path(p: &std::path::Path) -> String {
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(rel) = p.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    p.display().to_string()
}

/// Tally rows per `GroupKey` so each header can show its count. Groups are
/// few, so a linear list beats hashing; consecutive rows usually share a
/// group, which the first check catches without a search.
struct GroupCounts<'a> {
    inner: Vec<(&'a GroupKey, usize)>,
}

impl GroupCounts<'_> {
    fn lookup(&self, gk: &GroupKey) -> usize {
        self.inner
            .iter()
            .find(|(k, _)| *k == gk)
            .map_or(0, |(_, n)| *n)
    }
}

fn group_counts(groups: &[GroupKey]) -> GroupCounts<'_> {
    let mut inner: Vec<(&GroupKey, usize)> = Vec::new();
    let mut last: Option<usize> = None;
    for g in groups {
        if matches!(g, GroupKey::None) {
            continue;
        }
        let slot = match last {
            Some(j) if inner[j].0 == g => j,
            _ => match inner.iter().position(|(k, _)| *k == g) {
                Some(j) => j,
                None => {
                    inner.push((g, 0));
                    inner.len() - 1
                }
            },
        };
        inner[slot].1 += 1;
        last = Some(slot);
    }
    GroupCounts { inner }
}

/// Section header. A collapsed group (`za`) adds `[+] N hidden`; when the
/// cursor sits on that folded row it gets the cursor background.
fn group_header<'a>(
    theme: &Theme,
    gk: &GroupKey,
    count: usize,
    collapsed: bool,
    focused: bool,
    app: &App,
) -> Line<'a> {
    let (label, color) = match gk {
        GroupKey::ListPriority(Some(c)) => (format!("PRIORITY {c}"), theme.priority_color(*c)),
        GroupKey::ListPriority(None) => ("NO PRIORITY".to_string(), theme.dim),
        GroupKey::ListDue(b) => (b.label().to_string(), due_bucket_color(theme, *b)),
        GroupKey::ListStatus(Some(s)) => (filter::status_label(s), theme.accent),
        GroupKey::ListStatus(None) => ("NO STATUS".to_string(), theme.dim),
        GroupKey::Done => ("DONE".to_string(), theme.done),
        // Defensive fallthrough — not produced under List view.
        GroupKey::ArchiveDate(d) => (d.clone(), theme.accent),
        GroupKey::None => (String::new(), theme.fg),
    };

    let show_task_count = app.prefs.layout.task_count;
    let mut char_count = super::display_width(&label);
    let mut task_count: Span = Span::raw("   ");
    if show_task_count {
        char_count += count.to_string().len();
        task_count = Span::styled(format!("({})", count), Style::default().ink(theme.dim));
    }
    let fold = collapsed.then(|| format!("[+] {count} hidden  "));
    char_count += fold.as_ref().map_or(0, String::len);
    let divider_length = 80usize.saturating_sub(char_count);

    let mut spans = vec![
        Span::raw(" "),
        task_count,
        Span::raw("  "),
        Span::styled(
            label,
            Style::default().ink(color).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
    ];
    if let Some(fold) = fold {
        spans.push(Span::styled(
            fold,
            Style::default().ink(color).add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        "─".repeat(divider_length),
        Style::default().ink(theme.border),
    ));
    if focused && let Some(fg) = theme.el.list_cursor_fg {
        for span in &mut spans {
            span.style = span.style.ink(fg);
        }
    }
    let line = Line::from(spans);
    if focused {
        line.style(Style::default().bg(theme.cursor.color))
    } else {
        line
    }
}

fn due_bucket_color(theme: &Theme, b: ListDueBucket) -> Ink {
    match b {
        ListDueBucket::Overdue => theme.overdue,
        ListDueBucket::Today => theme.today,
        ListDueBucket::ThisWeek => theme.accent,
        ListDueBucket::NextWeek => theme.accent,
        ListDueBucket::Later => theme.accent,
        ListDueBucket::NoDue => theme.dim,
    }
}

#[cfg(test)]
mod tests {
    use crate::app::GroupKey;
    use crate::app::test_support::build_app;
    use crate::theme::MUTED;

    #[test]
    fn group_header_divider_spans_the_same_width_for_wide_labels() {
        let app = build_app("a task\n");
        let header = |status: &str| {
            let gk = GroupKey::ListStatus(Some(status.to_string()));
            super::group_header(&MUTED, &gk, 2, false, false, &app).width()
        };
        assert_eq!(header("研究中"), header("doing"));
    }

    #[test]
    fn scrolled_list_draws_the_cursor_row_and_maps_clicks_to_it() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::layout::Rect;

        use crate::app::View;

        let raw: String = (0..50).map(|i| format!("task {i:02}\n")).collect();
        let mut app = build_app(&raw);
        app.cursor = 40;
        let want = format!("task {:02}", app.cur_abs().expect("cursor on a task"));
        // Header + spacer + a six-line body.
        let (w, h) = (60, 8);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("terminal");
        terminal
            .draw(|f| super::render(f, Rect::new(0, 0, w, h), &app))
            .expect("draw");
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (2..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let at = rows
            .iter()
            .position(|r| r.contains('▸'))
            .unwrap_or_else(|| panic!("cursor row scrolled away\n{rows:#?}"));
        assert!(rows[at].contains(&want), "{rows:#?}");
        // The click index points at the line the cursor row landed on.
        let scroll = usize::from(app.view_scroll[View::List.idx()].get());
        let line = app.view_row_index[View::List.idx()]
            .borrow()
            .iter()
            .find(|&&(_, row)| row == 40)
            .map(|&(line, _)| line);
        assert_eq!(line, Some(scroll + at));
    }
}
