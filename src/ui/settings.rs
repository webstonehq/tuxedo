use crate::theme::InkStyle;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::App;
use crate::ui::header;

/// Draw the settings screen into `area`. When the rows don't fit, the spacer
/// under the header and the blank separators go first; if it still doesn't
/// fit, the body scrolls from [`App::help_scroll`] (Help and Settings never
/// show together; clamped here, so key handlers can overshoot) and a bottom
/// row shows the visible range.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.bg.color));
    let mut lines: Vec<Line> = Vec::new();
    let density = match app.prefs.density {
        crate::app::Density::Compact => "compact",
        crate::app::Density::Comfortable => "comfortable",
        crate::app::Density::Cozy => "cozy",
    };
    let on = |b: bool| if b { "on" } else { "off" };

    let config_path = app
        .config_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "(unavailable)".into());

    let items: &[(&str, Option<String>)] = &[
        ("FILES", None),
        ("  todo file", Some(app.file_path.display().to_string())),
        ("  config file", Some(config_path)),
        ("", Some("".into())),
        ("DISPLAY", None),
        ("  theme", Some(format!("{} ▾  (T to cycle)", theme.name))),
        ("  density", Some(format!("{} ▾  (D to cycle)", density))),
        (
            "  line numbers",
            Some(format!("{}  (L to toggle)", on(app.prefs.layout.line_num))),
        ),
        ("  task count", Some(on(app.prefs.layout.task_count).into())),
        ("  status bar", Some(on(app.prefs.layout.status_bar).into())),
        (
            "  filter sidebar",
            Some(format!("{}  ([ to toggle)", on(app.prefs.layout.left))),
        ),
        (
            "  detail sidebar",
            Some(format!("{}  (] to toggle)", on(app.prefs.layout.right))),
        ),
        (
            "  show done in list",
            Some(format!("{}  (H to toggle)", on(app.prefs.show_done))),
        ),
        (
            "  show future in list",
            Some(format!("{}  (F to toggle)", on(app.prefs.show_future))),
        ),
        (
            "  show blocked in list",
            Some(format!("{}  (B to toggle)", on(app.prefs.show_blocked))),
        ),
        (
            "  relative dates",
            Some(format!("{}  (R to toggle)", on(app.prefs.relative_dates))),
        ),
        (
            "  status markers",
            Some(app.prefs.status_markers.as_str().into()),
        ),
        ("", Some("".into())),
        ("BEHAVIOR", None),
        (
            "  default sort",
            Some(format!("{} (S to cycle)", app.sort_label())),
        ),
        (
            "  group by",
            Some(format!("{} (fg to choose)", app.prefs.group_by.label())),
        ),
        (
            "  search mode",
            Some(format!("{} (config: search_mode)", app.prefs.search_mode)),
        ),
        ("", Some("".into())),
        ("KEYBINDINGS", None),
        ("  ", Some("press ? for the full list".into())),
    ];

    let rows = area.height.saturating_sub(1);
    // Room for every row plus the spacer under the header.
    let roomy = items.len() < usize::from(rows);
    for (k, v) in items {
        match v {
            None => {
                lines.push(Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        k.to_string(),
                        Style::default()
                            .ink(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
            }
            Some(_) if k.is_empty() => {
                if roomy {
                    lines.push(Line::raw(" "));
                }
            }
            Some(val) => {
                let mut padded = k.to_string();
                let len = padded.chars().count();
                if len < 30 {
                    padded.push_str(&" ".repeat(30 - len));
                }
                lines.push(Line::from(vec![
                    Span::raw(" "),
                    Span::styled(padded, Style::default().ink(theme.fg)),
                    Span::styled(val.clone(), Style::default().ink(theme.dim)),
                ]));
            }
        }
    }

    let total = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let scrolls = total > rows;
    let [header_area, _sp, body_area, hint_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(u16::from(roomy)),
        Constraint::Min(0),
        Constraint::Length(u16::from(scrolls)),
    ])
    .areas(area);

    header::render(
        frame,
        header_area,
        theme,
        header::HeaderProps {
            title: Some("settings"),
            count: app.tasks().len(),
            sort: app.sort_label(),
            filter: None,
        },
    );

    let visible = body_area.height;
    let top = app.help_scroll().min(total.saturating_sub(visible));
    app.set_help_scroll(top);
    let para = Paragraph::new(lines)
        .style(Style::default().bg(theme.bg.color).ink(theme.fg))
        .scroll((top, 0));
    frame.render_widget(para, body_area);
    if scrolls {
        frame.render_widget(
            Line::from(Span::styled(
                format!("j/k scroll · {}–{} of {} ", top + 1, top + visible, total),
                Style::default().ink(theme.dim),
            ))
            .right_aligned(),
            hint_area,
        );
    }
}
