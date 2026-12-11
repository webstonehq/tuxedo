//! Full-frame snapshot tests for every major mode/view.
//!
//! Each scene renders the real `ui::draw` into a fixed-size `TestBackend` and
//! emits two snapshots:
//!
//! * `*_text` — the visible character grid. Catches layout, content, and
//!   widget-placement regressions.
//! * `*_styled` — the same grid with inline `{fg=#hex bg=#hex mod=…}` tags.
//!   Catches styling regressions (priority colors, due-date buckets, cursor
//!   highlight, dim, bold) that the plain-text view would miss.
//!
//! Run `cargo insta review` after intentional UI changes to accept new
//! snapshots, or `INSTA_UPDATE=auto cargo test --test snapshots` to bulk-accept
//! during local iteration.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use tuxedo::app::{
    App, BuilderField, CalendarState, CalendarTarget, Density, DraftOverlay, FilterOrder,
    FilterSection, Mode, PriorityChooserState, RecurrenceBuilderState, SlashMenuState, Sort, View,
};
use tuxedo::config::Config;
use tuxedo::recurrence::RecUnit;
use tuxedo::sample;
use tuxedo::ui;

const COLS: u16 = 100;
const ROWS: u16 = 32;

/// Path the header displays in every fixture. Hard-coded (not `temp_dir()`)
/// so the header line stays byte-identical across runs and machines. Tests
/// that need the file on disk write a private copy ([`fixture`]) and
/// only display this path, so parallel tests and other users' runs never
/// share one file.
const FIXTURE_PATH: &str = "/tmp/tuxedo-snapshot.txt";

/// Config-file path for the settings-overlay fixture. Hard-coded for the
/// same reason as `FIXTURE_PATH`: `Config::path()` resolves `$HOME` at
/// runtime, which would otherwise bake the author's home directory into
/// the snapshot and break on any other machine (CI included).
const FIXTURE_CONFIG_PATH: &str = "/tmp/tuxedo-snapshot.toml";

/// A per-process temp file, removed on drop so runs don't litter the temp
/// dir.
struct TempFile(PathBuf);

