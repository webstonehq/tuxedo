use std::borrow::Cow;

use crate::app::TreePos;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::config::StatusMarkers;
use crate::link;
use crate::search::{SearchMode, match_ci};
use crate::theme::{Ink, InkStyle, Theme};
use crate::todo::{Task, body_after_priority, split_due};

#[derive(Clone, Copy, Default)]
pub struct RowOpts<'a> {
    pub idx_label: usize,
    pub cursor: bool,
    pub multi_mode: bool,
    pub multi_checked: bool,
    pub selected: bool,
    pub show_line_num: bool,
    pub match_term: Option<&'a str>,
    /// How `match_term` is matched for highlighting; see `Prefs::search_mode`.
    pub search_mode: SearchMode,
    pub today: &'a str,
    /// Wall-clock `HH:MM`; a timed `due:` today turns overdue once this is
    /// past its time.
    pub now: &'a str,
    /// `key:value` tokens whose key is in this list are omitted from the
    /// rendered body. Empty (the common case) means render everything,
    /// byte-for-byte as before.
    pub hidden_keys: &'a [String],
    /// True when an undone task carries a `p:` pointing at this task's `id:`.
    pub blocked: bool,
    /// Subtask nesting: indents the row under its parent with a `└` glyph
    /// and marks a folded parent with `[+N]`.
    pub tree: TreePos,
    /// How standalone bracket status markers (`[x]`, `[!]`, ...) are colored.
    pub status_markers: StatusMarkers,
    /// Render `due:`/`t:` dates as relative labels (see `relative_date_label`).
    pub relative_dates: bool,
    /// Validated `date_format` for the `due:` token; `None` shows it as stored.
    pub date_format: Option<&'a str>,
}

