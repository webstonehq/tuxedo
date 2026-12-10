use crate::theme::InkStyle;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::task_row::ellipsize;
use crate::app::App;
use crate::link::Link;

const MIN_W: u16 = 44;
const MAX_W: u16 = 100;
/// Cells before a row's label: ` ▶ ` plus the `1 ` shortcut digit.
const GUTTER: usize = 5;
/// Gap between a templated label and the URL it expands to.
const GAP: &str = "  ";

/// The URL shown after `link`'s label, or `None` when the label already
/// spells it out (a bare URL or a `link:<url>` tag).
fn expansion(link: &Link) -> Option<&str> {
    (!link.label.ends_with(&link.url)).then_some(link.url.as_str())
}

/// Overlay size: wide enough for the longest row within `[MIN_W, MAX_W]`,
/// one row per link plus a spacer and the footer inside a border.
pub fn size_for(app: &App) -> (u16, u16) {
    let widest = app
        .link_pick
        .iter()
        .map(|l| GUTTER + l.label.width() + expansion(l).map_or(0, |u| GAP.len() + u.width()) + 1)
        .max()
        .unwrap_or(0);
    let w = u16::try_from(widest + 2)
        .unwrap_or(MAX_W)
        .clamp(MIN_W, MAX_W);
    let h = u16::try_from(app.link_pick.len() + 4).unwrap_or(u16::MAX);
    (w, h)
}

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
            Span::styled(" · open link ", Style::default().ink(theme.dim)),
        ]))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [list_area, footer_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);

    let lines: Vec<Line> = app
        .link_pick
        .iter()
        .enumerate()
        .map(|(i, link)| {
            let is_sel = i == app.link_pick_idx;
            let row_bg = if is_sel { theme.cursor } else { theme.panel };
            let sigil_fg = if is_sel { theme.accent } else { row_bg };
            let digit = if i < 9 {
                format!("{} ", i + 1)
            } else {
                "  ".to_string()
            };
            let mut spans = vec![
                Span::styled(
                    if is_sel { " ▶ " } else { "   " },
                    Style::default()
                        .ink(sigil_fg)
                        .bg(row_bg.color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(digit, Style::default().ink(theme.dim).bg(row_bg.color)),
                Span::styled(
                    link.label.as_str(),
                    Style::default()
                        .ink(theme.fg)
                        .bg(row_bg.color)
                        .add_modifier(if is_sel {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
            ];
            if let Some(url) = expansion(link) {
                spans.push(Span::styled(
                    format!("{GAP}{url}"),
                    Style::default().ink(theme.dim).bg(row_bg.color),
                ));
            }
            ellipsize(
                Line::from(spans).style(Style::default().bg(row_bg.color)),
                list_area.width.saturating_sub(1),
            )
        })
        .collect();
    // Keep the highlighted row on screen when the terminal is too short for
    // every link.
    let scroll = (app.link_pick_idx + 1).saturating_sub(usize::from(list_area.height));
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((u16::try_from(scroll).unwrap_or(0), 0))
            .style(Style::default().bg(theme.panel.color).ink(theme.fg)),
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
        Span::styled("/", Style::default().ink(theme.dim)),
        key("1-9"),
        Span::styled(" open · ", Style::default().ink(theme.dim)),
        key("Esc"),
        Span::styled(" cancel", Style::default().ink(theme.dim)),
    ]);
    frame.render_widget(
        Paragraph::new(footer).style(Style::default().bg(theme.panel.color)),
        footer_area,
    );
}