impl TempFile {
    /// Reserve a fresh path ending in `suffix`; nothing is written.
    fn new(suffix: &str) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!(
            "tuxedo-snapshot-{}-{n}.{suffix}",
            std::process::id()
        )))
    }

    /// A fresh file ending in `suffix` holding `body`.
    fn with_body(suffix: &str, body: &str) -> Self {
        let file = Self::new(suffix);
        std::fs::write(&file.0, body).expect("seed fixture file");
        file
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// An `App` plus the temp files it reads and writes. Fields drop in order,
/// so the files outlive the app.
struct Fixture {
    app: App,
    _files: Vec<TempFile>,
}

impl Deref for Fixture {
    type Target = App;
    fn deref(&self) -> &App {
        &self.app
    }
}

impl DerefMut for Fixture {
    fn deref_mut(&mut self) -> &mut App {
        &mut self.app
    }
}

/// Point `app` at a scratch config file so settings writes never reach the
/// user's real config.
fn with_scratch_config(mut app: App) -> Fixture {
    let config = TempFile::new("toml");
    app.config_path = Some(config.0.clone());
    Fixture {
        app,
        _files: vec![config],
    }
}

/// An app over `body` with a private on-disk copy of it. Mutating snapshot
/// tests reconcile against disk, so the file must match the in-memory body;
/// `app.file_path` shows [`FIXTURE_PATH`] (the store keeps the real path).
fn fixture(body: &str) -> Fixture {
    let todo = TempFile::with_body("txt", body);
    let mut app = App::new(
        todo.0.clone(),
        body.to_string(),
        "2026-05-06".to_string(),
        Config::default(),
    );
    app.file_path = PathBuf::from(FIXTURE_PATH);
    // Compact density keeps each scene dense and stable: blank-line counts
    // shift with density, which would churn snapshots without adding signal.
    app.prefs.density = Density::Compact;
    let mut fx = with_scratch_config(app);
    fx._files.push(todo);
    fx
}

fn make_app() -> Fixture {
    fixture(sample::TODO_RAW)
}

fn render(app: &App) -> Buffer {
    let backend = TestBackend::new(COLS, ROWS);
    let mut terminal = Terminal::new(backend).expect("terminal init");
    terminal.draw(|f| ui::draw(f, app)).expect("draw frame");
    terminal.backend().buffer().clone()
}

/// Flatten a buffer to a plain character grid. Trailing whitespace per row is
/// preserved so width regressions show up as missing/extra padding columns.
fn buffer_to_text(buf: &Buffer) -> String {
    let cols = buf.area.width;
    let rows = buf.area.height;
    let mut out = String::with_capacity(usize::from(rows) * usize::from(cols + 1));
    for y in 0..rows {
        for x in 0..cols {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

/// Flatten a buffer to text with inline style tags. Adjacent cells sharing
/// the same style are collapsed into one run; default styles are omitted.
///
/// Format: `{fg=#xxxxxx bg=#xxxxxx mod=bold,dim}…{/}`. Either attribute is
/// dropped when it's `Color::Reset`. The closing `{/}` only appears when the
/// run was non-default.
fn buffer_to_styled(buf: &Buffer) -> String {
    let cols = buf.area.width;
    let rows = buf.area.height;
    let mut out = String::new();

    for y in 0..rows {
        let mut x = 0u16;
        let mut current: Option<StyleKey> = None;
        while x < cols {
            let cell = &buf[(x, y)];
            let key = StyleKey::from_cell(cell);
            if Some(&key) != current.as_ref() {
                if current.as_ref().is_some_and(|k| !k.is_default()) {
                    out.push_str("{/}");
                }
                if !key.is_default() {
                    push_open_tag(&mut out, &key);
                }
                current = Some(key);
            }
            out.push_str(escape(cell.symbol()).as_str());
            x += 1;
        }
        if current.as_ref().is_some_and(|k| !k.is_default()) {
            out.push_str("{/}");
        }
        out.push('\n');
    }
    out
}

#[derive(Clone, PartialEq, Eq)]
struct StyleKey {
    fg: Color,
    bg: Color,
    modifier: Modifier,
}

impl StyleKey {
    fn from_cell(cell: &ratatui::buffer::Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            modifier: cell.modifier,
        }
    }

    fn is_default(&self) -> bool {
        matches!(self.fg, Color::Reset)
            && matches!(self.bg, Color::Reset)
            && self.modifier.is_empty()
    }
}

fn push_open_tag(out: &mut String, key: &StyleKey) {
    out.push('{');
    let mut first = true;
    if !matches!(key.fg, Color::Reset) {
        out.push_str("fg=");
        out.push_str(&color_repr(key.fg));
        first = false;
    }
    if !matches!(key.bg, Color::Reset) {
        if !first {
            out.push(' ');
        }
        out.push_str("bg=");
        out.push_str(&color_repr(key.bg));
        first = false;
    }
    if !key.modifier.is_empty() {
        if !first {
            out.push(' ');
        }
        out.push_str("mod=");
        out.push_str(&modifier_repr(key.modifier));
    }
    out.push('}');
}

fn color_repr(c: Color) -> String {
    match c {
        Color::Rgb(r, g, b) => format!("#{:02x}{:02x}{:02x}", r, g, b),
        Color::Reset => "reset".into(),
        // Themes are RGB-only today; keep a fallback so a future ANSI color
        // still produces a stable, readable token instead of `Debug` noise.
        other => format!("{:?}", other).to_lowercase(),
    }
}

fn modifier_repr(m: Modifier) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if m.contains(Modifier::BOLD) {
        parts.push("bold");
    }
    if m.contains(Modifier::DIM) {
        parts.push("dim");
    }
    if m.contains(Modifier::ITALIC) {
        parts.push("italic");
    }
    if m.contains(Modifier::UNDERLINED) {
        parts.push("underlined");
    }
    if m.contains(Modifier::REVERSED) {
        parts.push("reversed");
    }
    if m.contains(Modifier::SLOW_BLINK) {
        parts.push("slow_blink");
    }
    if m.contains(Modifier::RAPID_BLINK) {
        parts.push("rapid_blink");
    }
    if m.contains(Modifier::CROSSED_OUT) {
        parts.push("crossed_out");
    }
    if m.contains(Modifier::HIDDEN) {
        parts.push("hidden");
    }
    parts.join(",")
}

/// Escape brace literals so they don't collide with our `{tag}` syntax.
fn escape(s: &str) -> String {
    s.replace('{', "{{").replace('}', "}}")
}

/// Snapshot both the text grid and the styled grid for the given scene.
/// Uses two separate insta calls so a layout-only change doesn't force a
/// styling review (and vice versa).
fn snapshot_app(name: &str, app: &App) {
    let buf = render(app);
    insta::assert_snapshot!(format!("{name}_text"), buffer_to_text(&buf));
    insta::assert_snapshot!(format!("{name}_styled"), buffer_to_styled(&buf));
}

// ---------------------------------------------------------------------------
// Scenes
// ---------------------------------------------------------------------------

#[test]
fn list_default() {
    snapshot_app("list_default", &make_app());
}

#[test]
fn list_terminal_theme() {
    let mut app = make_app();
    let idx = tuxedo::theme::all()
        .iter()
        .position(|t| t.name == "Terminal")
        .expect("Terminal theme registered");
    app.prefs.set_theme_idx(idx);
    snapshot_app("list_terminal_theme", &app);
}

#[test]
fn list_with_search() {
    let mut app = make_app();
    app.set_search("work".to_string());
    snapshot_app("list_with_search", &app);
}

#[test]
fn list_with_project_filter() {
    let mut app = make_app();
    app.set_project_filter(Some("work".to_string()));
    snapshot_app("list_with_project_filter", &app);
}

#[test]
fn list_grouped_by_due() {
    let mut app = make_app();
    // Default sort is Priority (groups by priority bucket); cycle once to
    // exercise the Due grouping path which has different bucket logic.
    app.cycle_sort();
    snapshot_app("list_grouped_by_due", &app);
}

#[test]
fn list_grouped_by_status() {
    let body = "(A) 2026-05-01 Fix login redirect @alex +web status:in_progress\n\
                (B) 2026-05-01 Add CSV export @sam +reports status:in_progress\n\
                (C) 2026-05-01 Rate-limit public API +api status:in_review\n\
                2026-05-01 Cache dashboard queries +api status:todo\n\
                2026-05-01 Spike: edge caching +api status:research\n\
                2026-05-01 Audit unused dependencies +api\n";
    let mut app = fixture(body);
    app.prefs.sort = Sort::Status;
    app.recompute_visible();
    snapshot_app("list_grouped_by_status", &app);
}

#[test]
fn list_no_sidebars() {
    let mut app = make_app();
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    snapshot_app("list_no_sidebars", &app);
}

#[test]
fn list_sidebar_empty_hints() {
    // Tasks present but none carry +project / @context tags — the sidebar
    // should fall back to the "tag with +project" / "tag with @context" hints
    // instead of leaving the PROJECTS / CONTEXTS sections blank.
    let body = "(A) Buy milk\n(B) Call mom\nWrite up notes\n";
    let app = fixture(body);
    snapshot_app("list_sidebar_empty_hints", &app);
}

#[test]
fn list_sidebar_alpha_saved_first() {
    // `filter_order = alpha` + `filter_sections = saved, contexts`: SAVED on
    // top, CONTEXTS before PROJECTS, names alphabetical rather than by count.
    let mut app = make_app();
    app.reload_config(Config {
        filters: vec![("errands".into(), "@errands".into())],
        filter_order: Some(FilterOrder::Alpha),
        filter_sections: FilterSection::parse_list("saved, contexts"),
        ..Config::default()
    });
    app.prefs.density = Density::Compact;
    snapshot_app("list_sidebar_alpha_saved_first", &app);
}

#[test]
fn list_collapsed_group() {
    // `za` on the first task folds its group into one `[+]` row.
    let mut app = make_app();
    app.toggle_group();
    snapshot_app("list_collapsed_group", &app);
}

#[test]
fn grouping_picker() {
    let mut app = make_app();
    app.enter_pick_grouping();
    app.pick_grouping_step(true);
    snapshot_app("grouping_picker", &app);
}

/// A task carrying a templated tag, a `link:` tag and a bare URL long enough
/// to be clipped: pins the row layout, the expansion column and the ellipsis.
#[test]
fn link_picker() {
    let body = "Ship release github:245 jira:OPS-7 link:https://example.com/spec \
                https://example.com/a/very/long/path/that/runs/well/past/the/dialog/edge/and/then/some/more/still\n\
                Unrelated task\n";
    let cfg = Config {
        link_templates: vec![
            (
                "github".into(),
                "https://github.com/webstonehq/tuxedo/issues/{}".into(),
            ),
            (
                "jira".into(),
                "https://example.atlassian.net/browse/{}".into(),
            ),
        ],
        ..Config::default()
    };
    let mut app = with_scratch_config(App::new(
        PathBuf::from(FIXTURE_PATH),
        body.to_string(),
        "2026-05-06".to_string(),
        cfg,
    ));
    app.prefs.density = Density::Compact;
    app.open_link_for_current();
    app.pick_link_step(true);
    snapshot_app("link_picker", &app);
}

#[test]
fn archive_view() {
    let mut app = make_app();
    app.set_view(View::Archive);
    snapshot_app("archive_view", &app);
}

/// Sample tasks plus an overdue one, with the selection on a day that has
/// tasks: pins the grid, today/overdue/selected styling, and the day panel.
fn make_calendar_app() -> Fixture {
    let body = format!(
        "{}\n2026-04-20 Return library books due:2026-05-04\n",
        sample::TODO_RAW.trim_end()
    );
    let mut app = with_scratch_config(App::new(
        PathBuf::from(FIXTURE_PATH),
        body,
        "2026-05-06".to_string(),
        Config::default(),
    ));
    app.prefs.density = Density::Compact;
    app.toggle_calendar_view();
    app.calendar_move_days(9);
    app
}

#[test]
fn calendar_view() {
    let app = make_calendar_app();
    snapshot_app("calendar_view", &app);
}

#[test]
fn calendar_view_without_sidebars() {
    let mut app = make_calendar_app();
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    snapshot_app("calendar_view_without_sidebars", &app);
}

/// Day cells and the day panel lead timed tasks with their due time; the
/// panel's date follows `date_format`, and with relative dates on it names
/// the day relative to today.
#[test]
fn calendar_shows_due_times_and_date_display_rules() {
    let cfg = Config {
        date_format: Some("%d.%m.%Y".into()),
        ..Config::default()
    };
    let mut app = with_scratch_config(App::new(
        PathBuf::from(FIXTURE_PATH),
        "Standup +work due:2026-05-08T09:30\nUntimed +work due:2026-05-08\n".into(),
        "2026-05-06".to_string(),
        cfg,
    ));
    app.toggle_calendar_view();
    app.calendar_move_days(2);
    let text = render_text(&app, COLS, ROWS);
    assert!(text.contains("Fri 08.05.2026"), "{text}");
    assert!(text.contains("09:30 Standup"), "{text}");
    assert!(
        text.contains(" 09…"),
        "grid cell leads with the time: {text}"
    );
    app.prefs.relative_dates = true;
    let text = render_text(&app, COLS, ROWS);
    assert!(text.contains("Fri 08.05.2026  in 2d"), "{text}");
}

/// Small terminals: cells shrink to the day number with a `+N` overflow
/// count, and a frame too small for the grid says so instead of garbling.
#[test]
fn calendar_view_on_small_terminals() {
    let mut app = make_calendar_app();
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    let small = render_text(&app, 56, 12);
    assert!(small.contains("May 2026"), "{small}");
    assert!(small.contains(" 15 +2 "), "{small}");
    assert!(small.contains(" 20 +1 "), "{small}");
    assert!(!small.contains("window too small"), "{small}");

    let tiny = render_text(&app, 30, 8);
    assert!(tiny.contains("window too small"), "{tiny}");
}

#[test]
fn help_overlay() {
    let mut app = make_app();
    app.mode = Mode::Help;
    snapshot_app("help_overlay", &app);
}

/// On a terminal too short for the whole overlay, the help scrolls instead
/// of clipping: the bottom border shows the visible range, and scrolling to
/// the end (clamped from an overshoot) reveals the last FORMAT row.
#[test]
fn help_overlay_scrolls_on_a_short_terminal() {
    let mut app = make_app();
    app.mode = Mode::Help;
    let top = render_text(&app, COLS, 20);
    assert!(top.contains("NAVIGATION"), "{top}");
    assert!(top.contains("j/k scroll · 1–16 of 28"), "{top}");
    assert!(!top.contains("x DATE BODY"), "{top}");

    app.set_help_scroll(u16::MAX);
    let end = render_text(&app, COLS, 20);
    assert_eq!(app.help_scroll(), 12, "clamped to the last full page");
    assert!(end.contains("x DATE BODY"), "{end}");
    assert!(end.contains("13–28 of 28"), "{end}");
}

#[test]
fn settings_overlay() {
    let mut app = make_app();
    // Rendering only: keep the displayed path stable without saving to it.
    app.config_path = Some(PathBuf::from(FIXTURE_CONFIG_PATH));
    app.mode = Mode::Settings;
    snapshot_app("settings_overlay", &app);
}

/// On an 80x24 terminal the settings rows fit once the spacer and blank
/// separators drop, so the last rows aren't cut off.
#[test]
fn settings_fit_an_80x24_terminal() {
    let mut app = make_app();
    app.config_path = Some(PathBuf::from(FIXTURE_CONFIG_PATH));
    app.mode = Mode::Settings;
    let text = render_text(&app, 80, 24);
    for row in [
        "FILES",
        "search mode",
        "KEYBINDINGS",
        "press ? for the full list",
    ] {
        assert!(text.contains(row), "{row:?} missing:\n{text}");
    }
    assert!(!text.contains("j/k scroll"), "{text}");
}

/// Shorter still, the settings scroll: a range hint shows, and scrolling to
/// the end (clamped from an overshoot) reveals the last row.
#[test]
fn settings_scroll_on_a_short_terminal() {
    let mut app = make_app();
    app.config_path = Some(PathBuf::from(FIXTURE_CONFIG_PATH));
    app.mode = Mode::Settings;
    let top = render_text(&app, 80, 14);
    assert!(top.contains("FILES"), "{top}");
    assert!(top.contains("j/k scroll · 1–11 of 22"), "{top}");
    assert!(!top.contains("press ? for the full list"), "{top}");

    app.set_help_scroll(u16::MAX);
    let end = render_text(&app, 80, 14);
    assert_eq!(app.help_scroll(), 11, "clamped to the last full page");
    assert!(end.contains("press ? for the full list"), "{end}");
    assert!(end.contains("12–22 of 22"), "{end}");
}

#[test]
fn command_palette_unfiltered() {
    let mut app = make_app();
    app.command_palette.open(Mode::Normal);
    app.mode = Mode::CommandPalette;
    snapshot_app("command_palette_unfiltered", &app);
}

#[test]
fn command_palette_filtered() {
    let mut app = make_app();
    app.command_palette.open(Mode::Normal);
    app.mode = Mode::CommandPalette;
    app.draft_set("arch".to_string());
    app.command_palette.refresh("arch");
    snapshot_app("command_palette_filtered", &app);
}

#[test]
fn command_palette_preserves_visual_selection() {
    // Open the palette mid-Visual with two rows ticked: the underlying list
    // must keep its checkboxes visible while the overlay is shown.
    let mut app = make_app();
    app.mode = Mode::Visual;
    app.selection.toggle(0);
    app.selection.toggle(1);
    app.command_palette.open(Mode::Visual);
    app.mode = Mode::CommandPalette;
    snapshot_app("command_palette_preserves_visual_selection", &app);
}

#[test]
fn insert_dialog() {
    let mut app = make_app();
    app.mode = Mode::Insert;
    app.draft_set_insert("(A) Buy milk +groceries @errands due:2026-05-10".to_string());
    snapshot_app("insert_dialog", &app);
}

/// A task longer than the dialog soft-wraps onto extra input rows (breaking
/// after spaces) and the dialog grows to show all of it. The cursor sits at
/// the start after `0`, drawn on the first wrapped row.
#[test]
fn insert_dialog_long_task_wraps() {
    let mut app = make_app();
    app.mode = Mode::Insert;
    app.draft_set(
        "(A) 2026-05-01 Renew the passport before the summer trip and book the visa \
         appointment +travel @errands due:2026-06-15 id:pass sec:home zone:eu note:passport.md"
            .to_string(),
    );
    app.draft_home();
    snapshot_app("insert_dialog_long_task_wraps", &app);
}

/// Below the dialog's minimum width the dialog shrinks to the terminal, and
/// its height follows the wrap at that real width: every draft row shows.
#[test]
fn insert_dialog_on_a_narrow_terminal_shows_every_wrapped_row() {
    let mut app = make_app();
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    app.mode = Mode::Insert;
    // 60 characters of distinct words.
    let words: Vec<String> = (1..=15).map(|i| format!("w{i:02}")).collect();
    app.draft_set(words.join(" ") + " ");
    app.draft_home();
    let text = render_text(&app, 30, 24);
    for w in &words {
        assert!(text.contains(w.as_str()), "{w} missing:\n{text}");
    }
}

/// The autocomplete popup anchors below the grown dialog, not over the
/// wrapped input rows.
#[test]
fn insert_dialog_wrapped_autocomplete_anchors_below() {
    let mut app = make_app();
    app.mode = Mode::Insert;
    app.draft_set_insert(
        "Pick up the dry cleaning on the way home and drop the library books at the branch \
         before it closes +fin"
            .to_string(),
    );
    snapshot_app("insert_dialog_wrapped_autocomplete_anchors_below", &app);
}

#[test]
fn insert_dialog_after_nl_parse() {
    // Type a prose buffer, press Enter once: the NL pre-pass rewrites the
    // draft to canonical todo.txt and surfaces a flash asking the user to
    // confirm. Mode stays in Insert so the user can review/edit.
    let mut app = make_app();
    app.mode = Mode::Insert;
    app.draft_set_insert(
        "Pay rent monthly on the first of the month, show the todo 3 days before the due date. \
         It's part of project home and context bank"
            .to_string(),
    );
    let outcome = app.add_from_draft();
    // The snapshot captures the visible buffer + flash; checking it first
    // surfaces *what* changed if the rewrite drifts. The outcome assertion
    // runs after as a contract check on AddOutcome::Parsed — a regression
    // either way will fail the test.
    snapshot_app("insert_dialog_after_nl_parse", &app);
    assert_eq!(outcome, tuxedo::app::AddOutcome::Parsed);
}

#[test]
fn insert_slash_menu() {
    // Mirrors mockup 1: slash menu open after the user has typed text plus
    // tags and is now picking metadata via `/`.
    let mut app = make_app();
    app.mode = Mode::Insert;
    app.draft_set_insert("Schedule team offsite +work @phone /".to_string());
    // The `/` lives at the last byte; install the overlay state that
    // `maybe_open_slash_menu` would normally produce.
    let anchor = app.draft.text().len() - 1;
    app.draft
        .set_overlay(Some(DraftOverlay::SlashMenu(SlashMenuState {
            anchor,
            selected: 0,
        })));
    snapshot_app("insert_slash_menu", &app);
}

#[test]
fn insert_calendar_for_due() {
    // Mirrors mockup 2: calendar picker open after the user chose /due. The
    // focused date is one ahead of today so the focus/today highlights are
    // distinguishable in the snapshot.
    let mut app = make_app();
    app.mode = Mode::Insert;
    app.draft_set_insert("(A) Renew passport before summer trip +travel @errands".to_string());
    app.draft
        .set_overlay(Some(DraftOverlay::Calendar(CalendarState {
            target: CalendarTarget::Due,
            focused: chrono::NaiveDate::from_ymd_opt(2026, 5, 7).expect("static date"),
            anchor: None,
            bulk: false,
        })));
    snapshot_app("insert_calendar_for_due", &app);
}

#[test]
fn insert_recurrence_builder() {
    // Mirrors mockup 3: recurrence builder open after /rec.
    let mut app = make_app();
    app.mode = Mode::Insert;
    app.draft_set_insert("Water the plants +home".to_string());
    app.draft.set_overlay(Some(DraftOverlay::RecurrenceBuilder(
        RecurrenceBuilderState {
            interval: 1,
            unit: RecUnit::Week,
            strict: true,
            field: BuilderField::Interval,
            anchor: None,
        },
    )));
    snapshot_app("insert_recurrence_builder", &app);
}

#[test]
fn insert_priority_chooser() {
    let mut app = make_app();
    app.mode = Mode::Insert;
    app.draft_set_insert("Buy milk +groceries".to_string());
    app.draft
        .set_overlay(Some(DraftOverlay::PriorityChooser(PriorityChooserState {
            selected: 0,
        })));
    snapshot_app("insert_priority_chooser", &app);
}

#[test]
fn insert_priority_chooser_custom_ring() {
    let mut app = make_app();
    app.prefs.priority_presets = vec!['A', 'C', 'E', 'F'];
    app.mode = Mode::Insert;
    app.draft_set_insert("Buy milk +groceries".to_string());
    app.draft
        .set_overlay(Some(DraftOverlay::PriorityChooser(PriorityChooserState {
            selected: 2,
        })));
    snapshot_app("insert_priority_chooser_custom_ring", &app);
}

/// A 26-letter ring does not fit the chooser on a short terminal. The popup
/// clamps to the screen and the rows scroll, so the draw must stay inside the
/// buffer rather than panicking on an out-of-bounds write.
#[test]
fn priority_chooser_clamps_to_a_short_screen() {
    let mut app = make_app();
    app.prefs.priority_presets = ('A'..='Z').collect();
    app.mode = Mode::Insert;
    app.draft_set_insert("Buy milk".to_string());
    app.draft
        .set_overlay(Some(DraftOverlay::PriorityChooser(PriorityChooserState {
            selected: 25,
        })));
    let mut terminal = Terminal::new(TestBackend::new(COLS, 12)).expect("terminal init");
    terminal.draw(|f| ui::draw(f, &app)).expect("draw frame");
}

#[test]
fn empty_state() {
    let mut app = App::new(
        PathBuf::from(FIXTURE_PATH),
        String::new(),
        "2026-05-06".to_string(),
        Config::default(),
    );
    app.prefs.density = Density::Compact;
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    snapshot_app("empty_state", &app);
}

#[test]
fn welcome_overlay() {
    // First-run prompt: empty backdrop, welcome box centered on top.
    let mut app = App::new(
        PathBuf::from(FIXTURE_PATH),
        String::new(),
        "2026-05-06".to_string(),
        Config::default(),
    );
    app.prefs.density = Density::Compact;
    app.mode = Mode::Welcome;
    snapshot_app("welcome_overlay", &app);
}

#[test]
fn welcome_overlay_hides_empty_state_card() {
    // On a wide terminal the empty-state card is not fully covered by the
    // welcome box, so it used to show through as a second stacked dialog.
    let mut app = App::new(
        PathBuf::from(FIXTURE_PATH),
        String::new(),
        "2026-05-06".to_string(),
        Config::default(),
    );
    app.prefs.density = Density::Compact;
    app.mode = Mode::Welcome;

    let backend = TestBackend::new(160, 32);
    let mut terminal = Terminal::new(backend).expect("terminal init");
    terminal.draw(|f| ui::draw(f, &app)).expect("draw frame");
    let text = buffer_to_text(terminal.backend().buffer());

    assert!(text.contains("no todo.txt in this folder yet"));
    assert!(
        !text.contains("no tasks yet"),
        "empty-state card rendered behind the welcome overlay:\n{text}"
    );
}

/// Build a synthetic todo body with N rows so the list overflows any
/// reasonable viewport. Each row gets a unique label we can search for in the
/// rendered buffer.
fn many_tasks_body(n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        s.push_str(&format!(
            "2026-05-04 row-{:03} task body for scrolling +work @laptop\n",
            i
        ));
    }
    s
}

/// Render `app` into a fixed-size buffer and return its plain-text grid.
fn render_text(app: &App, cols: u16, rows: u16) -> String {
    let backend = TestBackend::new(cols, rows);
    let mut terminal = Terminal::new(backend).expect("terminal init");
    terminal.draw(|f| ui::draw(f, app)).expect("draw frame");
    buffer_to_text(terminal.backend().buffer())
}

#[test]
fn list_scrolls_to_keep_cursor_visible_when_below_fold() {
    // 50 rows of tasks rendered into a viewport that only fits a handful.
    // Without scrolling, advancing the cursor past the fold would leave the
    // active row off-screen even as the right-pane detail updated. With the
    // fix, the cursor's row text must appear in the rendered buffer.
    let mut app = with_scratch_config(App::new(
        PathBuf::from(FIXTURE_PATH),
        many_tasks_body(50),
        "2026-05-06".to_string(),
        Config::default(),
    ));
    app.prefs.density = Density::Compact;
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    // Switch to file-order sort so rows render flat (no priority/due groups
    // injecting extra header lines into the line-index math).
    while app.prefs.sort != tuxedo::app::Sort::File {
        app.cycle_sort();
    }

    let cursor_target = 40usize;
    app.cursor = cursor_target;
    let label = format!("row-{:03}", cursor_target);

    // Tiny viewport: with 12 rows total the body is well under 40 lines.
    let text = render_text(&app, 80, 12);
    assert!(
        text.contains(&label),
        "cursor row {label:?} should be visible in the scrolled viewport:\n{text}"
    );
}

#[test]
fn archive_view_filtered() {
    // Dedicated done.txt so this scene doesn't depend on whatever sits next
    // to the shared fixture path.
    let done = TempFile::with_body(
        "done.txt",
        "x 2026-05-04 2026-05-01 ship release +work @laptop\n\
         x 2026-05-04 2026-05-01 water plants +home\n\
         x 2026-05-03 2026-04-28 review PR +work @laptop\n\
         x 2026-05-02 2026-04-20 call bank +finance @phone\n",
    );
    let todo = TempFile::with_body("txt", sample::TODO_RAW);
    let mut app = with_scratch_config(App::new_with_done(
        todo.0.clone(),
        done.0.clone(),
        sample::TODO_RAW.to_string(),
        "2026-05-06".to_string(),
        Config::default(),
    ));
    app._files.extend([todo, done]);
    app.file_path = PathBuf::from(FIXTURE_PATH);
    app.prefs.density = Density::Compact;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.archive().len() < 4 && std::time::Instant::now() < deadline {
        app.poll_archive();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(app.archive().len(), 4, "done.txt failed to load");
    app.set_view(View::Archive);
    app.set_project_filter(Some("work".into()));
    // Detail pane off so the header has room for the filter chip.
    app.prefs.layout.right = false;
    snapshot_app("archive_view_filtered", &app);
}