pub fn build_line<'a>(task: &'a Task, opts: RowOpts<'a>, theme: &Theme) -> Line<'a> {
    let mut spans: Vec<Span<'a>> = Vec::new();

    if opts.show_line_num {
        // fixes in line color selection
        let num_color = if opts.cursor { theme.fg } else { theme.dim };
        spans.push(Span::styled(
            format!("{:>3} ", opts.idx_label + 1),
            Style::default().ink(num_color),
        ));
    }
    if opts.multi_mode {
        let mark = if opts.multi_checked { "[x] " } else { "[ ] " };
        let c = if opts.multi_checked {
            theme.accent
        } else {
            theme.dim
        };
        spans.push(Span::styled(mark, Style::default().ink(c)));
    }

    // status glyph + priority box
    let glyph = if task.done {
        "✓ "
    } else if opts.cursor {
        "▸ "
    } else {
        "  "
    };
    // makes glyph visible on the cursor row
    let glyph_color = if task.done && !opts.cursor {
        theme.done
    } else {
        theme.list_cursor_marker()
    };
    let mut glyph_style = Style::default().ink(glyph_color);
    if opts.cursor {
        glyph_style = glyph_style.add_modifier(Modifier::BOLD);
    }
    spans.push(Span::styled(glyph, glyph_style));

    if opts.tree.depth > 0 {
        spans.push(Span::styled(
            format!("{}└ ", "  ".repeat(opts.tree.depth - 1)),
            Style::default().ink(theme.dim),
        ));
    }

    if task.done {
        spans.push(Span::styled("    ", Style::default().ink(theme.done)));
    } else if let Some(p) = task.priority {
        spans.push(Span::styled(
            format!("({}) ", p),
            Style::default()
                .ink(theme.priority_color(p))
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        spans.push(Span::raw("    "));
    }

    // body — walk &str slices instead of collecting Vec<char>. Spans borrow
    // straight from `task.raw`, so most rows allocate only for the format!()
    // calls above.
    let body = body_after_priority(&task.clean_raw);
    let body_match_positions: Option<Vec<usize>> = opts
        .match_term
        .and_then(|n| match_ci(body, n, opts.search_mode));
    let body_start = body.as_ptr() as usize;
    let mut rest = body;
    // Whether any visible body token has been emitted yet. Drives the
    // hidden-token branch's whitespace fix-up so a skipped token never
    // leaves a leading, trailing, or doubled space. When `hidden_keys`
    // is empty the branch is never entered and output is byte-identical
    // to before.
    let mut emitted_body_token = false;
    while !rest.is_empty() {
        let ws_end = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        let pushed_ws = ws_end > 0;
        if pushed_ws {
            // ratatui drops control characters, so a tab would vanish and
            // glue its neighbours together; it shows as one space instead.
            spans.push(Span::raw(control_ws_as_spaces(&rest[..ws_end])));
            rest = &rest[ws_end..];
        }
        if rest.is_empty() {
            break;
        }
        // `[ ]` contains a space, so whitespace splitting would break it in
        // two; claim it as one token when it stands alone.
        let tok_end = if opts.status_markers != StatusMarkers::Off
            && rest.starts_with("[ ]")
            && rest[3..].chars().next().is_none_or(char::is_whitespace)
        {
            3
        } else {
            rest.find(char::is_whitespace).unwrap_or(rest.len())
        };
        let token = &rest[..tok_end];
        if is_hidden_kv(token, opts.hidden_keys) {
            // Drop the separator we just emitted for this token...
            if pushed_ws {
                spans.pop();
            }
            rest = &rest[tok_end..];
            // ...and if nothing visible precedes it, also swallow the
            // following whitespace run so the next token doesn't inherit
            // an orphan leading space.
            if !emitted_body_token {
                let n = rest
                    .find(|c: char| !c.is_whitespace())
                    .unwrap_or(rest.len());
                rest = &rest[n..];
            }
            continue;
        }
        let token_offset = token.as_ptr() as usize - body_start;
        push_token_spans(
            &mut spans,
            token,
            token_offset,
            body_match_positions.as_deref(),
            task,
            opts,
            theme,
        );
        emitted_body_token = true;
        rest = &rest[tok_end..];
    }
    if opts.tree.folded {
        spans.push(Span::styled(
            format!(" [+{}]", opts.tree.subtasks),
            Style::default().ink(theme.dim),
        ));
    }
    let line_style = if opts.cursor {
        // handles the background highligh and serves as a fallback.
        Style::default()
            .bg(theme.cursor.color)
            .ink(theme.list_cursor_fg())
    } else if opts.selected {
        Style::default().bg(theme.selected.color).ink(theme.fg)
    } else {
        Style::default()
    };
    // An explicit `list.cursor_fg` wins over every token color on the cursor
    // row, so no palette color can blend into the cursor background.
    if opts.cursor
        && let Some(fg) = theme.el.list_cursor_fg
    {
        for span in &mut spans {
            span.style = span.style.ink(fg);
        }
    }
    Line::from(spans).style(line_style.add_modifier(if opts.blocked {
        Modifier::DIM
    } else {
        Modifier::empty()
    }))
}

/// `s` with every control whitespace character (tab, vertical tab, form
/// feed, CR, LF, NEL) replaced by one space. Terminal renderers drop control
/// characters while width math counts each as one cell, so text shows them
/// as spaces to keep the two in agreement. Borrows when nothing changes.
pub(crate) fn control_ws_as_spaces(s: &str) -> Cow<'_, str> {
    let is_control_ws = |c: char| c.is_whitespace() && c.is_control();
    if s.contains(is_control_ws) {
        Cow::Owned(
            s.chars()
                .map(|c| if is_control_ws(c) { ' ' } else { c })
                .collect(),
        )
    } else {
        Cow::Borrowed(s)
    }
}

/// Clip `line` to `width` terminal cells, ending it with `…` when content was
/// cut so a row running off the pane edge says so. Widths are measured per
/// grapheme, so wide CJK/emoji count as two cells and are never split; a wide
/// grapheme that doesn't fit is dropped whole. Lines that fit (and a zero
/// width) come back untouched. Hidden `key:value` tokens are already absent
/// from the spans, so they never count against the budget. A cut URL loses
/// its underline (and so does the ellipsis copying its style): the OSC 8
/// overlay links underlined URL text, and a clipped URL is no valid target.
pub fn ellipsize(mut line: Line<'_>, width: u16) -> Line<'_> {
    let width = usize::from(width);
    let cells = super::display_width;
    if width == 0 || line.spans.iter().map(|s| cells(&s.content)).sum::<usize>() <= width {
        return line;
    }
    // One cell is reserved for the ellipsis itself.
    let budget = width - 1;
    let mut used = 0;
    let mut ellipsis_style = Style::default();
    let mut keep = line.spans.len();
    for (i, span) in line.spans.iter_mut().enumerate() {
        let w = cells(&span.content);
        if used + w <= budget {
            used += w;
            continue;
        }
        if link::is_url(&span.content) {
            span.style = span.style.remove_modifier(Modifier::UNDERLINED);
        }
        ellipsis_style = span.style;
        let mut end = 0;
        for g in span.content.graphemes(true) {
            let gw = g.width();
            if used + gw > budget {
                break;
            }
            used += gw;
            end += g.len();
        }
        match &mut span.content {
            Cow::Borrowed(s) => {
                let full = *s;
                *s = &full[..end];
            }
            Cow::Owned(s) => s.truncate(end),
        }
        keep = i + 1;
        break;
    }
    line.spans.truncate(keep);
    line.spans.push(Span::styled("…", ellipsis_style));
    line
}

fn push_token_spans<'a>(
    spans: &mut Vec<Span<'a>>,
    token: &'a str,
    token_offset_in_body: usize,
    body_match_positions: Option<&[usize]>,
    task: &Task,
    opts: RowOpts<'a>,
    theme: &Theme,
) {
    if let Some(style) = status_marker_style(token, opts.status_markers, theme) {
        spans.push(Span::styled(token, style));
        return;
    }
    if let Some(c) = sigil_token_color(token, task, theme) {
        spans.push(Span::styled(token, Style::default().ink(c)));
        return;
    }
    if let Some(rest) = token.strip_prefix("due:") {
        let style = due_token_style(task.done, rest, opts.today, opts.now, theme);
        let (date, time) = split_due(rest);
        let shown = format_due(
            date,
            time,
            opts.today,
            opts.relative_dates,
            opts.date_format,
        );
        match shown {
            Some(s) => spans.push(Span::styled(format!("due:{s}"), style)),
            None => spans.push(Span::styled(token, style)),
        }
        return;
    }
    if let Some(rest) = token.strip_prefix("t:")
        && let Some(label) = relative_token(opts, rest)
    {
        spans.push(Span::styled(
            format!("t:{label}"),
            Style::default().ink(theme.dim),
        ));
        return;
    }
    if let Some(style) = status_token_style(token, task.done, theme) {
        spans.push(Span::styled(token, style));
        return;
    }
    // URLs are picked off before the generic key:value branch — `http:` would
    // otherwise classify as a lowercase key and steal the underline + accent
    // styling that doubles as the OSC 8 hyperlink marker (see `ui::hyperlinks`).
    if link::is_url(token) {
        spans.push(Span::styled(token, url_token_style(task.done, theme)));
        return;
    }
    // generic key:value (lowercase key)
    if let Some((k, _v)) = token.split_once(':')
        && !k.is_empty()
        && k.chars()
            .next()
            .expect("invariant: !k.is_empty() guarded above")
            .is_ascii_lowercase()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        spans.push(Span::styled(token, Style::default().ink(theme.dim)));
        return;
    }

    // plain word — highlight each matched char inside this token.
    // makes the task body text visible on the cursor row
    let base_color = if task.done && !opts.cursor {
        theme.done
    } else {
        overdue_text(task, opts.today, opts.now, theme).unwrap_or(theme.fg)
    };
    let base_style = apply_dim(Style::default().ink(base_color), task.done);
    let hl_style = Style::default()
        .ink(theme.bg)
        .bg(theme.matched.color)
        .add_modifier(Modifier::BOLD);

    let token_end = token_offset_in_body + token.len();
    let mut local_positions = body_match_positions
        .into_iter()
        .flatten()
        .copied()
        .filter(|&p| p >= token_offset_in_body && p < token_end)
        .map(|p| p - token_offset_in_body)
        .peekable();

    if local_positions.peek().is_none() {
        spans.push(Span::styled(token, base_style));
        return;
    }

    let mut cursor = 0usize;
    for p in local_positions {
        if cursor < p {
            spans.push(Span::styled(&token[cursor..p], base_style));
        }
        let ch = token[p..]
            .chars()
            .next()
            .expect("match offset lands on a char boundary");
        let next = p + ch.len_utf8();
        spans.push(Span::styled(&token[p..next], hl_style));
        cursor = next;
    }
    if cursor < token.len() {
        spans.push(Span::styled(&token[cursor..], base_style));
    }
}

