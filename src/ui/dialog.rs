use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::{
    App, BuilderField, CalendarTarget, DraftOverlay, Mode, REC_UNIT_ORDER, SlashEntry, SlashKind,
    TokenKind, WeekStart,
};
use crate::theme::{InkStyle, Theme};
use crate::ui::task_row::control_ws_as_spaces;

/// Classifier output: byte range + what kind of token lives there. Segments
/// cover the input contiguously and don't overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SegmentKind {
    Plain,
    Priority(char),
    Date,
    Project,
    Context,
    Due,
    KeyValue,
}

/// Walk a draft and tag each byte range with what it represents in the
/// todo.txt format. Used by the dialog to syntax-highlight what the user is
/// typing. Mirrors `todo::parse_line`'s grammar at the token level but
/// doesn't share code — the highlighter must keep up character-by-character
/// even on partially-typed input that the parser would reject.
pub(crate) fn classify_draft(s: &str) -> Vec<(std::ops::Range<usize>, SegmentKind)> {
    let mut out: Vec<(std::ops::Range<usize>, SegmentKind)> = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;

    // Optional leading "x " marker (done) followed by an optional done-date.
    if bytes.len() >= 2 && bytes[0] == b'x' && bytes[1].is_ascii_whitespace() {
        out.push((0..1, SegmentKind::Plain));
        out.push((1..2, SegmentKind::Plain));
        i = 2;
        if let Some(end) = match_date(bytes, i) {
            out.push((i..end, SegmentKind::Date));
            i = end;
            if i < bytes.len() && bytes[i].is_ascii_whitespace() {
                out.push((i..i + 1, SegmentKind::Plain));
                i += 1;
            }
        }
    }

    // Leading priority "(A)" through "(Z)".
    if let Some(end) = match_priority(bytes, i) {
        let pri_char = bytes[i + 1] as char;
        out.push((i..end, SegmentKind::Priority(pri_char)));
        i = end;
        if i < bytes.len() && bytes[i].is_ascii_whitespace() {
            out.push((i..i + 1, SegmentKind::Plain));
            i += 1;
        }
    }

    // Optional creation date.
    if let Some(end) = match_date(bytes, i) {
        out.push((i..end, SegmentKind::Date));
        i = end;
        if i < bytes.len() && bytes[i].is_ascii_whitespace() {
            out.push((i..i + 1, SegmentKind::Plain));
            i += 1;
        }
    }

    // Walk the rest as alternating whitespace runs and word tokens.
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push((start..i, SegmentKind::Plain));
            continue;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            // Detect a key-value pair with a quoted value, e.g. `note:"this is a note"`.
            if i + 1 < bytes.len() && bytes[i] == b':' && bytes[i + 1] == b'"' {
                let init_i = i + 2;
                let mut j = init_i;
                while j < bytes.len() && bytes[j] != b'"' {
                    j += 1;
                }
                if j < bytes.len() {
                    i = j + 1;
                    break;
                }
            }
            i += 1;
        }
        let word = &s[start..i];
        out.push((start..i, classify_word(word)));
    }

    out
}

fn match_priority(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.len() >= i + 3
        && bytes[i] == b'('
        && bytes[i + 1].is_ascii_uppercase()
        && bytes[i + 2] == b')'
    {
        Some(i + 3)
    } else {
        None
    }
}

fn match_date(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.len() < i + 10 {
        return None;
    }
    let d = |k: usize| bytes[i + k].is_ascii_digit();
    if d(0)
        && d(1)
        && d(2)
        && d(3)
        && bytes[i + 4] == b'-'
        && d(5)
        && d(6)
        && bytes[i + 7] == b'-'
        && d(8)
        && d(9)
    {
        Some(i + 10)
    } else {
        None
    }
}

fn classify_word(w: &str) -> SegmentKind {
    if w.starts_with('+') && w.len() > 1 {
        return SegmentKind::Project;
    }
    if w.starts_with('@') && w.len() > 1 {
        return SegmentKind::Context;
    }
    if let Some((k, v)) = w.split_once(':')
        && !v.is_empty()
        && is_kv_key(k)
    {
        if k == "due" {
            return SegmentKind::Due;
        }
        return SegmentKind::KeyValue;
    }
    SegmentKind::Plain
}

fn is_kv_key(k: &str) -> bool {
    let mut chars = k.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Width of the fixed `  › ` prompt left of the add/edit dialog's input.
const PREFIX_W: u16 = 4;
/// Dialog rows that aren't input: borders, padding, preview, format hint.
const CHROME_H: u16 = 7;
/// Most rows the wrapped input grows to before it scrolls vertically.
const MAX_INPUT_ROWS: u16 = 6;

/// Height of the add/edit dialog when it is `dlg_w` columns wide: the fixed
/// chrome plus one row per wrapped input line, capped at `MAX_INPUT_ROWS`.
pub fn height(app: &App, dlg_w: u16) -> u16 {
    let rows = wrap_rows(app.draft.text(), input_width(dlg_w)).len() as u16;
    CHROME_H + rows.clamp(1, MAX_INPUT_ROWS)
}

/// Columns available to the draft text inside a dialog `dlg_w` wide.
fn input_width(dlg_w: u16) -> usize {
    usize::from(dlg_w.saturating_sub(2 + PREFIX_W))
}

/// Soft-wrap `text` into rows no wider than `width` display columns, returned
/// as contiguous byte ranges covering the whole text. Rows break after the
/// last space that fits (the space stays on the upper row); a word wider than
/// the row is split mid-word. Widths are measured per grapheme, as ratatui
/// draws them, so wide (CJK) glyphs take two columns. One cell is reserved
/// after the text for the end-of-line cursor block, which wraps onto an empty
/// trailing row when the last row is full — so the dialog never changes
/// height just because the cursor moved.
pub(crate) fn wrap_rows(text: &str, width: usize) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut start = 0;
    let mut row_w = 0;
    // Byte offset just past the row's last space; `start` when there is none.
    let mut brk = 0;
    for (i, g) in text.grapheme_indices(true) {
        let w = g.width();
        while row_w + w > width && i > start {
            let next = if brk > start { brk } else { i };
            rows.push(start..next);
            start = next;
            brk = start;
            row_w = text[start..i].width();
        }
        row_w += w;
        if g == " " {
            brk = i + g.len();
        }
    }
    if row_w + 1 > width {
        rows.push(start..text.len());
        start = text.len();
    }
    rows.push(start..text.len());
    rows
}

/// Index of the wrapped row holding byte offset `cursor`. A cursor on a row
/// boundary belongs to the row it starts.
pub(crate) fn cursor_row(rows: &[Range<usize>], cursor: usize) -> usize {
    rows.iter().rposition(|r| r.start <= cursor).unwrap_or(0)
}

