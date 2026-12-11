use super::App;
use super::draft_overlay::DraftOverlay;

/// Sub-mode for the edit/add dialog, mirroring vim's modal editing model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DialogInputMode {
    #[default]
    Insert,
    Normal,
}

/// Byte offset within a draft `String`. Construction enforces UTF-8 char-boundary
/// landing, so cursor positions can't be left mid-codepoint by direct assignment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DraftCursor(usize);

impl DraftCursor {
    /// Clamp to the nearest char boundary at or before `byte` (or to `s.len()`).
    pub fn clamped(s: &str, byte: usize) -> Self {
        let mut b = byte.min(s.len());
        while b > 0 && !s.is_char_boundary(b) {
            b -= 1;
        }
        Self(b)
    }

    pub fn at_end(s: &str) -> Self {
        Self(s.len())
    }

    pub fn zero() -> Self {
        Self(0)
    }

    pub fn byte(self) -> usize {
        self.0
    }
}

#[derive(Debug, Default, Clone)]
pub struct DraftState {
    text: String,
    cursor: DraftCursor,
    autocomplete_selected: usize,
    autocomplete_suppressed: bool,
    /// Open metadata picker (slash menu, calendar, recurrence builder,
    /// priority chooser). At most one at a time. `None` is the default — the
    /// user is just editing text.
    overlay: Option<DraftOverlay>,
    input_mode: DialogInputMode,
}