/// Color for a whole-token bracket status marker, or `None` when `token`
/// is not one. Callers pass whitespace-delimited tokens, so a marker only
/// matches when it stands alone (`[x]y` is not a marker).
fn status_marker_color(token: &str, theme: &Theme) -> Option<Ink> {
    Some(match token {
        "[ ]" | "[_]" => theme.marker_open(),
        "[x]" => theme.marker_done(),
        "[-]" => theme.marker_cancelled(),
        "[i]" => theme.marker_info(),
        "[!]" | "[.]" | "[..]" | "[·]" => theme.marker_important(),
        "[?]" => theme.marker_question(),
        _ => return None,
    })
}

fn status_marker_style(token: &str, mode: StatusMarkers, theme: &Theme) -> Option<Style> {
    if mode == StatusMarkers::Off {
        return None;
    }
    let c = status_marker_color(token, theme)?;
    Some(match mode {
        StatusMarkers::Bg => Style::default()
            .fg(theme.bg.color)
            .bg(c.color)
            .add_modifier(c.mods | Modifier::BOLD),
        _ => Style::default().ink(c).add_modifier(Modifier::BOLD),
    })
}

/// True when `token` is a `key:value` pair whose key (case-insensitively)
/// appears in `hidden_keys`. Empty list short-circuits so the common path
/// stays allocation- and comparison-free.
fn is_hidden_kv(token: &str, hidden_keys: &[String]) -> bool {
    if hidden_keys.is_empty() {
        return false;
    }
    match token.split_once(':') {
        Some((k, v)) if !k.is_empty() && !v.is_empty() => {
            hidden_keys.iter().any(|h| h.eq_ignore_ascii_case(k))
        }
        _ => false,
    }
}

/// Accent for a `status:<value>` token, the done color on completed tasks.
pub(crate) fn status_token_style(token: &str, task_done: bool, theme: &Theme) -> Option<Style> {
    let value = token.strip_prefix("status:")?;
    if value.is_empty() || value.starts_with('"') {
        return None;
    }
    Some(Style::default().ink(if task_done { theme.done } else { theme.accent }))
}

pub(crate) fn url_token_style(task_done: bool, theme: &Theme) -> Style {
    let color = if task_done { theme.done } else { theme.accent };
    let mut style = Style::default()
        .ink(color)
        .add_modifier(Modifier::UNDERLINED);
    if task_done {
        style = style.add_modifier(Modifier::DIM);
    }
    style
}

fn sigil_token_color(token: &str, task: &Task, theme: &Theme) -> Option<Ink> {
    if !token.starts_with('+') && !token.starts_with('@') {
        return None;
    }
    if task.done {
        return Some(theme.done);
    }
    if token.starts_with('+') {
        Some(theme.project)
    } else {
        Some(theme.context)
    }
}

/// The theme's `list.overdue_text` ink when `task` is open and overdue;
/// `None` keeps the default body color.
fn overdue_text(task: &Task, today: &str, now: &str, theme: &Theme) -> Option<Ink> {
    let ink = theme.el.list_overdue_text?;
    let due = crate::todo::join_due(task.due.as_deref()?, task.due_time.as_deref());
    (!task.done && matches!(due_status(&due, today, now), DueStatus::Overdue)).then_some(ink)
}

fn apply_dim(style: Style, dim: bool) -> Style {
    if dim {
        style.add_modifier(Modifier::DIM)
    } else {
        style
    }
}

#[derive(Copy, Clone)]
enum DueStatus {
    Overdue,
    Today,
    Soon,
    Later,
    None,
}

/// Status of a raw `due:` value (`YYYY-MM-DD` or `YYYY-MM-DDTHH:MM`)
/// against `today` and the wall-clock `now` (`HH:MM`).
fn due_status(due: &str, today: &str, now: &str) -> DueStatus {
    let (due, time) = split_due(due);
    if due.len() != 10 || today.len() != 10 {
        return DueStatus::None;
    }
    match due.cmp(today) {
        std::cmp::Ordering::Less => DueStatus::Overdue,
        std::cmp::Ordering::Equal if time.is_some_and(|t| now > t) => DueStatus::Overdue,
        std::cmp::Ordering::Equal => DueStatus::Today,
        std::cmp::Ordering::Greater => {
            // within 2 days?
            let d = day_diff(due, today).unwrap_or(99);
            if d <= 2 {
                DueStatus::Soon
            } else {
                DueStatus::Later
            }
        }
    }
}

fn day_diff(a: &str, b: &str) -> Option<i64> {
    let to_ymd = |s: &str| -> Option<(i32, u32, u32)> {
        let y = s.get(0..4)?.parse().ok()?;
        let mo = s.get(5..7)?.parse().ok()?;
        let d = s.get(8..10)?.parse().ok()?;
        Some((y, mo, d))
    };
    let (ay, am, ad) = to_ymd(a)?;
    let (by, bm, bd) = to_ymd(b)?;
    let da = chrono::NaiveDate::from_ymd_opt(ay, am, ad)?;
    let db = chrono::NaiveDate::from_ymd_opt(by, bm, bd)?;
    Some(da.signed_duration_since(db).num_days())
}

pub(crate) fn due_token_style(
    task_done: bool,
    due: &str,
    today: &str,
    now: &str,
    theme: &Theme,
) -> Style {
    let status = due_status(due, today, now);
    let c = if task_done {
        theme.done
    } else {
        match status {
            DueStatus::Overdue => theme.overdue,
            DueStatus::Today => theme.today,
            DueStatus::Soon => theme.due,
            DueStatus::Later | DueStatus::None => theme.dim,
        }
    };
    let mut style = Style::default().ink(c);
    if matches!(status, DueStatus::Overdue | DueStatus::Today) {
        style = style.add_modifier(Modifier::BOLD);
    }
    style
}