/// Syntax-highlighted draft with cursor inversion, one `Line` per wrapped
/// row. Walks `classify_draft` and emits one styled span per segment slice
/// on each row, splitting whichever slice contains the cursor so its glyph
/// stays readable with swapped fg/bg. A cursor past the last char draws a
/// block glyph at the end of the last row.
pub(crate) fn highlighted_draft_lines<'a>(
    draft: &'a str,
    cursor: usize,
    theme: &Theme,
    rows: &[Range<usize>],
) -> Vec<Line<'a>> {
    let segments = classify_draft(draft);
    let cursor = cursor.min(draft.len());
    let last = rows.len().saturating_sub(1);
    rows.iter()
        .enumerate()
        .map(|(n, row)| {
            let mut spans: Vec<Span<'a>> = Vec::new();
            for (range, kind) in &segments {
                let start = range.start.max(row.start);
                let end = range.end.min(row.end);
                if start >= end {
                    continue;
                }
                let style = segment_style(*kind, theme);
                if cursor >= start && cursor < end {
                    let before = &draft[start..cursor];
                    let next = next_boundary(draft, cursor);
                    let cursor_char = &draft[cursor..next];
                    let after = &draft[next..end];
                    if !before.is_empty() {
                        spans.push(Span::styled(control_ws_as_spaces(before), style));
                    }
                    // Invert: glyph fg = panel bg, glyph bg = segment colour.
                    let fg = style.fg.unwrap_or(theme.fg.color);
                    let inv = Style::default().ink(theme.panel).bg(fg);
                    spans.push(Span::styled(control_ws_as_spaces(cursor_char), inv));
                    if !after.is_empty() {
                        spans.push(Span::styled(control_ws_as_spaces(after), style));
                    }
                } else {
                    spans.push(Span::styled(
                        control_ws_as_spaces(&draft[start..end]),
                        style,
                    ));
                }
            }
            if n == last && cursor == draft.len() {
                spans.push(Span::styled("█", Style::default().ink(theme.fg)));
            }
            Line::from(spans).style(Style::default().bg(theme.panel.color))
        })
        .collect()
}

fn segment_style(kind: SegmentKind, theme: &Theme) -> Style {
    let (color, bold) = match kind {
        SegmentKind::Plain => (theme.fg, false),
        SegmentKind::Priority(p) => (theme.priority_color(p), true),
        SegmentKind::Date => (theme.dim, false),
        SegmentKind::Project => (theme.project, false),
        SegmentKind::Context => (theme.context, false),
        SegmentKind::Due => (theme.due, false),
        SegmentKind::KeyValue => (theme.dim, false),
    };
    let s = Style::default().ink(color);
    if bold {
        s.add_modifier(Modifier::BOLD)
    } else {
        s
    }
}

fn next_boundary(s: &str, i: usize) -> usize {
    let len = s.len();
    let mut j = (i + 1).min(len);
    while j < len && !s.is_char_boundary(j) {
        j += 1;
    }
    j
}

/// Render `draft` with the insertion point highlighted at byte offset `cursor`.
/// When the cursor sits past the last char, append a block glyph; otherwise the
/// character under the cursor is drawn with swapped fg/bg so it stays readable.
pub fn draft_cursor_spans<'a>(
    draft: &'a str,
    cursor: usize,
    fg: Color,
    bg: Color,
) -> Vec<Span<'a>> {
    let cursor = cursor.min(draft.len());
    let before = &draft[..cursor];
    let after = &draft[cursor..];
    let mut iter = after.char_indices();
    if let Some((_, _)) = iter.next() {
        let next = iter.next().map(|(i, _)| i).unwrap_or(after.len());
        let cursor_char = &after[..next];
        let rest = &after[next..];
        vec![
            Span::styled(control_ws_as_spaces(before), Style::default().fg(fg)),
            Span::styled(
                control_ws_as_spaces(cursor_char),
                Style::default().fg(bg).bg(fg),
            ),
            Span::styled(control_ws_as_spaces(rest), Style::default().fg(fg)),
        ]
    } else {
        vec![
            Span::styled(control_ws_as_spaces(before), Style::default().fg(fg)),
            Span::styled("█", Style::default().fg(fg)),
        ]
    }
}

/// Byte offset to start drawing a one-line `text` from so the cursor at byte
/// `cursor` (its glyph, or the end-of-line block) fits in `width` columns.
/// 0 while everything up to the cursor fits; past that the cursor rides the
/// right edge with as much of the text before it as fits.
pub(crate) fn scroll_to_cursor(text: &str, cursor: usize, width: usize) -> usize {
    let cursor = cursor.min(text.len());
    let cursor_w = text[cursor..]
        .graphemes(true)
        .next()
        .map_or(1, |g| g.width().max(1));
    let mut used = cursor_w;
    let mut start = cursor;
    for (i, g) in text[..cursor].grapheme_indices(true).rev() {
        used += g.width();
        if used > width {
            break;
        }
        start = i;
    }
    start
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let bulk_title;
    let title = if app.calendar_state().is_some_and(|s| s.bulk) {
        bulk_title = format!(" RESCHEDULE {} TASKS ", app.selection.len());
        bulk_title.as_str()
    } else if app.selection.editing().is_some() {
        " EDIT TASK "
    } else if app.selection.subtask_of().is_some() {
        " ADD SUBTASK "
    } else {
        " ADD TASK "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .ink(theme.dialog_border())
                .bg(theme.panel.color),
        )
        .title(Line::from(vec![Span::styled(
            title,
            Style::default()
                .ink(theme.dialog_title())
                .add_modifier(Modifier::BOLD),
        )]))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let input_h = area.height.saturating_sub(CHROME_H).max(1);
    let [_p1, input_area, preview_area, _p2, hint_area, _p3] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(input_h),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    // Split the input rows into a fixed prefix ("  › ") and a content area
    // the draft soft-wraps into, so a long task stays fully visible. The
    // prefix sits on the first visible row; past `MAX_INPUT_ROWS` the content
    // scrolls vertically to keep the cursor's row onscreen.
    let [prefix_area, content_area] =
        Layout::horizontal([Constraint::Length(PREFIX_W), Constraint::Min(0)]).areas(input_area);

    let prefix_line = Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "› ",
            Style::default()
                .ink(theme.dialog_prompt())
                .add_modifier(Modifier::BOLD),
        ),
    ])
    .style(Style::default().bg(theme.panel.color));
    frame.render_widget(
        Paragraph::new(prefix_line).style(Style::default().bg(theme.panel.color)),
        prefix_area,
    );

    app.dialog_input_w.set(content_area.width);
    let text = app.draft.text();
    let rows = wrap_rows(text, usize::from(content_area.width));
    // Stateless scroll: pin the cursor's row to the bottom visible row when
    // it would otherwise overflow; otherwise show from the top.
    let scroll_y = cursor_row(&rows, app.draft.cursor())
        .saturating_sub(usize::from(content_area.height.saturating_sub(1)))
        as u16;
    let content = highlighted_draft_lines(text, app.draft.cursor(), theme, &rows);
    frame.render_widget(
        Paragraph::new(content)
            .style(Style::default().bg(theme.panel.color))
            .scroll((scroll_y, 0)),
        content_area,
    );

    let preview = preview_line(app);
    frame.render_widget(
        Paragraph::new(preview).style(Style::default().bg(theme.panel.color)),
        preview_area,
    );

    let hint = hint_line(theme);
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().bg(theme.panel.color)),
        hint_area,
    );
}

