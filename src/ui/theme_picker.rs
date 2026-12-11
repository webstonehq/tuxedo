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
    // Window the list so the selected theme stays on-screen.
    let first = (cur + 1).saturating_sub(usize::from(list_area.height));

    let lines: Vec<Line> = all
        .iter()
        .enumerate()
        .skip(first)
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    use crate::app::test_support::build_app;
    use crate::theme;

    #[test]
    fn selected_theme_stays_visible_in_a_short_list() {
        let mut app = build_app("a task\n");
        let last = theme::all().len() - 1;
        app.prefs.set_theme_idx(last);
        // Border + one list row + footer + border.
        let (w, h) = (40, 4);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::render(f, Rect::new(0, 0, w, h), &app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..w).map(|x| buf[(x, 1)].symbol()).collect();
        assert!(
            row.contains('▶') && row.contains(theme::all()[last].name),
            "selected theme scrolled out of view\n{row}"
        );
    }
}