/// Short countdown for the detail pane's due row (`overdue 3d`, `today`,
/// `tomorrow`, `in 4d`). A timed due today reads `overdue` once `now` is
/// past its time. `None` a week or more out, or for a malformed date, where
/// the date shown beside it already says enough.
pub fn due_label(due: &str, time: Option<&str>, today: &str, now: &str) -> Option<String> {
    let d = day_diff(due, today)?;
    Some(match d {
        -1 => "overdue 1d".into(),
        _ if d < 0 => format!("overdue {}d", -d),
        0 if time.is_some_and(|t| now > t) => "overdue".into(),
        0 => "today".into(),
        1 => "tomorrow".into(),
        _ if d < 7 => format!("in {d}d"),
        _ => return None,
    })
}

/// Relative label for a `YYYY-MM-DD` date when `opts.relative_dates` is on.
fn relative_token(opts: RowOpts<'_>, date: &str) -> Option<String> {
    if opts.relative_dates {
        relative_date_label(date, opts.today)
    } else {
        None
    }
}

/// A due date (and optional `HH:MM` time) as shown on screen: the relative
/// label inside its window when `relative` is on, otherwise the date in
/// `date_format`, followed by ` HH:MM` when timed. `None` when neither
/// applies, so callers can keep the stored text.
pub fn format_due(
    date: &str,
    time: Option<&str>,
    today: &str,
    relative: bool,
    date_format: Option<&str>,
) -> Option<String> {
    let shown = relative
        .then(|| relative_date_label(date, today))
        .flatten()
        .or_else(|| match crate::config::display_date(date, date_format) {
            std::borrow::Cow::Owned(d) => Some(d),
            std::borrow::Cow::Borrowed(_) => None,
        })?;
    Some(match time {
        Some(t) => format!("{shown} {t}"),
        None => shown,
    })
}

/// Days either side of today that get a relative label; dates further out
/// keep their absolute form so long-range plans stay unambiguous.
const RELATIVE_WINDOW_DAYS: i64 = 14;