fn preview_line<'a>(app: &App) -> Line<'a> {
    let theme = app.theme();
    let parsed = match app.preview_parse() {
        Some(r) => r,
        None => return Line::raw("").style(Style::default().bg(theme.panel.color)),
    };
    let mut spans: Vec<Span<'a>> = vec![Span::raw("  ")];
    match parsed {
        Ok(t) => {
            spans.push(Span::styled("ok ", Style::default().ink(theme.dim)));
            if let Some(p) = t.priority {
                spans.push(Span::styled("· ", Style::default().ink(theme.dim)));
                spans.push(Span::styled(
                    format!("pri {p} "),
                    Style::default()
                        .ink(theme.priority_color(p))
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if let (Some(date), Some(stored)) = (t.due.as_deref(), t.due_display()) {
                let d = crate::ui::task_row::format_due(
                    date,
                    t.due_time.as_deref(),
                    app.today(),
                    app.prefs.relative_dates,
                    app.prefs.date_format.as_deref(),
                )
                .unwrap_or(stored);
                spans.push(Span::styled("· ", Style::default().ink(theme.dim)));
                spans.push(Span::styled(
                    format!("due {d} "),
                    Style::default().ink(theme.due),
                ));
            }
            let np = t.projects.len();
            let nc = t.contexts.len();
            if np + nc > 0 {
                spans.push(Span::styled("· ", Style::default().ink(theme.dim)));
            }
            if np > 0 {
                spans.push(Span::styled(
                    format!("{np} +"),
                    Style::default().ink(theme.dim),
                ));
                spans.push(Span::styled(
                    if np == 1 { "project " } else { "projects " },
                    Style::default().ink(theme.project),
                ));
            }
            if nc > 0 {
                spans.push(Span::styled(
                    format!("{nc} @"),
                    Style::default().ink(theme.dim),
                ));
                spans.push(Span::styled(
                    if nc == 1 { "context" } else { "contexts" },
                    Style::default().ink(theme.context),
                ));
            }
        }
        Err(e) => {
            spans.push(Span::styled(
                "err ",
                Style::default()
                    .ink(theme.overdue)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("{e}"),
                Style::default().ink(theme.dim),
            ));
        }
    }
    Line::from(spans).style(Style::default().bg(theme.panel.color))
}

pub fn render_prompt(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let (sigil, label) = match app.mode {
        Mode::PromptProject => ("+", " TOGGLE PROJECT "),
        Mode::PromptContext => ("@", " TOGGLE CONTEXT "),
        Mode::PromptSaveFilter => ("✦", " SAVE FILTER AS "),
        Mode::PromptRenameProject => ("✦", " RENAME PROJECT "),
        Mode::PromptRenameContext => ("✦", " RENAME CONTEXT "),
        Mode::PromptGithub => ("#", " ADD GITHUB ISSUE "),
        Mode::PromptStatus => ("status:", " SET STATUS "),
        _ => return,
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .ink(theme.dialog_border())
                .bg(theme.panel.color),
        )
        .title(Line::from(Span::styled(
            label,
            Style::default()
                .ink(theme.dialog_title())
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [_p, input_area, _p2] = Layout::vertical([
        Constraint::Length(0),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(inner);

    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            sigil,
            Style::default()
                .fg(match sigil {
                    "+" => theme.project.color,
                    "status:" => theme.accent.color,
                    _ => theme.context.color,
                })
                .add_modifier(Modifier::BOLD),
        ),
    ];
    // Scroll the draft sideways so the cursor stays inside the input.
    let text_w = usize::from(input_area.width).saturating_sub(2 + crate::ui::display_width(sigil));
    let text = app.draft.text();
    let cursor = app.draft.cursor().min(text.len());
    let start = scroll_to_cursor(text, cursor, text_w);
    spans.extend(draft_cursor_spans(
        &text[start..],
        cursor - start,
        theme.fg.color,
        theme.panel.color,
    ));
    let line = Line::from(spans).style(Style::default().bg(theme.panel.color));
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.panel.color)),
        input_area,
    );
}

/// Colored example tokens illustrating the todo.txt format.
/// Used by both the empty state and the add/edit dialog so they stay in sync.
pub fn format_hint_spans<'a>(theme: &Theme) -> Vec<Span<'a>> {
    use ratatui::style::Modifier;
    vec![
        Span::styled(
            "(A) ",
            Style::default()
                .ink(theme.pri_a)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("Buy milk ", Style::default().ink(theme.fg)),
        Span::styled("+shop ", Style::default().ink(theme.project)),
        Span::styled("@home ", Style::default().ink(theme.context)),
        Span::styled("due:2026-05-12", Style::default().ink(theme.due)),
    ]
}

/// Floating suggestion popup anchored just below the add/edit dialog.
/// `dlg` is the dialog rect we're attached to; `screen` is the full frame
/// area, used to keep the popup on-screen when the dialog is near the bottom
/// or right edge. No-op when the popup is hidden.
pub fn render_autocomplete(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    if !app.autocomplete_visible() {
        return;
    }
    let matches = app.autocomplete_matches();
    if matches.is_empty() {
        return;
    }
    let theme = app.theme();
    let kind = match app.autocomplete_target() {
        Some(t) => t.kind,
        None => return,
    };
    let sigil = kind.sigil();
    let sigil_color = match kind {
        TokenKind::Project => theme.project,
        TokenKind::Context => theme.context,
        TokenKind::Status => theme.accent,
    };

    let longest = matches
        .iter()
        .map(|s| crate::ui::display_width(s))
        .max()
        .unwrap_or(0);
    // Leading space, sigil, trailing space.
    let chrome = 2 + crate::ui::display_width(sigil) as u16;
    let popup_w: u16 = (((longest as u16).saturating_add(chrome)).max(16)).min(dlg.width.max(16));
    let popup_h: u16 = matches.len() as u16;

    // Anchor below the dialog, aligned to the input prefix ("  › " = 4 cols).
    let mut popup_x = dlg.x + 4;
    let mut popup_y = dlg.y + dlg.height;
    // Keep on-screen when the dialog hugs the bottom/right edge.
    let max_x = screen.x + screen.width.saturating_sub(popup_w);
    let max_y = screen.y + screen.height.saturating_sub(popup_h);
    if popup_x > max_x {
        popup_x = max_x;
    }
    if popup_y > max_y {
        popup_y = max_y;
    }

    let area = Rect {
        x: popup_x,
        y: popup_y,
        width: popup_w,
        height: popup_h,
    };
    frame.render_widget(Clear, area);

    let selected = app.draft.autocomplete_index().min(matches.len() - 1);
    let lines: Vec<Line> = matches
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let is_sel = i == selected;
            let bg = if is_sel {
                theme.autocomplete_sel_bg()
            } else {
                theme.autocomplete_bg()
            };
            let fg = if is_sel {
                theme.autocomplete_sel_fg()
            } else {
                theme.autocomplete_fg()
            };
            Line::from(vec![
                Span::styled(
                    format!(" {}", sigil),
                    Style::default()
                        .fg(if is_sel {
                            theme.autocomplete_sigil_sel().color
                        } else {
                            sigil_color.color
                        })
                        .bg(bg.color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{} ", s), Style::default().ink(fg).bg(bg.color)),
            ])
            .style(Style::default().bg(bg.color))
        })
        .collect();

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.autocomplete_bg().color)),
        area,
    );
}

/// Anchor a popup `popup_w` × `popup_h` cells just below `dlg`, clamping into
/// `screen` so it stays visible at the bottom/right edges. Mirrors the
/// `render_autocomplete` placement code so every overlay floats in the same
/// place.
fn anchor_below_dialog(dlg: Rect, screen: Rect, popup_w: u16, popup_h: u16) -> Rect {
    let mut popup_x = dlg.x + 4;
    let mut popup_y = dlg.y + dlg.height;
    let max_x = screen.x + screen.width.saturating_sub(popup_w);
    let max_y = screen.y + screen.height.saturating_sub(popup_h);
    if popup_x > max_x {
        popup_x = max_x;
    }
    if popup_y > max_y {
        popup_y = max_y;
    }
    Rect {
        x: popup_x,
        y: popup_y,
        width: popup_w,
        height: popup_h,
    }
}

/// Dispatch to the right per-overlay render function. Returns true when an
/// overlay rendered, so the caller can skip the regular autocomplete popup.
pub fn render_overlay(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) -> bool {
    match app.draft.overlay() {
        Some(DraftOverlay::SlashMenu(_)) => {
            render_slash_menu(frame, dlg, screen, app);
            true
        }
        Some(DraftOverlay::Calendar(_)) => {
            render_calendar(frame, dlg, screen, app);
            true
        }
        Some(DraftOverlay::RecurrenceBuilder(_)) => {
            render_recurrence_builder(frame, dlg, screen, app);
            true
        }
        Some(DraftOverlay::PriorityChooser(_)) => {
            render_priority_chooser(frame, dlg, screen, app);
            true
        }
        None => false,
    }
}

fn render_slash_menu(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    let theme = app.theme();
    let matches = app.slash_matches();
    if matches.is_empty() {
        return;
    }
    let selected = app.slash_selected();

    // Width: longest label + spacer + longest description + spacer + cmd.
    let label_w = matches
        .iter()
        .map(|e| e.label.chars().count())
        .max()
        .unwrap_or(0);
    // The Priority entry advertises the configured ring, so its description is
    // computed rather than read from the static table.
    let pri_desc = slash_priority_desc(&app.prefs.priority_presets);
    let describe = |e: &SlashEntry| -> String {
        if e.kind == SlashKind::Priority {
            pri_desc.clone()
        } else {
            e.description.to_string()
        }
    };
    let desc_w = matches
        .iter()
        .map(|e| describe(e).chars().count())
        .max()
        .unwrap_or(0);
    let cmd_w = matches
        .iter()
        .map(|e| e.cmd.chars().count())
        .max()
        .unwrap_or(0);
    let content_w = label_w + 4 + desc_w + 4 + cmd_w + 4; // padding/spacers
    // Wider than the dialog on purpose so the footer hint fits — anchor
    // placement clamps to the screen edge below.
    let popup_w: u16 = (content_w as u16).max(60).min(screen.width.max(40));
    // Title row + entries + spacer + footer + 2 borders.
    let popup_h: u16 = matches.len() as u16 + 5;

    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .ink(theme.dialog_border())
                .bg(theme.panel.color),
        )
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();
    lines.push(
        Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "ATTACH METADATA",
                Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
            ),
        ])
        .style(Style::default().bg(theme.panel.color)),
    );
    for (i, entry) in matches.iter().enumerate() {
        let is_sel = i == selected;
        let bg = if is_sel { theme.cursor } else { theme.panel };
        let label_style = if is_sel {
            Style::default()
                .ink(theme.fg)
                .bg(bg.color)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().ink(theme.fg).bg(bg.color)
        };
        let desc_style = Style::default().ink(theme.dim).bg(bg.color);
        let cmd_style = Style::default().ink(theme.dim).bg(bg.color);

        // Right-align the /cmd by padding between description and cmd.
        let label_w_pad = label_w + 2;
        let desc_w_pad = desc_w + 2;
        let total = inner.width as usize;
        let used = 2 + label_w_pad + desc_w_pad + entry.cmd.chars().count() + 1;
        let pad = total.saturating_sub(used);

        let label_padded = pad_to(entry.label, label_w_pad);
        let desc_padded = pad_to(&describe(entry), desc_w_pad);
        lines.push(
            Line::from(vec![
                Span::styled("  ", Style::default().bg(bg.color)),
                Span::styled(label_padded, label_style),
                Span::styled(desc_padded, desc_style),
                Span::styled(" ".repeat(pad), Style::default().bg(bg.color)),
                Span::styled(entry.cmd.to_string(), cmd_style),
                Span::styled(" ", Style::default().bg(bg.color)),
            ])
            .style(Style::default().bg(bg.color)),
        );
    }
    lines.push(Line::raw("").style(Style::default().bg(theme.panel.color)));
    lines.push(slash_footer(theme));

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel.color)),
        inner,
    );
}

