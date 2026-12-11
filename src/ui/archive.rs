use crate::theme::InkStyle;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, GroupKey, Mode, View};
use crate::ui::{header, keep_cursor_visible, task_row};

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.bg.color));

    let [header_area, _sp, body_area] = Layout::vertical([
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
            title: Some("done.txt"),
            // file: "completed",
            count: app.visible_indices().len(),
            sort: "completion-date",
            filter: filter_label.as_deref(),
        },
    );

    app.view_body_rect[View::Archive.idx()].set(body_area);

    let visible = app.visible_indices();
    let groups = app.visible_groups();
    let blank = super::density_blank_lines(app.prefs.density);
    let cursor_active = app.mode != Mode::Help && app.mode != Mode::Settings;

    if visible.is_empty() {
        app.view_row_index[View::Archive.idx()].replace(Vec::new());
        let msg = if app.filter.has_any() {
            "   no archived tasks match the filter"
        } else {
            "   no completed tasks yet"
        };
        let para = Paragraph::new(vec![Line::from(Span::styled(
            msg.to_string(),
            Style::default().ink(theme.dim),
        ))])
        .style(Style::default().bg(theme.bg.color).ink(theme.fg));
        frame.render_widget(para, body_area);
        return;
    }

    // Pass 1: lay out every line without building any of it, so the scroll
    // offset is known before the (costly) row styling runs.
    let mut slots: Vec<Slot> = Vec::with_capacity(visible.len() * (1 + blank));
    let mut last_date: Option<&str> = None;
    let mut cursor_line: Option<usize> = None;
    // Date header of the cursor's group when the cursor is its first task.
    let mut cursor_header_line: Option<usize> = None;
    let mut row_index: Vec<(usize, usize)> = Vec::new();
    // Line of the latest date header.
    let mut header_slot = 0;

    for (i, (&abs, gk)) in visible.iter().zip(groups.iter()).enumerate() {
        let date = match gk {
            GroupKey::ArchiveDate(d) => d.as_str(),
            _ => continue,
        };
        let mut header_line = None;
        if last_date != Some(date) {
            if !slots.is_empty() {
                slots.extend(std::iter::repeat_n(Slot::Blank, blank));
            }
            header_line = Some(slots.len());
            header_slot = slots.len();
            slots.push(Slot::Header { date, count: 0 });
            last_date = Some(date);
        }
        // Rows are sorted by date, so each date is one run under its
        // header; the header's count tallies the run.
        if let Slot::Header { count, .. } = &mut slots[header_slot] {
            *count += 1;
        }
        if i == app.cursor {
            cursor_line = Some(slots.len());
            cursor_header_line = header_line;
        }
        row_index.push((slots.len(), i));
        slots.push(Slot::Task { i, abs });
    }

    let scroll_cell = &app.view_scroll[View::Archive.idx()];
    let scroll = keep_cursor_visible(
        scroll_cell.get(),
        cursor_line,
        cursor_header_line,
        body_area.height,
        slots.len(),
    );
    scroll_cell.set(scroll);
    app.view_row_index[View::Archive.idx()].replace(row_index);

    // Pass 2: build only the lines on screen.
    let start = usize::from(scroll).min(slots.len());
    let end = (start + usize::from(body_area.height)).min(slots.len());
    let window = &slots[start..end];

    let lines: Vec<Line> = window
        .iter()
        .map(|slot| match *slot {
            Slot::Blank => Line::raw(" "),
            Slot::Header { date, count } => Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    app.prefs.display_date(date).into_owned(),
                    Style::default()
                        .ink(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(
                    format!("{count} completed"),
                    Style::default().ink(theme.dim),
                ),
            ]),
            Slot::Task { i, abs } => {
                let opts = task_row::RowOpts {
                    idx_label: i,
                    cursor: i == app.cursor && cursor_active,
                    multi_mode: false,
                    multi_checked: false,
                    selected: false,
                    show_line_num: app.prefs.layout.line_num,
                    match_term: None,
                    search_mode: app.prefs.search_mode,
                    today: app.today(),
                    now: app.now_time(),
                    hidden_keys: &app.prefs.hidden_keys,
                    status_markers: app.prefs.status_markers,
                    date_format: app.prefs.date_format.as_deref(),
                    blocked: false,
                    tree: Default::default(),
                    relative_dates: app.prefs.relative_dates,
                };
                task_row::ellipsize(
                    task_row::build_line(&app.archive().tasks()[abs], opts, theme),
                    body_area.width,
                )
            }
        })
        .collect();

    let para = Paragraph::new(lines).style(Style::default().bg(theme.bg.color).ink(theme.fg));
    frame.render_widget(para, body_area);
}

/// One line of the archive body, laid out before any of it is styled.
#[derive(Clone, Copy)]
enum Slot<'a> {
    Blank,
    /// Date header of a run of tasks completed that day, with its length.
    Header {
        date: &'a str,
        count: usize,
    },
    /// `i` indexes `visible_indices()` (and is the cursor stop); `abs` is
    /// the done.txt task.
    Task {
        i: usize,
        abs: usize,
    },
}