impl DraftState {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor.byte()
    }

    pub fn autocomplete_index(&self) -> usize {
        self.autocomplete_selected
    }

    pub fn autocomplete_suppressed(&self) -> bool {
        self.autocomplete_suppressed
    }

    pub fn overlay(&self) -> Option<&DraftOverlay> {
        self.overlay.as_ref()
    }

    pub fn overlay_mut(&mut self) -> Option<&mut DraftOverlay> {
        self.overlay.as_mut()
    }

    pub fn set_overlay(&mut self, overlay: Option<DraftOverlay>) {
        self.overlay = overlay;
    }

    pub fn input_mode(&self) -> DialogInputMode {
        self.input_mode
    }

    pub fn set_input_mode(&mut self, mode: DialogInputMode) {
        self.input_mode = mode;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = DraftCursor::zero();
        self.reset_autocomplete();
        self.overlay = None;
        self.input_mode = DialogInputMode::Insert;
    }

    /// Replace the text and park the cursor at the end. Used when entering
    /// edit mode or otherwise seeding the input from existing text. The input
    /// sub-mode is the caller's choice — `App::draft_set` (`e`) lands in
    /// Normal mode, `App::draft_set_insert` (`i`) lands in Insert mode.
    pub fn set(&mut self, s: String, mode: DialogInputMode) {
        self.cursor = DraftCursor::at_end(&s);
        self.text = s;
        self.reset_autocomplete();
        self.overlay = None;
        self.input_mode = mode;
    }

    pub fn insert_char(&mut self, c: char) {
        let pos = self.cursor.byte();
        self.text.insert(pos, c);
        self.cursor = DraftCursor(pos + c.len_utf8());
        self.reset_autocomplete();
    }

    /// Insert pasted text at the cursor as part of the single-line draft.
    /// Trailing line breaks are dropped (a copied line usually ends in one);
    /// every other control character — CR, LF (a CRLF pair counts once),
    /// tab, ESC, … — becomes one space, so a multi-line paste can neither
    /// submit the draft nor smuggle a second line into todo.txt. Returns
    /// whether the text changed.
    pub fn insert_paste(&mut self, s: &str) -> bool {
        let s = s.trim_end_matches(['\r', '\n']);
        if s.is_empty() {
            return false;
        }
        let mut clean = String::with_capacity(s.len());
        let mut prev_cr = false;
        for c in s.chars() {
            if c == '\n' && prev_cr {
                prev_cr = false;
                continue;
            }
            prev_cr = c == '\r';
            clean.push(if c.is_control() { ' ' } else { c });
        }
        let pos = self.cursor.byte();
        self.text.insert_str(pos, &clean);
        self.cursor = DraftCursor(pos + clean.len());
        self.reset_autocomplete();
        true
    }

    pub fn backspace(&mut self) {
        let pos = self.cursor.byte();
        if pos == 0 {
            return;
        }
        let prev = prev_char_boundary(&self.text, pos);
        self.text.drain(prev..pos);
        self.cursor = DraftCursor(prev);
        self.reset_autocomplete();
    }

    pub fn delete_forward(&mut self) {
        let pos = self.cursor.byte();
        if pos >= self.text.len() {
            return;
        }
        let next = next_char_boundary(&self.text, pos);
        self.text.drain(pos..next);
        self.reset_autocomplete();
    }

    pub fn move_left(&mut self) {
        let pos = self.cursor.byte();
        if pos == 0 {
            return;
        }
        self.cursor = DraftCursor(prev_char_boundary(&self.text, pos));
    }

    pub fn move_right(&mut self) {
        let pos = self.cursor.byte();
        if pos >= self.text.len() {
            return;
        }
        self.cursor = DraftCursor(next_char_boundary(&self.text, pos));
    }

    pub fn move_home(&mut self) {
        self.cursor = DraftCursor::zero();
    }

    pub fn move_end(&mut self) {
        self.cursor = DraftCursor::at_end(&self.text);
    }

    /// Put the cursor at byte `byte`, snapped back to a char boundary.
    pub(crate) fn move_to(&mut self, byte: usize) {
        self.cursor = DraftCursor::clamped(&self.text, byte);
    }

    /// Move to the first non-whitespace char of the line (`^`). Lands at the
    /// end when the draft is blank.
    pub fn move_first_non_blank(&mut self) {
        let pos = self
            .text
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(self.text.len());
        self.cursor = DraftCursor(pos);
    }

    /// Move to the start of the next word (`w`).
    pub fn move_word_forward(&mut self) {
        let s = &self.text;
        let mut pos = self.cursor.byte();
        while pos < s.len() && !s.as_bytes()[pos].is_ascii_whitespace() {
            pos = next_char_boundary(s, pos);
        }
        while pos < s.len() && s.as_bytes()[pos].is_ascii_whitespace() {
            pos = next_char_boundary(s, pos);
        }
        self.cursor = DraftCursor(pos);
    }

    /// Move to the start of the current or previous word (`b`).
    pub fn move_word_backward(&mut self) {
        let s = &self.text;
        let pos = self.cursor.byte();
        if pos == 0 {
            return;
        }
        let mut p = prev_char_boundary(s, pos);
        while p > 0 && s.as_bytes()[p].is_ascii_whitespace() {
            p = prev_char_boundary(s, p);
        }
        while p > 0 && !s.as_bytes()[prev_char_boundary(s, p)].is_ascii_whitespace() {
            p = prev_char_boundary(s, p);
        }
        self.cursor = DraftCursor(p);
    }

    /// Delete from the cursor to the start of the next word (`dw`/`cw`).
    pub fn delete_word_forward(&mut self) {
        let start = self.cursor.byte();
        let s = &self.text;
        let mut end = start;
        while end < s.len() && !s.as_bytes()[end].is_ascii_whitespace() {
            end = next_char_boundary(s, end);
        }
        while end < s.len() && s.as_bytes()[end].is_ascii_whitespace() {
            end = next_char_boundary(s, end);
        }
        if end > start {
            self.text.drain(start..end);
            self.reset_autocomplete();
        }
    }

    /// Delete from the start of the previous word to the cursor (`Ctrl+W`).
    /// Whitespace-delimited, mirroring `move_word_backward` and matching
    /// readline's unix-word-rubout.
    pub fn delete_word_backward(&mut self) {
        let end = self.cursor.byte();
        if end == 0 {
            return;
        }
        let s = &self.text;
        let mut start = prev_char_boundary(s, end);
        // Skip whitespace immediately before the cursor, then the word itself.
        while start > 0 && s.as_bytes()[start].is_ascii_whitespace() {
            start = prev_char_boundary(s, start);
        }
        while start > 0 && !s.as_bytes()[prev_char_boundary(s, start)].is_ascii_whitespace() {
            start = prev_char_boundary(s, start);
        }
        self.text.drain(start..end);
        self.cursor = DraftCursor(start);
        self.reset_autocomplete();
    }

    /// Delete from the start of the line to the cursor (`Ctrl+U`).
    pub fn kill_to_start(&mut self) {
        let pos = self.cursor.byte();
        if pos == 0 {
            return;
        }
        self.text.drain(0..pos);
        self.cursor = DraftCursor::zero();
        self.reset_autocomplete();
    }

    /// Delete from the cursor to the end of the line (`Ctrl+K`). The cursor
    /// stays put.
    pub fn kill_to_end(&mut self) {
        let pos = self.cursor.byte();
        if pos >= self.text.len() {
            return;
        }
        self.text.truncate(pos);
        self.reset_autocomplete();
    }

    /// Move to the end of the current or next word (`e`).
    pub fn move_word_end(&mut self) {
        let s = &self.text;
        let mut pos = self.cursor.byte();
        // Step off the current position first
        if pos < s.len() {
            pos = next_char_boundary(s, pos);
        }
        while pos < s.len() && s.as_bytes()[pos].is_ascii_whitespace() {
            pos = next_char_boundary(s, pos);
        }
        while pos < s.len() && {
            let next = next_char_boundary(s, pos);
            next < s.len() && !s.as_bytes()[next].is_ascii_whitespace()
        } {
            pos = next_char_boundary(s, pos);
        }
        self.cursor = DraftCursor(pos);
    }

    /// Cycle the selected autocomplete match. `n` is the current match-list length.
    /// No-op when `n == 0`.
    pub fn step_autocomplete(&mut self, n: usize, forward: bool) {
        if n == 0 {
            return;
        }
        let cur = self.autocomplete_selected.min(n - 1);
        self.autocomplete_selected = if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        };
    }

    /// Hide the popup until the next text mutation.
    pub fn suppress_autocomplete(&mut self) {
        self.autocomplete_suppressed = true;
    }

    /// Replace the byte range `[start, end)` with `with`, parking the cursor
    /// at `start + with.len()`. Used by `autocomplete_accept` to swap in a
    /// chosen suggestion. Caller guarantees `start` and `end` are char boundaries.
    pub fn replace_token(&mut self, start: usize, end: usize, with: &str) {
        self.text.replace_range(start..end, with);
        self.cursor = DraftCursor(start + with.len());
        self.autocomplete_selected = 0;
        self.autocomplete_suppressed = false;
    }

    fn reset_autocomplete(&mut self) {
        self.autocomplete_selected = 0;
        self.autocomplete_suppressed = false;
    }

    #[cfg(test)]
    pub(crate) fn force_cursor(&mut self, byte: usize) {
        self.cursor = DraftCursor::clamped(&self.text, byte);
    }
}