/// Priority letters shown beside the `/prio` slash entry. Long rings are
/// truncated so one configured key cannot blow out the popup's width.
fn slash_priority_desc(presets: &[char]) -> String {
    const MAX: usize = 6;
    let mut out = presets
        .iter()
        .take(MAX)
        .map(char::to_string)
        .collect::<Vec<_>>()
        .join(" · ");
    if presets.len() > MAX {
        out.push_str(" · …");
    }
    out
}

fn pad_to(s: &str, width: usize) -> String {
    let n = s.chars().count();
    if n >= width {
        s.to_string()
    } else {
        let mut out = String::with_capacity(s.len() + (width - n));
        out.push_str(s);
        for _ in n..width {
            out.push(' ');
        }
        out
    }
}

fn slash_footer<'a>(theme: &Theme) -> Line<'a> {
    Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "↑↓",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" pick · ", Style::default().ink(theme.dim)),
        Span::styled(
            "Enter",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" insert · ", Style::default().ink(theme.dim)),
        Span::styled(
            "Esc",
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" dismiss · type to filter", Style::default().ink(theme.dim)),
    ])
    .style(Style::default().bg(theme.panel.color))
}

fn render_calendar(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    let theme = app.theme();
    let Some(state) = app.calendar_state() else {
        return;
    };
    let popup_w: u16 = 50u16.min(screen.width.max(40));
    let popup_h: u16 = 13;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    frame.render_widget(Clear, area);
    let label = match state.target {
        CalendarTarget::Due => "DUE",
        CalendarTarget::Threshold => "THRESHOLD",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .ink(theme.dialog_border())
                .bg(theme.panel.color),
        )
        .title(Line::from(Span::styled(
            format!(" {label} "),
            Style::default()
                .ink(theme.dialog_title())
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    use chrono::{Datelike, NaiveDate};
    let focused = state.focused;
    let today = NaiveDate::parse_from_str(app.today(), "%Y-%m-%d").ok();
    let first_of_month =
        NaiveDate::from_ymd_opt(focused.year(), focused.month(), 1).unwrap_or(focused);

    let mut lines: Vec<Line> = Vec::new();
    // Header: « Month YYYY »
    let header = Line::from(vec![
        Span::raw("  "),
        Span::styled("‹  ", Style::default().ink(theme.dim)),
        Span::styled(
            format!("{} {}", month_name(focused.month()), focused.year()),
            Style::default().ink(theme.fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ›", Style::default().ink(theme.dim)),
    ])
    .style(Style::default().bg(theme.panel.color));
    lines.push(header);
    // Weekday row. Each label occupies a 4-char column ("  X ") so it lines up
    // with the day numbers below, which render as ` {:>2} `.
    let dow_header = if app.prefs.week_start == WeekStart::Sunday {
        Span::styled(
            "  S   M   T   W   T   F   S ",
            Style::default().ink(theme.dim),
        )
    } else {
        Span::styled(
            "  M   T   W   T   F   S   S ",
            Style::default().ink(theme.dim),
        )
    };
    let dow =
        Line::from(vec![Span::raw("  "), dow_header]).style(Style::default().bg(theme.panel.color));
    lines.push(dow);
    // Up to 6 week rows; `calendar_cells` stops before any all-blank trailing row.
    for row in calendar_cells(first_of_month, app.prefs.week_start) {
        let mut spans: Vec<Span> = vec![Span::raw("  ")];
        for cell in row {
            match cell {
                None => spans.push(Span::styled("    ", Style::default().bg(theme.panel.color))),
                Some(n) => {
                    let date = NaiveDate::from_ymd_opt(focused.year(), focused.month(), n);
                    let is_today = today == date;
                    let is_focus = focused.day() == n;
                    let mut style = Style::default().ink(theme.fg).bg(theme.panel.color);
                    if is_today {
                        style = style.ink(theme.today);
                    }
                    if is_focus {
                        style = style.bg(theme.cursor.color).add_modifier(Modifier::BOLD);
                        if let Some(fg) = theme.el.list_cursor_fg {
                            style = style.ink(fg);
                        }
                    }
                    spans.push(Span::styled(format!(" {:>2} ", n), style));
                }
            }
        }
        lines.push(Line::from(spans).style(Style::default().bg(theme.panel.color)));
    }
    // Spacer + focused-date label.
    lines.push(Line::raw("").style(Style::default().bg(theme.panel.color)));
    lines.push(
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format_focused(focused),
                Style::default().ink(theme.due).add_modifier(Modifier::BOLD),
            ),
        ])
        .style(Style::default().bg(theme.panel.color)),
    );
    lines.push(calendar_footer(theme));

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel.color)),
        inner,
    );
}

