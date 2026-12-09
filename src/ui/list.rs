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

    // Highlight only the free-text part — a `due:` term filters by date and
    // never appears verbatim in the body.
    let resolved_needle = (!app.filter.search.is_empty())
        .then(|| filter::resolve_needle(&app.filter.search, app.today(), app.prefs.search_mode));
    let match_term: Option<&str> = resolved_needle
        .as_ref()
        .and_then(|n| (!n.text.is_empty()).then_some(n.text.as_str()));

    let visible = app.visible_indices();
    let groups = app.visible_groups();
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor_line: Option<usize> = None;
    // Header line of the cursor task's group when the cursor is on that
    // group's first task, so scrolling up reveals the header too.
    let mut cursor_header_line: Option<usize> = None;
    let mut row_index: Vec<(usize, usize)> = Vec::new();

    if visible.is_empty() {
        lines.push(Line::from(Span::styled(
            "   no tasks match".to_string(),
            Style::default().ink(theme.dim),
        )));
    } else {
        let blank = super::density_blank_lines(app.prefs.density);
        let counts = group_counts(groups);
        let last = visible.len().saturating_sub(1);
        let cursor_active = app.mode != Mode::Help && app.mode != Mode::Settings;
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
                if !lines.is_empty() {
                    push_blanks(&mut lines, blank);
                }
                header_line = Some(lines.len());
                let on_fold = collapsed && row == app.cursor;
                if on_fold {
                    cursor_line = Some(lines.len());
                }
                lines.push(group_header(
                    theme,
                    gk,
                    counts.lookup(gk),
                    collapsed,
                    on_fold && cursor_active,
                    app,
                ));
                last_group = Some(gk);
                if collapsed {
                    // The folded header is a row of its own; clicking it
                    // lands the cursor there like `j`/`k` do.
                    row_index.push((lines.len() - 1, row));
                    row += 1;
                }
            }
            if collapsed {
                continue;
            }

            let task = &app.tasks()[abs];
            let blocked = app.visible_blocked()[i];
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
                blocked,
                tree: app.visible_tree()[i],
                relative_dates: app.prefs.relative_dates,
            };
            if row == app.cursor {
                cursor_line = Some(lines.len());
                cursor_header_line = header_line;
            }
            row_index.push((lines.len(), row));
            lines.push(task_row::ellipsize(
                task_row::build_line(task, opts, theme),
                body_area.width,
            ));
            row += 1;
            if matches!(gk, GroupKey::None) && i != last {
                for _ in 0..blank {
                    lines.push(Line::raw(""));
                }
            }
        }
    }

    let scroll_cell = &app.view_scroll[View::List.idx()];
    let scroll = keep_cursor_visible(
        scroll_cell.get(),
        cursor_line,
        cursor_header_line,
        body_area.height,
        lines.len(),
    );
    scroll_cell.set(scroll);
    app.view_row_index[View::List.idx()].replace(row_index);

    let para = Paragraph::new(lines)
        .style(Style::default().bg(theme.bg.color).ink(theme.fg))
        .scroll((scroll, 0));
    frame.render_widget(para, body_area);
}

fn display_path(p: &std::path::Path) -> String {
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(rel) = p.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    p.display().to_string()
}

/// Tally rows per `GroupKey` so each header can show its count without an
/// extra rescan during the render loop. Keyed by a stable string form so
/// `GroupKey::ListPriority(None)` and `ListPriority(Some('A'))` don't collide.
struct GroupCounts {
    inner: std::collections::HashMap<String, usize>,
}

impl GroupCounts {
    fn lookup(&self, gk: &GroupKey) -> usize {
        self.inner.get(&group_count_key(gk)).copied().unwrap_or(0)
    }
}

fn group_counts(groups: &[GroupKey]) -> GroupCounts {
    let mut inner: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for g in groups {
        if matches!(g, GroupKey::None) {
            continue;
        }
        *inner.entry(group_count_key(g)).or_insert(0) += 1;
    }
    GroupCounts { inner }
}

fn group_count_key(gk: &GroupKey) -> String {
    match gk {
        GroupKey::ListPriority(Some(c)) => format!("p:{c}"),
        GroupKey::ListPriority(None) => "p:_".to_string(),
        GroupKey::ListDue(b) => format!("d:{}", b.label()),
        GroupKey::ListStatus(Some(s)) => format!("s:{s}"),
        GroupKey::ListStatus(None) => "s_".to_string(),
        GroupKey::Done => "done".to_string(),
        // Not produced for List view; encode defensively.
        GroupKey::ArchiveDate(d) => format!("a:{d}"),
        GroupKey::None => String::new(),
    }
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
    let mut char_count = label.len();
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

fn push_blanks(lines: &mut Vec<Line>, n: usize) {
    for _ in 0..n {
        lines.push(Line::raw(" "));
    }
}
