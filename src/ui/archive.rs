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

    // Pre-count rows per date so each header can show "{date}  N completed".
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for g in groups {
        if let GroupKey::ArchiveDate(d) = g {
            *counts.entry(d.as_str()).or_insert(0) += 1;
        }
    }

    let mut lines: Vec<Line> = Vec::new();
    let mut last_date: Option<&str> = None;
    let mut cursor_line: Option<usize> = None;
    // Date header of the cursor's group when the cursor is its first task.
    let mut cursor_header_line: Option<usize> = None;
    let mut row_index: Vec<(usize, usize)> = Vec::new();

    for (i, (&abs, gk)) in visible.iter().zip(groups.iter()).enumerate() {
        let date = match gk {
            GroupKey::ArchiveDate(d) => d.as_str(),
            _ => continue,
        };
        let mut header_line = None;
        if last_date != Some(date) {
            if !lines.is_empty() {
                for _ in 0..blank {
                    lines.push(Line::raw(" "));
                }
            }
            let count = *counts.get(date).unwrap_or(&0);
            header_line = Some(lines.len());
            lines.push(Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    app.prefs.display_date(date).into_owned(),
                    Style::default()
                        .ink(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(
                    format!("{} completed", count),
                    Style::default().ink(theme.dim),
                ),
            ]));
            last_date = Some(date);
        }

        let task = &app.archive().tasks()[abs];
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
        if i == app.cursor {
            cursor_line = Some(lines.len());
            cursor_header_line = header_line;
        }
        row_index.push((lines.len(), i));
        lines.push(task_row::ellipsize(
            task_row::build_line(task, opts, theme),
            body_area.width,
        ));
    }

    let scroll_cell = &app.view_scroll[View::Archive.idx()];
    let scroll = keep_cursor_visible(
        scroll_cell.get(),
        cursor_line,
        cursor_header_line,
        body_area.height,
        lines.len(),
    );
    scroll_cell.set(scroll);
    app.view_row_index[View::Archive.idx()].replace(row_index);

    let para = Paragraph::new(lines)
        .style(Style::default().bg(theme.bg.color).ink(theme.fg))
        .scroll((scroll, 0));
    frame.render_widget(para, body_area);
}
