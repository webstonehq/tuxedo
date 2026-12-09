use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, Filter, FilterSection, FilterTarget, View};
use crate::core::filter;
use crate::theme::{InkStyle, Theme};

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.panel.color));
    app.filters_rect.set(area);

    // Archive view lists done.txt's tags: its filter narrows done.txt.
    let projects = app.view_tag_counts(|t| &t.projects);
    let contexts = app.view_tag_counts(|t| &t.contexts);

    let mut lines: Vec<Line> = Vec::new();
    let mut row_index: Vec<(usize, FilterTarget)> = Vec::new();
    lines.push(line_pad(
        theme,
        vec![Span::styled(
            " FILTERS",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        )],
    ));
    for section in &app.prefs.filter_sections {
        match section {
            FilterSection::Projects => {
                lines.push(line_pad(theme, vec![Span::raw(" ")]));
                lines.push(heading(
                    theme,
                    " PROJECTS",
                    theme.filters_projects_heading(),
                ));
                if projects.is_empty() {
                    lines.push(hint_row(theme, "+project", theme.project.color));
                } else {
                    for (name, count) in &projects {
                        let active = app.filter.projects.contains(name);
                        row_index.push((lines.len(), FilterTarget::Project(name.clone())));
                        lines.push(filter_row(
                            theme,
                            "+",
                            name,
                            *count,
                            active,
                            theme.project.color,
                        ));
                    }
                }
            }
            FilterSection::Contexts => {
                lines.push(line_pad(theme, vec![Span::raw(" ")]));
                lines.push(heading(
                    theme,
                    " CONTEXTS",
                    theme.filters_contexts_heading(),
                ));
                if contexts.is_empty() {
                    lines.push(hint_row(theme, "@context", theme.context.color));
                } else {
                    for (name, count) in &contexts {
                        let active = app.filter.contexts.contains(name);
                        row_index.push((lines.len(), FilterTarget::Context(name.clone())));
                        lines.push(filter_row(
                            theme,
                            "@",
                            name,
                            *count,
                            active,
                            theme.context.color,
                        ));
                    }
                }
            }
            FilterSection::Statuses => {
                // Board order, literal tags only — the same values `fm`
                // cycles. Hidden until some task carries a `status:` tag.
                let statuses = app.view_status_counts();
                if statuses.is_empty() {
                    continue;
                }
                lines.push(line_pad(theme, vec![Span::raw(" ")]));
                lines.push(heading(theme, " STATUSES", theme.accent));
                for (name, count) in statuses {
                    let active = app.filter.statuses.iter().any(|s| s == name);
                    row_index.push((lines.len(), FilterTarget::Status(name.to_string())));
                    lines.push(filter_row(
                        theme,
                        "",
                        name,
                        count,
                        active,
                        theme.accent.color,
                    ));
                }
            }
            FilterSection::Saved => {
                // Saved filters can't be picked in the archive, so hide them there.
                let saved = app.saved_filters();
                if saved.is_empty() || app.view() != View::List {
                    continue;
                }
                lines.push(line_pad(theme, vec![Span::raw(" ")]));
                lines.push(heading(theme, " SAVED", theme.filters_saved_heading()));
                let today = app.today();
                let default_filter = Filter::default();
                for f in saved {
                    let active = app.filter().search == f.query;
                    // Same predicate the list view uses, so a saved `due:` query
                    // counts by date range instead of its own literal text.
                    let needle = filter::resolve_needle(&f.query, today, app.prefs.search_mode);
                    let count = app
                        .tasks()
                        .iter()
                        .filter(|t| {
                            !t.done && filter::passes_user_filter(t, &default_filter, Some(&needle))
                        })
                        .count();
                    lines.push(filter_row(
                        theme,
                        "",
                        &f.name,
                        count,
                        active,
                        theme.filters_saved().color,
                    ));
                }
            }
        }
    }

    app.filters_row_index.replace(row_index);

    let para = Paragraph::new(lines).style(Style::default().bg(theme.panel.color).ink(theme.fg));
    frame.render_widget(para, area);
}

fn filter_row<'a>(
    theme: &Theme,
    sigil: &str,
    name: &'a str,
    count: usize,
    active: bool,
    sigil_color: ratatui::style::Color,
) -> Line<'a> {
    let bg = if active { theme.selected } else { theme.panel };
    let prefix = if active { "▸ " } else { "  " };
    let mut padded = format!("{}{}", sigil, name);
    if padded.chars().count() < 16 {
        let pad = 16 - padded.chars().count();
        padded.push_str(&" ".repeat(pad));
    }
    Line::from(vec![
        Span::raw(" "),
        Span::styled(
            prefix.to_string(),
            Style::default().ink(theme.filters_marker()),
        ),
        Span::styled(padded, Style::default().fg(sigil_color)),
        Span::styled(format!("{:>3}", count), Style::default().ink(theme.dim)),
    ])
    .style(Style::default().bg(bg.color))
}

fn hint_row<'a>(theme: &Theme, token: &'a str, token_color: ratatui::style::Color) -> Line<'a> {
    Line::from(vec![
        Span::raw("   "),
        Span::styled("tag with ", Style::default().ink(theme.dim)),
        Span::styled(token, Style::default().fg(token_color)),
    ])
    .style(Style::default().bg(theme.panel.color))
}

fn heading<'a>(theme: &Theme, label: &'a str, ink: crate::theme::Ink) -> Line<'a> {
    line_pad(
        theme,
        vec![Span::styled(
            label,
            Style::default().ink(ink).add_modifier(Modifier::BOLD),
        )],
    )
}

fn line_pad<'a>(theme: &Theme, spans: Vec<Span<'a>>) -> Line<'a> {
    Line::from(spans).style(Style::default().bg(theme.panel.color))
}
