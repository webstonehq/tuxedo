use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::app::{App, GroupBy};

/// Overlay size: one row per choice, a spacer and the footer inside a border.
pub const WIDTH: u16 = 44;
pub const HEIGHT: u16 = GroupBy::ALL.len() as u16 + 4;

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.dialog_border()).bg(theme.panel))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "tuxedo",
                Style::default()
                    .fg(theme.dialog_title())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · group by ", Style::default().fg(theme.dim)),
        ]))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [list_area, footer_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);

    let lines: Vec<Line> = GroupBy::ALL
        .iter()
        .enumerate()
        .map(|(i, choice)| {
            let is_sel = i == app.grouping_pick_idx;
            let row_bg = if is_sel { theme.cursor } else { theme.panel };
            let sigil_fg = if is_sel { theme.accent } else { row_bg };
            let current = if *choice == app.prefs.group_by {
                "  (current)"
            } else {
                ""
            };
            Line::from(vec![
                Span::styled(
                    if is_sel { " ▶ " } else { "   " },
                    Style::default()
                        .fg(sigil_fg)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    choice.label(),
                    Style::default()
                        .fg(theme.fg)
                        .bg(row_bg)
                        .add_modifier(if is_sel {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(current, Style::default().fg(theme.dim).bg(row_bg)),
            ])
            .style(Style::default().bg(row_bg))
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel).fg(theme.fg)),
        list_area,
    );

    let key = |text: &'static str| {
        Span::styled(
            text,
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        )
    };
    let footer = Line::from(vec![
        Span::raw("  "),
        key("j/k"),
        Span::styled(" choose · ", Style::default().fg(theme.dim)),
        key("Enter"),
        Span::styled(" apply · ", Style::default().fg(theme.dim)),
        key("Esc"),
        Span::styled(" cancel", Style::default().fg(theme.dim)),
    ]);
    frame.render_widget(
        Paragraph::new(footer).style(Style::default().bg(theme.panel)),
        footer_area,
    );
}
