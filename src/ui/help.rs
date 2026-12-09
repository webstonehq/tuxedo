use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::borrow::Cow;
use unicode_width::UnicodeWidthStr;

use crate::action::{Action, RecAction};
use crate::app::App;
use crate::theme::Theme;

/// A help row: the key label and what it does.
type Entry = (String, Cow<'static, str>);
type Section = (&'static str, Vec<Entry>);

/// Width of the key column. Labels that would leave less than two spaces
/// before the description wrap onto continuation rows, so custom aliases
/// never push the description out of alignment.
const KEY_W: usize = 18;

/// Longest `p` description the help column fits. Past this the ring is
/// dropped from the row rather than colliding with the next column.
const PRIORITY_HINT_BUDGET: usize = 27;

/// Effective task-list keys for one action. Aliases are comma-separated;
/// an action with no reachable key shows `—`.
fn action_keys(app: &App, action: Action) -> String {
    alias_label(app.keybinds.effective_keys(action))
}

fn alias_label(keys: Vec<String>) -> String {
    if keys.is_empty() {
        return "—".into();
    }
    keys.into_iter()
        .map(|key| match key.as_str() {
            "Down" => "↓".into(),
            "Up" => "↑".into(),
            "Left" => "←".into(),
            "Right" => "→".into(),
            _ => key,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One row covering one or more related actions (`/` separates actions).
fn keys(app: &App, actions: &[Action]) -> String {
    actions
        .iter()
        .map(|&action| action_keys(app, action))
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Built-in recurrence aliases left out of the overlay to keep RECURRENCE at
/// three rows (arrows and the unshifted `=` / `_` twins of `+` / `-`). They
/// still work, and the README lists them. Custom keys are always shown.
const REC_IMPLIED: &[(&str, RecAction)] = &[
    ("Down", RecAction::FocusNext),
    ("Up", RecAction::FocusPrev),
    ("Shift-Tab", RecAction::FocusPrev),
    ("Left", RecAction::ValuePrev),
    ("Right", RecAction::ValueNext),
    ("=", RecAction::ValueNext),
    ("_", RecAction::ValuePrev),
];

/// The count row, e.g. `5j / 5k / 5G`, from the first key of each motion.
fn count_keys(app: &App) -> String {
    [Action::CursorDown, Action::CursorUp, Action::CursorBottom]
        .into_iter()
        .filter_map(|action| app.keybinds.effective_keys(action).into_iter().next())
        .map(|key| format!("5{key}"))
        .collect::<Vec<_>>()
        .join(" / ")
}

fn rec_keys(app: &App, actions: &[RecAction]) -> String {
    actions
        .iter()
        .map(|&action| {
            let mut keys = app.keybinds.effective_recurrence_keys(action);
            keys.retain(|key| !REC_IMPLIED.contains(&(key.as_str(), action)));
            alias_label(keys)
        })
        .collect::<Vec<_>>()
        .join(" / ")
}

// Opposed key pairs share a row. The overlay is height-bound (it fills a
// 32-row terminal exactly), so pairing is what buys the room for RECURRENCE
// without pushing FORMAT off the bottom.
fn navigation(app: &App) -> Section {
    use Action::*;
    (
        "NAVIGATION",
        vec![
            (
                keys(app, &[CursorDown, CursorUp]),
                "next / previous task".into(),
            ),
            (
                keys(app, &[CursorTop, CursorBottom]),
                "first / last task".into(),
            ),
            (count_keys(app), "count: move 5 / to #5".into()),
            (
                keys(app, &[HalfPageDown, HalfPageUp]),
                "page down / up".into(),
            ),
        ],
    )
}

fn editing(app: &App) -> Section {
    use Action::*;
    (
        "EDITING",
        vec![
            (keys(app, &[BeginAdd]), "new task".into()),
            (
                keys(app, &[BeginEdit, BeginEditInsert]),
                "edit (normal / insert)".into(),
            ),
            (keys(app, &[Reschedule]), "reschedule task".into()),
            (keys(app, &[ToggleComplete]), "toggle complete".into()),
            (keys(app, &[Delete]), "delete task".into()),
            (
                keys(app, &[CyclePriority]),
                priority_hint(&app.prefs.priority_presets).into(),
            ),
            (
                keys(app, &[MoveTaskDown, MoveTaskUp]),
                "move task down / up".into(),
            ),
            (
                keys(app, &[BeginPromptContext]),
                "add/remove context".into(),
            ),
            (
                keys(app, &[BeginPromptProject, BeginPromptGithub]),
                "add project / issue".into(),
            ),
            (keys(app, &[CopyLine, CopyBody]), "copy line / body".into()),
            (keys(app, &[Undo]), "undo".into()),
        ],
    )
}

/// Motions inside the `↻ REPEAT` overlay that `rec:` opens in the create/edit
/// dialog. Rebindable under `[recurrence]` in `keybinds.toml`.
fn recurrence(app: &App) -> Section {
    use RecAction::*;
    (
        "RECURRENCE (rec:)",
        vec![
            (
                rec_keys(app, &[FocusNext, FocusPrev]),
                "next / prev field".into(),
            ),
            (
                rec_keys(app, &[ValuePrev, ValueNext]),
                "change value".into(),
            ),
            (rec_keys(app, &[Accept, Cancel]), "save / cancel".into()),
        ],
    )
}

fn view(app: &App) -> Section {
    use Action::*;
    (
        "VIEW",
        vec![
            (keys(app, &[BeginSearch]), "fuzzy search".into()),
            (
                keys(app, &[PickProject, PickContext]),
                "filter project/context".into(),
            ),
            (
                keys(app, &[PickSavedFilter, SaveCurrentFilter]),
                "saved filter pick/save".into(),
            ),
            // One row keeps the height-bound overlay from growing.
            (
                keys(app, &[CycleSort, PickGrouping, ToggleGroup]),
                "sort / group by / fold".into(),
            ),
            (keys(app, &[ToggleVisual]), "visual / multi-select".into()),
            (keys(app, &[GoList]), "list view".into()),
            (keys(app, &[ToggleArchiveView]), "archive view".into()),
            (keys(app, &[ArchiveCompleted]), "archive completed".into()),
            (keys(app, &[ToggleShowDone]), "show done in list".into()),
            (keys(app, &[ToggleShowFuture]), "show future in list".into()),
            (
                keys(app, &[ToggleShowBlocked]),
                "show blocked in list".into(),
            ),
            (
                keys(app, &[ToggleLeftPane, ToggleRightPane]),
                "toggle filter / detail".into(),
            ),
            (keys(app, &[OpenThemePicker]), "theme picker".into()),
            (keys(app, &[CycleDensity]), "cycle density".into()),
            (keys(app, &[ToggleLineNum]), "toggle line numbers".into()),
        ],
    )
}

fn system(app: &App) -> Section {
    use Action::*;
    (
        "SYSTEM",
        vec![
            (keys(app, &[OpenCommandPalette]), "command palette".into()),
            (keys(app, &[OpenShare]), "share capture QR".into()),
            (keys(app, &[OpenLink]), "open URL / link: tag".into()),
            (
                keys(app, &[OpenHelp, OpenSettings]),
                "help / settings".into(),
            ),
            (keys(app, &[Quit]), "quit".into()),
        ],
    )
}

const FORMAT: (&str, &[(&str, &str)]) = (
    "FORMAT",
    &[
        ("(A)", "priority A-Z"),
        ("YYYY-MM-DD", "creation / done date"),
        ("+project", "project tag(s)"),
        ("@context", "context tag(s)"),
        ("due:YYYY-MM-DD", "due date (+1w = range)"),
        ("rec:Nu", "recur (u in d/w/m/y/b)"),
        ("rec:+Nu", "strict: anchor on due:"),
        ("x DATE BODY", "completed task prefix"),
    ],
);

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
            Span::styled(" · help ".to_string(), Style::default().fg(theme.dim)),
        ]))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let bg = Style::default().bg(theme.panel).fg(theme.fg);

    // Keybindings (top, two columns) — divider — Format (bottom, two columns).
    // Each half splits sections across left/right; the last section in each
    // column drops its trailing blank so the divider lands tight.
    let kb_lines = two_columns(
        theme,
        inner.width,
        &[navigation(app), editing(app), recurrence(app)],
        &[view(app), system(app)],
    );
    let kb_height = u16::try_from(kb_lines.len()).unwrap_or(u16::MAX);

    let format_entries = |items: &[(&str, &'static str)]| -> Vec<Entry> {
        items
            .iter()
            .map(|&(k, d)| (k.to_string(), d.into()))
            .collect()
    };
    let (fmt_left, fmt_right) = FORMAT.1.split_at(FORMAT.1.len().div_ceil(2));
    let fmt_left_section: Section = (FORMAT.0, format_entries(fmt_left));
    let fmt_right_section: Section = ("", format_entries(fmt_right));
    let fmt_lines = two_columns(
        theme,
        inner.width,
        &[fmt_left_section],
        &[fmt_right_section],
    );

    let [kb_area, divider, fmt_area] = Layout::vertical([
        Constraint::Length(kb_height),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(inner);

    frame.render_widget(Paragraph::new(kb_lines).style(bg), kb_area);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(usize::from(divider.width)),
            Style::default().fg(theme.border),
        )))
        .style(bg),
        divider,
    );
    frame.render_widget(Paragraph::new(fmt_lines).style(bg), fmt_area);
}

/// Render `left` and `right` section lists side-by-side. Each side gets half
/// the available width; rows are zipped so column heights stay aligned. The
/// trailing blank that `render_sections` adds after every section is dropped
/// from the last section in each column — visually that just means the column
/// ends flush with its final entry rather than carrying dead space below.
fn two_columns<'a>(
    theme: &Theme,
    total_width: u16,
    left: &[Section],
    right: &[Section],
) -> Vec<Line<'a>> {
    let left_lines = render_sections_trimmed(theme, left);
    let right_lines = render_sections_trimmed(theme, right);
    let rows = left_lines.len().max(right_lines.len());
    let half = usize::from(total_width / 2);
    let mut out: Vec<Line> = Vec::with_capacity(rows);
    for i in 0..rows {
        let mut spans: Vec<Span> = Vec::new();
        let left_spans: Vec<Span> = left_lines.get(i).map_or_else(Vec::new, |l| l.spans.clone());
        let left_width: usize = left_spans.iter().map(Span::width).sum();
        spans.extend(left_spans);
        if left_width < half {
            spans.push(Span::raw(" ".repeat(half - left_width)));
        }
        if let Some(r) = right_lines.get(i) {
            spans.extend(r.spans.clone());
        }
        out.push(Line::from(spans));
    }
    out
}

