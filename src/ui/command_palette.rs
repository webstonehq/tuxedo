use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::app::App;
use crate::app::palette::{self, ENTRIES};
use crate::theme::{InkStyle, Theme};
use crate::ui::dialog::{draft_cursor_spans, scroll_to_cursor};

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
            Span::styled(" · command ", Style::default().ink(theme.dim)),
        ]))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let bg = Style::default().bg(theme.panel.color).ink(theme.fg);

    let hits = app.command_palette.hits();
    // Footer reserved (1 row) + divider (1 row); the rest is for input + list.
    let [input_area, divider_area, list_area, footer_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let mut input_spans = vec![
        Span::raw(" "),
        Span::styled(
            ">",
            Style::default()
                .ink(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];
    // Scroll the query sideways so the cursor stays inside the row.
    let text_w = usize::from(input_area.width).saturating_sub(3);
    let text = app.draft.text();
    let cursor = app.draft.cursor().min(text.len());
    let start = scroll_to_cursor(text, cursor, text_w);
    input_spans.extend(draft_cursor_spans(
        &text[start..],
        cursor - start,
        theme.fg.color,
        theme.panel.color,
    ));
    let summary = if app.draft.text().is_empty() {
        String::new()
    } else {
        format!("  {} matches", hits.len())
    };
    input_spans.push(Span::styled(summary, Style::default().ink(theme.dim)));
    frame.render_widget(
        Paragraph::new(Line::from(input_spans).style(bg)).style(bg),
        input_area,
    );

    frame.render_widget(
        Paragraph::new(
            Line::from(Span::styled(
                "─".repeat(usize::from(divider_area.width)),
                Style::default().ink(theme.border),
            ))
            .style(bg),
        )
        .style(bg),
        divider_area,
    );

    let list_h = usize::from(list_area.height);
    if hits.is_empty() {
        let line = Line::from(vec![
            Span::raw("  "),
            Span::styled("no matches", Style::default().ink(theme.dim)),
        ])
        .style(bg);
        frame.render_widget(Paragraph::new(line).style(bg), list_area);
    } else {
        let cursor = app.command_palette.cursor.min(hits.len() - 1);
        // Window the list so the cursor stays on-screen.
        let start = if cursor < list_h {
            0
        } else {
            cursor + 1 - list_h
        };
        let end = (start + list_h).min(hits.len());
        let lines: Vec<Line> = hits[start..end]
            .iter()
            .enumerate()
            .map(|(i, hit)| {
                let abs = start + i;
                let is_sel = abs == cursor;
                let entry = ENTRIES[hit.entry_idx];
                render_row(
                    entry,
                    app.keybinds.effective_keys(entry.action),
                    &hit.match_positions,
                    is_sel,
                    list_area.width,
                    theme,
                )
            })
            .collect();
        frame.render_widget(Paragraph::new(lines).style(bg), list_area);
    }

    let footer = Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "↑↓ / Ctrl-N/P",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" navigate · ", Style::default().ink(theme.dim)),
        Span::styled(
            "Enter",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" run · ", Style::default().ink(theme.dim)),
        Span::styled(
            "Esc",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" cancel", Style::default().ink(theme.dim)),
    ])
    .style(bg);
    frame.render_widget(Paragraph::new(footer).style(bg), footer_area);
}

fn render_row<'a>(
    entry: palette::PaletteEntry,
    keys: Vec<String>,
    match_positions: &[usize],
    selected: bool,
    width: u16,
    theme: &Theme,
) -> Line<'a> {
    // Layout per row: " ▶ <label, match-highlighted, padded>   <keys dimmed> "
    // Selected rows get a cursor mark, bold label, and accent-tinted bg.
    let bg = if selected { theme.cursor } else { theme.panel };
    let label_fg = theme.fg;
    let dim_fg = theme.dim;
    let hl_style = Style::default()
        .ink(theme.bg)
        .bg(theme.matched.color)
        .add_modifier(Modifier::BOLD);
    let label_style = if selected {
        Style::default()
            .ink(label_fg)
            .bg(bg.color)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().ink(label_fg).bg(bg.color)
    };

    let mut spans: Vec<Span<'a>> = Vec::new();
    spans.push(Span::styled(
        if selected { " ▶ " } else { "   " },
        Style::default()
            .fg(if selected {
                theme.accent.color
            } else {
                bg.color
            })
            .bg(bg.color)
            .add_modifier(Modifier::BOLD),
    ));

    // Label with per-byte match highlighting. `entry.label` is `&'static
    // str`, so all of these slices are `&'static str` and the spans borrow
    // them — no allocation per row.
    let total = usize::from(width);
    // Keep a complete key visible before spending space on a long label.
    // Help retains the full alias list when the palette cannot fit it.
    let all_keys = keys.join(" / ");
    let keys = if Line::raw(all_keys.as_str()).width() <= total.saturating_sub(12) {
        all_keys
    } else {
        keys.into_iter()
            .find(|key| Line::raw(key.as_str()).width() <= total.saturating_sub(8))
            .unwrap_or_default()
    };
    let keys_cols = Line::raw(keys.as_str()).width() + 1;
    let label_budget = total.saturating_sub(keys_cols + 4);
    let mut label_end = 0;
    let mut label_width = 0;
    for (offset, ch) in entry.label.char_indices() {
        let char_width = Span::raw(ch.to_string()).width();
        if label_width + char_width > label_budget {
            break;
        }
        label_width += char_width;
        label_end = offset + ch.len_utf8();
    }
    let label = &entry.label[..label_end];
    let truncated = label_end < entry.label.len();
    let mut cursor = 0usize;
    for &p in match_positions {
        if p < cursor || p >= label.len() {
            continue;
        }
        if cursor < p {
            spans.push(Span::styled(&label[cursor..p], label_style));
        }
        // Match offsets land on char boundaries (see `subseq_match_ci`).
        let ch_len = label[p..].chars().next().map(char::len_utf8).unwrap_or(1);
        spans.push(Span::styled(&label[p..p + ch_len], hl_style));
        cursor = p + ch_len;
    }
    if cursor < label.len() {
        spans.push(Span::styled(&label[cursor..], label_style));
    }

    if truncated {
        spans.push(Span::styled("…", label_style));
    }
    // Pad to right-align the complete keys.
    let label_cols = label_width + usize::from(truncated) + 3;
    if label_cols + keys_cols < total {
        spans.push(Span::styled(
            " ".repeat(total - label_cols - keys_cols),
            Style::default().bg(bg.color),
        ));
    }
    spans.push(Span::styled(
        keys,
        Style::default().ink(dim_fg).bg(bg.color),
    ));
    spans.push(Span::styled(" ", Style::default().bg(bg.color)));

    Line::from(spans).style(Style::default().bg(bg.color))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    use crate::app::test_support::build_app;

    #[test]
    fn palette_input_scrolls_long_query_to_keep_the_cursor_visible() {
        let mut app = build_app("a task\n");
        app.draft_set_insert(format!("{}END", "x".repeat(60)));
        let (w, h) = (24, 8);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::render(f, Rect::new(0, 0, w, h), &app))
            .unwrap();
        let buf = terminal.backend().buffer();
        // Row 1 is the input line inside the border.
        let row: String = (0..w).map(|x| buf[(x, 1)].symbol()).collect();
        assert!(row.contains("END█│"), "cursor should stay in view\n{row}");
    }
}