fn calendar_footer<'a>(theme: &Theme) -> Line<'a> {
    let chip = |k: &'static str, label: &'static str| -> Vec<Span<'a>> {
        vec![
            Span::styled(
                k,
                Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {label} "), Style::default().ink(theme.dim)),
        ]
    };
    let mut spans = vec![Span::raw("  ")];
    spans.extend(chip("t", "today"));
    spans.push(Span::styled("· ", Style::default().ink(theme.dim)));
    spans.extend(chip("T", "tmw"));
    spans.push(Span::styled("· ", Style::default().ink(theme.dim)));
    spans.extend(chip("w/W", "±1w"));
    spans.push(Span::styled("· ", Style::default().ink(theme.dim)));
    spans.extend(chip("m/M", "±1m"));
    spans.push(Span::styled("· ", Style::default().ink(theme.dim)));
    spans.extend(chip("x", "clear"));
    Line::from(spans).style(Style::default().bg(theme.panel.color))
}

fn render_recurrence_builder(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    let theme = app.theme();
    let Some(state) = app.recurrence_state() else {
        return;
    };
    let popup_w: u16 = 60;
    // 8 content lines + 2 border rows. Was 9, which clipped the footer hint
    // off the bottom so the key legend never actually rendered.
    let popup_h: u16 = 10;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .ink(theme.dialog_border())
                .bg(theme.panel.color),
        )
        .title(Line::from(Span::styled(
            " ↻ REPEAT ",
            Style::default()
                .ink(theme.dialog_title())
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let pill = |label: &str, focused: bool, theme: &Theme| -> Span<'static> {
        let bg = if focused { theme.cursor } else { theme.panel };
        let fg = theme.fg;
        let m = if focused {
            Modifier::BOLD
        } else {
            Modifier::empty()
        };
        Span::styled(
            format!(" {label} "),
            Style::default().ink(fg).bg(bg.color).add_modifier(m),
        )
    };

    let interval_focus = state.field == BuilderField::Interval;
    let unit_focus = state.field == BuilderField::Unit;
    let mode_focus = state.field == BuilderField::Mode;

    // every {N} day/business/week/month/year — single source of truth in
    // REC_UNIT_ORDER so the cycle and render can't drift apart.
    let mut every_spans: Vec<Span> = vec![
        Span::raw("  "),
        Span::styled("every ", Style::default().ink(theme.dim)),
        pill(&state.interval.to_string(), interval_focus, theme),
        Span::raw("  "),
    ];
    for unit in REC_UNIT_ORDER.iter().copied() {
        let sel = state.unit == unit;
        let label = match unit {
            crate::recurrence::RecUnit::Day => "day",
            crate::recurrence::RecUnit::Week => "week",
            crate::recurrence::RecUnit::Month => "month",
            crate::recurrence::RecUnit::Year => "year",
            crate::recurrence::RecUnit::BusinessDay => "business",
        };
        let focused = unit_focus && sel;
        let style = if sel {
            Style::default()
                .ink(theme.fg)
                .bg(if focused {
                    theme.accent.color
                } else {
                    theme.cursor.color
                })
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().ink(theme.dim).bg(theme.panel.color)
        };
        every_spans.push(Span::styled(format!(" {label} "), style));
    }
    let line1 = Line::from(every_spans).style(Style::default().bg(theme.panel.color));

    // mode  strict / after-complete    next: ...
    let strict_label = " strict ";
    let after_label = " after-complete ";
    let mode_bg_strict = if state.strict {
        theme.cursor
    } else {
        theme.panel
    };
    let mode_bg_after = if !state.strict {
        theme.cursor
    } else {
        theme.panel
    };
    let mode_emph_strict = if mode_focus && state.strict {
        theme.accent
    } else {
        mode_bg_strict
    };
    let mode_emph_after = if mode_focus && !state.strict {
        theme.accent
    } else {
        mode_bg_after
    };
    let mut line2_spans: Vec<Span> = vec![
        Span::raw("  "),
        Span::styled("mode  ", Style::default().ink(theme.dim)),
        Span::styled(
            strict_label,
            Style::default()
                .ink(theme.fg)
                .bg(mode_emph_strict.color)
                .add_modifier(if state.strict {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
        Span::raw(" "),
        Span::styled(
            after_label,
            Style::default()
                .ink(theme.fg)
                .bg(mode_emph_after.color)
                .add_modifier(if !state.strict {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
    ];
    let next = crate::app::recurrence_next_preview(state, app.today())
        .map(format_focused)
        .unwrap_or_else(|| "—".into());
    let next_label = format!("next: {next}");
    // Measure the already-built left side instead of hardcoding a width that
    // silently drifts when the mode-line copy changes. The `+ 2` keeps a
    // 2-cell margin from the right border when there's room.
    let left_width: usize = line2_spans.iter().map(|s| s.content.chars().count()).sum();
    let next_pad =
        (inner.width as usize).saturating_sub(left_width + next_label.chars().count() + 2);
    line2_spans.push(Span::styled(
        " ".repeat(next_pad),
        Style::default().bg(theme.panel.color),
    ));
    line2_spans.push(Span::styled(next_label, Style::default().ink(theme.dim)));
    let line2 = Line::from(line2_spans).style(Style::default().bg(theme.panel.color));

    let value = crate::app::format_rec_value(state);
    let line_preview = Line::from(vec![
        Span::raw("  "),
        Span::styled("→ writes ", Style::default().ink(theme.dim)),
        Span::styled(
            format!("rec:{value}"),
            Style::default().ink(theme.due).add_modifier(Modifier::BOLD),
        ),
    ])
    .style(Style::default().bg(theme.panel.color));

    let lines = vec![
        Line::raw("").style(Style::default().bg(theme.panel.color)),
        line1,
        Line::raw("").style(Style::default().bg(theme.panel.color)),
        line2,
        Line::raw("").style(Style::default().bg(theme.panel.color)),
        line_preview,
        Line::raw("").style(Style::default().bg(theme.panel.color)),
        rec_footer(theme, app),
    ];

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel.color)),
        inner,
    );
}

/// Footer hints from the effective `[recurrence]` bindings: the first key
/// of each action, so a rebound overlay advertises what actually fires.
/// Segments whose actions are all unbound are left out.
fn rec_footer<'a>(theme: &Theme, app: &App) -> Line<'a> {
    use crate::action::RecAction;
    let first = |action| {
        app.keybinds
            .effective_recurrence_keys(action)
            .into_iter()
            .next()
    };
    let segments: [(&[RecAction], &str); 4] = [
        (&[RecAction::FocusNext, RecAction::FocusPrev], "field"),
        (&[RecAction::ValuePrev, RecAction::ValueNext], "change"),
        (&[RecAction::Accept], "save"),
        (&[RecAction::Cancel], "cancel"),
    ];
    let mut spans = vec![Span::raw("  ")];
    for (actions, label) in segments {
        let keys: Vec<String> = actions.iter().filter_map(|&action| first(action)).collect();
        if keys.is_empty() {
            continue;
        }
        if spans.len() > 1 {
            spans.push(Span::styled(" · ", Style::default().ink(theme.dim)));
        }
        spans.push(Span::styled(
            keys.join("/"),
            Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().ink(theme.dim),
        ));
    }
    Line::from(spans).style(Style::default().bg(theme.panel.color))
}

fn render_priority_chooser(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    let theme = app.theme();
    let Some(state) = app.priority_state() else {
        return;
    };
    let presets = &app.prefs.priority_presets;
    // The ring plus the trailing `clear` row.
    let row_count = presets.len() + 1;
    let popup_w: u16 = 24;
    // Two borders, a blank line, and the key hint sit around the rows.
    let chrome: u16 = 4;
    let popup_h = u16::try_from(row_count)
        .unwrap_or(u16::MAX)
        .saturating_add(chrome)
        .min(screen.height);
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .ink(theme.dialog_border())
                .bg(theme.panel.color),
        )
        .title(Line::from(Span::styled(
            " PRIORITY ",
            Style::default()
                .ink(theme.dialog_title())
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.panel.color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // A long ring on a short terminal cannot draw every row, so scroll the
    // window to keep the cursor in view.
    let visible = usize::from(inner.height).saturating_sub(2).max(1);
    let offset = state
        .selected
        .saturating_sub(visible.saturating_sub(1))
        .min(row_count.saturating_sub(visible));
    let mut lines: Vec<Line> = Vec::new();
    for i in offset..(offset + visible).min(row_count) {
        let (label, color) = match presets.get(i) {
            Some(&p) => (format!("({p})"), theme.priority_color(p)),
            None => ("clear".to_string(), theme.dim),
        };
        let is_sel = state.selected == i;
        let bg = if is_sel { theme.cursor } else { theme.panel };
        let m = if is_sel {
            Modifier::BOLD
        } else {
            Modifier::empty()
        };
        lines.push(
            Line::from(vec![
                Span::styled("  ", Style::default().bg(bg.color)),
                Span::styled(
                    label.clone(),
                    Style::default().ink(color).bg(bg.color).add_modifier(m),
                ),
                Span::styled(
                    " ".repeat((inner.width as usize).saturating_sub(2 + label.chars().count())),
                    Style::default().bg(bg.color),
                ),
            ])
            .style(Style::default().bg(bg.color)),
        );
    }
    lines.push(Line::raw("").style(Style::default().bg(theme.panel.color)));
    lines.push(
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "jk",
                Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" move · ", Style::default().ink(theme.dim)),
            Span::styled(
                "Enter",
                Style::default().ink(theme.dim).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" set", Style::default().ink(theme.dim)),
        ])
        .style(Style::default().bg(theme.panel.color)),
    );

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel.color)),
        inner,
    );
}