/// App-level delegators. These keep the existing `app.draft_*()` call surface
/// intact for main.rs key handlers; the actual logic lives on `DraftState`.
impl App {
    pub fn draft_clear(&mut self) {
        self.draft.clear();
    }

    /// Seed the edit dialog and open it in Normal mode (`e`), so vim users can
    /// navigate before changing anything.
    pub fn draft_set(&mut self, s: String) {
        self.draft.set(s, DialogInputMode::Normal);
    }

    /// Seed the edit dialog and open it in Insert mode (`i`), for immediate
    /// typing without the vim modal step.
    pub fn draft_set_insert(&mut self, s: String) {
        self.draft.set(s, DialogInputMode::Insert);
    }

    pub fn draft_insert_char(&mut self, c: char) {
        self.draft.insert_char(c);
    }

    /// Bracketed paste into the draft; see [`DraftState::insert_paste`].
    pub fn draft_insert_paste(&mut self, s: &str) -> bool {
        self.draft.insert_paste(s)
    }

    pub fn draft_backspace(&mut self) {
        self.draft.backspace();
    }

    pub fn draft_delete_forward(&mut self) {
        self.draft.delete_forward();
    }

    pub fn draft_left(&mut self) {
        self.draft.move_left();
    }

    pub fn draft_right(&mut self) {
        self.draft.move_right();
    }

    pub fn draft_home(&mut self) {
        self.draft.move_home();
    }

    pub fn draft_end(&mut self) {
        self.draft.move_end();
    }