fn priority_hint(presets: &[char]) -> String {
    let mut out = String::from("cycle priority ");
    for p in presets {
        out.push(*p);
        out.push('→');
    }
    out.push('·');
    if out.chars().count() > PRIORITY_HINT_BUDGET {
        return "cycle priority".to_string();
    }
    out
}

fn render_sections_trimmed<'a>(theme: &Theme, sections: &[Section]) -> Vec<Line<'a>> {
    let mut lines = render_sections(theme, sections);
    // Drop the trailing blank that `render_sections` appends after the last
    // section so columns end flush.
    if matches!(lines.last(), Some(line) if line_is_blank(line)) {
        lines.pop();
    }
    lines
}

fn line_is_blank(line: &Line) -> bool {
    line.spans
        .iter()
        .all(|s| s.content.chars().all(|c| c == ' '))
}

fn render_sections<'a>(theme: &Theme, sections: &[Section]) -> Vec<Line<'a>> {
    let mut lines: Vec<Line> = Vec::new();
    for (title, items) in sections {
        // An empty title means "this is a continuation column, skip the
        // header row" — used to align the right half of a 2-col section
        // (e.g. FORMAT) with the left half that owns the header.
        if title.is_empty() {
            lines.push(Line::raw(" "));
        } else {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    (*title).to_string(),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        }
        for (k, d) in items {
            let key_style = Style::default()
                .fg(theme.context)
                .add_modifier(Modifier::BOLD);
            for (i, key_row) in wrap_keys(k, KEY_W - 2).into_iter().enumerate() {
                let mut spans = vec![
                    Span::raw("    "),
                    Span::styled(pad_str(&key_row, KEY_W), key_style),
                ];
                if i == 0 {
                    spans.push(Span::styled(
                        (*d).to_string(),
                        Style::default().fg(theme.fg),
                    ));
                }
                lines.push(Line::from(spans));
            }
        }
        lines.push(Line::raw(" "));
    }
    lines
}

