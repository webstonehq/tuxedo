use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, Filter, FilterTarget, View};
use crate::core::filter;
use crate::theme::Theme;

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.panel));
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
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        )],
    ));
    lines.push(line_pad(theme, vec![Span::raw(" ")]));
    lines.push(line_pad(
        theme,
        vec![Span::styled(
            " PROJECTS",
            Style::default()
                .fg(theme.filters_projects_heading())
                .add_modifier(Modifier::BOLD),
        )],
    ));
    if projects.is_empty() {
        lines.push(hint_row(theme, "+project", theme.project));
    } else {
        for (name, count) in &projects {
            let active = app.filter.project.as_deref() == Some(name.as_str());
            row_index.push((lines.len(), FilterTarget::Project(name.clone())));
            lines.push(filter_row(theme, "+", name, *count, active, theme.project));
        }
    }
    lines.push(line_pad(theme, vec![Span::raw(" ")]));
    lines.push(line_pad(
        theme,
        vec![Span::styled(
            " CONTEXTS",
            Style::default()
                .fg(theme.filters_contexts_heading())
                .add_modifier(Modifier::BOLD),
        )],
    ));
    if contexts.is_empty() {
        lines.push(hint_row(theme, "@context", theme.context));
    } else {
        for (name, count) in &contexts {
            let active = app.filter.context.as_deref() == Some(name.as_str());
            row_index.push((lines.len(), FilterTarget::Context(name.clone())));
            lines.push(filter_row(theme, "@", name, *count, active, theme.context));
        }
    }

    // Saved filters can't be picked in the archive, so hide them there.
    let saved = app.saved_filters();
    if !saved.is_empty() && app.view() == View::List {
        lines.push(line_pad(theme, vec![Span::raw(" ")]));
        lines.push(line_pad(
            theme,
            vec![Span::styled(
                " SAVED",
                Style::default()
                    .fg(theme.filters_saved_heading())
                    .add_modifier(Modifier::BOLD),
            )],
        ));
        let today = app.today();
        let default_filter = Filter::default();
        for f in saved {
            let active = app.filter().search == f.query;
            // Same predicate the list view uses, so a saved `due:` query
            // counts by date range instead of its own literal text.
            let needle = filter::resolve_needle(&f.query, today);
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
                theme.filters_saved(),
            ));
        }
    }

    app.filters_row_index.replace(row_index);

    let para = Paragraph::new(lines).style(Style::default().bg(theme.panel).fg(theme.fg));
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
            Style::default().fg(theme.filters_marker()),
        ),
        Span::styled(padded, Style::default().fg(sigil_color)),
        Span::styled(format!("{:>3}", count), Style::default().fg(theme.dim)),
    ])
    .style(Style::default().bg(bg))
}

fn hint_row<'a>(theme: &Theme, token: &'a str, token_color: ratatui::style::Color) -> Line<'a> {
    Line::from(vec![
        Span::raw("   "),
        Span::styled("tag with ", Style::default().fg(theme.dim)),
        Span::styled(token, Style::default().fg(token_color)),
    ])
    .style(Style::default().bg(theme.panel))
}

fn line_pad<'a>(theme: &Theme, spans: Vec<Span<'a>>) -> Line<'a> {
    Line::from(spans).style(Style::default().bg(theme.panel))
}
