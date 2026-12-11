//! Calendar view (`C`): a month grid of due tasks, plus the selected day's
//! task list drawn in the detail-pane slot.

use std::collections::BTreeMap;

use chrono::{Datelike, NaiveDate};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Filter, View, WeekStart, last_of_month, month_grid};
use crate::theme::InkStyle;
use crate::todo::{self, Task};
use crate::ui::header;
use crate::ui::task_row::{control_ws_as_spaces, relative_date_label};

/// Narrowest cell that still shows a two-digit day number plus the gutter.
const MIN_CELL_W: u16 = 3;

/// Draws the month grid and returns its due tasks by day (see
/// [`App::calendar_tasks`]), which also hold the selected day's tasks for
/// [`render_day_panel`].
pub fn render(frame: &mut Frame, area: Rect, app: &App) -> BTreeMap<NaiveDate, Vec<usize>> {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.bg.color));
    // The grid has no task rows, so clicks must not resolve against the list.
    app.view_body_rect[View::Calendar.idx()].set(Rect::default());

    let [header_area, title_area, body_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);

    let selected = app.calendar_day();
    let first = selected.with_day(1).unwrap_or(selected);
    let by_day = app.calendar_tasks(first, last_of_month(selected));

    // The grid ignores the `/`-search, so the chip only names the filters
    // it applies (projects, contexts, due date).
    let filter_label = header::filter_label(
        &Filter {
            search: String::new(),
            ..app.filter.clone()
        },
        |d| app.display_day(d),
    );
    header::render(
        frame,
        header_area,
        theme,
        header::HeaderProps {
            title: Some("calendar"),
            count: by_day.values().map(Vec::len).sum(),
            sort: "due",
            filter: filter_label.as_deref(),
        },
    );

    let title = Line::from(vec![
        Span::styled("‹  ", Style::default().ink(theme.dim)),
        Span::styled(
            selected.format("%B %Y").to_string(),
            Style::default().ink(theme.fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ›", Style::default().ink(theme.dim)),
    ])
    .centered();
    frame.render_widget(
        Paragraph::new(title).style(Style::default().bg(theme.bg.color)),
        title_area,
    );

    let weeks = month_grid(selected, app.prefs.week_start);
    let rows = weeks.len() as u16;
    if body_area.width < 7 * MIN_CELL_W || body_area.height < rows + 1 {
        frame.render_widget(
            Paragraph::new(Line::styled(
                " window too small for the calendar",
                Style::default().ink(theme.dim),
            ))
            .style(Style::default().bg(theme.bg.color)),
            body_area,
        );
        return by_day;
    }

    let [dow_area, grid_area] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(body_area);
    let cols = Layout::horizontal([Constraint::Ratio(1, 7); 7]).split(dow_area);
    let row_rects = Layout::vertical(vec![
        Constraint::Ratio(1, u32::from(rows));
        usize::from(rows)
    ])
    .split(grid_area);

    let names = match app.prefs.week_start {
        WeekStart::Sunday => ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
        WeekStart::Monday => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
    };
    let dow_style = Style::default()
        .ink(theme.dim)
        .bg(theme.bg.color)
        .add_modifier(Modifier::BOLD);
    for (col, name) in cols.iter().zip(names) {
        let text = fit(&format!(" {name}"), usize::from(col.width));
        frame.render_widget(Paragraph::new(Span::styled(text, dow_style)), *col);
    }

    let today = NaiveDate::parse_from_str(app.today(), "%Y-%m-%d").ok();
    for (week, row) in weeks.iter().zip(row_rects.iter()) {
        for (cell, col) in week.iter().zip(cols.iter()) {
            let Some(date) = cell else { continue };
            let rect = Rect::new(col.x, row.y, col.width, row.height);
            let idxs = by_day.get(date).map(Vec::as_slice).unwrap_or(&[]);
            render_cell(frame, rect, app, *date, idxs, today);
        }
    }
    by_day
}

/// `09:30 ` for a timed `due:`, empty otherwise: the time leads a task's
/// text in both the grid and the day panel.
fn time_prefix(t: &Task) -> String {
    t.due_time
        .as_deref()
        .map(|time| format!("{time} "))
        .unwrap_or_default()
}

/// One day: a band with the day number (and `+N` when tasks overflow), then
/// one truncated task per remaining row, led by its due time when timed. The
/// rightmost column is left as a gutter so neighbouring cells read as
/// separate squares.
fn render_cell(
    frame: &mut Frame,
    rect: Rect,
    app: &App,
    date: NaiveDate,
    idxs: &[usize],
    today: Option<NaiveDate>,
) {
    let theme = app.theme();
    let tasks = app.tasks();
    let inner = Rect {
        width: rect.width.saturating_sub(1),
        ..rect
    };
    let w = usize::from(inner.width);
    let selected = date == app.calendar_day();
    let past = today.is_some_and(|t| date < t);
    let overdue = past && idxs.iter().any(|&i| !tasks[i].done);
    let bg = if selected { theme.cursor } else { theme.bg }.color;
    let band = if selected { theme.cursor } else { theme.panel }.color;

    let mut num_style = Style::default().bg(band).ink(theme.fg);
    if Some(date) == today {
        num_style = num_style.ink(theme.today).add_modifier(Modifier::BOLD);
    } else if overdue {
        num_style = num_style.ink(theme.overdue);
    }
    if selected {
        num_style = num_style.add_modifier(Modifier::BOLD);
    }

    let slots = usize::from(inner.height.saturating_sub(1));
    let shown = idxs.len().min(slots);
    let hidden = idxs.len() - shown;
    let num = format!(" {:>2}", date.day());
    let more = if hidden > 0 {
        format!("+{hidden} ")
    } else {
        String::new()
    };
    let day_line = if more.is_empty() || num.len() + more.len() > w {
        Line::from(Span::styled(fit(&num, w), num_style))
    } else {
        Line::from(vec![
            Span::styled(fit(&num, w - more.len()), num_style),
            Span::styled(more, Style::default().bg(band).ink(theme.dim)),
        ])
    };

    let mut lines = vec![day_line];
    for &i in &idxs[..shown] {
        let t = &tasks[i];
        let style = if t.done {
            Style::default()
                .ink(theme.done)
                .add_modifier(Modifier::CROSSED_OUT)
        } else if past {
            Style::default().ink(theme.overdue)
        } else {
            Style::default().ink(theme.fg)
        };
        let text = format!(" {}{}", time_prefix(t), todo::body_only(&t.raw));
        lines.push(Line::from(Span::styled(fit(&text, w), style.bg(bg))));
    }
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(bg)), inner);
}