    /// `↑`/`↓` in the dialog's Insert mode: move to the previous / next
    /// wrapped row, keeping the display column; on the first / last row,
    /// jump to the start / end of the line instead.
    pub fn draft_row_step(&mut self, down: bool) {
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;
        let text = self.draft.text();
        let width = usize::from(self.dialog_input_w.get());
        let rows = if width == 0 {
            std::iter::once(0..text.len()).collect()
        } else {
            crate::ui::dialog::wrap_rows(text, width)
        };
        let cursor = self.draft.cursor().min(text.len());
        let row = crate::ui::dialog::cursor_row(&rows, cursor);
        let target = if down {
            Some(row + 1).filter(|&r| r < rows.len())
        } else {
            row.checked_sub(1)
        };
        let Some(target) = target else {
            if down {
                self.draft.move_end();
            } else {
                self.draft.move_home();
            }
            return;
        };
        let col = text[rows[row].start..cursor].width();
        let r = rows[target].clone();
        let mut pos = r.start;
        let mut acc = 0;
        let mut last_start = r.start;
        for (i, g) in text[r.clone()].grapheme_indices(true) {
            let at = r.start + i;
            last_start = at;
            if acc + g.width() > col {
                pos = at;
                break;
            }
            acc += g.width();
            pos = at + g.len();
        }
        // A cursor on a row's end belongs to the next row; stay on this one.
        if pos >= r.end && target + 1 < rows.len() {
            pos = last_start;
        }
        self.draft.move_to(pos);
    }

    pub fn draft_first_non_blank(&mut self) {
        self.draft.move_first_non_blank();
    }

    pub fn draft_word_forward(&mut self) {
        self.draft.move_word_forward();
    }

    pub fn draft_word_backward(&mut self) {
        self.draft.move_word_backward();
    }

    pub fn draft_word_end(&mut self) {
        self.draft.move_word_end();
    }

    pub fn draft_delete_word_forward(&mut self) {
        self.draft.delete_word_forward();
    }

    pub fn draft_delete_word_backward(&mut self) {
        self.draft.delete_word_backward();
    }

    pub fn draft_kill_to_start(&mut self) {
        self.draft.kill_to_start();
    }

    pub fn draft_kill_to_end(&mut self) {
        self.draft.kill_to_end();
    }
}

pub(super) fn prev_char_boundary(s: &str, i: usize) -> usize {
    let mut j = i.saturating_sub(1);
    while j > 0 && !s.is_char_boundary(j) {
        j -= 1;
    }
    j
}

fn next_char_boundary(s: &str, i: usize) -> usize {
    let len = s.len();
    let mut j = (i + 1).min(len);
    while j < len && !s.is_char_boundary(j) {
        j += 1;
    }
    j
}

#[cfg(test)]
mod tests {
    use super::DialogInputMode;
    use crate::app::test_support::build_app;

    #[test]
    fn draft_set_opens_in_normal_mode() {
        // `e` seeds the edit dialog in Normal mode for vim-style navigation.
        let mut app = build_app("");
        app.draft_set("hello".into());
        assert_eq!(app.draft.input_mode(), DialogInputMode::Normal);
    }

    #[test]
    fn draft_set_insert_opens_in_insert_mode() {
        // `i` seeds the edit dialog in Insert mode for immediate typing.
        let mut app = build_app("");
        app.draft_set_insert("hello".into());
        assert_eq!(app.draft.input_mode(), DialogInputMode::Insert);
    }

    #[test]
    fn draft_left_right_navigates_within_text() {
        let mut app = build_app("");
        app.draft_set("hello".into());
        assert_eq!(app.draft.cursor(), 5);
        app.draft_left();
        app.draft_left();
        assert_eq!(app.draft.cursor(), 3);
        app.draft_insert_char('X');
        assert_eq!(app.draft.text(), "helXlo");
        assert_eq!(app.draft.cursor(), 4);
        app.draft_right();
        app.draft_right();
        // Already at end; further right is a no-op.
        app.draft_right();
        assert_eq!(app.draft.cursor(), app.draft.text().len());
    }

    #[test]
    fn draft_backspace_deletes_before_cursor() {
        let mut app = build_app("");
        app.draft_set("abc".into());
        app.draft_left();
        // Cursor between 'b' and 'c'; backspace removes 'b'.
        app.draft_backspace();
        assert_eq!(app.draft.text(), "ac");
        assert_eq!(app.draft.cursor(), 1);
    }

    #[test]
    fn draft_delete_forward_removes_char_at_cursor() {
        let mut app = build_app("");
        app.draft_set("abc".into());
        app.draft_home();
        app.draft_delete_forward();
        assert_eq!(app.draft.text(), "bc");
        assert_eq!(app.draft.cursor(), 0);
    }

    #[test]
    fn draft_handles_multibyte_chars_on_char_boundaries() {
        // "café" — 'é' is two bytes (U+00E9 = 0xC3 0xA9).
        let mut app = build_app("");
        app.draft_set("café".into());
        assert_eq!(app.draft.cursor(), 5);
        app.draft_left();
        // Cursor must land on a char boundary (before 'é', at byte 3).
        assert_eq!(app.draft.cursor(), 3);
        app.draft_backspace();
        assert_eq!(app.draft.text(), "caé");
    }

