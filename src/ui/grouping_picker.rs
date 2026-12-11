use crate::theme::InkStyle;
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
            Span::styled(" · group by ", Style::default().ink(theme.dim)),
        ]))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [list_area, footer_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);

    // Window the list so the highlighted choice stays on short terminals.
    let first = (app.grouping_pick_idx + 1).saturating_sub(usize::from(list_area.height));
    let lines: Vec<Line> = GroupBy::ALL
        .iter()
        .enumerate()
        .skip(first)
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
                        .ink(sigil_fg)
                        .bg(row_bg.color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    choice.label(),
                    Style::default()
                        .ink(theme.fg)
                        .bg(row_bg.color)
                        .add_modifier(if is_sel {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(current, Style::default().ink(theme.dim).bg(row_bg.color)),
            ])
            .style(Style::default().bg(row_bg.color))
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel.color).ink(theme.fg)),
        list_area,
    );

    let key = |text: &'static str| {
        Span::styled(
            text,
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        )
    };
    let footer = Line::from(vec![
        Span::raw("  "),
        key("j/k"),
        Span::styled(" choose · ", Style::default().ink(theme.dim)),
        key("Enter"),
        Span::styled(" apply · ", Style::default().ink(theme.dim)),
        key("Esc"),
        Span::styled(" cancel", Style::default().ink(theme.dim)),
    ]);
    frame.render_widget(
        Paragraph::new(footer).style(Style::default().bg(theme.panel.color)),
        footer_area,
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    use crate::app::GroupBy;
    use crate::app::test_support::build_app;

    #[test]
    fn highlighted_choice_stays_visible_on_a_short_terminal() {
        let mut app = build_app("a task\n");
        let last = GroupBy::ALL.len() - 1;
        app.grouping_pick_idx = last;
        // Border + two list rows + footer + border.
        let (w, h) = (super::WIDTH, 5);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::render(f, Rect::new(0, 0, w, h), &app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..w).map(|x| buf[(x, 2)].symbol()).collect();
        assert!(
            row.contains('▶') && row.contains(GroupBy::ALL[last].label()),
            "highlighted choice scrolled out of view\n{row}"
        );
    }
}
