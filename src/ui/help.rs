use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::borrow::Cow;
use unicode_width::UnicodeWidthStr;

use crate::action::{Action, RecAction};
use crate::app::App;
use crate::theme::{InkStyle, Theme};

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

// Opposed key pairs share a row. The overlay grows to fit its content and
// scrolls when the terminal is too short; pairing is what lets everything fit
// a 32-row terminal without scrolling.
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
            (
                keys(app, &[BeginAdd, AddSubtask]),
                "new task / subtask".into(),
            ),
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
                "add/rm project / issue".into(),
            ),
            (keys(app, &[CopyLine, CopyBody]), "copy line / body".into()),
            (
                keys(app, &[Undo, Redo, RepeatLast]),
                "undo / redo / repeat".into(),
            ),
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
                keys(app, &[PickProject, PickContext, PickDueDate]),
                "filter proj/ctx/due".into(),
            ),
            (
                keys(
                    app,
                    &[PickStatus, StatusNext, StatusPrev, BeginPromptStatus],
                ),
                "status filter/move/set".into(),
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
            (
                keys(app, &[ToggleArchiveView, ToggleCalendarView]),
                "archive / calendar".into(),
            ),
            (keys(app, &[ArchiveCompleted]), "archive completed".into()),
            // One row for two toggles keeps the overlay within its height.
            (
                keys(app, &[ToggleShowDone, ToggleShowFuture]),
                "show done / future".into(),
            ),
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
            (
                keys(app, &[ToggleLineNum, ToggleRelativeDates]),
                "line nums / rel dates".into(),
            ),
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

/// Overlay width bounds; the height follows the content.
const HELP_MIN_W: u16 = 76;
const HELP_MAX_W: u16 = 120;

/// Draw the help overlay centered in `area` (the whole frame). It is as tall
/// as its content, capped so the header and status rows stay visible. When
/// capped, the body scrolls from [`App::help_scroll`] (clamped here, so key
/// handlers can overshoot) and the bottom border shows the visible range.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let w = ((u32::from(area.width) * 9 / 10).clamp(u32::from(HELP_MIN_W), u32::from(HELP_MAX_W))
        as u16)
        .min(area.width);
    let lines = body_lines(app, w.saturating_sub(2));
    let total = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let h = total.saturating_add(2).min(area.height.saturating_sub(2));
    let r = super::centered_in(area, w, h);

    let visible = h.saturating_sub(2);
    let top = app.help_scroll().min(total.saturating_sub(visible));
    app.set_help_scroll(top);

    let mut block = Block::default()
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
            Span::styled(" · help ".to_string(), Style::default().ink(theme.dim)),
        ]))
        .style(Style::default().bg(theme.panel.color));
    if visible < total {
        block = block.title_bottom(
            Line::from(Span::styled(
                format!(" j/k scroll · {}–{} of {} ", top + 1, top + visible, total),
                Style::default().ink(theme.dim),
            ))
            .right_aligned(),
        );
    }
    frame.render_widget(Clear, r);
    let inner = block.inner(r);
    frame.render_widget(block, r);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.panel.color).ink(theme.fg))
            .scroll((top, 0)),
        inner,
    );
}

/// Every body row, top to bottom: keybindings in two columns, a divider
/// carrying the FORMAT title, then FORMAT in two columns.
fn body_lines<'a>(app: &App, width: u16) -> Vec<Line<'a>> {
    let theme = app.theme();
    let mut lines = two_columns(
        theme,
        width,
        &[navigation(app), editing(app), recurrence(app)],
        &[view(app), system(app)],
    );
    lines.push(divider(theme, width, FORMAT.0));
    let entries = |items: &[(&str, &'static str)]| -> Vec<Entry> {
        items
            .iter()
            .map(|&(k, d)| (k.to_string(), d.into()))
            .collect()
    };
    let (fmt_left, fmt_right) = FORMAT.1.split_at(FORMAT.1.len().div_ceil(2));
    lines.extend(zip_columns(
        width,
        render_entries(theme, &entries(fmt_left)),
        render_entries(theme, &entries(fmt_right)),
    ));
    lines
}

/// A full-width rule with `title` set into it like a section header.
fn divider<'a>(theme: &Theme, width: u16, title: &str) -> Line<'a> {
    let rule = Style::default().ink(theme.border);
    let tail = usize::from(width).saturating_sub(title.width() + 4);
    Line::from(vec![
        Span::styled("── ", rule),
        Span::styled(
            title.to_string(),
            Style::default()
                .ink(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {}", "─".repeat(tail)), rule),
    ])
}

/// Render `left` and `right` section lists side-by-side. The trailing blank
/// that `render_sections` adds after every section is dropped from the last
/// section in each column, so a column ends flush with its final entry.
fn two_columns<'a>(
    theme: &Theme,
    total_width: u16,
    left: &[Section],
    right: &[Section],
) -> Vec<Line<'a>> {
    zip_columns(
        total_width,
        render_sections_trimmed(theme, left),
        render_sections_trimmed(theme, right),
    )
}

/// Place two line lists side-by-side, each getting half the width; rows are
/// zipped so column heights stay aligned.
fn zip_columns<'a>(total_width: u16, left: Vec<Line<'a>>, right: Vec<Line<'a>>) -> Vec<Line<'a>> {
    let rows = left.len().max(right.len());
    let half = usize::from(total_width / 2);
    let mut left = left.into_iter();
    let mut right = right.into_iter();
    let mut out: Vec<Line> = Vec::with_capacity(rows);
    for _ in 0..rows {
        let mut spans: Vec<Span> = left.next().map_or_else(Vec::new, |l| l.spans);
        let left_width: usize = spans.iter().map(Span::width).sum();
        if left_width < half {
            spans.push(Span::raw(" ".repeat(half - left_width)));
        }
        if let Some(r) = right.next() {
            spans.extend(r.spans);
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
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                (*title).to_string(),
                Style::default()
                    .ink(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.extend(render_entries(theme, items));
        lines.push(Line::raw(" "));
    }
    lines
}

/// One row per entry; a key label too wide for its column wraps onto
/// continuation rows below it.
fn render_entries<'a>(theme: &Theme, items: &[Entry]) -> Vec<Line<'a>> {
    let key_style = Style::default()
        .ink(theme.context)
        .add_modifier(Modifier::BOLD);
    let mut lines = Vec::with_capacity(items.len());
    for (k, d) in items {
        for (i, key_row) in wrap_keys(k, KEY_W - 2).into_iter().enumerate() {
            let mut spans = vec![
                Span::raw("    "),
                Span::styled(pad_str(&key_row, KEY_W), key_style),
            ];
            if i == 0 {
                spans.push(Span::styled(
                    (*d).to_string(),
                    Style::default().ink(theme.fg),
                ));
            }
            lines.push(Line::from(spans));
        }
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