/// Split a key label into rows of at most `width` columns. Breaks fall only
/// between keys (after a `,` or `/` separator), so a key or chord is never
/// cut in half; an over-long key gets a row of its own.
fn wrap_keys(label: &str, width: usize) -> Vec<String> {
    let groups: Vec<&str> = label.split(" / ").collect();
    let mut atoms = Vec::new();
    for (g, group) in groups.iter().enumerate() {
        let aliases: Vec<&str> = group.split(", ").collect();
        for (a, alias) in aliases.iter().enumerate() {
            let mut atom = (*alias).to_string();
            if a + 1 < aliases.len() {
                atom.push(',');
            } else if g + 1 < groups.len() {
                atom.push_str(" /");
            }
            atoms.push(atom);
        }
    }
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    for atom in atoms {
        if !row.is_empty() && row.width() + 1 + atom.width() > width {
            rows.push(std::mem::take(&mut row));
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.push_str(&atom);
    }
    rows.push(row);
    rows
}

fn pad_str(s: &str, w: usize) -> String {
    let len = s.width();
    if len >= w {
        s.to_string()
    } else {
        let mut o = s.to_string();
        o.push_str(&" ".repeat(w - len));
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_hint_renders_the_default_ring() {
        assert_eq!(priority_hint(&['A', 'B', 'C']), "cycle priority A→B→C→·");
    }

    #[test]
    fn priority_hint_renders_a_custom_ring() {
        assert_eq!(priority_hint(&['A', 'C', 'E']), "cycle priority A→C→E→·");
    }

    #[test]
    fn priority_hint_falls_back_when_the_ring_overruns_the_column() {
        let long: Vec<char> = ('A'..='Z').collect();
        assert_eq!(priority_hint(&long), "cycle priority");
    }
}
