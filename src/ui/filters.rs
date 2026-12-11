use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, FilterSection, FilterTarget, View};
use crate::theme::{InkStyle, Theme};

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.panel.color));
    app.filters_rect.set(area);

    // Archive view lists done.txt's tags: its filter narrows done.txt.
    // Counted once per change, not per frame; see `App::sidebar_tally`.
    let tally = app.sidebar_tally();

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
                if tally.projects.is_empty() {
                    lines.push(hint_row(theme, "+project", theme.project.color));
                } else {
                    for (name, count) in &tally.projects {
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
                if tally.contexts.is_empty() {
                    lines.push(hint_row(theme, "@context", theme.context.color));
                } else {
                    for (name, count) in &tally.contexts {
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
                for (f, &count) in saved.iter().zip(&tally.saved) {
                    let active = app.filter().search == f.query;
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
    // Pad by display columns so wide (CJK) names keep the count aligned.
    let width = super::display_width(&padded);
    if width < 16 {
        padded.push_str(&" ".repeat(16 - width));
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

#[cfg(test)]
mod tests {
    use crate::theme::MUTED;

    #[test]
    fn rows_pad_by_display_width() {
        let color = MUTED.project.color;
        let ascii = super::filter_row(&MUTED, "+", "ab", 3, false, color);
        let wide = super::filter_row(&MUTED, "+", "研究", 3, false, color);
        assert_eq!(wide.width(), ascii.width());
        // Nine CJK glyphs (18 columns) still leave the count inside the
        // 26-column pane.
        let long = super::filter_row(&MUTED, "+", "研究计划资料整理库", 3, false, color);
        assert!(long.width() <= 26, "count pushed off the pane");
    }
}