/// Human label for `date` relative to `today` (both `YYYY-MM-DD`):
/// `today`, `tomorrow`, `yesterday`, `in Nd`, `Nd ago`. `None` when either
/// date is malformed or `date` is more than two weeks away.
pub fn relative_date_label(date: &str, today: &str) -> Option<String> {
    if date.len() != 10 || today.len() != 10 {
        return None;
    }
    let d = day_diff(date, today)?;
    Some(match d {
        0 => "today".into(),
        1 => "tomorrow".into(),
        -1 => "yesterday".into(),
        2..=RELATIVE_WINDOW_DAYS => format!("in {d}d"),
        _ if (-RELATIVE_WINDOW_DAYS..=-2).contains(&d) => format!("{}d ago", -d),
        _ => return None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::theme::MUTED;
    use crate::todo::parse_line;
    use ratatui::style::Color;

    #[test]
    fn build_line_does_not_panic_on_unicode_with_match_term() {
        // Regression: the previous lowercase-find-then-byte-slice approach
        // panics here. "İ".to_lowercase() = "i" + combining dot (3 bytes vs
        // 2 in the original), so the match offset derived from the
        // lowercased string lands off a char boundary in the source token.
        let task = parse_line("İa").unwrap();
        let opts = RowOpts {
            idx_label: 0,
            cursor: false,
            multi_mode: false,
            multi_checked: false,
            selected: false,
            show_line_num: false,
            match_term: Some("a"),
            search_mode: SearchMode::Fuzzy,
            today: "2026-05-06",
            now: "12:00",
            hidden_keys: &[],
            status_markers: StatusMarkers::Off,
            blocked: false,
            tree: Default::default(),
            relative_dates: false,
            date_format: None,
        };
        // Build must not panic; we don't assert on the rendered spans.
        let _ = build_line(&task, opts, &MUTED);
    }

    #[test]
    fn build_line_highlights_subsequence_chars() {
        // "cade" is a subsequence of "Call dentist": C(0), a(1), D(5), e(6).
        // The renderer should emit highlighted single-char spans for those
        // positions, with the unmatched chars rendered in the base style.
        let task = parse_line("Call dentist").unwrap();
        let opts = RowOpts {
            idx_label: 0,
            cursor: false,
            multi_mode: false,
            multi_checked: false,
            selected: false,
            show_line_num: false,
            match_term: Some("cade"),
            search_mode: SearchMode::Fuzzy,
            today: "2026-05-06",
            now: "12:00",
            hidden_keys: &[],
            status_markers: StatusMarkers::Off,
            blocked: false,
            tree: Default::default(),
            relative_dates: false,
            date_format: None,
        };
        let line = build_line(&task, opts, &MUTED);
        let highlight_bg = MUTED.matched;
        let highlighted: String = line
            .spans
            .iter()
            .filter(|s| s.style.bg == Some(highlight_bg.color))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(highlighted, "Cade");
    }

    /// Render `raw` and return the body text (all span content joined,
    /// fixed glyph/priority prefix trimmed). Tasks here carry no priority
    /// and aren't done, so the prefix is pure leading whitespace and the
    /// "no leading body space" invariant makes `trim_start` exact.
    fn body_text(raw: &str, hidden: &[String]) -> String {
        let task = parse_line(raw).unwrap();
        let opts = RowOpts {
            idx_label: 0,
            cursor: false,
            multi_mode: false,
            multi_checked: false,
            selected: false,
            show_line_num: false,
            match_term: None,
            search_mode: SearchMode::Fuzzy,
            today: "2026-05-06",
            now: "12:00",
            hidden_keys: hidden,
            status_markers: StatusMarkers::Off,
            blocked: false,
            tree: Default::default(),
            relative_dates: false,
            date_format: None,
        };
        let line = build_line(&task, opts, &MUTED);
        line.spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>()
            .trim_start()
            .to_string()
    }

    #[test]
    fn hidden_key_in_middle_omitted() {
        let h = vec!["uid".to_string()];
        assert_eq!(
            body_text("Call dentist uid:abc-123 @phone +health", &h),
            "Call dentist @phone +health",
        );
    }

    #[test]
    fn hidden_key_at_start_omitted() {
        let h = vec!["uid".to_string()];
        assert_eq!(body_text("uid:abc-123 Call dentist", &h), "Call dentist");
    }

    #[test]
    fn hidden_key_at_end_omitted() {
        let h = vec!["uid".to_string()];
        assert_eq!(body_text("Call dentist uid:abc-123", &h), "Call dentist");
    }

    #[test]
    fn adjacent_hidden_keys_collapse_to_single_space() {
        let h = vec!["uid".to_string(), "sync".to_string()];
        assert_eq!(body_text("Call uid:a sync:b dentist", &h), "Call dentist",);
    }

    #[test]
    fn hidden_key_match_is_case_insensitive() {
        let h = vec!["uid".to_string()];
        assert_eq!(body_text("Call UID:abc done", &h), "Call done");
    }

    #[test]
    fn empty_hidden_list_renders_everything_unchanged() {
        assert_eq!(
            body_text("Call dentist uid:abc @phone +health", &[]),
            "Call dentist uid:abc @phone +health",
        );
    }

    #[test]
    fn url_token_is_underlined_and_accented() {
        // `ui::hyperlinks::collect` links underlined URL text. If this test
        // fails, OSC 8 hyperlinks silently stop being emitted — break it
        // intentionally only when changing the marker.
        let task = parse_line("See https://example.com for details").unwrap();
        let opts = RowOpts {
            idx_label: 0,
            cursor: false,
            multi_mode: false,
            multi_checked: false,
            selected: false,
            show_line_num: false,
            match_term: None,
            search_mode: SearchMode::Fuzzy,
            today: "2026-05-06",
            now: "12:00",
            hidden_keys: &[],
            status_markers: StatusMarkers::Off,
            blocked: false,
            tree: Default::default(),
            relative_dates: false,
            date_format: None,
        };
        let line = build_line(&task, opts, &MUTED);
        let url_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "https://example.com")
            .expect("URL token rendered as its own span");
        assert!(
            url_span.style.add_modifier.contains(Modifier::UNDERLINED),
            "URL span must carry Modifier::UNDERLINED; got {:?}",
            url_span.style,
        );
        assert_eq!(url_span.style.fg, Some(MUTED.accent.color));
    }

    #[test]
    fn url_token_not_classified_as_key_value() {
        // Without the URL branch in front of the generic key:value branch,
        // `http:` would split into ("http", "//example.com") and render with
        // the dim key-value style instead of the accent + underline.
        let task = parse_line("note http://example.com").unwrap();
        let opts = RowOpts {
            idx_label: 0,
            cursor: false,
            multi_mode: false,
            multi_checked: false,
            selected: false,
            show_line_num: false,
            match_term: None,
            search_mode: SearchMode::Fuzzy,
            today: "2026-05-06",
            now: "12:00",
            hidden_keys: &[],
            status_markers: StatusMarkers::Off,
            blocked: false,
            tree: Default::default(),
            relative_dates: false,
            date_format: None,
        };
        let line = build_line(&task, opts, &MUTED);
        let url_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "http://example.com")
            .expect("URL span");
        assert_ne!(
            url_span.style.fg,
            Some(MUTED.dim.color),
            "URL must not pick up the dim key-value color",
        );
    }

    #[test]
    fn non_listed_key_not_hidden() {
        let h = vec!["uid".to_string()];
        // `due:` stays; only configured keys are dropped.
        assert_eq!(
            body_text("Pay rent due:2026-05-15 uid:x", &h),
            "Pay rent due:2026-05-15",
        );
    }

    #[test]
    fn due_token_uses_configured_date_format() {
        let task = parse_line("Pay rent due:2026-05-15").unwrap();
        let render = |date_format| {
            let opts = RowOpts {
                today: "2026-05-06",
                date_format,
                ..RowOpts::default()
            };
            build_line(&task, opts, &MUTED)
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert!(render(Some("%d.%m.%Y")).ends_with("Pay rent due:15.05.2026"));
        assert!(render(None).ends_with("Pay rent due:2026-05-15"));
        // Display-only: the task line itself is untouched.
        assert_eq!(task.raw, "Pay rent due:2026-05-15");
    }

    #[test]
    fn blocked_row_is_dimmed() {
        let task = parse_line("Blocked task +project").unwrap();
        let opts = RowOpts {
            idx_label: 0,
            cursor: false,
            multi_mode: false,
            multi_checked: false,
            selected: false,
            show_line_num: false,
            match_term: None,
            search_mode: SearchMode::Fuzzy,
            today: "2026-05-06",
            now: "12:00",
            hidden_keys: &[],
            status_markers: StatusMarkers::Off,
            blocked: true,
            tree: Default::default(),
            relative_dates: false,
            date_format: None,
        };
        let line = build_line(&task, opts, &MUTED);
        assert!(
            line.style.add_modifier.contains(Modifier::DIM),
            "blocked row line style must carry DIM"
        );
    }

    #[test]
    fn timed_due_turns_overdue_once_its_time_passes() {
        let today = "2026-05-06";
        let overdue =
            |due: &str, now: &str| matches!(due_status(due, today, now), DueStatus::Overdue);
        assert!(!overdue("2026-05-06T14:30", "14:30"));
        assert!(overdue("2026-05-06T14:30", "14:31"));
        // Date-only today never goes overdue mid-day.
        assert!(!overdue("2026-05-06", "23:59"));
        assert!(overdue("2026-05-05T23:00", "00:00"));
        assert!(!overdue("2026-05-07T00:00", "23:59"));
        assert!(matches!(
            due_status("2026-05-06T14:30", today, "09:00"),
            DueStatus::Today
        ));
        let label = |due, time, now| due_label(due, Some(time), today, now);
        assert_eq!(
            label("2026-05-06", "14:30", "15:00").as_deref(),
            Some("overdue")
        );
        assert_eq!(
            label("2026-05-06", "14:30", "09:00").as_deref(),
            Some("today")
        );
        assert_eq!(
            label("2026-05-07", "08:00", "09:00").as_deref(),
            Some("tomorrow")
        );
    }

    #[test]
    fn relative_date_label_boundaries() {
        let today = "2026-05-06";
        let l = |d| relative_date_label(d, today);
        assert_eq!(l("2026-05-06").as_deref(), Some("today"));
        assert_eq!(l("2026-05-07").as_deref(), Some("tomorrow"));
        assert_eq!(l("2026-05-05").as_deref(), Some("yesterday"));
        assert_eq!(l("2026-05-08").as_deref(), Some("in 2d"));
        assert_eq!(l("2026-05-20").as_deref(), Some("in 14d"));
        assert_eq!(l("2026-05-21"), None);
        assert_eq!(l("2026-05-04").as_deref(), Some("2d ago"));
        assert_eq!(l("2026-04-22").as_deref(), Some("14d ago"));
        assert_eq!(l("2026-04-21"), None);
        // Month/year rollover uses calendar days.
        assert_eq!(
            relative_date_label("2027-01-01", "2026-12-31").as_deref(),
            Some("tomorrow")
        );
        assert_eq!(l("2026-02-30"), None);
        assert_eq!(l("soon"), None);
    }

    fn rendered(raw: &str, relative_dates: bool) -> String {
        let task = parse_line(raw).unwrap();
        let opts = RowOpts {
            today: "2026-05-06",
            relative_dates,
            ..RowOpts::default()
        };
        build_line(&task, opts, &MUTED)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect()
    }

    #[test]
    fn relative_dates_render_only_when_enabled() {
        let raw = "Pay rent due:2026-05-07 t:2026-05-04 due:2027-01-01";
        let off = rendered(raw, false);
        assert!(off.ends_with("Pay rent due:2026-05-07 t:2026-05-04 due:2027-01-01"));
        let on = rendered(raw, true);
        assert!(on.ends_with("Pay rent due:tomorrow t:2d ago due:2027-01-01"));
    }

    #[test]
    fn relative_label_wins_in_window_and_date_format_applies_outside() {
        let render = |raw: &str, relative_dates, date_format| {
            let task = parse_line(raw).unwrap();
            let opts = RowOpts {
                today: "2026-05-06",
                relative_dates,
                date_format,
                ..RowOpts::default()
            };
            build_line(&task, opts, &MUTED)
                .spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        let fmt = Some("%d.%m.%Y");
        let raw = "Pay rent due:2026-05-07 due:2027-01-01";
        assert!(render(raw, true, fmt).ends_with("Pay rent due:tomorrow due:01.01.2027"));
        assert!(render(raw, false, fmt).ends_with("Pay rent due:07.05.2026 due:01.01.2027"));
        // A due time follows the relative label or the formatted date; with
        // neither applying, the stored token shows as is.
        let timed = "Call due:2026-05-07T09:30 due:2027-01-01T18:00";
        assert!(render(timed, true, fmt).ends_with("Call due:tomorrow 09:30 due:01.01.2027 18:00"));
        assert!(
            render(timed, false, fmt).ends_with("Call due:07.05.2026 09:30 due:01.01.2027 18:00")
        );
        assert!(
            render(timed, false, None).ends_with("Call due:2026-05-07T09:30 due:2027-01-01T18:00")
        );
    }

    #[test]
    fn relative_due_keeps_due_color() {
        let task = parse_line("Pay rent due:2026-05-06").unwrap();
        let opts = RowOpts {
            today: "2026-05-06",
            relative_dates: true,
            ..RowOpts::default()
        };
        let line = build_line(&task, opts, &MUTED);
        let span = line
            .spans
            .iter()
            .find(|s| s.content == "due:today")
            .unwrap();
        assert_eq!(
            span.style,
            due_token_style(false, "2026-05-06", "2026-05-06", "", &MUTED)
        );
    }

    fn row_spans(raw: &str, theme: &Theme) -> Line<'static> {
        let task = Box::leak(Box::new(parse_line(raw).unwrap()));
        let opts = RowOpts {
            today: "2026-05-06",
            ..RowOpts::default()
        };
        build_line(task, opts, theme)
    }

    fn span_style(line: &Line<'_>, text: &str) -> Style {
        line.spans
            .iter()
            .find(|s| s.content == text)
            .unwrap_or_else(|| panic!("no span {text:?}"))
            .style
    }

    #[test]
    fn themed_modifiers_apply_to_rendered_row() {
        let mut theme = MUTED;
        theme.fg.mods = Modifier::BOLD | Modifier::ITALIC;
        theme.project.mods = Modifier::UNDERLINED;
        let line = row_spans("Call mom +family", &theme);
        let body = span_style(&line, "Call");
        assert_eq!(body.fg, Some(MUTED.fg.color));
        assert!(
            body.add_modifier
                .contains(Modifier::BOLD | Modifier::ITALIC)
        );
        let project = span_style(&line, "+family");
        assert!(project.add_modifier.contains(Modifier::UNDERLINED));
        assert!(!project.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn overdue_text_styles_only_overdue_tasks() {
        let mut theme = MUTED;
        let ink = Ink {
            color: Color::Rgb(1, 2, 3),
            mods: Modifier::BOLD,
        };
        theme.el.list_overdue_text = Some(ink);

        let overdue = span_style(&row_spans("Pay rent due:2026-05-01", &theme), "Pay");
        assert_eq!(overdue.fg, Some(ink.color));
        assert!(overdue.add_modifier.contains(Modifier::BOLD));

        for raw in [
            "Pay rent due:2026-05-06",
            "Pay rent due:2026-06-01",
            "Pay rent",
            "x 2026-05-02 Pay rent due:2026-05-01",
        ] {
            let style = span_style(&row_spans(raw, &theme), "Pay");
            assert_ne!(style.fg, Some(ink.color), "{raw}");
        }

        // Unset: overdue tasks keep the default body color.
        let plain = span_style(&row_spans("Pay rent due:2026-05-01", &MUTED), "Pay");
        assert_eq!(plain.fg, Some(MUTED.fg.color));
    }

    #[test]
    fn cursor_fg_override_recolors_every_cursor_span() {
        use crate::theme::TERMINAL;
        let task = parse_line("(A) Call mom +family @phone due:2026-05-01").unwrap();
        let opts = |cursor| RowOpts {
            idx_label: 0,
            cursor,
            multi_mode: false,
            multi_checked: false,
            selected: false,
            show_line_num: true,
            match_term: None,
            search_mode: SearchMode::Fuzzy,
            today: "2026-05-06",
            now: "12:00",
            hidden_keys: &[],
            status_markers: StatusMarkers::Off,
            blocked: false,
            tree: Default::default(),
            relative_dates: false,
            date_format: None,
        };
        let line = build_line(&task, opts(true), &TERMINAL);
        assert_eq!(line.style.bg, Some(TERMINAL.cursor.color));
        for span in &line.spans {
            assert_eq!(span.style.fg, Some(Color::Black), "span {:?}", span.content);
        }
        // Off the cursor row, token colors are untouched.
        let line = build_line(&task, opts(false), &TERMINAL);
        assert!(
            line.spans
                .iter()
                .any(|s| s.style.fg == Some(TERMINAL.project.color))
        );
        // Without the override, the cursor row keeps its token colors.
        let line = build_line(&task, opts(true), &MUTED);
        assert!(
            line.spans
                .iter()
                .any(|s| s.style.fg == Some(MUTED.project.color))
        );
        // Style words on the override reach every cursor-row span.
        let mut theme = TERMINAL;
        theme.el.list_cursor_fg = Some(Ink {
            color: Color::Black,
            mods: Modifier::BOLD,
        });
        let line = build_line(&task, opts(true), &theme);
        for span in &line.spans {
            assert_eq!(span.style.fg, Some(Color::Black), "span {:?}", span.content);
            assert!(
                span.style.add_modifier.contains(Modifier::BOLD),
                "span {:?}",
                span.content
            );
        }
    }

    fn marker_spans(raw: &str, mode: StatusMarkers) -> Vec<(String, Style)> {
        let task = parse_line(raw).unwrap();
        let opts = RowOpts {
            today: "2026-05-06",
            status_markers: mode,
            ..RowOpts::default()
        };
        build_line(&task, opts, &MUTED)
            .spans
            .into_iter()
            .map(|s| (s.content.into_owned(), s.style))
            .collect()
    }

    fn marker_style(raw: &str, marker: &str, mode: StatusMarkers) -> Option<Style> {
        marker_spans(raw, mode)
            .into_iter()
            .find(|(t, _)| t == marker)
            .map(|(_, s)| s)
    }

    #[test]
    fn each_marker_takes_its_color() {
        let t = &MUTED;
        let cases = [
            ("[ ]", t.marker_open()),
            ("[_]", t.marker_open()),
            ("[x]", t.marker_done()),
            ("[-]", t.marker_cancelled()),
            ("[i]", t.marker_info()),
            ("[!]", t.marker_important()),
            ("[?]", t.marker_question()),
            ("[.]", t.marker_important()),
            ("[..]", t.marker_important()),
            ("[·]", t.marker_important()),
        ];
        for (marker, ink) in cases {
            let raw = format!("write {marker} report");
            let style = marker_style(&raw, marker, StatusMarkers::Fg)
                .unwrap_or_else(|| panic!("{marker} not rendered as its own span"));
            assert_eq!(style.fg, Some(ink.color), "{marker}");
            assert_eq!(style.bg, None, "{marker}");
        }
    }

    #[test]
    fn marker_fallbacks_follow_base_palette() {
        let t = &MUTED;
        assert_eq!(t.marker_open(), t.overdue);
        assert_eq!(t.marker_done(), t.project);
        assert_eq!(t.marker_cancelled(), t.dim);
        assert_eq!(t.marker_info(), t.pri_d);
        assert_eq!(t.marker_important(), t.context);
        assert_eq!(t.marker_question(), t.accent);
    }

    #[test]
    fn marker_at_line_edges_counts() {
        assert!(marker_style("[ ] start", "[ ]", StatusMarkers::Fg).is_some());
        assert!(marker_style("end [ ]", "[ ]", StatusMarkers::Fg).is_some());
        assert!(marker_style("end [x]", "[x]", StatusMarkers::Fg).is_some());
    }

    #[test]
    fn marker_must_stand_alone() {
        let marker_fgs = [
            MUTED.marker_done().color,
            MUTED.marker_open().color,
            MUTED.marker_important().color,
        ];
        for raw in ["a [x]y b", "a y[x] b", "a [ ]y b", "a [..]. b"] {
            let spans = marker_spans(raw, StatusMarkers::Fg);
            assert!(
                spans
                    .iter()
                    .all(|(_, s)| !s.fg.is_some_and(|c| marker_fgs.contains(&c))),
                "{raw}: {spans:?}"
            );
        }
    }

    #[test]
    fn double_dot_marker_is_one_span() {
        let spans = marker_spans("a [..] b", StatusMarkers::Fg);
        assert!(spans.iter().any(|(t, _)| t == "[..]"));
        assert!(!spans.iter().any(|(t, _)| t == "[.]"));
        let spans = marker_spans("a [.] b", StatusMarkers::Fg);
        assert!(spans.iter().any(|(t, _)| t == "[.]"));
    }

    #[test]
    fn off_mode_renders_markers_plain() {
        let plain = marker_style("a [x] b", "[x]", StatusMarkers::Off).unwrap();
        let word = marker_style("a [x] b", "b", StatusMarkers::Off).unwrap();
        assert_eq!(plain, word);
        // `[ ]` keeps the plain whitespace split when off.
        let spans = marker_spans("a [ ] b", StatusMarkers::Off);
        assert!(!spans.iter().any(|(t, _)| t == "[ ]"));
    }

    #[test]
    fn bg_mode_colors_background() {
        let style = marker_style("a [!] b", "[!]", StatusMarkers::Bg).unwrap();
        assert_eq!(style.bg, Some(MUTED.marker_important().color));
        assert_eq!(style.fg, Some(MUTED.bg.color));
    }

    #[test]
    fn markers_leave_other_tokens_untouched() {
        let style = marker_style("[x] +proj", "+proj", StatusMarkers::Bg).unwrap();
        assert_eq!(style.fg, Some(MUTED.project.color));
        assert_eq!(style.bg, None);
    }

    #[test]
    fn marker_override_key_applies() {
        let mut theme = MUTED;
        let ink = Ink {
            color: Color::Rgb(1, 2, 3),
            mods: Modifier::ITALIC,
        };
        theme.el.marker_done = Some(ink);
        assert_eq!(theme.marker_done(), ink);
        // The override's style words reach the rendered marker too.
        let task = parse_line("a [x] b").unwrap();
        let opts = RowOpts {
            today: "2026-05-06",
            status_markers: StatusMarkers::Fg,
            ..RowOpts::default()
        };
        let line = build_line(&task, opts, &theme);
        let style = span_style(&line, "[x]");
        assert_eq!(style.fg, Some(ink.color));
        assert!(
            style
                .add_modifier
                .contains(Modifier::ITALIC | Modifier::BOLD)
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod ellipsize_tests {
    use super::*;
    use crate::theme::MUTED;
    use crate::todo::parse_line;
    use ratatui::style::Color;

    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn fitting_line_is_untouched() {
        assert_eq!(text(&ellipsize(Line::from("abc"), 3)), "abc");
        assert_eq!(text(&ellipsize(Line::from("abc"), 0)), "abc");
    }

    #[test]
    fn overflowing_line_ends_with_ellipsis_at_the_edge() {
        let line = ellipsize(Line::from("abcdef"), 4);
        assert_eq!(text(&line), "abc…");
        assert_eq!(line.width(), 4);
    }

    #[test]
    fn wide_graphemes_are_measured_by_cells_and_never_split() {
        // Budget 5 cells: two CJK chars (4) fit, the third (2) does not.
        let line = ellipsize(Line::from("日本語テキスト"), 6);
        assert_eq!(text(&line), "日本…");
        assert!(line.width() <= 6);

        let line = ellipsize(Line::from("👍👍👍"), 4);
        assert_eq!(text(&line), "👍…");
    }

    #[test]
    fn cut_span_keeps_its_style_and_later_spans_are_dropped() {
        let red = Style::default().fg(Color::Red);
        let blue = Style::default().fg(Color::Blue);
        let line = Line::from(vec![
            Span::styled("ab", red),
            Span::styled(String::from("cdef"), blue),
            Span::raw("gh"),
        ]);
        let line = ellipsize(line, 4);
        assert_eq!(text(&line), "abc…");
        assert_eq!(line.spans.last().unwrap().style, blue);
    }

    #[test]
    fn hidden_keys_do_not_count_toward_the_cutoff() {
        let task = parse_line("Call mom uid:abcdefghijklmnop").unwrap();
        let hidden = vec!["uid".to_string()];
        let opts = RowOpts {
            today: "2026-05-06",
            hidden_keys: &hidden,
            ..RowOpts::default()
        };
        let line = build_line(&task, opts, &MUTED);
        let visible = text(&line);
        assert_eq!(visible.trim_start(), "Call mom");
        let width = u16::try_from(visible.chars().count()).unwrap();
        assert_eq!(text(&ellipsize(line.clone(), width)), visible);
        assert!(text(&ellipsize(line, width - 1)).ends_with("Call m…"));
    }

    /// Render `raw` and cut it inside `token`, returning the token's style
    /// and the ellipsis span's style.
    fn cut_inside(raw: &str, token: &str, opts: RowOpts) -> (Style, Style) {
        let task = parse_line(raw).unwrap();
        let line = build_line(&task, opts, &MUTED);
        let full = text(&line);
        let at = full.find(token).unwrap() + token.chars().count() - 1;
        let token_style = line
            .spans
            .iter()
            .find(|s| s.content == token)
            .unwrap()
            .style;
        let cut = ellipsize(line, u16::try_from(at + 1).unwrap());
        assert!(text(&cut).ends_with('…'), "{}", text(&cut));
        (token_style, cut.spans.last().unwrap().style)
    }

    #[test]
    fn ellipsis_takes_a_cut_status_markers_style() {
        for mode in [StatusMarkers::Fg, StatusMarkers::Bg] {
            let opts = RowOpts {
                today: "2026-05-06",
                status_markers: mode,
                ..RowOpts::default()
            };
            let (marker, ellipsis) = cut_inside("write [!] report", "[!]", opts);
            assert_eq!(ellipsis, marker);
            assert!(ellipsis.add_modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn ellipsis_takes_a_cut_relative_due_tokens_style() {
        let opts = RowOpts {
            today: "2026-05-06",
            relative_dates: true,
            ..RowOpts::default()
        };
        let (due, ellipsis) = cut_inside("Pay rent due:2026-05-07 +home", "due:tomorrow", opts);
        assert_eq!(ellipsis, due);
        assert_eq!(
            due,
            due_token_style(false, "2026-05-07", "2026-05-06", "", &MUTED)
        );
    }

    #[test]
    fn cut_url_is_not_left_as_a_hyperlink() {
        let task = parse_line("read https://example.com/some/path").unwrap();
        let opts = RowOpts {
            today: "2026-05-06",
            ..RowOpts::default()
        };
        let line = build_line(&task, opts, &MUTED);
        let full = text(&line);
        let before = &full[..full.find("/some").unwrap()];
        let width = u16::try_from(before.width() + 1).unwrap();
        let cut = ellipsize(line, width);
        assert!(
            text(&cut).ends_with("https://example.com…"),
            "{}",
            text(&cut)
        );
        let area = ratatui::layout::Rect::new(0, 0, width, 1);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        buf.set_line(0, 0, &cut, width);
        // The visible prefix keeps the URL color but no underline, so the
        // OSC 8 overlay never links the clipped `https://example.com…`.
        assert!(crate::ui::hyperlinks::collect(&buf).is_empty());
        let url = cut
            .spans
            .iter()
            .find(|s| s.content.starts_with("https"))
            .unwrap();
        assert_eq!(url.style.fg, Some(MUTED.accent.color));
    }

    #[test]
    fn tabs_show_as_spaces_in_rows() {
        // ratatui drops `\t`, which would print `Buymilk`.
        let task = parse_line("Buy\tmilk +shop").unwrap();
        let opts = RowOpts {
            today: "2026-05-06",
            now: "12:00",
            ..Default::default()
        };
        let line = build_line(&task, opts, &MUTED);
        let shown = text(&line);
        assert!(shown.ends_with("Buy milk +shop"), "{shown:?}");
        // Clipping measures the same text that is drawn: one cell per tab,
        // so one column short cuts exactly `op` for the ellipsis.
        let cut = ellipsize(line, (crate::ui::display_width(&shown) - 1) as u16);
        assert!(text(&cut).ends_with("Buy milk +sh…"), "{:?}", text(&cut));
    }
}
