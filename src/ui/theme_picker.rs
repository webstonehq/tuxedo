use crate::theme::InkStyle;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::app::App;
use crate::theme;

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let all = theme::all();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .ink(theme.dialog_border())
                .bg(theme.panel.color),
        )
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "tuxedo",
                Style::default()
                    .ink(theme.dialog_title())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · themes ", Style::default().ink(theme.dim)),
        ]))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let bg = Style::default().bg(theme.panel.color).ink(theme.fg);

    let [list_area, footer_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);

    let cur = app.prefs.theme_idx();

    let lines: Vec<Line> = all
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let is_sel = i == cur;
            let row_bg = if is_sel { theme.cursor } else { theme.panel };
            let sigil_fg = if is_sel { theme.accent } else { row_bg };
            Line::from(vec![
                Span::styled(
                    if is_sel { " ▶ " } else { "   " },
                    Style::default()
                        .ink(sigil_fg)
                        .bg(row_bg.color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    t.name,
                    Style::default()
                        .ink(theme.fg)
                        .bg(row_bg.color)
                        .add_modifier(if is_sel {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
            ])
            .style(Style::default().bg(row_bg.color))
        })
        .collect();

    frame.render_widget(Paragraph::new(lines).style(bg), list_area);

    let footer = Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "j/k/T",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" navigate · ", Style::default().ink(theme.dim)),
        Span::styled(
            "Enter",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" select · ", Style::default().ink(theme.dim)),
        Span::styled(
            "Esc",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" cancel", Style::default().ink(theme.dim)),
    ])
    .style(bg);
    frame.render_widget(Paragraph::new(footer).style(bg), footer_area);
}