/// Build the calendar grid for `first_of_month`'s month as rows of 7 columns.
/// Each cell is `Some(day)` for a real day-of-month or `None` for a blank
/// leading/trailing cell. Column 0 is the configured week-start weekday.
fn calendar_cells(
    first_of_month: chrono::NaiveDate,
    week_start: WeekStart,
) -> Vec<[Option<u32>; 7]> {
    use chrono::Datelike;
    crate::app::month_grid(first_of_month, week_start)
        .into_iter()
        .map(|week| week.map(|cell| cell.map(|d| d.day())))
        .collect()
}

fn month_name(m: u32) -> &'static str {
    match m {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "?",
    }
}

fn format_focused(d: chrono::NaiveDate) -> String {
    use chrono::Datelike;
    let dow = match d.weekday() {
        chrono::Weekday::Mon => "Mon",
        chrono::Weekday::Tue => "Tue",
        chrono::Weekday::Wed => "Wed",
        chrono::Weekday::Thu => "Thu",
        chrono::Weekday::Fri => "Fri",
        chrono::Weekday::Sat => "Sat",
        chrono::Weekday::Sun => "Sun",
    };
    let mon = match d.month() {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "?",
    };
    format!("{dow} {mon} {}", d.day())
}

fn hint_line<'a>(theme: &Theme) -> Line<'a> {
    let mut spans = vec![
        Span::raw("  "),
        Span::styled("format: ", Style::default().ink(theme.dim)),
    ];
    spans.extend(format_hint_spans(theme));
    Line::from(spans).style(Style::default().bg(theme.panel.color))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Color;

    use crate::app::{App, Mode};
    use crate::config::Config;

    /// Pull just the rows immediately below the centered Insert dialog where
    /// the popup floats — avoids matching against the sidebar / status bar
    /// content that contains the same project / context names.
    fn popup_region_text(buf: &Buffer) -> String {
        // Mirror the dialog placement in `ui::draw`: 8 rows tall, centered.
        // The popup begins at dlg.y + dlg.height and is up to 8 rows tall.
        let rows = buf.area.height;
        let cols = buf.area.width;
        let dlg_h: u16 = 8;
        let dlg_y = (rows.saturating_sub(dlg_h)) / 2;
        let popup_top = dlg_y + dlg_h;
        let popup_bottom = (popup_top + 8).min(rows);
        let mut out = String::new();
        for y in popup_top..popup_bottom {
            for x in 0..cols {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn build_insert_app(seed: &str, draft: &str) -> App {
        let path = std::env::temp_dir().join(format!(
            "tuxedo-dialog-test-{}-{}.txt",
            std::process::id(),
            seed.len(),
        ));
        std::fs::write(&path, seed).unwrap();
        let mut app = App::new(
            path,
            seed.to_string(),
            "2026-05-06".to_string(),
            Config::default(),
        );
        app.mode = Mode::Insert;
        app.draft_set_insert(draft.to_string());
        app
    }

    /// Render just the add/edit dialog into a `w`-wide rect at the origin,
    /// sized the way `ui::draw` sizes it.
    fn render_dialog(app: &App, w: u16) -> Buffer {
        let h = super::height(app, w);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::render(f, ratatui::layout::Rect::new(0, 0, w, h), app))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    /// Content cells start after the left border and the `  › ` prefix; the
    /// first input row sits under the top border and one padding row.
    const CONTENT_X: u16 = 1 + super::PREFIX_W;
    const INPUT_Y: u16 = 2;

    #[test]
    fn wrap_rows_breaks_after_the_last_space_that_fits() {
        assert_eq!(super::wrap_rows("aaaa bbbb cccc", 10), vec![0..10, 10..14]);
    }

    #[test]
    fn wrap_rows_splits_a_word_wider_than_the_row() {
        assert_eq!(super::wrap_rows("abcdefghij", 4), vec![0..4, 4..8, 8..10]);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)] // one-row results, not ranges to expand
    fn wrap_rows_reserves_a_cell_for_the_end_cursor() {
        // A full last row pushes the end-of-line cursor block onto its own row.
        assert_eq!(super::wrap_rows("abcd", 4), vec![0..4, 4..4]);
        assert_eq!(super::wrap_rows("abc", 4), vec![0..3]);
        assert_eq!(super::wrap_rows("", 4), vec![0..0]);
    }

    #[test]
    fn wrap_rows_counts_wide_glyphs_as_two_columns() {
        // 漢字 fills 4 of 5 columns; the third wide glyph can't fit in one.
        assert_eq!(super::wrap_rows("漢字漢", 5), vec![0..6, 6..9]);
    }

    #[test]
    fn cursor_row_on_a_boundary_belongs_to_the_row_it_starts() {
        let rows = super::wrap_rows("aaaa bbbb cccc", 10);
        assert_eq!(super::cursor_row(&rows, 9), 0);
        assert_eq!(super::cursor_row(&rows, 10), 1);
        assert_eq!(super::cursor_row(&rows, 14), 1);
        let full = super::wrap_rows("abcd", 4);
        assert_eq!(super::cursor_row(&full, 4), 1);
    }

    #[test]
    fn dialog_grows_with_wrapped_rows_up_to_the_cap() {
        let short = build_insert_app("", "buy milk");
        assert_eq!(super::height(&short, 40), 8);
        // 20-wide dialog → 14 content columns; 3 full rows + end-cursor row.
        let three = build_insert_app("", &"x".repeat(42));
        assert_eq!(super::height(&three, 20), super::CHROME_H + 4);
        let huge = build_insert_app("", &"x".repeat(500));
        assert_eq!(
            super::height(&huge, 20),
            super::CHROME_H + super::MAX_INPUT_ROWS
        );
    }

    #[test]
    fn cursor_renders_on_its_wrapped_row_and_display_column() {
        // 20-wide dialog → 14 content columns. Row 0 is "aaaa bbbb ", row 1
        // "漢字漢字 cc"; the wide glyphs push `c` to display column 9.
        let mut app = build_insert_app("", "aaaa bbbb 漢字漢字 cc");
        let c = app.draft.text().find('c').unwrap();
        app.draft.force_cursor(c);
        let buf = render_dialog(&app, 20);
        let theme = app.theme();
        let row1 = INPUT_Y + 1;
        assert_eq!(buf[(CONTENT_X, INPUT_Y)].symbol(), "a");
        assert_eq!(buf[(CONTENT_X, row1)].symbol(), "漢");
        let cell = &buf[(CONTENT_X + 9, row1)];
        assert_eq!(cell.symbol(), "c");
        assert_eq!(cell.bg, theme.fg.color, "cursor glyph is drawn inverted");
        assert_eq!(cell.fg, theme.panel.color);
    }

    #[test]
    fn long_input_scrolls_to_keep_the_cursor_row_visible() {
        // 8 full rows of 14 + an end-cursor row = 9 rows, capped at 6 visible.
        let mut app = build_insert_app("", &"x".repeat(14 * 8));
        let bottom = INPUT_Y + super::MAX_INPUT_ROWS - 1;
        let fg = app.theme().fg.color;

        // Cursor at the end: the block sits on the bottom visible row.
        let buf = render_dialog(&app, 20);
        assert_eq!(buf[(CONTENT_X, bottom)].symbol(), "█");

        // Cursor at the start: no scroll, the inverted glyph is top-left.
        app.draft_home();
        let buf = render_dialog(&app, 20);
        let cell = &buf[(CONTENT_X, INPUT_Y)];
        assert_eq!(cell.symbol(), "x");
        assert_eq!(cell.bg, fg);
        assert_eq!(buf[(CONTENT_X, bottom)].symbol(), "x");
    }

    #[test]
    fn calendar_cells_sunday_start_places_days_without_off_by_one() {
        use crate::app::WeekStart;
        // May 2026: the 1st is a Friday (weekday index 5 in a Sunday-leading grid).
        let first = chrono::NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
        let grid = super::calendar_cells(first, WeekStart::Sunday);

        // Leading blanks Sun..Thu, then day 1 under Friday, day 2 under Saturday.
        assert_eq!(
            grid[0],
            [None, None, None, None, None, Some(1), Some(2)],
            "first day must land under its real weekday with no phantom day 0"
        );

        // Every real day appears exactly once, in order 1..=31 (no 0, no missing 31).
        let days: Vec<u32> = grid.iter().flatten().flatten().copied().collect();
        assert_eq!(days, (1..=31).collect::<Vec<_>>());
    }

    #[test]
    fn calendar_cells_monday_start_shifts_first_column() {
        use crate::app::WeekStart;
        // May 2026, 1st = Friday. In a Monday-leading grid Friday is column 4.
        let first = chrono::NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
        let grid = super::calendar_cells(first, WeekStart::Monday);

        assert_eq!(grid[0], [None, None, None, None, Some(1), Some(2), Some(3)]);
        let days: Vec<u32> = grid.iter().flatten().flatten().copied().collect();
        assert_eq!(days, (1..=31).collect::<Vec<_>>());
    }

    #[test]
    fn classify_plain_text_is_all_plain() {
        let r = super::classify_draft("Hello world");
        assert!(
            r.iter()
                .all(|(_, k)| matches!(k, super::SegmentKind::Plain))
        );
        let mut prev = 0;
        for (range, _) in &r {
            assert_eq!(range.start, prev);
            prev = range.end;
        }
        assert_eq!(prev, "Hello world".len());
    }

    #[test]
    fn classify_priority_at_start() {
        let r = super::classify_draft("(A) Hello");
        assert!(matches!(r[0].1, super::SegmentKind::Priority('A')));
        assert_eq!(r[0].0, 0..3);
    }

    #[test]
    fn classify_creation_date() {
        let r = super::classify_draft("2026-05-01 Hello");
        assert!(matches!(r[0].1, super::SegmentKind::Date));
        assert_eq!(r[0].0, 0..10);
    }

    #[test]
    fn classify_project_token() {
        let s = "Hello +work";
        let r = super::classify_draft(s);
        let proj = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::Project))
            .unwrap();
        assert_eq!(&s[proj.0.clone()], "+work");
    }

    #[test]
    fn classify_context_token() {
        let s = "Hello @home";
        let r = super::classify_draft(s);
        let ctx = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::Context))
            .unwrap();
        assert_eq!(&s[ctx.0.clone()], "@home");
    }

    #[test]
    fn classify_due_keyvalue() {
        let s = "Hello due:2026-05-15";
        let r = super::classify_draft(s);
        let due = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::Due))
            .unwrap();
        assert_eq!(&s[due.0.clone()], "due:2026-05-15");
    }

    #[test]
    fn classify_other_keyvalue() {
        let s = "Hello rec:1w";
        let r = super::classify_draft(s);
        let kv = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::KeyValue))
            .unwrap();
        assert_eq!(&s[kv.0.clone()], "rec:1w");
    }

    #[test]
    fn classify_full_line_covers_all_bytes() {
        let s = "(A) 2026-05-01 Buy milk +shop @home due:2026-05-12";
        let r = super::classify_draft(s);
        let mut prev = 0;
        for (range, _) in &r {
            assert_eq!(range.start, prev);
            prev = range.end;
        }
        assert_eq!(prev, s.len());
        assert!(matches!(r[0].1, super::SegmentKind::Priority('A')));
    }

    #[test]
    fn classify_done_marker_then_date() {
        let s = "x 2026-05-05 thing";
        let r = super::classify_draft(s);
        let date_seg = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::Date))
            .unwrap();
        assert_eq!(&s[date_seg.0.clone()], "2026-05-05");
    }

    #[test]
    fn classify_lone_sigil_stays_plain() {
        // A bare "+" or "@" with no following text shouldn't get a sigil
        // colour — it's just a character the user is mid-typing.
        let s = "Foo + bar";
        let r = super::classify_draft(s);
        let plus = r
            .iter()
            .find(|(range, _)| &s[range.clone()] == "+")
            .expect("lone + should appear as its own segment");
        assert!(matches!(plus.1, super::SegmentKind::Plain));
    }

    /// Pull the dialog's interior rows (between the borders) — preview lives
    /// on row 3 of the inner area in the current layout.
    fn dialog_inner_text(buf: &Buffer) -> String {
        let rows = buf.area.height;
        let cols = buf.area.width;
        let dlg_h: u16 = 9;
        let dlg_y = (rows.saturating_sub(dlg_h)) / 2;
        let mut out = String::new();
        for y in dlg_y..(dlg_y + dlg_h) {
            for x in 0..cols {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn preview_line_shows_priority_chip() {
        let app = build_insert_app("plain\n", "(A) Buy milk");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let text = dialog_inner_text(terminal.backend().buffer());
        assert!(text.contains("ok"), "preview should say 'ok'\n{text}");
        assert!(
            text.contains("pri A"),
            "preview should show 'pri A'\n{text}"
        );
    }

    #[test]
    fn preview_line_blank_when_draft_empty() {
        let app = build_insert_app("plain\n", "");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let text = dialog_inner_text(terminal.backend().buffer());
        // No "ok" or "err" badge when draft is empty.
        assert!(
            !text.contains("ok "),
            "empty draft should not render preview\n{text}"
        );
        assert!(
            !text.contains("err "),
            "empty draft should not render preview\n{text}"
        );
    }

    #[test]
    fn autocomplete_popup_renders_project_matches() {
        let app = build_insert_app(
            "(A) 2026-05-01 a +work\n(A) 2026-05-01 b +health\n",
            "Foo +",
        );
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = popup_region_text(terminal.backend().buffer());
        assert!(
            popup.contains("health"),
            "expected 'health' in popup\n{popup}"
        );
        assert!(popup.contains("work"), "expected 'work' in popup\n{popup}");
    }

    #[test]
    fn autocomplete_popup_hidden_when_no_token() {
        // A draft with no `+` / `@` token at the cursor should leave the
        // popup region empty even if the corpus has projects.
        let app = build_insert_app("(A) 2026-05-01 a +uniqueprojname\n", "plain text");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = popup_region_text(terminal.backend().buffer());
        assert!(
            !popup.contains("uniqueprojname"),
            "popup region should not list corpus when no active token\n{popup}"
        );
    }

    #[test]
    fn autocomplete_popup_filters_by_context_kind() {
        let app = build_insert_app("(A) 2026-05-01 a +uniqueprojname @uniquecontext\n", "Foo @");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = popup_region_text(terminal.backend().buffer());
        assert!(
            popup.contains("uniquecontext"),
            "expected context value in popup\n{popup}"
        );
        assert!(
            !popup.contains("uniqueprojname"),
            "context popup must not list projects\n{popup}"
        );
    }

    fn build_prompt_app(seed: &str, draft: &str, mode: Mode) -> App {
        let path = std::env::temp_dir().join(format!(
            "tuxedo-prompt-dialog-test-{}-{}.txt",
            std::process::id(),
            seed.len(),
        ));
        std::fs::write(&path, seed).unwrap();
        let mut app = App::new(
            path,
            seed.to_string(),
            "2026-05-06".to_string(),
            Config::default(),
        );
        app.mode = mode;
        app.draft_set(draft.to_string());
        app
    }

    fn prompt_popup_region_text(buf: &Buffer) -> String {
        let rows = buf.area.height;
        let cols = buf.area.width;
        let dlg_h: u16 = 5; // PROMPT_H
        let dlg_y = (rows.saturating_sub(dlg_h)) / 2;
        let popup_top = dlg_y + dlg_h;
        let popup_bottom = (popup_top + 8).min(rows);
        let mut out = String::new();
        for y in popup_top..popup_bottom {
            for x in 0..cols {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn prompt_autocomplete_popup_renders_project_matches() {
        let app = build_prompt_app(
            "(A) 2026-05-01 a +work\n(A) 2026-05-01 b +health\n",
            "hea",
            Mode::PromptProject,
        );
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = prompt_popup_region_text(terminal.backend().buffer());
        assert!(
            popup.contains("health"),
            "expected 'health' in popup\n{popup}"
        );
        assert!(
            !popup.contains("work"),
            "expected 'work' not to be in popup (doesn't match 'hea')\n{popup}"
        );
    }

    #[test]
    fn prompt_autocomplete_popup_renders_context_matches() {
        let app = build_prompt_app(
            "(A) 2026-05-01 a @work\n(A) 2026-05-01 b @health\n",
            "hea",
            Mode::PromptContext,
        );
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = prompt_popup_region_text(terminal.backend().buffer());
        assert!(
            popup.contains("health"),
            "expected 'health' in popup\n{popup}"
        );
        assert!(
            !popup.contains("work"),
            "expected 'work' not to be in popup (doesn't match 'hea')\n{popup}"
        );
    }

    fn row_text(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    #[test]
    fn scroll_to_cursor_keeps_the_cursor_in_view() {
        // Fits: draw from the start.
        assert_eq!(super::scroll_to_cursor("abc", 3, 10), 0);
        // End-of-line block plus as much text before it as fits.
        assert_eq!(super::scroll_to_cursor("abcdefghij", 10, 4), 7);
        // Cursor on `c`: its glyph plus `ab` fill three columns.
        assert_eq!(super::scroll_to_cursor("abcdefghij", 2, 3), 0);
        assert_eq!(super::scroll_to_cursor("abcdefghij", 5, 3), 3);
        // Wide glyphs count two columns and are never split.
        assert_eq!(super::scroll_to_cursor("漢字漢字", 12, 5), 6);
    }

    #[test]
    fn prompt_scrolls_long_input_to_keep_the_cursor_visible() {
        let long = format!("{}END", "x".repeat(60));
        let app = build_prompt_app("one task\n", &long, Mode::PromptSaveFilter);
        let (w, h) = (30, 5);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::render_prompt(f, ratatui::layout::Rect::new(0, 0, w, h), &app))
            .unwrap();
        let row = row_text(terminal.backend().buffer(), 1);
        assert!(row.contains("END█│"), "cursor should stay in view\n{row}");
    }

    #[test]
    fn draft_tabs_render_as_spaces() {
        let app = build_insert_app("plain task\n", "Buy\tmilk");
        let buf = render_dialog(&app, 40);
        let row = row_text(&buf, INPUT_Y);
        assert!(
            row.contains("Buy milk█"),
            "tab should show as a space\n{row}"
        );

        let spans = super::draft_cursor_spans("a\tb", 1, Color::White, Color::Black);
        let texts: Vec<&str> = spans.iter().map(|s| s.content.as_ref()).collect();
        // A cursor on the tab is a visible (inverted) space.
        assert_eq!(texts, ["a", " ", "b"]);
    }

    #[test]
    fn autocomplete_popup_fits_wide_names() {
        // Eight CJK glyphs are 16 columns: wider than the 16-column minimum
        // popup once the sigil and padding are added.
        let app = build_insert_app("(A) 2026-05-01 a +研究计划资料整理\n", "Foo +");
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = popup_region_text(terminal.backend().buffer());
        assert!(popup.contains('理'), "last glyph clipped\n{popup}");
    }
}
