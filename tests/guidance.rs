//! Action guidance (help, palette, hints) must reflect what dispatch does.
use ratatui::{Terminal, backend::TestBackend};
use std::path::PathBuf;
use tuxedo::{
    app::{App, Mode},
    config::Config,
    keybinds::KeyBindings,
    ui,
};

fn app() -> App {
    App::new(
        PathBuf::from("/tmp/tuxedo-guidance-unused.txt"),
        "Alpha\nBeta\n".into(),
        "2026-05-06".into(),
        Config::default(),
    )
}

fn screen(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn help_shows_custom_aliases_and_hides_shadowed_defaults() {
    let mut app = app();
    app.mode = Mode::Help;
    app.keybinds = KeyBindings::parse(
        "[normal]\nbegin_add = \"zz\"\nopen_help = \"n\"\ncursor_down = [\"N\", \"Down\"]\n\
         [recurrence]\naccept = \"Tab\"\n",
    );
    let text = screen(&app, 110, 32);
    let row = |needle: &str| {
        text.lines()
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("no help row for {needle}:\n{text}"))
            .to_string()
    };
    // `n` now opens help, so new task is only reachable via the custom chord.
    let new_task = row("new task");
    assert!(new_task.contains("zz"), "{new_task}");
    assert!(!new_task.contains(" n "), "{new_task}");
    assert!(row("help / settings").contains("?, n / ,"));
    assert!(row("next / previous task").contains("j, ↓, N / k, ↑"));
    // Tab moved from focus_next to accept inside the recurrence overlay.
    assert!(row("save / cancel").contains("Enter, Tab / Esc"));
    assert!(!row("next / prev field").contains("Tab /"));
}

#[test]
fn help_wraps_long_alias_lists_inside_the_key_column() {
    let mut app = app();
    app.mode = Mode::Help;
    app.keybinds =
        KeyBindings::parse("[normal]\nundo = [\"Ctrl-z\", \"Alt-u\", \"F5\", \"Ctrl-y\"]\n");
    let text = screen(&app, 110, 32);
    let lines: Vec<&str> = text.lines().collect();
    let first = lines
        .iter()
        .position(|line| line.contains("undo") && line.contains("u, Ctrl-z,"))
        .unwrap_or_else(|| panic!("undo row missing:\n{text}"));
    // The overflow sits on the next rows in the same key column, and the
    // description column still starts at the usual offset.
    assert!(lines[first + 1].contains("Alt-u, F5,"), "{text}");
    assert!(lines[first + 2].contains("Ctrl-y"), "{text}");
    let desc_col = |line: &str, needle: &str| line.find(needle).map(|b| line[..b].chars().count());
    assert_eq!(
        desc_col(lines[first], "undo"),
        desc_col(
            lines.iter().find(|l| l.contains("new task")).unwrap(),
            "new task"
        )
    );
}

#[test]
fn help_draws_safely_in_tiny_panes() {
    let mut app = app();
    app.mode = Mode::Help;
    for width in 0..10 {
        for height in 0..8 {
            screen(&app, width, height);
        }
    }
}

#[test]
fn palette_displays_reachable_alias_for_overridden_default() {
    let mut app = app();
    app.keybinds = KeyBindings::parse("[normal]\nbegin_add = \"N\"\nopen_help = \"n\"\n");
    app.command_palette.open(Mode::Normal);
    app.mode = Mode::CommandPalette;
    app.draft_set_insert("new task".into());
    app.command_palette.refresh("new task");
    let text = screen(&app, 80, 24);
    assert!(text.contains("new task"));
    assert!(text.contains("N "));
    assert!(!text.contains("n / N"));
}

#[test]
fn palette_keeps_complete_key_after_long_action_label() {
    let mut app = app();
    app.keybinds =
        KeyBindings::parse("[normal]\nbegin_prompt_context = \"Ctrl-c\"\nopen_help = \"c\"\n");
    app.command_palette.open(Mode::Normal);
    app.mode = Mode::CommandPalette;
    app.draft_set_insert("context on current task".into());
    app.command_palette.refresh("context on current task");
    let text = screen(&app, 80, 24);
    assert!(text.contains("Ctrl-c "));
    assert!(!text.contains("c / Ctrl"));
}

#[test]
fn status_hint_uses_effective_keys_and_drops_unbound_actions() {
    let mut app = app();
    // `n` now opens help and `x` quits, so new task is only on `a` and
    // toggle_complete has no key left.
    app.keybinds =
        KeyBindings::parse("[normal]\nbegin_add = \"a\"\nopen_help = \"n\"\nquit = \"x\"\n");
    let text = screen(&app, 120, 24);
    let status = text.lines().last().unwrap();
    assert!(status.contains("a new"), "{status}");
    assert!(!status.contains("n new"), "{status}");
    assert!(!status.contains("done"), "{status}");
    assert!(status.contains("q quit"), "{status}");
}

#[test]
fn status_lists_chord_continuations_while_a_prefix_is_pending() {
    let mut app = app();
    app.chord.arm('f');
    let status = screen(&app, 220, 24).lines().last().unwrap().to_string();
    assert!(status.contains("NORMAL f…"), "{status}");
    assert!(
        status.contains(
            "p filter by project · c filter by context · m filter by status · d filter by due date · \
             f pick saved filter · s save search as filter · g pick task grouping"
        ),
        "{status}"
    );
    assert!(!status.contains("n new"), "{status}");

    app.chord.clear();
    let status = screen(&app, 220, 24).lines().last().unwrap().to_string();
    assert!(!status.contains("filter by project"), "{status}");
    assert!(status.contains("n new"), "{status}");
}

#[test]
fn status_chord_hint_drops_whole_entries_on_narrow_terminals() {
    let mut app = app();
    app.chord.arm('f');
    let status = screen(&app, 100, 24).lines().last().unwrap().to_string();
    assert!(status.contains("p filter by project · "), "{status}");
    assert!(status.contains(" …"), "{status}");
    assert!(!status.contains("g pick task grouping"), "{status}");
}

#[test]
fn status_chord_hint_follows_custom_prefixes() {
    let mut app = app();
    app.keybinds = KeyBindings::parse("[normal]\npick_project = \"mp\"\nundo = \"mu\"\n");
    app.chord.arm('m');
    let status = screen(&app, 160, 24).lines().last().unwrap().to_string();
    assert!(status.contains("p filter by project · u undo"), "{status}");
}

#[test]
fn search_line_shows_with_status_bar_hidden() {
    let mut app = app();
    app.prefs.layout.status_bar = false;
    let idle = screen(&app, 80, 24);
    assert!(!idle.lines().last().unwrap().contains("NORMAL"));

    app.mode = Mode::Search;
    app.draft_set_insert("alp".into());
    app.set_search("alp".into());
    let text = screen(&app, 80, 24);
    let bottom = text.lines().last().unwrap();
    assert!(bottom.contains("/ alp█"), "{bottom}");
    assert!(
        bottom.contains("1 matches · Enter accept · Esc cancel"),
        "{bottom}"
    );

    // Leaving search gives the row back to the list.
    app.mode = Mode::Normal;
    assert_eq!(screen(&app, 80, 24), {
        let mut fresh = self::app();
        fresh.prefs.layout.status_bar = false;
        fresh.set_search("alp".into());
        screen(&fresh, 80, 24)
    });
}
