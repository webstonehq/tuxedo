use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, Clear};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Mode, View};

pub mod archive;
pub mod calendar;
pub mod command_palette;
pub mod detail;
pub mod dialog;
pub mod empty;
pub mod filters;
pub mod grouping_picker;
pub mod header;
pub mod help;
pub mod hyperlinks;
pub mod link_picker;
pub mod list;
pub mod logo;
pub mod settings;
pub mod share;
pub mod status;
pub mod task_row;
pub mod theme_picker;
pub mod title;
pub mod welcome;

// Pane and overlay sizing. Promoted out of inline literals so the three
// `MIN_BODY_W` references below stay in sync, and so tweaking a sidebar
// width is a one-line change.
const LEFT_PANE_W: u16 = 26;
const RIGHT_PANE_W: u16 = 34;
const MIN_BODY_W: u16 = 40;

const DIALOG_MIN_W: u16 = 40;
const DIALOG_MAX_W: u16 = 100;

const PROMPT_H: u16 = 5;
const PROMPT_MAX_W: u16 = 50;

const PALETTE_MAX_H: u16 = 20;
const PALETTE_MIN_W: u16 = 50;
const PALETTE_MAX_W: u16 = 80;

pub fn draw(frame: &mut Frame, app: &App) {
    let theme = app.theme();
    let area = frame.area();

    // Paint full background.
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.bg.color)),
        area,
    );

    // With the status bar hidden, the search line still pops in while typing
    // a search so the query and match count stay visible.
    let bottom = if app.prefs.layout.status_bar || app.mode == Mode::Search {
        1
    } else {
        0
    };
    let [body_area, bottom_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(bottom)]).areas(area);

    // Determine pane widths. Sidebars apply to every view; navigation +
    // detail pane track the cursor regardless of which view is active.
    let show_left = app.prefs.layout.left;
    let show_right = app.prefs.layout.right;
    let left_w = if show_left { LEFT_PANE_W } else { 0 };
    let right_w = if show_right { RIGHT_PANE_W } else { 0 };

    let constraints = match (show_left, show_right) {
        (true, true) => vec![
            Constraint::Length(left_w),
            Constraint::Min(MIN_BODY_W),
            Constraint::Length(right_w),
        ],
        (true, false) => vec![Constraint::Length(left_w), Constraint::Min(MIN_BODY_W)],
        (false, true) => vec![Constraint::Min(MIN_BODY_W), Constraint::Length(right_w)],
        (false, false) => vec![Constraint::Min(1)],
    };
    let chunks = Layout::horizontal(constraints).split(body_area);

    let (left_area, center_area, right_area) = match (show_left, show_right) {
        (true, true) => (Some(chunks[0]), chunks[1], Some(chunks[2])),
        (true, false) => (Some(chunks[0]), chunks[1], None),
        (false, true) => (None, chunks[0], Some(chunks[1])),
        (false, false) => (None, chunks[0], None),
    };

    if let Some(la) = left_area {
        filters::render(frame, la, app);
    } else {
        // Pane hidden this frame: so a click where the
        // sidebar used to be falls through to the list body
        // instead of resolving against stale rows.
        app.filters_rect.set(Rect::default());
        app.filters_row_index.replace(Vec::new());
    }
    // The calendar grid's month of due tasks also feeds the day panel, so
    // it is gathered once per frame.
    let calendar_days = match app.view() {
        View::List => {
            list::render(frame, center_area, app);
            None
        }
        View::Archive => {
            archive::render(frame, center_area, app);
            None
        }
        View::Calendar => Some(calendar::render(frame, center_area, app)),
    };
    if let Some(ra) = right_area {
        if let Some(days) = &calendar_days {
            calendar::render_day_panel(frame, ra, app, days);
        } else {
            detail::render(frame, ra, app);
        }
    } else {
        app.detail_rect.set(Rect::default());
        app.detail_token_index.replace(Vec::new());
    }

    if app.mode == Mode::Search {
        status::render_command_line(frame, bottom_area, app);
    } else if app.prefs.layout.status_bar {
        status::render(frame, bottom_area, app);
    }

    // Overlays
    match app.mode {
        Mode::Insert => {
            let dlg_w: u16 = (u32::from(center_area.width) * 4 / 5)
                .clamp(u32::from(DIALOG_MIN_W), u32::from(DIALOG_MAX_W))
                as u16;
            // `centered_in` shrinks the dialog to the frame on narrow
            // terminals; wrap the draft at the width it is drawn at.
            let dlg_w = dlg_w.min(area.width);
            let dlg = centered_in(area, dlg_w, dialog::height(app, dlg_w));
            frame.render_widget(Clear, dlg);
            dialog::render(frame, dlg, app);
            // At most one overlay shows at a time. The autocomplete popup is
            // suppressed while a metadata picker is open so we don't stack
            // two floating panels in the same spot.
            if !dialog::render_overlay(frame, dlg, area, app) {
                dialog::render_autocomplete(frame, dlg, area, app);
            }
        }
        Mode::Help => help::render(frame, area, app),
        Mode::Settings => {
            frame.render_widget(Clear, body_area);
            settings::render(frame, body_area, app);
        }
        Mode::PromptProject
        | Mode::PromptContext
        | Mode::PromptSaveFilter
        | Mode::PromptRenameProject
        | Mode::PromptRenameContext
        | Mode::PromptGithub
        | Mode::PromptStatus => {
            let w: u16 = PROMPT_MAX_W.min(area.width.saturating_sub(4));
            let r = centered_in(area, w, PROMPT_H);
            frame.render_widget(Clear, r);
            dialog::render_prompt(frame, r, app);
            if matches!(
                app.mode,
                Mode::PromptProject | Mode::PromptContext | Mode::PromptStatus
            ) {
                dialog::render_autocomplete(frame, r, area, app);
            }
        }
        Mode::CommandPalette => {
            let h: u16 = area.height.saturating_sub(4).min(PALETTE_MAX_H);
            let w: u16 = (u32::from(area.width) * 3 / 5)
                .clamp(u32::from(PALETTE_MIN_W), u32::from(PALETTE_MAX_W))
                as u16;
            let r = centered_in(area, w, h);
            frame.render_widget(Clear, r);
            command_palette::render(frame, r, app);
        }
        Mode::Share => {
            let (w, h) = share::size_for(app);
            let r = centered_in(area, w, h);
            frame.render_widget(Clear, r);
            share::render(frame, r, app);
        }
        Mode::PickGrouping => {
            let r = centered_in(area, grouping_picker::WIDTH, grouping_picker::HEIGHT);
            frame.render_widget(Clear, r);
            grouping_picker::render(frame, r, app);
        }
        Mode::PickLink => {
            let (w, h) = link_picker::size_for(app);
            let r = centered_in(area, w.min(area.width.saturating_sub(4)), h);
            frame.render_widget(Clear, r);
            link_picker::render(frame, r, app);
        }
        Mode::PickTheme => {
            let h: u16 = area.height.saturating_sub(4).min(PALETTE_MAX_H);
            let w: u16 = (u32::from(area.width) * 3 / 5)
                .clamp(u32::from(PALETTE_MIN_W), u32::from(PALETTE_MAX_W))
                as u16;
            let r = centered_in(area, w, h);
            frame.render_widget(Clear, r);
            theme_picker::render(frame, r, app);
        }
        Mode::Welcome => {
            let r = centered_in(area, welcome::WIDTH, welcome::HEIGHT);
            frame.render_widget(Clear, r);
            welcome::render(frame, r, app);
        }
        _ => {}
    }
    // OSC 8 hyperlinks are applied post-draw by the caller (see
    // `hyperlinks::collect` + `emit_overlay`). Doing it inside the buffer
    // breaks ratatui's diff width calculation — keep cell symbols pristine.
}