/// Detail-pane slot in calendar view: the selected day's tasks, in the same
/// order and with the same filters as the grid. The day reads in
/// `date_format`, followed by its relative label when relative dates are on
/// (else a `today` marker on today). `days` is what [`render`] returned; the
/// selected day always lies inside its month.
pub fn render_day_panel(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    days: &BTreeMap<NaiveDate, Vec<usize>>,
) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.panel.color));
    app.detail_rect.set(area);
    app.detail_token_index.replace(Vec::new());

    let day = app.calendar_day();
    let iso = day.format("%Y-%m-%d").to_string();
    let idxs = days.get(&day).map(Vec::as_slice).unwrap_or(&[]);
    let w = usize::from(area.width).saturating_sub(2);
    let dim = Style::default().ink(theme.dim);

    let mut date_spans = vec![Span::styled(
        format!(" {} {}", day.format("%a"), app.prefs.display_date(&iso)),
        Style::default().ink(theme.fg).add_modifier(Modifier::BOLD),
    )];
    let marker = if app.prefs.relative_dates {
        relative_date_label(&iso, app.today())
    } else {
        (iso == app.today()).then(|| "today".to_string())
    };
    if let Some(label) = marker {
        let ink = if iso == app.today() {
            theme.today
        } else {
            theme.dim
        };
        date_spans.push(Span::styled(
            format!("  {label}"),
            Style::default().ink(ink),
        ));
    }
    let mut lines = vec![
        Line::from(Span::styled(" DAY", dim.add_modifier(Modifier::BOLD))),
        Line::raw(""),
        Line::from(date_spans),
        Line::raw(""),
    ];
    if idxs.is_empty() {
        lines.push(Line::styled(" nothing due", dim));
    }
    for &i in idxs {
        let t = &app.tasks()[i];
        let mut spans = vec![Span::raw(" ")];
        let mut used = 0;
        if t.done {
            spans.push(Span::styled("x ", Style::default().ink(theme.done)));
            used += 2;
        } else if let Some(p) = t.priority {
            spans.push(Span::styled(
                format!("({p}) "),
                Style::default()
                    .ink(theme.priority_color(p))
                    .add_modifier(Modifier::BOLD),
            ));
            used += 4;
        }
        let time = time_prefix(t);
        if !time.is_empty() {
            used += time.chars().count();
            spans.push(Span::styled(time, dim));
        }
        let style = if t.done {
            Style::default().ink(theme.done)
        } else {
            Style::default().ink(theme.fg)
        };
        spans.push(Span::styled(
            fit(&todo::body_only(&t.raw), w.saturating_sub(used)),
            style,
        ));
        lines.push(Line::from(spans));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(" Enter  list this day's tasks", dim));
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel.color).ink(theme.fg)),
        area,
    );
}

/// `s` cut to `w` display columns (ending in `…` when cut) and padded with
/// spaces to exactly `w`, so a styled background covers the whole width.
/// Measured per grapheme, so a ZWJ emoji or a variation-selector sequence
/// is kept or dropped whole at the width the terminal draws it. Tabs show as
/// spaces (see [`control_ws_as_spaces`]).
fn fit(s: &str, w: usize) -> String {
    let s = control_ws_as_spaces(s);
    let mut out = String::new();
    let mut used = 0;
    let total = super::display_width(&s);
    let budget = if total > w { w.saturating_sub(1) } else { w };
    for g in s.graphemes(true) {
        let gw = g.width();
        if used + gw > budget {
            break;
        }
        out.push_str(g);
        used += gw;
    }
    if total > w && w > 0 {
        out.push('…');
        used += 1;
    }
    out.extend(std::iter::repeat_n(' ', w.saturating_sub(used)));
    out
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn fit_truncates_with_ellipsis_and_pads() {
        assert_eq!(fit("hello", 8), "hello   ");
        assert_eq!(fit("hello world", 6), "hello…");
        assert_eq!(fit("日本語", 4), "日… ");
        assert_eq!(fit("abc", 0), "");
    }

    #[test]
    fn fit_measures_whole_graphemes() {
        // A ZWJ family is one 2-column glyph, not three emoji plus joiners.
        assert_eq!(fit("👨‍👩‍👧x", 3), "👨‍👩‍👧x");
        // `❤️` (with VS16) draws two columns wide; cutting it keeps it whole
        // or drops it whole and the result is exactly `w` columns.
        assert_eq!(fit("❤️❤️", 3), "❤️…");
        assert_eq!(super::super::display_width(&fit("❤️❤️", 3)), 3);
    }

    #[test]
    fn fit_shows_tabs_as_spaces() {
        assert_eq!(fit("a\tb", 5), "a b  ");
    }
}
