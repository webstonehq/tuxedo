use crate::theme::InkStyle;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::action::Action;
use crate::app::{App, DialogInputMode, Mode, View, palette};
use crate::ui::dialog::{draft_cursor_spans, scroll_to_cursor};

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let mut mode_label: std::borrow::Cow<'static, str> = match app.mode {
        Mode::Normal => "NORMAL".into(),
        Mode::Insert => match app.draft.input_mode() {
            DialogInputMode::Normal => "NORMAL",
            DialogInputMode::Insert => "INSERT",
        }
        .into(),
        Mode::Search => "SEARCH".into(),
        Mode::Visual => "VISUAL".into(),
        Mode::Help => "HELP".into(),
        Mode::Settings => "SETTINGS".into(),
        Mode::PromptProject => "PROJECT".into(),
        Mode::PromptContext => "CONTEXT".into(),
        Mode::PickProject => "PICK +PROJECT".into(),
        Mode::PickContext => "PICK @CONTEXT".into(),
        Mode::PickStatus => "PICK STATUS".into(),
        Mode::PromptStatus => "STATUS".into(),
        Mode::PickDueDate => "PICK DUE".into(),
        Mode::PromptRenameProject => "RENAME +PROJECT".into(),
        Mode::PromptRenameContext => "RENAME @CONTEXT".into(),
        Mode::PickSavedFilter => "PICK FILTER".into(),
        Mode::PromptSaveFilter => "SAVE FILTER".into(),
        Mode::CommandPalette => "COMMAND".into(),
        Mode::Share => "SHARE".into(),
        Mode::PickTheme => "PICK THEME".into(),
        Mode::PickGrouping => "GROUP BY".into(),
        Mode::PickLink => "OPEN LINK".into(),
        Mode::Welcome => "WELCOME".into(),
        Mode::PromptGithub => "GITHUB".into(),
    };
    match app.view {
        View::Archive => mode_label = "ARCHIVE".into(),
        View::Calendar => mode_label = "CALENDAR".into(),
        View::List => {}
    }
    if let Some(f) = app.flash_active() {
        mode_label = format!("{mode_label} · {f}").into();
    }

    let mut right_parts = Vec::new();
    if matches!(app.view, View::Archive) {
        right_parts.push(format!("{} archived", app.archive().len()));
    } else {
        right_parts.push(format!("{} open", app.visible_indices().len()));
    }
    if !app.selection.is_empty() {
        right_parts.push(format!("{} selected", app.selection.len()));
    }
    right_parts.push(app.today().to_string());
    right_parts.push(concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")).to_string());
    // Track where the update suffix would slot in so we can paint it in the
    // accent color (the rest of the right text is dim).
    let update_suffix = app
        .update_available()
        .map(|tag| format!(" · ↑ {tag} (tuxedo update)"));
    let right_text = right_parts.join(" · ");

    // Append a chord indicator (e.g. " g…") so two-key sequences like gg/dd/fp
    // give visible feedback on the first press. Only shown while armed.
    let chord_suffix = app
        .chord
        .active()
        .map(|c| format!(" {c}…"))
        .unwrap_or_default();

    // Append a count indicator (e.g. " 12…") so the motion sequences like 12j/5G
    // give visible feedback when pressed. Only shown while active.
    let count_suffix = app
        .count
        .active()
        .map(|c| format!(" {c}…"))
        .unwrap_or_default();

    // Layout: mode chip on left, hint in middle, right text right-aligned.
    // Count comes before chord since a count prefix is typed first (e.g.
    // `5gg`), matching the order keys are actually pressed.
    let chip_text = format!(" {mode_label}{count_suffix}{chord_suffix} ");
    let chip_w = super::display_width(&chip_text) as u16;
    let update_w = update_suffix
        .as_deref()
        .map(|s| super::display_width(s) as u16)
        .unwrap_or(0);
    let right_w = super::display_width(&right_text) as u16 + update_w + 1;
    let middle_w = area.width.saturating_sub(chip_w).saturating_sub(right_w);

    let hint_text;
    let hint: &str = match app.mode {
        Mode::Insert => match app.draft.input_mode() {
            DialogInputMode::Normal => {
                "h/l navigate · w/b/e word · 0/$ line · i/a/I/A insert · Enter save · Esc cancel"
            }
            DialogInputMode::Insert => "Enter save · Esc normal",
        },
        Mode::Visual => {
            hint_text = visual_hint(app);
            &hint_text
        }
        Mode::Help => "? close help",
        Mode::Settings => "Esc back",
        Mode::PromptProject => "type +project name · Enter toggle · Esc cancel",
        Mode::PromptContext => "type @context name · Enter toggle · Esc cancel",
        Mode::PickProject => {
            "j/k or ↑↓ cycle projects · space add more · r rename · Enter keep · Esc clear"
        }
        Mode::PickContext => {
            "j/k or ↑↓ cycle contexts · space add more · r rename · Enter keep · Esc clear"
        }
        Mode::PickStatus => "j/k or ↑↓ cycle statuses · space add more · Enter keep · Esc clear",
        Mode::PromptStatus => "↑↓ pick or type a status · Enter set (empty clears) · Esc cancel",
        Mode::PickDueDate => "j/k ±1 day · J/K next/prev date with tasks · Enter keep · Esc clear",
        Mode::PickSavedFilter => "j/k or ↑↓ cycle filters · Enter keep · Esc revert",
        Mode::PromptSaveFilter => "type a filter name · Enter save · Esc cancel",
        Mode::CommandPalette => "type to filter · Enter run · Esc cancel",
        Mode::PickGrouping => "j/k or ↑↓ choose · Enter apply · Esc cancel",
        Mode::PickLink => "j/k choose · Enter/1-9 open · Esc cancel",
        Mode::Share => "scan the QR · any key dismisses",
        Mode::Welcome => "c create ./todo.txt · s open sample · q quit",
        Mode::PromptGithub => "issue number (123 or #123) · Enter save · Esc cancel",
        Mode::Normal if app.view == View::Calendar && app.chord.active().is_none() => {
            "hjkl day · </> month · t today · Enter list"
        }
        _ => {
            // While a task-list chord leader is armed, list what can follow
            // it in place of the usual hints. The leading "  " pad eats two
            // columns of the middle area.
            let pending = (app.mode == Mode::Normal)
                .then(|| app.chord.active())
                .flatten()
                .map(|leader| chord_hint(app, leader, usize::from(middle_w).saturating_sub(2)))
                .filter(|hint| !hint.is_empty());
            hint_text = pending.unwrap_or_else(|| normal_hint(app));
            &hint_text
        }
    };

    let [chip_area, mid_area, right_area] = Layout::horizontal([
        Constraint::Length(chip_w),
        Constraint::Length(middle_w),
        Constraint::Length(right_w),
    ])
    .areas(area);

    let chip_bg = match app.mode {
        Mode::Normal => theme.mode_normal_bg(),
        Mode::Insert => match app.draft.input_mode() {
            DialogInputMode::Normal => theme.mode_normal_bg(),
            DialogInputMode::Insert => theme.mode_insert_bg(),
        },
        Mode::Search => theme.mode_search_bg(),
        Mode::Visual => theme.mode_visual_bg(),
        _ => theme.mode_bg,
    };
    let chip = Paragraph::new(Span::styled(
        chip_text,
        Style::default()
            .bg(chip_bg.color)
            .ink(theme.mode_fg)
            .add_modifier(Modifier::BOLD),
    ))
    .style(Style::default().bg(theme.statusbar.color));
    frame.render_widget(chip, chip_area);

    let mid_line = Line::from(vec![
        Span::raw("  "),
        Span::styled(hint, Style::default().ink(theme.status_fg)),
    ])
    .style(Style::default().bg(theme.statusbar.color));
    frame.render_widget(
        Paragraph::new(mid_line).style(Style::default().bg(theme.statusbar.color)),
        mid_area,
    );

    let right_line = if let Some(suffix) = update_suffix {
        Line::from(vec![
            Span::styled(right_text, Style::default().ink(theme.dim)),
            Span::styled(
                suffix,
                Style::default()
                    .ink(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ", Style::default().ink(theme.dim)),
        ])
        .style(Style::default().bg(theme.statusbar.color))
    } else {
        Line::from(Span::styled(
            format!("{right_text} "),
            Style::default().ink(theme.dim),
        ))
        .style(Style::default().bg(theme.statusbar.color))
    };
    frame.render_widget(
        Paragraph::new(right_line)
            .style(Style::default().bg(theme.statusbar.color))
            .right_aligned(),
        right_area,
    );
}

/// `key label` hints from the first effective key of each action, so custom
/// bindings are advertised and unbound actions drop out.
fn action_hints(app: &App, actions: &[(Action, &str)]) -> Vec<String> {
    actions
        .iter()
        .filter_map(|&(action, label)| {
            let key = app.keybinds.effective_keys(action).into_iter().next()?;
            Some(format!("{key} {label}"))
        })
        .collect()
}

/// `key label` for every second key that completes the armed `leader`,
/// fitted to `width` columns.
fn chord_hint(app: &App, leader: char, width: usize) -> String {
    let parts: Vec<String> = app
        .keybinds
        .chord_continuations(leader)
        .into_iter()
        .map(|(key, action)| match palette::label(action) {
            Some(label) => format!("{key} {label}"),
            None => key,
        })
        .collect();
    fit_parts(&parts, width)
}

/// Join `parts` with ` · `, dropping whole parts that would overflow `width`
/// and marking the cut with `…` rather than clipping mid-word.
fn fit_parts(parts: &[String], width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for (i, part) in parts.iter().enumerate() {
        let sep = if i == 0 { 0 } else { 3 };
        let next = used + sep + super::display_width(part);
        // Leave room for the " …" marker while more parts follow.
        let reserve = if i + 1 < parts.len() { 2 } else { 0 };
        if next + reserve > width {
            out.push_str(if i == 0 { "…" } else { " …" });
            break;
        }
        if i > 0 {
            out.push_str(" · ");
        }
        out.push_str(part);
        used = next;
    }
    out
}

fn normal_hint(app: &App) -> String {
    let first = |action| app.keybinds.effective_keys(action).into_iter().next();
    let mut parts = Vec::new();
    match (first(Action::CursorDown), first(Action::CursorUp)) {
        (Some(down), Some(up)) => parts.push(format!("{down}/{up}")),
        (Some(key), None) | (None, Some(key)) => parts.push(key),
        (None, None) => {}
    }
    parts.extend(action_hints(
        app,
        &[
            (Action::BeginAdd, "new"),
            (Action::Reschedule, "reschedule"),
            (Action::ToggleComplete, "done"),
            (Action::BeginSearch, "search"),
            (Action::OpenHelp, "help"),
            (Action::Undo, "undo"),
            (Action::Quit, "quit"),
        ],
    ));
    parts.join(" · ")
}

fn visual_hint(app: &App) -> String {
    action_hints(
        app,
        &[
            (Action::ToggleSelected, "toggle"),
            (Action::ToggleComplete, "complete"),
            (Action::Delete, "delete"),
            (Action::EscapeStack, "cancel"),
        ],
    )
    .join(" · ")
}

pub fn render_command_line(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let visible_count = app.visible_indices().len();
    let suggestion = format!("  {visible_count} matches · Enter accept · Esc cancel");
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(
            "/",
            Style::default()
                .ink(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];
    // Scroll the query sideways so the cursor stays inside the row.
    let text_w = usize::from(area.width).saturating_sub(3);
    let text = app.draft.text();
    let cursor = app.draft.cursor().min(text.len());
    let start = scroll_to_cursor(text, cursor, text_w);
    spans.extend(draft_cursor_spans(
        &text[start..],
        cursor - start,
        theme.fg.color,
        theme.bg.color,
    ));
    spans.push(Span::styled(suggestion, Style::default().ink(theme.dim)));
    let line = Line::from(spans).style(Style::default().bg(theme.bg.color));
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.bg.color)),
        area,
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    use crate::app::test_support::build_app;

    #[test]
    fn mode_chip_fits_a_wide_flash_message() {
        let mut app = build_app("a task\n");
        app.flash("保存しました");
        let (w, h) = (100, 1);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::render(f, Rect::new(0, 0, w, h), &app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..w).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.contains('た'), "flash cut short\n{row}");
    }

    #[test]
    fn search_input_scrolls_long_query_to_keep_the_cursor_visible() {
        let mut app = build_app("a task\n");
        app.draft_set_insert(format!("{}END", "x".repeat(60)));
        let (w, h) = (20, 1);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::render_command_line(f, Rect::new(0, 0, w, h), &app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..w).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.ends_with("END█"), "cursor should stay in view\n{row}");
    }
}