pub(crate) fn centered_in(parent: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(parent.width);
    let h = h.min(parent.height);
    let x = parent.x + (parent.width - w) / 2;
    let y = parent.y + (parent.height - h) / 2;
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

pub(crate) fn fill_bg(frame: &mut Frame, area: Rect, style: Style) {
    frame.render_widget(Block::default().style(style), area);
}

pub(crate) fn density_blank_lines(d: crate::app::Density) -> usize {
    match d {
        crate::app::Density::Compact => 0,
        crate::app::Density::Comfortable => 1,
        crate::app::Density::Cozy => 2,
    }
}

/// Terminal columns `s` occupies, measured per grapheme the way ratatui
/// lays text out: wide CJK/emoji take two cells and a ZWJ or
/// variation-selector sequence counts once.
pub(crate) fn display_width(s: &str) -> usize {
    s.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// Compute the new vertical scroll offset for a paragraph-backed list so the
/// cursor row stays inside the viewport. `prev` is the previous frame's offset,
/// `cursor_line` is the line index of the cursor (or `None` if there's no
/// cursor row in the current build, e.g. when the list is empty). `header_line`
/// is the group header directly above the cursor when the cursor is on its
/// group's first task: it is kept in view as well whenever the viewport fits
/// both, so moving up to a group never scrolls its header away. `height` is
/// the viewport height in rows; `total` is the total line count.
pub(crate) fn keep_cursor_visible(
    prev: u16,
    cursor_line: Option<usize>,
    header_line: Option<usize>,
    height: u16,
    total: usize,
) -> u16 {
    let h = usize::from(height);
    if h == 0 || total == 0 {
        return 0;
    }
    let max_offset = total.saturating_sub(h);
    let prev = usize::from(prev).min(max_offset);
    let mut new = match cursor_line {
        Some(cl) if cl < prev => cl,
        Some(cl) if cl >= prev + h => cl + 1 - h,
        _ => prev,
    };
    if let (Some(hl), Some(cl)) = (header_line, cursor_line)
        && hl < new
        && cl - hl < h
    {
        new = hl;
    }
    new.min(max_offset).min(usize::from(u16::MAX)) as u16
}

#[cfg(test)]
mod tests {
    use super::keep_cursor_visible;

    #[test]
    fn no_scroll_when_content_fits() {
        assert_eq!(keep_cursor_visible(0, Some(5), None, 10, 8), 0);
        assert_eq!(keep_cursor_visible(0, Some(7), None, 10, 8), 0);
    }

    #[test]
    fn scrolls_down_when_cursor_below_viewport() {
        // viewport rows 0..5, cursor at line 7 -> offset = 7 - 5 + 1 = 3
        assert_eq!(keep_cursor_visible(0, Some(7), None, 5, 20), 3);
    }

    #[test]
    fn scrolls_up_when_cursor_above_viewport() {
        // prev offset 10, cursor at line 3 -> offset = 3
        assert_eq!(keep_cursor_visible(10, Some(3), None, 5, 20), 3);
    }

    #[test]
    fn keeps_previous_offset_when_cursor_in_viewport() {
        // prev 5, cursor at line 7, height 5 -> 7 in [5, 10), stays 5
        assert_eq!(keep_cursor_visible(5, Some(7), None, 5, 20), 5);
    }

    #[test]
    fn clamps_to_max_offset_when_previous_exceeds_it() {
        // total shrank since last frame; previous offset 50 is now too large.
        assert_eq!(keep_cursor_visible(50, None, None, 5, 8), 3);
    }

    #[test]
    fn scrolling_up_to_a_groups_first_task_reveals_its_header() {
        // Header on line 4, first task on line 5; viewport was at 6.
        assert_eq!(keep_cursor_visible(6, Some(5), Some(4), 5, 20), 4);
        // Already visible: nothing moves.
        assert_eq!(keep_cursor_visible(2, Some(5), Some(4), 5, 20), 2);
        // A one-row viewport keeps the cursor rather than the header.
        assert_eq!(keep_cursor_visible(6, Some(5), Some(4), 1, 20), 5);
    }

    #[test]
    fn handles_degenerate_inputs() {
        assert_eq!(keep_cursor_visible(0, None, None, 0, 100), 0);
        assert_eq!(keep_cursor_visible(0, Some(0), None, 5, 0), 0);
    }
}