    #[test]
    fn draft_delete_word_backward_removes_prior_word() {
        let mut app = build_app("");
        app.draft_set("hello world".into());
        // Cursor parks at end (11) after `set`.
        app.draft_delete_word_backward();
        assert_eq!(app.draft.text(), "hello ");
        assert_eq!(app.draft.cursor(), 6);
    }

    #[test]
    fn draft_delete_word_backward_eats_trailing_space_then_word() {
        let mut app = build_app("");
        app.draft_set("hello world ".into());
        app.draft_delete_word_backward();
        assert_eq!(app.draft.text(), "hello ");
        assert_eq!(app.draft.cursor(), 6);
    }

    #[test]
    fn draft_delete_word_backward_at_start_is_noop() {
        let mut app = build_app("");
        app.draft_set("hello".into());
        app.draft_home();
        app.draft_delete_word_backward();
        assert_eq!(app.draft.text(), "hello");
        assert_eq!(app.draft.cursor(), 0);
    }

    #[test]
    fn draft_delete_word_backward_respects_multibyte_boundary() {
        // "café com" — 'é' is two bytes; the deleted word must start on a
        // char boundary so the surviving "café " stays valid UTF-8.
        let mut app = build_app("");
        app.draft_set("café com".into());
        app.draft_delete_word_backward();
        assert_eq!(app.draft.text(), "café ");
    }

    #[test]
    fn draft_kill_to_start_removes_text_before_cursor() {
        let mut app = build_app("");
        app.draft_set("hello world".into());
        app.draft.force_cursor(6); // between "hello " and "world"
        app.draft_kill_to_start();
        assert_eq!(app.draft.text(), "world");
        assert_eq!(app.draft.cursor(), 0);
    }

    #[test]
    fn draft_kill_to_start_at_start_is_noop() {
        let mut app = build_app("");
        app.draft_set("hello".into());
        app.draft_home();
        app.draft_kill_to_start();
        assert_eq!(app.draft.text(), "hello");
        assert_eq!(app.draft.cursor(), 0);
    }

    #[test]
    fn draft_kill_to_end_removes_text_after_cursor() {
        let mut app = build_app("");
        app.draft_set("hello world".into());
        app.draft.force_cursor(5); // right after "hello"
        app.draft_kill_to_end();
        assert_eq!(app.draft.text(), "hello");
        assert_eq!(app.draft.cursor(), 5);
    }

    #[test]
    fn draft_kill_to_end_at_end_is_noop() {
        let mut app = build_app("");
        app.draft_set("hello".into());
        // Cursor already at end after `set`.
        app.draft_kill_to_end();
        assert_eq!(app.draft.text(), "hello");
        assert_eq!(app.draft.cursor(), 5);
    }

    #[test]
    fn draft_first_non_blank_skips_leading_whitespace() {
        let mut app = build_app("");
        app.draft_set(" \tbuy milk".into());
        app.draft_first_non_blank();
        assert_eq!(app.draft.cursor(), 2);
    }

    #[test]
    fn draft_first_non_blank_on_blank_text_lands_at_end() {
        let mut app = build_app("");
        app.draft_set("   ".into());
        app.draft_home();
        app.draft_first_non_blank();
        assert_eq!(app.draft.cursor(), 3);
    }

    #[test]
    fn paste_lands_at_the_cursor_as_one_line() {
        let mut app = build_app("");
        app.draft_set_insert("héllo".into());
        app.draft.force_cursor(1); // after `h`
        assert!(app.draft_insert_paste("ü\r\nñ\tx\u{1b}"));
        assert_eq!(app.draft.text(), "hü ñ x éllo");
        assert_eq!(app.draft.cursor(), "hü ñ x ".len());
    }

    #[test]
    fn paste_turns_every_line_break_into_a_space_and_drops_trailing_ones() {
        let mut app = build_app("");
        app.draft_clear();
        assert!(app.draft_insert_paste("fix bug\nadd tests\rdd\r\n\n"));
        assert_eq!(app.draft.text(), "fix bug add tests dd");
        assert_eq!(app.draft.cursor(), app.draft.text().len());
        assert!(
            !app.draft_insert_paste("\r\n"),
            "a bare newline changes nothing"
        );
        assert_eq!(app.draft.text(), "fix bug add tests dd");
    }
}
