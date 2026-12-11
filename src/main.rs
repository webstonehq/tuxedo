#![warn(clippy::unwrap_used)]

use std::io::{self, IsTerminal};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::{DefaultTerminal, Terminal};

use std::io::Write;

use tuxedo::action::{Action, RecAction};
use tuxedo::app::{AddOutcome, App, CalendarTarget, DialogInputMode, Mode, OverlayKind, Row, View};
use tuxedo::cli;
use tuxedo::config::Config;
use tuxedo::config_watcher;
use tuxedo::core::outcome::Reconcile;
use tuxedo::keybinds::{KeyBindings, is_exit_key};
use tuxedo::theme;
use tuxedo::ui::hyperlinks;
use tuxedo::{clipboard, outln, todo, ui, update};

const EVENT_POLL: Duration = Duration::from_millis(250);

fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // A recognized subcommand (possibly preceded by `-f`/`--json`) runs the
    // one-shot CLI and exits; otherwise we fall through to the TUI.
    if let Some(code) = tuxedo::cmd::run(&argv)? {
        std::process::exit(code);
    }
    // `--search-up` may appear anywhere; the rest is parsed positionally.
    let search_up_flag = argv.iter().any(|a| a == "--search-up");
    let arg = argv.iter().find(|a| *a != "--search-up").cloned();
    match arg.as_deref() {
        Some("help") | Some("--help") | Some("-h") => {
            print_usage();
            return exit_if_stdout_failed();
        }
        Some("--version") | Some("-V") => {
            outln!("tuxedo {}", env!("CARGO_PKG_VERSION"));
            return exit_if_stdout_failed();
        }
        Some("update") => {
            update::run();
            return exit_if_stdout_failed();
        }
        Some("serve") => {
            // Everything after `serve`, minus the global `--search-up`.
            let rest: Vec<String> = argv
                .iter()
                .skip_while(|a| *a != "serve")
                .skip(1)
                .filter(|a| *a != "--search-up")
                .cloned()
                .collect();
            let search_up = search_up_flag || tuxedo::cmd::search_parent_dirs(&Config::load());
            std::process::exit(tuxedo::serve::daemon::run(&rest, search_up)?)
        }
        Some(s) if s.starts_with('-') && s != "--sample" => {
            eprintln!("tuxedo: unknown option: {s}");
            eprintln!("try `tuxedo --help`");
            std::process::exit(2);
        }
        _ => {}
    }
    // Check before resolving the target: resolution can create a new file.
    anyhow::ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "the interactive UI requires a terminal; run tuxedo in a terminal or use `tuxedo --help` for command-line usage"
    );
    // `start_mode` is `Welcome` only on a true first run (no target and no
    // ./todo.txt); every other entry opens straight into Normal.
    let cfg = Config::load();
    let search_up = search_up_flag || tuxedo::cmd::search_parent_dirs(&cfg);
    let (path, done, start_mode) = match arg.as_deref() {
        Some("--sample") => {
            let cli::Resolved { todo, done } = cli::sample_path()?;
            (todo, done, Mode::Normal)
        }
        _ => match cli::resolve_target(arg, search_up)? {
            cli::Target::File(r) => (r.todo, r.done, Mode::Normal),
            // Open into the welcome prompt backed by an as-yet-uncreated
            // ./todo.txt; `handle_welcome` materializes the file the user
            // picks. A local todo.txt archives next to itself, never into
            // $DONE_FILE (matching how later sessions resolve it).
            cli::Target::FirstRun => {
                let todo = std::path::PathBuf::from("todo.txt");
                let done = cli::sibling_done(&todo);
                (todo, done, Mode::Welcome)
            }
        },
    };
    // A freshly-created file is empty; otherwise read it. We accept NotFound
    // (race with deletion between resolve_path and now) as "empty file" but
    // refuse to silently swallow other IO errors — an unreadable or non-UTF-8
    // file would otherwise present as an empty editor that, on first save,
    // overwrites the user's data.
    let body = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(e).with_context(|| format!("reading {}", path.display()));
        }
    };
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    // Load user-supplied themes before constructing App, so the theme named
    // in cfg can resolve to a custom theme on the first `Prefs::from_config`.
    let use_256 = cfg.color_mode.unwrap_or_default().use_256_from_env();
    let theme_warnings = match theme::themes_dir() {
        Some(dir) => {
            let (user_themes, warnings) = theme::load_user_themes(&dir);
            theme::init(user_themes, use_256);
            warnings
        }
        None => {
            theme::init(Vec::new(), use_256);
            Vec::new()
        }
    };
    let mut app_state = App::new_with_done(path.clone(), done, body, today, cfg);
    app_state.config_path = Config::path();
    app_state.keybinds = KeyBindings::load();
    app_state.mode = start_mode;
    // Start the config hot-reload watcher.
    let config_rx = app_state
        .config_path
        .as_ref()
        .and_then(|p| config_watcher::spawn(p.clone()));
    // Surface theme-load problems on the first frame. Flash is single-line,
    // so collapse multiple warnings to a count and let the user investigate
    // their themes directory.
    match theme_warnings.len() {
        0 => {}
        1 => app_state.flash(theme_warnings.into_iter().next().expect("len==1")),
        n => app_state.flash(format!(
            "{n} theme(s) skipped — check ~/.config/tuxedo/themes/"
        )),
    }
    // A bad `date_format` falls back to ISO; flash it now and repeat it on
    // stderr after the TUI exits (stderr written now is hidden by the
    // alternate screen).
    if let Some(e) = app_state.prefs.date_format_error.clone() {
        app_state.flash(e);
    }
    // Resolve the XDG bases now, while stderr still reaches the normal
    // screen: each warns once about an ignored relative value, and the first
    // lookup would otherwise happen inside the alternate screen (sharing,
    // the update-check thread) where the warning corrupts the frame.
    let _ = (
        tuxedo::xdg::config_home(),
        tuxedo::xdg::state_home(),
        tuxedo::xdg::cache_home(),
    );
    if std::env::var_os("TUXEDO_NO_UPDATE_CHECK").is_none() {
        app_state.set_update_check(update::spawn_check());
    }

    let terminal = ratatui::try_init()
        .inspect_err(|_| {
            // Initialization may have enabled raw mode before a later step failed.
            let _ = ratatui::try_restore();
        })
        .context("initializing terminal")?;
    // Installed after try_init so it runs before ratatui's own restore hook.
    let default_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        disable_input_extras();
        default_panic_hook(info);
    }));
    enable_input_extras(app_state.prefs.mouse);
    #[cfg(unix)]
    signals::install();
    // Give the window/tab a consistent `tuxedo <path>` title across terminals
    // and operating systems, shortening long paths to fit a fixed budget.
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let title = ui::title::terminal_title(&path, home.as_deref(), ui::title::DEFAULT_BUDGET);
    let _ = crossterm::execute!(io::stdout(), crossterm::terminal::SetTitle(title));
    let result = run(terminal, &mut app_state, config_rx);
    // A SIGTERM during a Ctrl-Z suspend (the shell's `kill %1`) ends `run`
    // with the terminal already handed back; restoring it again would write
    // to a terminal we may no longer own.
    let handed_back = matches!(result, Ok(TerminalState::HandedBack));
    if !handed_back {
        restore_terminal();
    }
    // As a background job, any terminal write stops us again with SIGTTOU
    // under `stty tostop`, and otherwise lands after the shell's prompt.
    #[cfg(unix)]
    let to_terminal = !handed_back || signals::in_foreground();
    #[cfg(not(unix))]
    let to_terminal = true;
    if to_terminal {
        // Clear the title on exit so the shell retitles on its next prompt
        // rather than leaving `tuxedo …` behind.
        let _ = crossterm::execute!(io::stdout(), crossterm::terminal::SetTitle(""));
        // Print the file path *after* restoring the terminal so the message
        // survives in the user's scrollback rather than being eaten by the
        // alt-screen. Read it back from the app: the welcome prompt may have
        // rebound to the sample. Skip the line if the user quit the welcome
        // prompt without choosing — no file was opened.
        if app_state.mode != Mode::Welcome {
            eprintln!("tuxedo: {}", app_state.file_path.display());
        }
        if let Some(e) = &app_state.prefs.date_format_error {
            eprintln!("tuxedo: {e}");
        }
    }
    result.map(drop)
}

/// Who holds the terminal when [`run`] or [`suspend_to_shell`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalState {
    /// Raw mode on the alternate screen: the TUI's, still to be restored.
    Owned,
    /// Already restored for the shell by a suspend that ended in SIGTERM.
    #[cfg_attr(not(unix), allow(dead_code))]
    HandedBack,
}

/// Exit 1 when an earlier stdout write failed (anything but a closed pipe),
/// so `tuxedo --help > /full/disk` doesn't report success.
fn exit_if_stdout_failed() -> Result<()> {
    if tuxedo::cmd::stdout_failed() {
        std::process::exit(1);
    }
    Ok(())
}

fn print_usage() {
    outln!("usage: tuxedo [--search-up] [FILE]   launch the TUI");
    outln!("       tuxedo <command> [args]       run a one-shot command");
    outln!("       tuxedo [--search-up] serve [start|stop|status]");
    outln!("       tuxedo update");
    outln!("       tuxedo help");
    outln!();
    outln!("Without FILE or a command, opens ./todo.txt if present; otherwise");
    outln!("prompts to create ./todo.txt here or open a sample todo.txt, in");
    outln!("the interactive TUI. With --search-up (or search_parent_dirs = true");
    outln!("in config), the nearest todo.txt in a parent directory is used.");
    outln!();
    outln!("Inside the TUI, press `s` to expose a phone-friendly capture");
    outln!("endpoint on your LAN and show a QR code for it. Captures land");
    outln!("in a sibling inbox.txt that the TUI merges on the next poll.");
    outln!("`tuxedo serve` runs the same server without the TUI (merging");
    outln!("inbox.txt itself); `serve start` runs it in the background,");
    outln!("`serve stop` stops it, `serve status` shows its URL.");
    outln!();
    outln!("Commands (task numbers are 1-based file lines, as shown by `list`):");
    outln!("  add, a TEXT...            add a task (natural-language dates supported)");
    outln!("  append, app N TEXT...     append text to task N");
    outln!("  prepend, prep N TEXT...   prepend text to task N");
    outln!("  replace N TEXT...         replace task N");
    outln!("  edit, e N                 edit task N in $VISUAL / $EDITOR");
    outln!("  pri, p N PRIORITY         set priority A-Z on task N");
    outln!("  depri, dp N...            remove priority from task N");
    outln!("  done, do N...             mark task N complete");
    outln!("  del, rm N [TERM]          delete task N (prompts; -f to force), or remove TERM");
    outln!("  archive                   move completed tasks to done.txt");
    outln!("  list, ls [TERM...]        list tasks (TERM: +project @context or text)");
    outln!("  listall, lsa [TERM...]    list todo.txt and done.txt");
    outln!("  listpri, lsp [PRIORITY]   list prioritized tasks");
    outln!("  listproj, lsprj           list +projects");
    outln!("  listcon, lsc              list @contexts");
    outln!("  listaddons                list installed todo.txt-cli add-ons");
    outln!("  command ACTION [args]     run a built-in ACTION, bypassing add-ons");
    outln!("  serve [start|stop|status] run the phone capture server (see above)");
    outln!(
        "  sync-vdir [DIR]           two-way sync with a vdir of .ics tasks (CalDAV via pimsync)"
    );
    outln!("  update                    print instructions for upgrading tuxedo");
    outln!();
    outln!("Add-ons (todo.txt-cli compatible): `tuxedo ACTION [args]` runs an executable");
    outln!("*/ACTION or ACTION from the :-separated $TODO_ACTIONS_DIR (default: first of");
    outln!(
        "~/.todo/actions, ~/.todo.actions.d, ~/.config/todo/actions). Add-ons override todo.sh built-ins"
    );
    outln!("(not help/update/listaddons/command/serve/sync-vdir); a non-built-in ACTION that");
    outln!("names an existing file opens that file instead.");
    outln!();
    outln!("Options:");
    outln!("  -f, --force      skip confirmation prompts (e.g. for del)");
    outln!("      --json       machine-readable output for the commands above");
    outln!("      --dry-run    sync-vdir: show planned changes without writing");
    outln!("  -c, --color      color list output even when stdout is not a terminal");
    outln!("  -p, --plain      never color list output (the last of -c/-p wins)");
    outln!("  -h, --help       show this message and exit");
    outln!("  -V, --version    print version and exit");
    outln!("      --sample     open the sample todo.txt in the TUI");
    outln!("      --search-up  look for todo.txt in parent directories too");
    outln!("      --           end of options: later arguments are task text, verbatim");
    outln!("                   (e.g. `tuxedo add -- -5C freezer check`)");
    outln!();
    outln!("Environment:");
    outln!("  An existing ./todo.txt (or one found by --search-up) takes precedence");
    outln!("  over these and archives into its sibling done.txt.");
    outln!("  TODO_DIR       directory holding todo.txt / done.txt");
    outln!("  TODO_FILE      path to the todo file (default $TODO_DIR/todo.txt)");
    outln!("  DONE_FILE      path to the archive file (default sibling done.txt)");
    outln!("  NO_COLOR       set and non-empty: no color unless -c (or TODOTXT_PLAIN=0)");
    outln!("  TODOTXT_PLAIN  1 = plain, 0 = color; overrides NO_COLOR and terminal");
    outln!("                 detection, overridden by -c/-p");
}

/// Event loop. Returns who holds the terminal on a clean exit; the caller
/// restores it unless it was already [`TerminalState::HandedBack`].
fn run(
    mut terminal: DefaultTerminal,
    app: &mut App,
    config_rx: Option<mpsc::Receiver<()>>,
) -> Result<TerminalState> {
    let mut dirty = true;
    // Link openers spawned by `Ctrl-O`, reaped without blocking so a slow
    // opener never stalls the UI.
    let mut openers: Vec<Child> = Vec::new();
    // Tracks the terminal's capture state so a hot-reloaded `mouse = …`
    // takes effect without a restart.
    let mut mouse_captured = app.prefs.mouse;
    while !app.should_quit {
        // SIGTERM: leave through the caller's terminal restore.
        #[cfg(unix)]
        if signals::terminate_requested() {
            break;
        }
        // Pick up midnight rollover so threshold-hidden tasks reveal
        // themselves without requiring an app restart.
        let now = chrono::Local::now();
        if app.refresh_today(now.format("%Y-%m-%d").to_string()) {
            dirty = true;
        }
        // Timed `due:` values turn overdue mid-day; redraw when the minute
        // ticks over.
        if app.refresh_now_time(now.format("%H:%M").to_string()) {
            dirty = true;
        }
        // Drain the startup archive loader (and pick up external edits to
        // done.txt). Non-blocking: the first frame can render todo.txt
        // before the archive read completes.
        if app.poll_archive() {
            dirty = true;
        }
        // Pick up the update-check result so the status-bar indicator can
        // appear without waiting for a keystroke.
        if app.poll_update_check() {
            dirty = true;
        }
        // Poll the config hot-reload watcher. On signal, reload strictly
        // and apply the new prefs. On parse failure the old config stays
        // intact and a warning is flashed.
        if poll_config_reload(app, &config_rx) {
            if app.prefs.mouse != mouse_captured {
                mouse_captured = app.prefs.mouse;
                set_mouse_capture(mouse_captured);
            }
            dirty = true;
        }
        if reap_link_openers(app, &mut openers) {
            dirty = true;
        }
        if dirty {
            // Extract URL runs from the completed frame before the borrow on
            // terminal ends, then write the OSC 8 overlay directly to the
            // backend writer. Doing this here (rather than inside `ui::draw`)
            // keeps cell symbols byte-identical to a plain render, so
            // ratatui's diff width calculation doesn't skip cells past the
            // URL — see `ui::hyperlinks` for the full explanation.
            let runs = {
                let frame = terminal.draw(|f| ui::draw(f, app))?;
                hyperlinks::collect(frame.buffer)
            };
            if !runs.is_empty() {
                let backend = terminal.backend_mut();
                hyperlinks::emit_overlay(backend, &runs)?;
                backend.flush()?;
            }
            dirty = false;
        }
        // `next_timeout` never exceeds `EVENT_POLL`, so a pending signal is
        // noticed within one poll interval.
        let timeout = next_timeout(app);
        if event::poll(timeout)? {
            match event::read()? {
                #[cfg(unix)]
                Event::Key(key) if key.kind == KeyEventKind::Press && is_suspend_key(app, key) => {
                    reset_for_suspend(app);
                    if suspend_to_shell(&mut terminal, mouse_captured)? == TerminalState::HandedBack
                    {
                        return Ok(TerminalState::HandedBack);
                    }
                    dirty = true;
                }
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    handle_key(app, key);
                    if let Some(path) = app.take_pending_editor_path() {
                        if let Err(e) = with_editor(&mut terminal, mouse_captured, |ed| {
                            tuxedo::editor::run_editor(ed, &path)
                        })? {
                            app.flash(format!("{e:#}"));
                        }
                        // Pick up an edited todo.txt now, not on the next
                        // idle tick; a no-op after editing a note.
                        app.check_external_changes();
                    }
                    if let Some((idx, raw)) = app.take_pending_editor_task() {
                        let result = with_editor(&mut terminal, mouse_captured, |ed| {
                            tuxedo::editor::edit_task_line(ed, &raw)
                        })?;
                        app.finish_editor_edit(idx, raw, result);
                    }
                    if let Some(url) = app.take_pending_link() {
                        match link_opener(&url).spawn() {
                            Ok(child) => openers.push(child),
                            Err(e) => app.flash(format!("couldn't run {LINK_OPENER}: {e}")),
                        }
                    }
                    dirty = true;
                }
                // Bracketed paste arrives whole; it never reaches key
                // dispatch, so a pasted newline can't submit or run commands.
                Event::Paste(text) => dirty |= handle_paste(app, &text),
                // A terminal resize must trigger an immediate redraw;
                // otherwise the screen stays stale until the next keystroke.
                Event::Resize(_, _) => {
                    dirty = true;
                }
                // Any-motion reporting floods us with Moved/Drag events;
                // only redraw when the event actually changed something.
                Event::Mouse(mouse) => dirty |= handle_mouse(app, mouse),
                _ => {}
            }
        } else if !app.check_external_changes() {
            // Idle tick — file changed under us; reload was performed.
            dirty = true;
        }
        if app.flash_should_clear() {
            app.clear_flash();
            dirty = true;
        }
    }
    Ok(TerminalState::Owned)
}

/// Poll the config watcher channel. On signal, reload config strictly and
/// apply it to the app. Returns `true` when a reload was attempted (whether
/// successful or not) so the caller can trigger a redraw.
///
/// Our own in-app save echoing back is reloaded too — the save merged the
/// file on disk, so it may carry keys edited elsewhere that memory lacks —
/// but keeps the save's feedback flash instead of `config reloaded`.
///
/// Deferred while `Mode::PickTheme` or `Mode::PickGrouping` is open. The
/// theme picker's live preview
/// (`pick_theme_step`) mutates `prefs.theme_idx` in memory without saving,
/// so an unrelated reload landing mid-preview would silently clobber it
/// back to whatever's on disk. The signal stays queued in `rx` and is
/// applied on the first poll after the picker closes.
fn poll_config_reload(app: &mut App, rx: &Option<mpsc::Receiver<()>>) -> bool {
    if matches!(app.mode, Mode::PickTheme | Mode::PickGrouping) {
        return false;
    }
    let rx = match rx {
        Some(r) => r,
        None => return false,
    };
    match rx.try_recv() {
        Ok(()) => {}
        Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => return false,
    }
    let Some(path) = &app.config_path else {
        return true;
    };
    let own = std::fs::read_to_string(path).is_ok_and(|s| app.prefs.is_own_save(&s));
    match Config::load_strict(path) {
        Ok(new_cfg) => {
            app.reload_config(new_cfg);
            if !own {
                match app.prefs.date_format_error.clone() {
                    Some(e) => app.flash(format!("config reloaded; {e}")),
                    None => app.flash("config reloaded"),
                }
            }
            true
        }
        Err(e) => {
            app.flash(format!("config reload failed: {e}"));
            true
        }
    }
}

/// Resolve `$VISUAL` / `$EDITOR`, suspend the TUI, run `f` with the editor
/// command, then restore the TUI. The outer `Result` is a terminal failure
/// (fatal); the inner one is the editor outcome, which callers flash. When no
/// editor is configured the TUI is never suspended. Mouse capture (when
/// `mouse` is on) is dropped while the editor owns the terminal, or its
/// clicks would arrive as raw escape codes.
fn with_editor<T>(
    terminal: &mut DefaultTerminal,
    mouse: bool,
    f: impl FnOnce(&str) -> Result<T>,
) -> Result<Result<T>> {
    let Some(editor) = tuxedo::editor::editor_from_env() else {
        return Ok(Err(anyhow::anyhow!(tuxedo::editor::NO_EDITOR)));
    };
    let _ = terminal.show_cursor();
    restore_terminal();
    let result = f(&editor);
    reenter_terminal(terminal, mouse)?;
    Ok(result)
}

/// Input features tuxedo turns on beyond ratatui's raw mode and alternate
/// screen: bracketed paste always, mouse capture when `mouse` is on. Best
/// effort, like [`set_mouse_capture`].
fn enable_input_extras(mouse: bool) {
    let _ = crossterm::execute!(io::stdout(), event::EnableBracketedPaste);
    if mouse {
        set_mouse_capture(true);
    }
}

/// Undo [`enable_input_extras`]. Harmless when they are already off, so
/// every exit path (including the panic hook) calls it unconditionally.
fn disable_input_extras() {
    let _ = crossterm::execute!(io::stdout(), event::DisableBracketedPaste);
    set_mouse_capture(false);
}

/// Hand the terminal back to the shell: input extras off, then ratatui's
/// raw-mode / alternate-screen restore.
fn restore_terminal() {
    disable_input_extras();
    ratatui::restore();
}

/// Take the terminal back after [`restore_terminal`] (editor exit, `fg`
/// after Ctrl-Z) and force a full redraw on the next frame.
fn reenter_terminal(terminal: &mut DefaultTerminal, mouse: bool) -> Result<()> {
    enable_raw_mode()?;
    ratatui::crossterm::execute!(
        io::stdout(),
        ratatui::crossterm::terminal::EnterAlternateScreen
    )?;
    enable_input_extras(mouse);
    redraw_from_scratch(terminal)?;
    Ok(())
}

/// Clear the screen and reset both frame buffers so the next draw repaints
/// every cell. `Terminal::clear` does the same but first asks the terminal
/// for the cursor position (`CSI 6n`) and fails when no reply arrives in
/// time; the size comes from the tty without a round trip.
fn redraw_from_scratch<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
) -> Result<(), B::Error> {
    let area = terminal.size()?.into();
    terminal.resize(area)
}

/// Raw mode, retrying a `tcsetattr` interrupted by a signal (macOS reports
/// EINTR when a SIGCONT/SIGTERM lands mid-call) a few times before giving up.
fn enable_raw_mode() -> io::Result<()> {
    const ATTEMPTS: u32 = 5;
    let mut attempt = 1;
    loop {
        match ratatui::crossterm::terminal::enable_raw_mode() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted && attempt < ATTEMPTS => {
                attempt += 1;
            }
            result => return result,
        }
    }
}

/// Ctrl-Z suspends from every mode. Raw mode delivers it as a key instead of
/// SIGTSTP and no built-in binding uses it, so only a custom `keybinds.toml`
/// binding takes precedence: `[normal]` in the task list (Normal / Visual),
/// `[recurrence]` while the ↻ REPEAT overlay is open. Those are the only
/// tables that accept modifiers.
#[cfg(unix)]
fn is_suspend_key(app: &App, key: KeyEvent) -> bool {
    if key.code != KeyCode::Char('z') || key.modifiers != KeyModifiers::CONTROL {
        return false;
    }
    let bound = match app.mode {
        Mode::Normal | Mode::Visual => {
            // A scratch copy: probing the bindings must not arm a chord.
            let mut chord = app.chord;
            app.keybinds.resolve_normal(key, &mut chord).is_some()
        }
        Mode::Insert => {
            app.draft.input_mode() == DialogInputMode::Insert
                && app.draft.overlay().map(|o| o.kind()) == Some(OverlayKind::RecurrenceBuilder)
                && app.keybinds.recurrence_action(key).is_some()
        }
        _ => false,
    };
    !bound
}

/// State a Ctrl-Z suspend drops: the suspend key cancels a pending chord
/// leader like any other key that neither completes nor re-arms it (it
/// never reaches [`handle_key`], which would settle it). The count prefix
/// is kept, as for other unbound keys.
#[cfg(unix)]
fn reset_for_suspend(app: &mut App) {
    app.chord.clear();
}

/// Job-control suspend: restore the shell's terminal, stop until resumed in
/// the foreground, then take the terminal back.
///
/// `bg`, or the shell's `kill %1` (SIGTERM + SIGCONT), resumes us as a
/// background job: taking the terminal back there would stop us again with
/// SIGTTOU (and fail with EINTR on `fg` on macOS). So a requested exit
/// returns [`TerminalState::HandedBack`] without re-entering — the caller
/// must not touch the terminal again — and otherwise we stop again until
/// the terminal is ours.
#[cfg(unix)]
fn suspend_to_shell(terminal: &mut DefaultTerminal, mouse: bool) -> Result<TerminalState> {
    // ratatui hides the cursor every frame; the shell needs it back.
    let _ = terminal.show_cursor();
    restore_terminal();
    signals::stop_job();
    while !signals::terminate_requested() && !signals::in_foreground() {
        signals::stop_job();
        // Guard for an orphaned group, where the kernel discards SIGTSTP
        // and `stop_job` returns at once.
        std::thread::sleep(Duration::from_millis(100));
    }
    if signals::terminate_requested() {
        return Ok(TerminalState::HandedBack);
    }
    reenter_terminal(terminal, mouse)?;
    Ok(TerminalState::Owned)
}

/// Minimal libc signal FFI (no `libc` crate, per the dependency policy).
#[cfg(unix)]
mod signals {
    use std::sync::atomic::{AtomicBool, Ordering};

    static TERMINATE: AtomicBool = AtomicBool::new(false);

    // SIGTERM is 15 on every Unix; SIGTSTP depends on the kernel and, on
    // Linux, on the architecture's inherited signal table. (Linux alpha
    // also uses 18, but rustc has no alpha target to name in a cfg.)
    const SIGTERM: i32 = 15;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "mips32r6",
            target_arch = "mips64r6"
        )
    ))]
    const SIGTSTP: i32 = 24;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "sparc", target_arch = "sparc64")
    ))]
    const SIGTSTP: i32 = 18;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "mips32r6",
            target_arch = "mips64r6",
            target_arch = "sparc",
            target_arch = "sparc64"
        ))
    ))]
    const SIGTSTP: i32 = 20;
    #[cfg(any(target_os = "solaris", target_os = "illumos", target_os = "nto"))]
    const SIGTSTP: i32 = 24;
    #[cfg(target_os = "haiku")]
    const SIGTSTP: i32 = 13;
    #[cfg(any(
        target_os = "redox",
        target_os = "emscripten",
        target_os = "nuttx",
        target_os = "l4re",
        target_os = "fuchsia"
    ))]
    const SIGTSTP: i32 = 20;
    // macOS, iOS, the BSDs, AIX, Hurd, Cygwin, VxWorks.
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "solaris",
        target_os = "illumos",
        target_os = "nto",
        target_os = "haiku",
        target_os = "redox",
        target_os = "emscripten",
        target_os = "nuttx",
        target_os = "l4re",
        target_os = "fuchsia"
    )))]
    const SIGTSTP: i32 = 18;

    unsafe extern "C" {
        // `sighandler_t signal(int, sighandler_t)`; the previous handler it
        // returns is pointer-sized and unused here.
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
        // `int kill(pid_t, int)`; `pid_t` is `int` on every supported Unix.
        fn kill(pid: i32, sig: i32) -> i32;
        // `pid_t tcgetpgrp(int)`: the terminal's foreground group, or -1.
        fn tcgetpgrp(fd: i32) -> i32;
        // `pid_t getpgrp(void)`.
        fn getpgrp() -> i32;
    }

    extern "C" fn request_terminate(_: i32) {
        // An atomic store is async-signal-safe.
        TERMINATE.store(true, Ordering::Relaxed);
    }

    /// Route SIGTERM to [`terminate_requested`] so the event loop exits
    /// through the normal terminal restore instead of dying in raw mode on
    /// the alternate screen. SIGHUP keeps its default action: after a
    /// hangup there is no terminal left to restore, and crossterm's read
    /// loop never returns on a hung-up tty, so a handler would leave the
    /// process spinning instead of exiting.
    pub fn install() {
        // SAFETY: `signal(2)` takes an integer and a function pointer that
        // stays valid for the whole program; the handler only performs an
        // async-signal-safe atomic store.
        unsafe { signal(SIGTERM, request_terminate) };
    }

    pub fn terminate_requested() -> bool {
        TERMINATE.load(Ordering::Relaxed)
    }

    /// Stop the whole foreground job as the shell's Ctrl-Z would; returns
    /// after SIGCONT. Signalling only this process would leave a wrapper
    /// (`sh -c`, `cargo run`) waiting on it, so the shell never got its
    /// prompt back.
    pub fn stop_job() {
        // SAFETY: `kill(2)` takes integers and touches no memory; pid 0 is
        // our own process group, and SIGTSTP keeps its default (stop) action
        // because we never install a handler.
        unsafe { kill(0, SIGTSTP) };
    }

    /// Whether our process group owns the terminal on stdin. With no
    /// controlling terminal to ask (`tcgetpgrp` fails) there is nothing to
    /// wait for, so that counts as foreground.
    pub fn in_foreground() -> bool {
        // SAFETY: both calls take integers and touch no memory.
        let fg = unsafe { tcgetpgrp(0) };
        fg <= 0 || fg == unsafe { getpgrp() }
    }
}

/// Bracketed paste. Text-entry modes take it as one line at the cursor
/// (see [`App::draft_insert_paste`]) with the same follow-up a typed edit
/// gets; every other mode — including dialog overlays and the dialog's
/// vim Normal sub-mode — ignores it. Returns whether to redraw.
fn handle_paste(app: &mut App, text: &str) -> bool {
    match app.mode {
        Mode::Insert => {
            if app.draft.input_mode() != DialogInputMode::Insert {
                return false;
            }
            match app.draft.overlay().map(|o| o.kind()) {
                None => app.draft_insert_paste(text),
                Some(OverlayKind::SlashMenu) => {
                    let changed = app.draft_insert_paste(text);
                    app.slash_menu_revalidate();
                    changed
                }
                Some(_) => false,
            }
        }
        Mode::Search => {
            let changed = app.draft_insert_paste(text);
            if changed {
                app.set_search(app.draft.text().to_string());
            }
            changed
        }
        Mode::PromptProject
        | Mode::PromptContext
        | Mode::PromptRenameProject
        | Mode::PromptRenameContext
        | Mode::PromptSaveFilter
        | Mode::PromptGithub
        | Mode::PromptStatus => app.draft_insert_paste(text),
        Mode::CommandPalette => {
            let changed = app.draft_insert_paste(text);
            if changed {
                app.command_palette.refresh(app.draft.text());
            }
            changed
        }
        _ => false,
    }
}

/// Turn terminal mouse reporting on or off. Best effort: a terminal that
/// rejects the sequence just keeps its native mouse behaviour.
fn set_mouse_capture(on: bool) {
    let _ = if on {
        crossterm::execute!(io::stdout(), event::EnableMouseCapture)
    } else {
        crossterm::execute!(io::stdout(), event::DisableMouseCapture)
    };
}

/// System opener `Ctrl-O` hands links to; named in failure flashes.
#[cfg(target_os = "macos")]
const LINK_OPENER: &str = "open";
#[cfg(windows)]
const LINK_OPENER: &str = "rundll32";
#[cfg(not(any(target_os = "macos", windows)))]
const LINK_OPENER: &str = "xdg-open";

/// Build the system-opener command for `url`. All stdio is detached so the
/// opener (or a browser it starts) can't write over the TUI; failures are
/// reported from the exit status by [`reap_link_openers`]. No shell is
/// involved: `url` (already vetted by [`tuxedo::link`], which refuses
/// anything an opener could read as an option) is a single argv entry.
fn link_opener(url: &str) -> Command {
    #[cfg(windows)]
    let mut cmd = {
        // `url.dll,FileProtocolHandler` hands the rest of the command line to
        // ShellExecute verbatim. Encoding `"` (never valid unescaped in a
        // URL) leaves an argument std passes unquoted, so the handler sees
        // exactly the URL.
        let mut cmd = Command::new(LINK_OPENER);
        cmd.arg("url.dll,FileProtocolHandler")
            .arg(url.replace('"', "%22"));
        cmd
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut cmd = Command::new(LINK_OPENER);
        cmd.arg(url);
        cmd
    };
    // Its own process group, so a Ctrl-Z suspend (which stops our whole
    // group) doesn't also freeze the opener or a browser it starts.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Drop finished link openers, flashing any that failed. Returns `true`
/// when a flash was set so the caller redraws.
fn reap_link_openers(app: &mut App, openers: &mut Vec<Child>) -> bool {
    let mut flashed = false;
    openers.retain_mut(|child| match child.try_wait() {
        Ok(None) => true,
        Ok(Some(status)) => {
            if !status.success() {
                app.flash(format!("couldn't open link: {LINK_OPENER} {status}"));
                flashed = true;
            }
            false
        }
        Err(e) => {
            app.flash(format!("couldn't open link: {e}"));
            flashed = true;
            false
        }
    });
    flashed
}

fn next_timeout(app: &App) -> Duration {
    match app.flash_deadline() {
        Some(deadline) => deadline
            .saturating_duration_since(Instant::now())
            .min(EVENT_POLL),
        None => EVENT_POLL,
    }
}

fn handle_key(app: &mut App, key: KeyEvent) {
    dispatch_key(app, key);
    // A chord leader waits for exactly one more key: one that neither
    // completed nor re-armed it cancels it, in every mode.
    app.chord.settle();
}

fn dispatch_key(app: &mut App, key: KeyEvent) {
    // Detect external edits before processing the key. On detection the
    // file is reloaded, the keystroke is consumed (re-press to act on the
    // new state), and the per-mutator checks become no-ops downstream.
    match app.poll_external_changes() {
        Reconcile::Reloaded => return,
        Reconcile::ReadError if app.mode != Mode::Insert => return,
        // Draft commands stay usable through read failure. Submit still goes
        // through store reconciliation, which refuses unverified disk state.
        Reconcile::ReadError | Reconcile::Unchanged => {}
    }
    match app.mode {
        Mode::Insert => handle_insert(app, key),
        Mode::Search => handle_search(app, key),
        Mode::Help => handle_help(app, key),
        Mode::Settings => handle_settings(app, key),
        Mode::PromptProject
        | Mode::PromptContext
        | Mode::PromptRenameProject
        | Mode::PromptRenameContext
        | Mode::PromptSaveFilter
        | Mode::PromptGithub
        | Mode::PromptStatus => handle_prompt(app, key),
        Mode::PickProject
        | Mode::PickContext
        | Mode::PickStatus
        | Mode::PickDueDate
        | Mode::PickSavedFilter => handle_pick(app, key),
        Mode::PickTheme => handle_pick_theme(app, key),
        Mode::PickGrouping => handle_pick_grouping(app, key),
        Mode::PickLink => handle_pick_link(app, key),
        Mode::CommandPalette => handle_command_palette(app, key),
        Mode::Share => handle_share(app, key),
        Mode::Welcome => handle_welcome(app, key),
        Mode::Normal | Mode::Visual => handle_normal(app, key),
    }
    app.run_pending_hook();
}

/// Handles mouse input: clicking a task row moves the cursor there,
/// clicking a project/context in the sidebar or a `+project`/`@context`
/// token in the detail pane toggles that filter, and the scroll wheel
/// moves the cursor up/down like `j`/`k`.
/// Ignored outside Normal/Visual.
/// Returns `true` when the event changed state (and so needs a redraw).
fn handle_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    if !matches!(app.mode, Mode::Normal | Mode::Visual) {
        return false;
    }
    let before = app.cursor;
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(target) = app
                .filter_target_at(mouse.column, mouse.row)
                .or_else(|| app.detail_target_at(mouse.column, mouse.row))
            {
                app.toggle_filter_target(target);
                app.clamp_cursor();
                return true;
            }
            if let Some(i) = app.row_at(mouse.column, mouse.row) {
                app.cursor = i;
            }
        }
        MouseEventKind::ScrollDown => app.cursor = app.cursor.saturating_add(1),
        MouseEventKind::ScrollUp => app.cursor = app.cursor.saturating_sub(1),
        _ => return false,
    }
    app.clamp_cursor();
    app.cursor != before
}

/// First-run welcome prompt. `c` creates `./todo.txt` (the App's current
/// `file_path`) and edits it; `s` opens the bundled sample; `q`/`Esc` quits
/// without creating anything. Any other key is ignored so a stray press
/// doesn't silently pick an option.
fn handle_welcome(app: &mut App, key: KeyEvent) {
    if is_exit_key(key) {
        app.should_quit = true;
        return;
    }

    match key.code {
        KeyCode::Char('c') => match cli::ensure_file(app.file_path.clone()) {
            Ok(_) => app.mode = Mode::Normal,
            Err(e) => app.flash(format!("could not create {}: {e}", app.file_path.display())),
        },
        KeyCode::Char('s') => match cli::sample_path() {
            Ok(cli::Resolved { todo, done }) => {
                let body = std::fs::read_to_string(&todo).unwrap_or_default();
                app.open_file(todo, done, body);
                app.mode = Mode::Normal;
            }
            Err(e) => app.flash(format!("could not open sample: {e}")),
        },
        KeyCode::Esc => app.should_quit = true,
        _ => {}
    }
}

/// Share overlay: any key dismisses, returning to Normal. The server
/// keeps running in the background; pressing `s` again re-shows the
/// same QR without rebinding.
fn handle_share(app: &mut App, _key: KeyEvent) {
    app.mode = Mode::Normal;
}

/// What the draft buffer changed (or didn't) in response to a key. Lets
/// callers like search distinguish a text edit (which must re-run the filter)
/// from a cursor move (which must not, otherwise navigating within the search
/// box would reset the visible-list cursor on every arrow press).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DraftEffect {
    Unhandled,
    CursorMoved,
    TextChanged,
}

/// A single text-editing operation on the draft buffer. Covers the standard
/// keys (insert/backspace/delete/arrows/Home/End) plus the readline/emacs set
/// (Ctrl+A/E/B/F/H/D/W/U/K, Alt+B/F/D) and Ctrl/Alt+Left/Right word motion.
/// Modeling the keystroke as an action keeps the insert/search/prompt/
/// command-palette contexts in sync — they all route through the same
/// resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditAction {
    Insert(char),
    DeleteBackward,
    DeleteForward,
    DeleteWordBackward,
    DeleteWordForward,
    KillToStart,
    KillToEnd,
    MoveLeft,
    MoveRight,
    MoveHome,
    MoveEnd,
    MoveWordForward,
    MoveWordBackward,
}

impl EditAction {
    fn apply(self, app: &mut App) -> DraftEffect {
        match self {
            EditAction::Insert(c) => {
                app.draft_insert_char(c);
                DraftEffect::TextChanged
            }
            EditAction::DeleteBackward => {
                app.draft_backspace();
                DraftEffect::TextChanged
            }
            EditAction::DeleteForward => {
                app.draft_delete_forward();
                DraftEffect::TextChanged
            }
            EditAction::DeleteWordBackward => {
                app.draft_delete_word_backward();
                DraftEffect::TextChanged
            }
            EditAction::DeleteWordForward => {
                app.draft_delete_word_forward();
                DraftEffect::TextChanged
            }
            EditAction::KillToStart => {
                app.draft_kill_to_start();
                DraftEffect::TextChanged
            }
            EditAction::KillToEnd => {
                app.draft_kill_to_end();
                DraftEffect::TextChanged
            }
            EditAction::MoveLeft => {
                app.draft_left();
                DraftEffect::CursorMoved
            }
            EditAction::MoveRight => {
                app.draft_right();
                DraftEffect::CursorMoved
            }
            EditAction::MoveHome => {
                app.draft_home();
                DraftEffect::CursorMoved
            }
            EditAction::MoveEnd => {
                app.draft_end();
                DraftEffect::CursorMoved
            }
            EditAction::MoveWordForward => {
                app.draft_word_forward();
                DraftEffect::CursorMoved
            }
            EditAction::MoveWordBackward => {
                app.draft_word_backward();
                DraftEffect::CursorMoved
            }
        }
    }
}

/// Map a single keystroke to an `EditAction`, or `None` when the key isn't a
/// text-editing key. A *single* Control or Alt chord is matched first and
/// never falls through to the plain `Char(c)` insert arm, so an unmapped chord
/// (e.g. Ctrl+G) is swallowed rather than typed as a literal control letter —
/// this is what fixes Ctrl+H inserting an 'h' instead of deleting. Ctrl+N/Ctrl+P
/// are deliberately left unmapped: upstream handlers reserve them for popup
/// and list navigation.
///
/// Plain Up/Down jump to the start/end of the (single-line) input. Every
/// context that uses Up/Down for its own navigation — autocomplete, the slash
/// menu, the pickers, the command palette — intercepts them before calling
/// this resolver, so they only reach the buffer when nothing else wants them.
///
/// CONTROL **and** ALT together is AltGr, which crossterm reports for printable
/// characters on international layouts (e.g. AltGr+E → `€`). That is text, not a
/// chord, so the chord arms are gated on exactly one modifier being held and
/// AltGr falls through to the `Char(c)` insert arm.
fn resolve_edit_key(key: KeyEvent) -> Option<EditAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if ctrl && !alt {
        return match key.code {
            KeyCode::Char('a') => Some(EditAction::MoveHome),
            KeyCode::Char('e') => Some(EditAction::MoveEnd),
            KeyCode::Char('b') => Some(EditAction::MoveLeft),
            KeyCode::Char('f') => Some(EditAction::MoveRight),
            KeyCode::Char('h') => Some(EditAction::DeleteBackward),
            KeyCode::Char('d') => Some(EditAction::DeleteForward),
            KeyCode::Char('w') => Some(EditAction::DeleteWordBackward),
            KeyCode::Char('u') => Some(EditAction::KillToStart),
            KeyCode::Char('k') => Some(EditAction::KillToEnd),
            // Ctrl+Backspace as delete-word is a common modern expectation;
            // terminals that report it this way get it for free.
            KeyCode::Backspace => Some(EditAction::DeleteWordBackward),
            KeyCode::Left => Some(EditAction::MoveWordBackward),
            KeyCode::Right => Some(EditAction::MoveWordForward),
            _ => None,
        };
    }
    if alt && !ctrl {
        return match key.code {
            KeyCode::Char('b') => Some(EditAction::MoveWordBackward),
            KeyCode::Char('f') => Some(EditAction::MoveWordForward),
            KeyCode::Char('d') => Some(EditAction::DeleteWordForward),
            // M-DEL is readline's backward-kill-word.
            KeyCode::Backspace => Some(EditAction::DeleteWordBackward),
            KeyCode::Left => Some(EditAction::MoveWordBackward),
            KeyCode::Right => Some(EditAction::MoveWordForward),
            _ => None,
        };
    }
    match key.code {
        KeyCode::Backspace => Some(EditAction::DeleteBackward),
        KeyCode::Delete => Some(EditAction::DeleteForward),
        KeyCode::Left => Some(EditAction::MoveLeft),
        KeyCode::Right => Some(EditAction::MoveRight),
        KeyCode::Up => Some(EditAction::MoveHome),
        KeyCode::Down => Some(EditAction::MoveEnd),
        KeyCode::Home => Some(EditAction::MoveHome),
        KeyCode::End => Some(EditAction::MoveEnd),
        KeyCode::Char(c) => Some(EditAction::Insert(c)),
        _ => None,
    }
}

/// Apply a standard text-editing key to the draft. Thin wrapper over
/// `resolve_edit_key` + `EditAction::apply`, returning `Unhandled` for keys
/// that aren't text editing so callers can layer their own handling.
fn apply_to_draft(app: &mut App, key: KeyEvent) -> DraftEffect {
    match resolve_edit_key(key) {
        Some(action) => action.apply(app),
        None => DraftEffect::Unhandled,
    }
}

fn submit_task_draft(app: &mut App) {
    let outcome = if app.selection.editing().is_some() {
        app.save_edit()
    } else {
        app.add_from_draft()
    };
    // Stay in Insert on `Parsed` (NL confirmation) and `Invalid` (failed
    // save, stale edit, or hook veto) so the user keeps their draft.
    if matches!(outcome, AddOutcome::Saved | AddOutcome::Empty) {
        app.mode = Mode::Normal;
        app.draft_clear();
        app.selection.exit_edit();
        app.chord.clear();
    }
}

fn handle_insert_normal(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Enter => submit_task_draft(app),
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.draft_clear();
            app.selection.exit_edit();
        }
        KeyCode::Char('h') | KeyCode::Left => app.draft_left(),
        KeyCode::Char('l') | KeyCode::Right => app.draft_right(),
        KeyCode::Char('0') | KeyCode::Home => app.draft_home(),
        KeyCode::Char('^') => app.draft_first_non_blank(),
        KeyCode::Char('$') | KeyCode::End => app.draft_end(),
        KeyCode::Char('w') if app.chord.consume('d') => app.draft_delete_word_forward(),
        KeyCode::Char('w') if app.chord.consume('c') => {
            app.draft_delete_word_forward();
            app.draft.set_input_mode(DialogInputMode::Insert);
        }
        KeyCode::Char('w') => app.draft_word_forward(),
        KeyCode::Char('b') => app.draft_word_backward(),
        KeyCode::Char('e') => app.draft_word_end(),
        KeyCode::Char('d') => app.chord.arm('d'),
        KeyCode::Char('c') => app.chord.arm('c'),
        KeyCode::Char('x') => app.draft_delete_forward(),
        KeyCode::Char('i') => app.draft.set_input_mode(DialogInputMode::Insert),
        KeyCode::Char('I') => {
            app.draft_first_non_blank();
            app.draft.set_input_mode(DialogInputMode::Insert);
        }
        KeyCode::Char('a') => {
            app.draft_right();
            app.draft.set_input_mode(DialogInputMode::Insert);
        }
        KeyCode::Char('A') => {
            app.draft_end();
            app.draft.set_input_mode(DialogInputMode::Insert);
        }
        _ => {}
    }
}

fn handle_insert(app: &mut App, key: KeyEvent) {
    // Ctrl-C cancels the dialog from any sub-mode or overlay, like Esc from
    // Normal: the draft is discarded and the app is never quit from here.
    if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
        app.mode = Mode::Normal;
        app.draft_clear();
        app.selection.exit_edit();
        return;
    }
    if app.draft.input_mode() == DialogInputMode::Normal {
        handle_insert_normal(app, key);
        return;
    }

    // Metadata-picker overlays take precedence. Non-slash overlays fully
    // consume keys until accepted or cancelled; the slash menu intercepts
    // only its navigation keys and lets text editing flow through so the
    // filter text in the buffer keeps growing as the user types.
    let overlay = app.draft.overlay().map(|o| o.kind());
    match overlay {
        Some(OverlayKind::Calendar) => {
            handle_insert_calendar(app, key);
            return;
        }
        Some(OverlayKind::RecurrenceBuilder) => {
            handle_insert_rec_builder(app, key);
            return;
        }
        Some(OverlayKind::PriorityChooser) => {
            handle_insert_priority(app, key);
            return;
        }
        Some(OverlayKind::SlashMenu) => {
            if handle_insert_slash_menu(app, key) {
                return;
            }
            // Fall through — let the key flow into the editor so filter chars
            // can be typed/erased. We re-check the overlay invariants after.
            apply_to_draft(app, key);
            // Backspacing past the `/` closes the menu; typing more chars
            // just narrows the filter.
            app.slash_menu_revalidate();
            return;
        }
        None => {}
    }

    // Autocomplete bindings take precedence — only when the popup is visible.
    // Tab accepts; Enter falls through to save so the popup never swallows the
    // submit keystroke (e.g. when the typed token already matches an existing
    // project/context). Esc with the popup open dismisses the popup but leaves
    // Insert mode intact; a second Esc enters Normal mode (handled below).
    if app.autocomplete_visible() {
        match key.code {
            KeyCode::Tab | KeyCode::Enter => {
                app.autocomplete_accept();
                app.draft.suppress_autocomplete();
                return;
            }
            _ => {
                if handle_autocomplete_keys(app, key) {
                    return;
                }
            }
        }
    }

    match key.code {
        KeyCode::Esc => {
            app.draft.set_input_mode(DialogInputMode::Normal);
        }
        KeyCode::Up | KeyCode::Down if key.modifiers.is_empty() => {
            app.draft_row_step(key.code == KeyCode::Down);
        }
        KeyCode::Enter => submit_task_draft(app),
        _ => {
            let before = app.draft.text().len();
            let effect = apply_to_draft(app, key);
            // `/` opens the slash menu; `:` after a recognised key
            // (`due` / `t` / `rec`) opens the matching picker directly. Both
            // detections run post-insert so they inspect what actually
            // landed in the buffer.
            if effect == DraftEffect::TextChanged && app.draft.text().len() > before {
                match key.code {
                    KeyCode::Char('/') => app.maybe_open_slash_menu(),
                    KeyCode::Char(':') => app.maybe_open_kv_overlay(),
                    _ => {}
                }
            }
        }
    }
}

/// Slash-menu key handler. Returns `true` when the key was consumed by the
/// menu (navigation, accept, dismiss); `false` when the key should fall
/// through to text editing so filter chars are typed into the buffer.
fn handle_insert_slash_menu(app: &mut App, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Up => {
            app.slash_step(false);
            true
        }
        KeyCode::Down => {
            app.slash_step(true);
            true
        }
        KeyCode::Char('n') if ctrl => {
            app.slash_step(true);
            true
        }
        KeyCode::Char('p') if ctrl => {
            app.slash_step(false);
            true
        }
        KeyCode::Tab | KeyCode::Enter => {
            app.slash_accept();
            true
        }
        KeyCode::Esc => {
            app.slash_cancel();
            true
        }
        _ => false,
    }
}

fn handle_insert_calendar(app: &mut App, key: KeyEvent) {
    // In auto-trigger mode (anchor set): digit, dash, and backspace are
    // forwarded to the draft buffer so the user can type the date directly.
    // The calendar grid tracks the typed date as it becomes valid.
    if app.calendar_state().is_some_and(|s| s.anchor.is_some()) {
        let is_date_char = matches!(key.code, KeyCode::Char(c) if c.is_ascii_digit() || c == '-');
        if is_date_char || matches!(key.code, KeyCode::Backspace) {
            apply_to_draft(app, key);
            app.calendar_sync_from_draft();
            return;
        }
    }
    match key.code {
        KeyCode::Char('h') | KeyCode::Left => app.calendar_move(-1, 0),
        KeyCode::Char('l') | KeyCode::Right => app.calendar_move(1, 0),
        KeyCode::Char('k') | KeyCode::Up => app.calendar_move(0, -1),
        KeyCode::Char('j') | KeyCode::Down => app.calendar_move(0, 1),
        KeyCode::Char('t') => app.calendar_set_relative(0),
        KeyCode::Char('T') => app.calendar_set_relative(1),
        KeyCode::Char('w') => app.calendar_move(0, 1),
        KeyCode::Char('W') => app.calendar_move(0, -1),
        KeyCode::Char('m') => app.calendar_add_months(1),
        KeyCode::Char('M') => app.calendar_add_months(-1),
        KeyCode::Char('x') => app.calendar_clear(),
        KeyCode::Enter => app.calendar_accept(),
        KeyCode::Esc => app.calendar_cancel(),
        _ => {}
    }
}

fn handle_insert_rec_builder(app: &mut App, key: KeyEvent) {
    if let Some(action) = app.keybinds.recurrence_action(key) {
        apply_rec_action(app, action);
    }
}

fn apply_rec_action(app: &mut App, action: RecAction) {
    match action {
        RecAction::FocusNext => app.recurrence_focus(1),
        RecAction::FocusPrev => app.recurrence_focus(-1),
        RecAction::ValueNext => app.recurrence_adjust(1),
        RecAction::ValuePrev => app.recurrence_adjust(-1),
        RecAction::Accept => app.recurrence_accept(),
        RecAction::Cancel => app.recurrence_cancel(),
    }
}

fn handle_insert_priority(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => app.priority_step(true),
        KeyCode::Char('k') | KeyCode::Up => app.priority_step(false),
        KeyCode::Enter => app.priority_accept(),
        KeyCode::Esc => app.priority_cancel(),
        _ => {}
    }
}

fn handle_search(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.draft_clear();
            app.clear_search();
        }
        KeyCode::Enter => {
            app.mode = Mode::Normal;
            app.cursor = 0;
        }
        _ => {
            if apply_to_draft(app, key) == DraftEffect::TextChanged {
                app.set_search(app.draft.text().to_string());
            }
        }
    }
}

/// Rows `Ctrl-d` / `Ctrl-u` / `PageDown` / `PageUp` move the help overlay.
const HELP_PAGE: u16 = 10;

fn handle_help(app: &mut App, key: KeyEvent) {
    if is_exit_key(key) || matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
        app.mode = Mode::Normal;
        return;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let row = app.help_scroll();
    // Overshooting is fine: the renderer clamps to the last full page.
    let row = match key.code {
        KeyCode::Char('j') | KeyCode::Down => row.saturating_add(1),
        KeyCode::Char('k') | KeyCode::Up => row.saturating_sub(1),
        KeyCode::Char('d') if ctrl => row.saturating_add(HELP_PAGE),
        KeyCode::Char('u') if ctrl => row.saturating_sub(HELP_PAGE),
        KeyCode::PageDown => row.saturating_add(HELP_PAGE),
        KeyCode::PageUp => row.saturating_sub(HELP_PAGE),
        KeyCode::Char('g') | KeyCode::Home => 0,
        KeyCode::Char('G') | KeyCode::End => u16::MAX,
        _ => return,
    };
    app.set_help_scroll(row);
}

fn handle_settings(app: &mut App, key: KeyEvent) {
    if is_exit_key(key) {
        app.mode = Mode::Normal;
        return;
    }

    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    // The settings screen scrolls on short terminals, sharing the help
    // overlay's offset (the renderer clamps overshoots).
    let row = app.help_scroll();
    match key.code {
        KeyCode::Esc | KeyCode::Char(',') => app.mode = Mode::Normal,
        KeyCode::Char('T') => apply_action(app, Action::CycleTheme),
        KeyCode::Char('D') => apply_action(app, Action::CycleDensity),
        KeyCode::Char('L') => apply_action(app, Action::ToggleLineNum),
        KeyCode::Char('[') => apply_action(app, Action::ToggleLeftPane),
        KeyCode::Char(']') => apply_action(app, Action::ToggleRightPane),
        KeyCode::Char('H') => apply_action(app, Action::ToggleShowDone),
        KeyCode::Char('F') => apply_action(app, Action::ToggleShowFuture),
        KeyCode::Char('B') => apply_action(app, Action::ToggleShowBlocked),
        KeyCode::Char('R') => apply_action(app, Action::ToggleRelativeDates),
        KeyCode::Char('S') => apply_action(app, Action::CycleSort),
        KeyCode::Char('f') => app.chord.arm('f'),
        KeyCode::Char('g') if app.chord.consume('f') => app.enter_pick_grouping(),
        KeyCode::Char('j') | KeyCode::Down => app.set_help_scroll(row.saturating_add(1)),
        KeyCode::Char('k') | KeyCode::Up => app.set_help_scroll(row.saturating_sub(1)),
        KeyCode::Char('d') if ctrl => app.set_help_scroll(row.saturating_add(HELP_PAGE)),
        KeyCode::Char('u') if ctrl => app.set_help_scroll(row.saturating_sub(HELP_PAGE)),
        KeyCode::PageDown => app.set_help_scroll(row.saturating_add(HELP_PAGE)),
        KeyCode::PageUp => app.set_help_scroll(row.saturating_sub(HELP_PAGE)),
        KeyCode::Char('g') | KeyCode::Home => app.set_help_scroll(0),
        KeyCode::Char('G') | KeyCode::End => app.set_help_scroll(u16::MAX),
        _ => {}
    }
}

fn handle_pick_grouping(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => app.pick_grouping_step(true),
        KeyCode::Char('k') | KeyCode::Up => app.pick_grouping_step(false),
        KeyCode::Enter => app.pick_grouping_accept(),
        KeyCode::Esc => app.pick_grouping_cancel(),
        _ => {}
    }
}

fn handle_pick_link(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => app.pick_link_step(true),
        KeyCode::Char('k') | KeyCode::Up => app.pick_link_step(false),
        KeyCode::Char(c @ '1'..='9') => app.pick_link_open(usize::from(c as u8 - b'1')),
        KeyCode::Enter => app.pick_link_accept(),
        KeyCode::Esc => app.pick_link_cancel(),
        _ => {}
    }
}

fn handle_pick(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => app.pick_step(true),
        KeyCode::Char('k') | KeyCode::Up => app.pick_step(false),
        // Renaming rewrites todo.txt; done.txt stays read-only.
        KeyCode::Char('r') if app.view() == View::Archive => app.flash("read-only in archive"),
        KeyCode::Char('J') if app.mode == Mode::PickDueDate => app.pick_due_jump(true),
        KeyCode::Char('K') if app.mode == Mode::PickDueDate => app.pick_due_jump(false),
        KeyCode::Char('r') => match app.mode {
            Mode::PickProject => app.begin_rename_project(),
            Mode::PickContext => app.begin_rename_context(),
            _ => {}
        },
        KeyCode::Char(' ') => app.pick_toggle(),
        KeyCode::Enter => app.pick_accept(),
        KeyCode::Esc => app.pick_cancel(),
        _ => {}
    }
}

fn handle_pick_theme(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down | KeyCode::Char('T') => app.pick_theme_step(true),
        KeyCode::Char('k') | KeyCode::Up => app.pick_theme_step(false),
        KeyCode::Enter => app.pick_theme_accept(),
        KeyCode::Esc => app.pick_theme_cancel(),
        _ => {}
    }
}

fn handle_command_palette(app: &mut App, key: KeyEvent) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    // List navigation. Plain j/k must type into the search box — the user
    // might be searching for "jump" — so navigation goes via arrows or
    // Ctrl-N/Ctrl-P (matches the autocomplete popup in handle_insert).
    match key.code {
        KeyCode::Esc => {
            app.mode = app.command_palette.take_prior();
            app.draft_clear();
            return;
        }
        KeyCode::Enter => {
            let chosen = app.command_palette.current_action();
            // Restore the prior mode (Normal or Visual) *before* dispatching
            // so visual-aware actions (ToggleComplete, Delete, ToggleSelected)
            // see the selection. The dispatched action may then set its own
            // mode (BeginAdd → Insert, etc.); we don't stomp it after.
            app.mode = app.command_palette.take_prior();
            app.draft_clear();
            if let Some(action) = chosen {
                apply_action(app, action);
            }
            return;
        }
        KeyCode::Down => {
            app.command_palette.step(1);
            return;
        }
        KeyCode::Up => {
            app.command_palette.step(-1);
            return;
        }
        KeyCode::Char('n') if ctrl => {
            app.command_palette.step(1);
            return;
        }
        KeyCode::Char('p') if ctrl => {
            app.command_palette.step(-1);
            return;
        }
        _ => {}
    }
    if apply_to_draft(app, key) == DraftEffect::TextChanged {
        // `refresh` resets the cursor when the needle actually changes; a
        // same-needle call (e.g. typed-and-deleted character) is a no-op.
        app.command_palette.refresh(app.draft.text());
    }
}

fn handle_autocomplete_keys(app: &mut App, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Up => {
            app.autocomplete_step(false);
            true
        }
        KeyCode::Down => {
            app.autocomplete_step(true);
            true
        }
        KeyCode::Char('n') if ctrl => {
            app.autocomplete_step(true);
            true
        }
        KeyCode::Char('p') if ctrl => {
            app.autocomplete_step(false);
            true
        }
        KeyCode::Esc => {
            app.draft.suppress_autocomplete();
            true
        }
        _ => false,
    }
}

fn handle_prompt(app: &mut App, key: KeyEvent) {
    if app.autocomplete_visible() {
        match key.code {
            KeyCode::Tab => {
                app.autocomplete_accept();
                return;
            }
            _ => {
                if handle_autocomplete_keys(app, key) {
                    return;
                }
            }
        }
    }

    match key.code {
        KeyCode::Esc => app.close_prompt(),
        KeyCode::Enter => {
            // The status prompt doubles as a picker: Enter takes the
            // highlighted column, unless the draft is still empty and the
            // highlight was never moved, which clears the tag instead.
            if app.mode == Mode::PromptStatus
                && app.autocomplete_visible()
                && (!app.draft.text().is_empty() || app.draft.autocomplete_index() > 0)
            {
                app.autocomplete_accept();
            }
            let prev_mode = app.mode;
            let value = app.draft.text().to_string();
            // Back to the mode the prompt came from first, so a prompt
            // opened from Visual sees (and edits) the selection.
            app.close_prompt();
            let bulk = app.bulk_active();
            match prev_mode {
                Mode::PromptProject if bulk => app.toggle_project_on_selected(&value),
                Mode::PromptProject => app.toggle_project_on_current(&value),
                Mode::PromptContext if bulk => app.toggle_context_on_selected(&value),
                Mode::PromptContext => app.toggle_context_on_current(&value),
                Mode::PromptSaveFilter => app.save_current_filter_as(&value),
                Mode::PromptRenameProject => app.rename_current_project_as(&value),
                Mode::PromptRenameContext => app.rename_current_context_as(&value),
                Mode::PromptGithub if bulk => app.add_github_issue_to_selected(&value),
                Mode::PromptGithub => app.add_github_issue_to_current(&value),
                Mode::PromptStatus => app.set_status_from_prompt(&value),
                _ => {}
            }
        }
        _ => {
            apply_to_draft(app, key);
        }
    }
}

// `Action` lives in `tuxedo::action` (see `src/action.rs`). Keeping it in the
// library lets the command palette enumerate every variant without pulling
// main.rs into the dependency graph.

/// Map a single keystroke to an `Action`. Returns `None` when the keystroke
/// is the *first* press of a chord (e.g. `g` of `gg`) or unknown — in both
/// cases there is no immediate behavior to apply.
///
/// Mutates the chord state because chord progress is part of interpreting
/// the key, not a separate concern.
fn resolve_normal_key(app: &mut App, key: KeyEvent) -> Option<Action> {
    app.keybinds
        .resolve_action(key, &mut app.chord, &mut app.count)
}

fn apply_action(app: &mut App, action: Action) {
    // Archive view is read-only with two exceptions: `x` un-archives the
    // row at the cursor, `dd` permanently removes it from done.txt. Other
    // mutating actions flash a hint and abort. Navigation, view-switch,
    // `/` search, `fp`/`fc`/`fm`/`fd` pickers (over done.txt's own tasks),
    // theme/density/layout toggles, and overlays (help/settings) fall
    // through to the normal handler below.
    if app.view() == View::Archive {
        match action {
            Action::ToggleComplete => {
                if let Some(idx) = app.cur_abs() {
                    app.unarchive(idx);
                }
                return;
            }
            Action::Delete => {
                if let Some(idx) = app.cur_abs() {
                    app.archive_delete(idx);
                }
                return;
            }
            Action::BeginAdd
            | Action::AddSubtask
            | Action::BeginEdit
            | Action::BeginEditInsert
            | Action::LaunchEditor
            | Action::CyclePriority
            | Action::MoveTaskDown
            | Action::MoveTaskUp
            | Action::ToggleVisual
            | Action::ToggleSelected
            | Action::BeginPromptProject
            | Action::BeginPromptContext
            | Action::StatusNext
            | Action::StatusPrev
            | Action::BeginPromptStatus
            | Action::PickSavedFilter
            | Action::SaveCurrentFilter
            | Action::CycleSort
            | Action::PickGrouping
            | Action::ToggleGroup
            | Action::ToggleShowDone
            | Action::ToggleShowFuture
            | Action::ToggleShowBlocked
            | Action::Undo
            | Action::Redo
            | Action::RepeatLast
            | Action::Reschedule
            | Action::BeginPromptGithub => {
                app.flash("read-only in archive");
                return;
            }
            _ => {}
        }
    }
    // Calendar view has no task cursor: anything that targets "the current
    // task" or the `/`-search (which the grid ignores) would act on rows the
    // user can't see. Enter filters the list to the selected day instead.
    if app.view() == View::Calendar
        && matches!(
            action,
            Action::AddSubtask
                | Action::BeginEdit
                | Action::BeginEditInsert
                | Action::LaunchEditor
                | Action::ToggleComplete
                | Action::Delete
                | Action::Reschedule
                | Action::CyclePriority
                | Action::MoveTaskDown
                | Action::MoveTaskUp
                | Action::ToggleVisual
                | Action::ToggleSelected
                | Action::BeginSearch
                | Action::PickSavedFilter
                | Action::SaveCurrentFilter
                | Action::PickGrouping
                | Action::ToggleGroup
                | Action::BeginPromptProject
                | Action::BeginPromptContext
                | Action::BeginPromptGithub
                | Action::CopyLine
                | Action::CopyBody
                | Action::OpenNote
                | Action::OpenLink
                | Action::RepeatLast
                | Action::PickDueDate
                | Action::StatusNext
                | Action::StatusPrev
                | Action::BeginPromptStatus
        )
    {
        app.flash("not in calendar · Enter lists the day");
        return;
    }
    let len = app.rows().len();
    match action {
        Action::Quit => app.should_quit = true,
        Action::CursorDown => {
            if len > 0 {
                app.cursor = (app.cursor + app.count.take().unwrap_or(1) as usize).min(len - 1);
            }
        }
        Action::CursorUp => {
            app.cursor = app
                .cursor
                .saturating_sub(app.count.take().unwrap_or(1) as usize)
        }
        Action::CursorTop => {
            // `0` is skipped (same as plain `gg`), matching vim. A count
            // beyond the list length clamps to the last item instead of
            // going out of bounds; on an empty list it just stays at 0.
            let n = app.count.take().unwrap_or(0) as usize;
            app.cursor = if n == 0 || len == 0 {
                0
            } else {
                (n - 1).min(len - 1)
            };
        }
        Action::CursorBottom => {
            if len > 0 {
                // skipping on '0' is acceptable as it's the same in vim
                let n = app.count.take().unwrap_or(0) as usize;
                if n != 0 && n < len {
                    app.cursor = n - 1;
                } else {
                    app.cursor = len - 1;
                }
            }
        }
        Action::HalfPageDown => {
            app.cursor = (app.cursor + 10).min(len.saturating_sub(1));
        }
        Action::HalfPageUp => app.cursor = app.cursor.saturating_sub(10),
        Action::BeginAdd => {
            app.mode = Mode::Insert;
            // Seed from the active filter: a task added under `+work` almost
            // always belongs to it, and without the tag it drops out of the
            // view the moment it saves. The cursor parks after the seed, so
            // an unwanted tag is a backspace away.
            let seed = app.filter().tag_seed();
            app.draft_set_insert(seed);
            app.selection.exit_edit();
        }
        Action::AddSubtask => {
            if let Some(parent) = app.cur_abs()
                && let Some(parent_raw) = app.task_raw(parent)
            {
                app.mode = Mode::Insert;
                // Seeded like `n`; the `p:` link is added on save.
                let seed = app.filter().tag_seed();
                app.draft_set_insert(seed);
                app.selection.enter_add_subtask(parent, parent_raw);
            }
        }
        Action::BeginEdit => {
            if let Some(abs) = app.cur_abs()
                && let Some(raw) = app.task_raw(abs)
            {
                app.selection.enter_edit(abs, raw.clone());
                app.draft_set(raw);
                app.mode = Mode::Insert;
            }
        }
        Action::BeginEditInsert => {
            if let Some(abs) = app.cur_abs()
                && let Some(raw) = app.task_raw(abs)
            {
                app.selection.enter_edit(abs, raw.clone());
                app.draft_set_insert(raw);
                app.mode = Mode::Insert;
            }
        }
        Action::ToggleComplete => {
            if app.mode == Mode::Visual && !app.selection.is_empty() {
                app.complete_selected();
            } else if let Some(abs) = app.cur_abs() {
                app.toggle_complete(abs);
            }
        }
        Action::Delete => {
            if app.mode == Mode::Visual && !app.selection.is_empty() {
                app.delete_selected();
            } else if let Some(abs) = app.cur_abs() {
                app.delete(abs);
            }
        }
        Action::CyclePriority => {
            if app.bulk_active() {
                app.cycle_priority_selected();
            } else if let Some(abs) = app.cur_abs() {
                app.cycle_priority(abs);
            }
        }
        Action::MoveTaskDown => app.move_tasks(true),
        Action::MoveTaskUp => app.move_tasks(false),
        Action::BeginSearch => {
            app.mode = Mode::Search;
            app.draft_clear();
            app.clear_search();
        }
        Action::OpenHelp => {
            app.set_help_scroll(0);
            app.mode = Mode::Help;
        }
        Action::OpenSettings => {
            app.set_help_scroll(0);
            app.mode = Mode::Settings;
        }
        Action::OpenCommandPalette => {
            // Snapshot the current mode (Normal or Visual) so cancel/run
            // can restore it — otherwise opening the palette from Visual
            // and cancelling silently exits Visual.
            let prior = app.mode;
            app.command_palette.open(prior);
            app.mode = Mode::CommandPalette;
            app.draft_clear();
        }
        Action::Undo => app.undo(),
        Action::Redo => app.redo(),
        Action::RepeatLast => app.repeat_last(),
        Action::ToggleVisual => {
            app.mode = if app.mode == Mode::Visual {
                Mode::Normal
            } else {
                Mode::Visual
            };
        }
        Action::ToggleSelected => {
            if app.mode == Mode::Visual
                && let Some(abs) = app.cur_abs()
            {
                app.selection.toggle(abs);
            }
        }
        Action::GoList => app.set_view(View::List),
        Action::ToggleArchiveView => {
            let next = if app.view() == View::Archive {
                View::List
            } else {
                View::Archive
            };
            app.set_view(next);
        }
        Action::ToggleCalendarView => app.toggle_calendar_view(),
        Action::ArchiveCompleted => {
            if app.view() == View::Archive {
                app.flash("already in archive");
            } else if app.has_completed_tasks() {
                app.archive_completed();
            } else {
                app.flash("no completed tasks to archive");
            }
        }
        Action::ArmF => app.chord.arm('f'),
        Action::PickProject => app.enter_pick_project(),
        Action::PickContext => app.enter_pick_context(),
        Action::PickStatus => app.enter_pick_status(),
        Action::StatusNext => app.step_status(true),
        Action::StatusPrev => app.step_status(false),
        Action::BeginPromptStatus => app.open_prompt(Mode::PromptStatus),
        Action::PickDueDate => app.enter_pick_due(),
        Action::PickSavedFilter => app.enter_pick_saved(),
        Action::SaveCurrentFilter => {
            if app.filter().search.is_empty() {
                app.flash("no active search to save");
            } else {
                app.mode = Mode::PromptSaveFilter;
                app.draft_clear();
            }
        }
        Action::CycleSort => app.cycle_sort(),
        Action::PickGrouping => app.enter_pick_grouping(),
        Action::ToggleGroup => app.toggle_group(),
        Action::BeginPromptProject => app.open_prompt(Mode::PromptProject),
        Action::BeginPromptContext => app.open_prompt(Mode::PromptContext),
        Action::ToggleLeftPane => {
            app.prefs.toggle_left();
            app.save_prefs();
        }
        Action::ToggleRightPane => {
            app.prefs.toggle_right();
            app.save_prefs();
        }
        Action::CycleTheme => app.cycle_theme(),
        Action::CycleDensity => app.cycle_density(),
        Action::ToggleLineNum => {
            app.prefs.toggle_line_num();
            app.save_prefs();
        }
        Action::ToggleRelativeDates => {
            app.prefs.toggle_relative_dates();
            app.save_prefs();
        }
        Action::ToggleShowDone => {
            app.prefs.toggle_show_done();
            app.cursor = 0;
            app.recompute_visible();
            app.save_prefs();
        }
        Action::ToggleShowFuture => {
            app.prefs.toggle_show_future();
            app.cursor = 0;
            app.recompute_visible();
            app.save_prefs();
        }
        Action::ToggleShowBlocked => {
            app.prefs.toggle_show_blocked();
            app.cursor = 0;
            app.recompute_visible();
            app.save_prefs();
        }
        Action::CopyLine => copy_current_task(app, false),
        Action::CopyBody => copy_current_task(app, true),
        Action::OpenNote => app.open_note_for_current(),
        Action::OpenShare => match app.ensure_share_started() {
            Ok(_) => {
                app.mode = Mode::Share;
            }
            Err(e) => app.flash(format!("share unavailable: {e}")),
        },
        Action::OpenThemePicker => {
            if theme::all().len() <= 1 {
                app.flash("only one theme");
            } else {
                app.enter_pick_theme();
            }
        }
        Action::EscapeStack => {
            let has_pc = !app.filter().projects.is_empty() || !app.filter().contexts.is_empty();
            let has_search = !app.filter().search.is_empty();
            if has_pc {
                app.set_project_filter(None);
                app.set_context_filter(None);
            } else if has_search {
                app.draft_clear();
                app.clear_search();
            } else if !app.selection.is_empty() {
                app.selection.clear();
            } else if app.mode == Mode::Visual {
                app.mode = Mode::Normal;
            } else if app.view() != View::List {
                app.set_view(View::List);
            }
        }
        // Opens to insert mode just like i/e but with the calendar open and the cursor on the calendar
        // If there is a due date, the cursor begins on the current due date
        // If there is no due date, the cursor begins on today
        // Enter/escape takes the user back to insert mode on the task
        // In Visual with a selection, the calendar sets `due:` on every
        // selected task instead.
        Action::Reschedule => {
            if app.bulk_active() {
                app.begin_reschedule_selected();
            } else if let Some(abs) = app.cur_abs()
                && let Some(raw) = app.task_raw(abs)
            {
                app.selection.enter_edit(abs, raw.clone());
                app.draft_set_insert(raw);
                app.mode = Mode::Insert;
                app.open_calendar(CalendarTarget::Due);
            }
        }
        Action::ChangeWeekStart => {
            app.toggle_week_start_date();
            app.recompute_visible();
        }
        Action::OpenLink => app.open_link_for_current(),
        Action::BeginPromptGithub => app.open_prompt(Mode::PromptGithub),
        Action::LaunchEditor => {
            if let Some(idx) = app.cur_abs()
                && let Some(raw) = app.task_raw(idx)
            {
                app.start_editor_edit(idx, raw);
            }
        }
        Action::EditFile => app.queue_editor_path(app.file_path.clone()),
    }
}

fn handle_normal(app: &mut App, key: KeyEvent) {
    if app.view() == View::Calendar && app.chord.active().is_none() && handle_calendar(app, key) {
        app.count.clear();
        return;
    }
    if let Some(action) = resolve_normal_key(app, key) {
        // A resolved key either completed the pending chord or cancelled it
        // (e.g. `f` then Esc), so the prefix and its key hints go away.
        // `ArmF` re-arms `f` in `apply_action`.
        app.chord.clear();
        apply_action(app, action);
        // A count applies only to the action it prefixes (e.g. `3x` must
        // not leave a pending 3 for a later `j`).
        app.count.clear();
    }
    app.clamp_cursor();
}

/// Calendar-view motions. Fixed keys (not rebindable): the grid owns
/// h/j/k/l and arrows, so `l` moves right instead of returning to the list.
/// A count prefix repeats the motion (`3j` = three weeks). Returns `false`
/// for any other key so global actions (`?`, `:`, `H`, `C`, `q`, …) still
/// resolve through the normal bindings.
fn handle_calendar(app: &mut App, key: KeyEvent) -> bool {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return false;
    }
    let n = i64::from(app.count.active().unwrap_or(1).max(1));
    match key.code {
        KeyCode::Char('h') | KeyCode::Left => app.calendar_move_days(-n),
        KeyCode::Char('l') | KeyCode::Right => app.calendar_move_days(n),
        KeyCode::Char('k') | KeyCode::Up => app.calendar_move_days(-7 * n),
        KeyCode::Char('j') | KeyCode::Down => app.calendar_move_days(7 * n),
        KeyCode::Char('<') | KeyCode::PageUp => app.calendar_move_months(-(n as i32)),
        KeyCode::Char('>') | KeyCode::PageDown => app.calendar_move_months(n as i32),
        KeyCode::Char('t') => app.calendar_go_today(),
        KeyCode::Enter => app.calendar_filter_selected_day(),
        KeyCode::Esc => app.set_view(View::List),
        _ => return false,
    }
    true
}

fn copy_current_task(app: &mut App, body_only: bool) {
    let multi = app.view() == View::List && app.mode == Mode::Visual && !app.selection.is_empty();
    let count = if multi { app.selection.len() } else { 1 };
    let Some(payload) = copy_payload(app, body_only) else {
        if multi {
            app.flash("selection includes hidden tasks");
        }
        return;
    };
    match clipboard::copy(&payload) {
        Ok(()) => app.flash(match (body_only, count) {
            (false, 1) => "copied".into(),
            (true, 1) => "copied (body)".into(),
            (false, count) => format!("copied {count}"),
            (true, count) => format!("copied {count} (body)"),
        }),
        Err(e) => app.flash(format!("copy failed: {e}")),
    }
}

fn copy_payload(app: &App, body_only: bool) -> Option<String> {
    let format = |raw: &str| {
        if body_only {
            todo::body_only(raw)
        } else {
            raw.to_string()
        }
    };
    if app.view() == View::List && app.mode == Mode::Visual && !app.selection.is_empty() {
        let lines: Vec<_> = app
            .rows()
            .iter()
            .filter_map(|row| match row {
                Row::Task(abs) if app.selection.is_selected(*abs) => {
                    Some(format(&app.tasks()[*abs].raw))
                }
                _ => None,
            })
            .collect();
        return (lines.len() == app.selection.len()).then(|| lines.join("\n"));
    }
    app.cur_task().map(|task| format(&task.raw))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use chrono::NaiveDate;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tuxedo::app::{Density, GroupKey, Sort};
    use tuxedo::config::Config;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn alt(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
    }

    fn resolve(app: &mut App, key: KeyEvent) -> Option<Action> {
        resolve_normal_key(app, key)
    }

    fn task_lines(app: &App) -> Vec<&str> {
        app.tasks().iter().map(|task| task.raw.as_str()).collect()
    }

    fn mktempcfg(basename: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("tuxedo-{basename}-{}-{n}.txt", std::process::id(),))
    }

    fn welcome_app(name: &str) -> (App, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "tuxedo-welcome-{name}-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut app = App::new(
            path.clone(),
            String::new(),
            "2026-05-07".into(),
            Config::default(),
        );
        app.config_path = Some(mktempcfg("welcome-config"));
        app.mode = Mode::Welcome;
        (app, path)
    }

    #[test]
    fn welcome_c_creates_cwd_file_and_enters_normal() {
        let (mut app, path) = welcome_app("c");
        assert!(!path.exists(), "precondition: file must not exist yet");
        handle_welcome(&mut app, key('c'));
        assert!(path.exists(), "`c` must create the target file");
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.file_path, path, "`c` keeps the cwd target path");
        assert!(!app.should_quit);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn welcome_s_opens_sample_and_enters_normal() {
        let (mut app, path) = welcome_app("s");
        handle_welcome(&mut app, key('s'));
        assert_eq!(app.mode, Mode::Normal);
        assert_ne!(app.file_path, path, "`s` rebinds away from the cwd target");
        assert!(
            app.file_path.ends_with("tuxedo-sample.txt"),
            "`s` opens the bundled sample, got {:?}",
            app.file_path
        );
        assert!(!app.tasks().is_empty(), "sample must load tasks");
        assert!(!path.exists(), "`s` must not create the cwd file");
    }

    #[test]
    fn welcome_q_and_esc_quit_without_creating_anything() {
        let (mut app, path) = welcome_app("q");
        handle_welcome(&mut app, key('q'));
        assert!(app.should_quit, "`q` must quit");
        assert!(!path.exists(), "`q` must not create a file");

        let (mut app, path) = welcome_app("esc");
        handle_welcome(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.should_quit, "Esc must quit");
        assert!(!path.exists(), "Esc must not create a file");
    }

    #[test]
    fn grouping_picker_opens_from_list_and_settings_and_returns_there() {
        let mut app = build_app();
        handle_key(&mut app, key('f'));
        handle_key(&mut app, key('g'));
        assert_eq!(app.mode, Mode::PickGrouping);
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.mode, Mode::Normal);

        app.mode = Mode::Settings;
        handle_settings(&mut app, key('f'));
        handle_settings(&mut app, key('g'));
        assert_eq!(app.mode, Mode::PickGrouping);
        handle_key(&mut app, key('j'));
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.mode, Mode::Settings);
        assert_eq!(app.prefs.group_by, tuxedo::app::GroupBy::None);
    }

    #[test]
    fn za_chord_folds_and_unfolds_the_current_group() {
        let mut app = build_app_with_archive("(A) a1\n(A) a2\n(B) b1\n", None);
        handle_key(&mut app, key('z'));
        handle_key(&mut app, key('a'));
        assert_eq!(app.rows().len(), 2, "group A folded to one row");
        assert_eq!(app.view(), View::List, "`a` after `z` is not archive view");
        handle_key(&mut app, key('j'));
        assert_eq!(app.cur_abs(), Some(2));
        handle_key(&mut app, key('k'));
        handle_key(&mut app, key('z'));
        handle_key(&mut app, key('a'));
        assert_eq!(app.rows().len(), 3);
        // Enter stays unbound in the task list.
        assert_eq!(
            resolve(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None
        );
    }

    #[test]
    fn settings_hinted_keys_apply_and_dialog_stays_open() {
        let mut app = build_app();
        app.mode = Mode::Settings;

        let theme_before = app.prefs.theme_idx();
        handle_settings(&mut app, key('T'));
        assert_ne!(
            app.prefs.theme_idx(),
            theme_before,
            "`T` must cycle the theme, per the settings screen's own hint"
        );
        assert_eq!(
            app.mode,
            Mode::Settings,
            "adjusting a setting must not close the dialog"
        );

        let show_done_before = app.prefs.show_done;
        handle_settings(&mut app, key('H'));
        assert_ne!(
            app.prefs.show_done, show_done_before,
            "`H` must toggle show-done, per the settings screen's own hint"
        );
        assert_eq!(app.mode, Mode::Settings);

        handle_settings(&mut app, key('q'));
        assert_eq!(app.mode, Mode::Normal, "`q` must still close the dialog");
    }

    #[test]
    fn cycle_prefs_persist_to_config_path() {
        let path = mktempcfg("prefs-save");
        let _ = std::fs::remove_file(&path);

        let mut app = build_app();
        app.config_path = Some(path.clone());

        app.cycle_density();
        app.cycle_sort();
        // cycle_theme() also exercised for parity — no dedicated App-level
        // wrapper test exists for it today either.
        app.cycle_theme();

        let saved = Config::load_from(&path);
        assert_eq!(saved.density, Some(app.prefs.density));
        assert_eq!(saved.sort, Some(app.prefs.sort));
        assert_eq!(saved.theme.as_deref(), Some(app.theme().name));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pick_theme_t_cycles_like_j_and_esc_still_cancels() {
        let mut app = build_app();
        app.enter_pick_theme();
        assert_eq!(app.mode, Mode::PickTheme);

        let orig = app.prefs.theme_idx();
        handle_pick_theme(&mut app, key('T'));
        assert_ne!(
            app.prefs.theme_idx(),
            orig,
            "`T` must step to the next theme, same as `j`, not just close the dialog"
        );
        assert_eq!(app.mode, Mode::PickTheme, "`T` must not close the dialog");

        handle_pick_theme(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(
            app.prefs.theme_idx(),
            orig,
            "Esc must still revert to the theme active when the picker opened"
        );
    }

    #[test]
    fn config_reload_is_deferred_while_pick_theme_is_open() {
        let mut app = build_app();
        app.enter_pick_theme();
        app.pick_theme_step(true);
        let previewed = app.prefs.theme_idx();

        let (tx, rx) = mpsc::channel();
        tx.send(()).expect("test channel receiver is alive");
        let rx = Some(rx);

        assert!(
            !poll_config_reload(&mut app, &rx),
            "a reload must not be applied while the picker's live preview is unsaved"
        );
        assert_eq!(
            app.prefs.theme_idx(),
            previewed,
            "the deferred reload must not clobber the in-memory preview"
        );

        app.mode = Mode::Normal;
        assert!(
            poll_config_reload(&mut app, &rx),
            "the queued signal must still be applied once the picker closes"
        );
    }

    fn build_app() -> App {
        let path = mktempcfg("bindings");
        let _ = std::fs::write(&path, "a\nb\nc\n");
        let mut app = App::new(
            path,
            "a\nb\nc\n".into(),
            "2026-05-07".into(),
            Config::default(),
        );
        // Give saves a scratch destination so tests that exercise a
        // save_prefs-triggering action (e.g. via handle_settings) never
        // fall through to the real XDG config path.
        app.config_path = Some(mktempcfg("config"));
        app
    }

    fn build_app_with_due() -> App {
        let path = mktempcfg("bindings");
        let _ = std::fs::write(&path, "Buy milk due:2026-06-30\n");
        let mut app = App::new(
            path,
            "Buy milk due:2026-06-30\n".into(),
            "2026-05-07".into(),
            Config::default(),
        );
        app.config_path = Some(mktempcfg("due-config"));
        app
    }

    #[test]
    fn disconnected_config_watcher_is_ignored() {
        let mut app = build_app();
        let (tx, rx) = mpsc::channel();
        drop(tx);
        assert!(!poll_config_reload(&mut app, &Some(rx)));
    }

    #[cfg(unix)]
    #[test]
    fn failed_link_opener_flashes_and_is_dropped() {
        let mut app = build_app();
        let mut ok = Command::new("true").spawn().expect("spawn true");
        let mut bad = Command::new("false").spawn().expect("spawn false");
        ok.wait().expect("wait true");
        bad.wait().expect("wait false");
        let mut openers = vec![ok, bad];
        assert!(reap_link_openers(&mut app, &mut openers));
        assert!(openers.is_empty(), "finished openers must be reaped");
        assert_eq!(
            app.flash_active(),
            Some(format!("couldn't open link: {LINK_OPENER} exit status: 1").as_str())
        );
    }

    #[test]
    fn hash_prompt_appends_github_tag_from_keys() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, ctrl('o')), Some(Action::OpenLink));
        handle_key(&mut app, key('#'));
        assert_eq!(app.mode, Mode::PromptGithub);
        for c in "#17".chars() {
            handle_key(&mut app, key(c));
        }
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.cur_task().map(|t| t.raw.as_str()), Some("a github:17"));
    }

    #[test]
    fn ctrl_o_on_several_links_picks_one_by_digit() {
        let raw = "read https://a.example link:https://b.example\n";
        let path = mktempcfg("links");
        let _ = std::fs::write(&path, raw);
        let mut app = App::new(path, raw.into(), "2026-05-07".into(), Config::default());
        app.config_path = Some(mktempcfg("links-config"));
        handle_key(&mut app, ctrl('o'));
        assert_eq!(app.mode, Mode::PickLink);
        handle_key(&mut app, key('3'));
        assert_eq!(app.mode, Mode::PickLink, "no third link: stay open");
        handle_key(&mut app, key('2'));
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(
            app.take_pending_link().as_deref(),
            Some("https://b.example")
        );
    }

    fn type_keys(app: &mut App, keys: &str) {
        for c in keys.chars() {
            handle_key(app, key(c));
        }
    }

    #[test]
    fn ctrl_c_cancels_the_dialog_from_every_sub_mode_without_quitting() {
        // `e` lands in Normal, `i` in Insert (typing into it), `r` with the
        // calendar overlay open, `n` adds.
        for (open, typed) in [("e", ""), ("i", "zz"), ("r", ""), ("n", "new")] {
            let mut app = build_app();
            type_keys(&mut app, open);
            type_keys(&mut app, typed);
            assert_eq!(app.mode, Mode::Insert, "`{open}` opens the dialog");
            handle_key(&mut app, ctrl('c'));
            assert_eq!(app.mode, Mode::Normal, "Ctrl-C after `{open}`");
            assert!(!app.should_quit, "Ctrl-C in the dialog must not quit");
            assert_eq!(app.draft.text(), "");
            assert!(app.draft.overlay().is_none());
            assert!(app.selection.editing().is_none());
            assert_eq!(task_lines(&app), ["a", "b", "c"], "nothing saved");
        }
    }

    #[test]
    fn editing_an_existing_tag_offers_every_tag_and_swaps_it() {
        let mut app = build_app_with_raw("call bob +work\nbuy milk +home\nplan +garden\n");
        handle_key(&mut app, key('e'));
        assert!(
            !app.autocomplete_visible(),
            "the popup stays hidden in the dialog's Normal sub-mode"
        );
        handle_key(&mut app, key('A')); // Insert at the end of `+work`
        assert_eq!(app.autocomplete_matches(), ["work", "garden", "home"]);
        handle_key(&mut app, ctrl('n'));
        handle_key(&mut app, KeyEvent::from(KeyCode::Tab));
        assert_eq!(app.draft.text(), "call bob +garden");
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(task_lines(&app)[0], "call bob +garden");

        // Cursor inside the token works too, and typing narrows again.
        handle_key(&mut app, key('e'));
        handle_key(&mut app, key('b')); // onto the `+`
        handle_key(&mut app, key('a')); // after the `+`
        // `work` is gone from the file now, so only the remaining tags show.
        assert_eq!(app.autocomplete_matches(), ["garden", "home"]);
        handle_key(&mut app, key('h'));
        assert_eq!(app.autocomplete_matches(), ["home"]);
    }

    fn build_visual_app() -> App {
        let mut app = build_app_with_raw("a\nb\nc\n");
        // Select the first two tasks.
        type_keys(&mut app, "v j ");
        assert_eq!(app.selection.len(), 2);
        app
    }

    #[test]
    fn visual_project_context_github_and_priority_hit_every_selected_task() {
        let mut app = build_visual_app();
        type_keys(&mut app, "+proj");
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.mode, Mode::Visual, "the prompt returns to Visual");
        assert_eq!(task_lines(&app), ["a +proj", "b +proj", "c"]);

        type_keys(&mut app, "chome");
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(task_lines(&app), ["a +proj @home", "b +proj @home", "c"]);
        // Every selected task has it now, so `c` again removes it from all.
        type_keys(&mut app, "chome");
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(task_lines(&app), ["a +proj", "b +proj", "c"]);

        type_keys(&mut app, "#7");
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(
            task_lines(&app),
            ["a +proj github:7", "b +proj github:7", "c"]
        );

        handle_key(&mut app, key('p'));
        assert!(app.tasks()[0].priority.is_some());
        assert_eq!(app.tasks()[0].priority, app.tasks()[1].priority);
        assert_eq!(app.tasks()[2].priority, None);

        // One undo reverts the whole bulk step.
        handle_key(&mut app, key('u'));
        assert_eq!(
            task_lines(&app),
            ["a +proj github:7", "b +proj github:7", "c"]
        );
    }

    #[test]
    fn visual_project_toggles_like_context() {
        let mut app = build_app_with_raw("a +proj\nb\nc +proj\n");
        type_keys(&mut app, "v j ");
        assert_eq!(app.selection.len(), 2);
        // Only some selected tasks have it: add it to the ones missing it.
        type_keys(&mut app, "+proj");
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(task_lines(&app), ["a +proj", "b +proj", "c +proj"]);
        // Every selected task has it: remove it from all of them, and only
        // from them.
        type_keys(&mut app, "+proj");
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(task_lines(&app), ["a", "b", "c +proj"]);
        assert_eq!(app.mode, Mode::Visual);
    }

    #[test]
    fn visual_prompt_esc_keeps_the_selection() {
        let mut app = build_visual_app();
        type_keys(&mut app, "+proj");
        handle_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.mode, Mode::Visual);
        assert_eq!(app.selection.len(), 2);
        assert_eq!(task_lines(&app), ["a", "b", "c"]);
    }

    #[test]
    fn visual_reschedule_sets_and_clears_due_on_every_selected_task() {
        let mut app = build_visual_app();
        handle_key(&mut app, key('r'));
        assert_eq!(app.mode, Mode::Insert);
        assert!(app.calendar_state().is_some_and(|s| s.bulk));
        handle_key(&mut app, key('w')); // a week from today (2026-05-07)
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.mode, Mode::Visual);
        assert_eq!(
            task_lines(&app),
            ["a due:2026-05-14", "b due:2026-05-14", "c"]
        );

        handle_key(&mut app, key('r'));
        handle_key(&mut app, key('x')); // clear
        assert_eq!(task_lines(&app), ["a", "b", "c"]);

        // Esc closes without touching anything.
        handle_key(&mut app, key('r'));
        handle_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.mode, Mode::Visual);
        assert_eq!(task_lines(&app), ["a", "b", "c"]);
    }

    #[test]
    fn picker_space_selects_several_projects_then_n_seeds_and_esc_clears() {
        let mut app = build_app_with_raw("a +x\nb +y\nc +z\n");
        type_keys(&mut app, "fp"); // previews +x (cursor task)
        type_keys(&mut app, " j"); // pin +x, preview +y
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.filter().projects, ["x", "y"]);
        assert_eq!(app.visible_indices(), [0, 1]);

        handle_key(&mut app, key('n'));
        assert_eq!(app.draft.text(), "+x +y ");
        handle_key(&mut app, ctrl('c'));

        handle_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(app.filter().projects.is_empty(), "Esc clears every project");
    }

    #[test]
    fn dot_repeats_project_prompt_on_next_task() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, key('.')), Some(Action::RepeatLast));
        handle_key(&mut app, key('+'));
        for c in "work".chars() {
            handle_key(&mut app, key(c));
        }
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        handle_key(&mut app, key('j'));
        handle_key(&mut app, key('.'));
        assert_eq!(task_lines(&app), ["a +work", "b +work", "c"]);
        assert_eq!(app.flash_active(), Some("+work"));
    }

    #[test]
    fn dot_is_read_only_in_archive() {
        let mut app = build_app();
        handle_key(&mut app, key('x'));
        handle_key(&mut app, key('a'));
        handle_key(&mut app, key('.'));
        assert_eq!(app.flash_active(), Some("read-only in archive"));
    }

    #[test]
    fn plain_keys_resolve_to_their_actions() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, key('q')), Some(Action::Quit));
        assert_eq!(resolve(&mut app, key('j')), Some(Action::CursorDown),);
        assert_eq!(resolve(&mut app, key('J')), Some(Action::MoveTaskDown),);
        assert_eq!(resolve(&mut app, key('K')), Some(Action::MoveTaskUp),);
        assert_eq!(resolve(&mut app, key('?')), Some(Action::OpenHelp));
        assert_eq!(resolve(&mut app, ctrl('d')), Some(Action::HalfPageDown),);
        assert_eq!(resolve(&mut app, key('n')), Some(Action::BeginAdd),);
        assert_eq!(resolve(&mut app, key('a')), Some(Action::ToggleArchiveView),);
        assert_eq!(resolve(&mut app, key('A')), Some(Action::ArchiveCompleted),);
        assert_eq!(resolve(&mut app, key('S')), Some(Action::CycleSort),);
    }

    #[test]
    fn custom_keybinds_override_builtins() {
        let mut app = build_app();
        app.keybinds = KeyBindings::parse("[normal]\nopen_help = \"q\"\n");
        assert_eq!(
            resolve_normal_key(&mut app, key('q')),
            Some(Action::OpenHelp)
        );
        assert_eq!(
            resolve_normal_key(&mut app, ctrl('d')),
            Some(Action::HalfPageDown),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('n')),
            Some(Action::BeginAdd),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('r')),
            Some(Action::Reschedule),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('a')),
            Some(Action::ToggleArchiveView),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('A')),
            Some(Action::ArchiveCompleted),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('S')),
            Some(Action::CycleSort),
        );
    }

    #[test]
    fn capital_a_archives_only_when_completed_tasks_exist() {
        // No completed tasks → flash, no archive write.
        let mut app = build_app_with_archive("a\nb\nc\n", None);
        apply_action(&mut app, Action::ArchiveCompleted);
        assert_eq!(app.flash_active(), Some("no completed tasks to archive"));
        assert_eq!(app.tasks().len(), 3);

        // One completed task → archive_completed runs.
        let mut app = build_app_with_archive("x 2026-05-08 done one\nb\n", None);
        apply_action(&mut app, Action::ArchiveCompleted);
        assert_eq!(app.tasks().len(), 1, "completed task must be archived");
    }

    #[test]
    fn lowercase_l_returns_to_list_from_any_view() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done\n"));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::GoList);
        assert_eq!(app.view(), View::List);
    }

    #[test]
    fn lowercase_a_toggles_archive_view() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done\n"));
        assert_eq!(app.view(), View::List);
        apply_action(&mut app, Action::ToggleArchiveView);
        assert_eq!(app.view(), View::Archive);
        apply_action(&mut app, Action::ToggleArchiveView);
        assert_eq!(app.view(), View::List);
    }

    #[test]
    fn calendar_keys_move_day_and_enter_filters_list() {
        let mut app = build_app_with_raw("a due:2026-05-08\nb due:2026-06-09\nc due:2026-05-08\n");
        press(&mut app, "C");
        assert_eq!(app.view(), View::Calendar);
        // Today is 2026-05-07: `l` is a day right (not "go list"), `>` next
        // month, `2k` two weeks up, `t` back to today.
        press(&mut app, "l");
        assert_eq!(
            app.calendar_day(),
            NaiveDate::from_ymd_opt(2026, 5, 8).expect("valid date")
        );
        press(&mut app, ">2k");
        assert_eq!(
            app.calendar_day(),
            NaiveDate::from_ymd_opt(2026, 5, 25).expect("valid date")
        );
        press(&mut app, "t>j");
        assert_eq!(
            app.calendar_day(),
            NaiveDate::from_ymd_opt(2026, 6, 14).expect("valid date")
        );
        press(&mut app, "hhhhh");
        handle_normal(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.view(), View::List);
        assert_eq!(app.filter().due.as_deref(), Some("2026-06-09"));
        assert_eq!(app.visible_indices(), &[1]);
    }

    #[test]
    fn calendar_esc_returns_to_list_and_task_actions_are_blocked() {
        let mut app = build_app_with_raw("a due:2026-05-07\n");
        press(&mut app, "C");
        press(&mut app, "x");
        assert!(!app.tasks()[0].done, "x must not complete a hidden row");
        // `N` would add a subtask of the hidden list cursor.
        press(&mut app, "N");
        assert_eq!(app.mode, Mode::Normal, "N must not open the subtask dialog");
        // `.` would replay on the hidden list cursor too.
        press(&mut app, "+");
        press(&mut app, ".");
        assert_eq!(task_lines(&app), ["a due:2026-05-07"]);
        assert_eq!(app.mode, Mode::Normal);
        handle_normal(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.view(), View::List);
        press(&mut app, "C");
        press(&mut app, "C");
        assert_eq!(app.view(), View::List, "C toggles back");
    }

    #[test]
    fn angle_brackets_move_status_in_list_and_months_in_calendar() {
        let mut app = build_app_with_raw("a status:todo due:2026-05-07\n");
        press(&mut app, ">");
        assert_eq!(task_lines(&app), ["a status:in_progress due:2026-05-07"]);
        press(&mut app, "<");
        assert_eq!(task_lines(&app), ["a status:todo due:2026-05-07"]);
        press(&mut app, "C>");
        assert_eq!(
            app.calendar_day(),
            NaiveDate::from_ymd_opt(2026, 6, 7).expect("valid date")
        );
        assert_eq!(task_lines(&app), ["a status:todo due:2026-05-07"]);
    }

    #[test]
    fn gg_chord_only_fires_on_second_press() {
        let mut app = build_app();
        // First 'g' arms the chord but produces no action.
        assert_eq!(resolve(&mut app, key('g')), None);
        // Second 'g' fires.
        assert_eq!(resolve(&mut app, key('g')), Some(Action::CursorTop));
    }

    #[test]
    fn fp_chord_routes_to_pick_project() {
        let mut app = build_app();
        // 'f' arms the leader.
        assert_eq!(resolve(&mut app, key('f')), Some(Action::ArmF));
        apply_action(&mut app, Action::ArmF);
        // 'p' after armed 'f' picks project, not cycles priority.
        assert_eq!(resolve(&mut app, key('p')), Some(Action::PickProject));
    }

    #[test]
    fn p_without_chord_cycles_priority() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, key('p')), Some(Action::CyclePriority),);
    }

    #[test]
    fn unknown_key_returns_none() {
        let mut app = build_app();
        let k = KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE);
        assert_eq!(resolve(&mut app, k), None);
    }

    #[test]
    fn yy_chord_only_fires_on_second_press() {
        let mut app = build_app();
        // First 'y' arms the chord but produces no action.
        assert_eq!(resolve(&mut app, key('y')), None);
        // Second 'y' fires the line copy.
        assert_eq!(resolve(&mut app, key('y')), Some(Action::CopyLine));
    }

    #[test]
    fn yb_chord_routes_to_copy_body() {
        let mut app = build_app();
        // 'y' arms the leader without firing.
        assert_eq!(resolve(&mut app, key('y')), None);
        // 'b' after armed 'y' copies the body.
        assert_eq!(resolve(&mut app, key('b')), Some(Action::CopyBody));
    }

    #[test]
    fn esc_cancels_a_pending_chord() {
        let mut app = build_app();
        handle_normal(&mut app, key('f'));
        assert_eq!(app.chord.active(), Some('f'));
        handle_normal(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.chord.active(), None);
        // A cancelled leader no longer turns a later `p` into `fp`.
        assert_eq!(resolve(&mut app, key('p')), Some(Action::CyclePriority));
    }

    #[test]
    fn a_leader_waits_for_the_next_key_and_only_that_key() {
        let mut app = build_app();
        // An unbound key after `f` cancels it, so `p` then cycles priority.
        handle_key(&mut app, key('f'));
        assert_eq!(app.chord.active(), Some('f'));
        handle_key(&mut app, KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE));
        assert_eq!(app.chord.active(), None);
        // A count digit is not a continuation either: `f5p` is not `fp`.
        handle_key(&mut app, key('f'));
        handle_key(&mut app, key('5'));
        assert_eq!(app.chord.active(), None);
        // A leader re-armed by its own key stays armed (`ff` is a chord, `zz`
        // is not).
        handle_key(&mut app, key('z'));
        handle_key(&mut app, key('z'));
        assert_eq!(app.chord.active(), Some('z'));
        // After Esc cancels `z`, `fp` completes as usual.
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        handle_key(&mut app, key('f'));
        assert_eq!(resolve(&mut app, key('p')), Some(Action::PickProject));
    }

    #[test]
    fn settings_leader_does_not_outlive_another_key() {
        let mut app = build_app();
        app.mode = Mode::Settings;
        handle_key(&mut app, key('f'));
        handle_key(&mut app, key('T'));
        handle_key(&mut app, key('g'));
        assert_eq!(app.mode, Mode::Settings, "`f T g` is not `fg`");
    }

    #[test]
    fn settings_scroll_keys_move_the_shared_offset() {
        let mut app = build_app();
        app.set_help_scroll(7);
        apply_action(&mut app, Action::OpenSettings);
        assert_eq!(app.help_scroll(), 0, "opening settings starts at the top");
        handle_key(&mut app, key('j'));
        handle_key(&mut app, key('j'));
        handle_key(&mut app, key('k'));
        assert_eq!(app.help_scroll(), 1);
        handle_key(&mut app, key('G'));
        assert_eq!(app.help_scroll(), u16::MAX);
        handle_key(&mut app, key('g'));
        assert_eq!(app.help_scroll(), 0);
        // `fg` still opens the grouping picker rather than jumping to the top.
        handle_key(&mut app, key('f'));
        handle_key(&mut app, key('g'));
        assert_eq!(app.mode, Mode::PickGrouping);
    }

    #[test]
    fn draft_operator_does_not_outlive_a_motion() {
        let mut app = dialog_normal("buy milk");
        handle_key(&mut app, key('0'));
        handle_key(&mut app, key('d'));
        handle_key(&mut app, key('l'));
        handle_key(&mut app, key('w'));
        assert_eq!(app.draft.text(), "buy milk", "`d l w` is not `dw`");
    }

    #[test]
    fn visual_copy_payload_uses_display_order() {
        let mut app = build_app_with_archive("(B) Second @phone\n(A) First +work\n", None);
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(1);

        assert_eq!(
            copy_payload(&app, false).as_deref(),
            Some("(A) First +work\n(B) Second @phone")
        );
        assert_eq!(copy_payload(&app, true).as_deref(), Some("First\nSecond"));
    }

    #[test]
    fn visual_copy_rejects_hidden_selections() {
        let mut app = build_app_with_archive("first +work\nhidden +home\n", None);
        app.prefs.sort = Sort::File;
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(1);
        app.set_project_filter(Some("work".into()));

        assert_eq!(copy_payload(&app, false), None);
        copy_current_task(&mut app, false);
        assert_eq!(app.flash_active(), Some("selection includes hidden tasks"));
    }

    #[test]
    fn plain_b_without_y_armed_is_unhandled() {
        let mut app = build_app();
        // No leader → 'b' is not bound to anything else, so nothing fires.
        assert_eq!(resolve(&mut app, key('b')), None);
    }

    fn build_app_n(n: usize) -> App {
        let raw: String = (1..=n).map(|i| format!("task {i}\n")).collect();
        let path = mktempcfg("count");
        let _ = std::fs::write(&path, &raw);
        let mut app = App::new(path, raw, "2026-05-07".into(), Config::default());
        app.config_path = Some(mktempcfg("count-config"));
        app
    }

    fn press(app: &mut App, keys: &str) {
        for c in keys.chars() {
            handle_normal(app, key(c));
        }
    }

    #[test]
    fn count_moves_down_n_rows() {
        let mut app = build_app_n(20);
        press(&mut app, "5j");
        assert_eq!(app.cursor, 5);
    }

    #[test]
    fn count_up_clamps_at_top() {
        let mut app = build_app_n(20);
        app.cursor = 2;
        press(&mut app, "5k");
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn count_capital_g_jumps_to_line() {
        let mut app = build_app_n(20);
        press(&mut app, "12G");
        assert_eq!(app.cursor, 11);
    }

    #[test]
    fn count_gg_jumps_to_line() {
        let mut app = build_app_n(20);
        app.cursor = 15;
        press(&mut app, "5gg");
        assert_eq!(app.cursor, 4);
    }

    #[test]
    fn count_on_empty_list_keeps_cursor_at_zero() {
        let mut app = build_app_n(0);
        for keys in ["5j", "5k", "12G", "5gg"] {
            press(&mut app, keys);
            assert_eq!(app.cursor, 0, "{keys}");
        }
    }

    #[test]
    fn count_is_cleared_by_any_action() {
        let mut app = build_app_n(20);
        press(&mut app, "3x");
        assert!(app.count.active().is_none());
        press(&mut app, "j");
        assert_eq!(app.cursor, 1);
    }

    #[test]
    fn leading_zero_is_not_a_count() {
        let mut app = build_app_n(20);
        press(&mut app, "0j");
        assert_eq!(app.cursor, 1);
        press(&mut app, "10j");
        assert_eq!(app.cursor, 11);
    }

    #[test]
    fn cursor_actions_clamp_to_visible_range() {
        let mut app = build_app();
        // 3 visible tasks, cursor starts at 0.
        apply_action(&mut app, Action::CursorBottom);
        assert_eq!(app.cursor, 2);
        apply_action(&mut app, Action::CursorDown);
        assert_eq!(app.cursor, 2);
        apply_action(&mut app, Action::CursorTop);
        assert_eq!(app.cursor, 0);
        apply_action(&mut app, Action::CursorUp);
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn capital_j_and_k_reorder_within_priority_sort_ties() {
        let mut app = build_app_with_archive("(A) first\n(B) middle\n(A) second\n", None);
        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(app.tasks()[0].raw, "(A) second");
        assert_eq!(app.tasks()[2].raw, "(A) first");
        assert_eq!(app.cursor, 1);

        apply_action(&mut app, Action::MoveTaskUp);
        assert_eq!(app.tasks()[0].raw, "(A) first");
        assert_eq!(app.tasks()[2].raw, "(A) second");
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn task_movement_preserves_priority_due_fallback() {
        let mut app = build_app_with_archive(
            "(A) later due:2026-06-20\n(A) sooner due:2026-06-01\n",
            None,
        );
        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(
            task_lines(&app),
            ["(A) later due:2026-06-20", "(A) sooner due:2026-06-01"]
        );
        assert_eq!(app.cursor, 0);
        assert_eq!(app.flash_active(), Some("edge of priority/due group"));
    }

    #[test]
    fn task_movement_reorders_equal_due_dates() {
        let mut app = build_app_with_archive(
            "first due:2026-06-01\nundated\nsecond due:2026-06-01\n",
            None,
        );
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(
            task_lines(&app),
            ["second due:2026-06-01", "undated", "first due:2026-06-01"]
        );
        assert_eq!(app.cursor, 1);

        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(app.flash_active(), Some("edge of due/priority group"));
    }

    #[test]
    fn task_movement_in_due_sort_stops_at_priority_boundary() {
        let mut app = build_app_with_archive(
            "(A) urgent due:2026-06-01\n(B) later due:2026-06-01\n",
            None,
        );
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(
            task_lines(&app),
            ["(A) urgent due:2026-06-01", "(B) later due:2026-06-01"]
        );
        assert_eq!(app.cursor, 0);
        assert_eq!(app.flash_active(), Some("edge of due/priority group"));

        app.cursor = 1;
        apply_action(&mut app, Action::MoveTaskUp);
        assert_eq!(
            task_lines(&app),
            ["(A) urgent due:2026-06-01", "(B) later due:2026-06-01"]
        );
        assert_eq!(app.cursor, 1);
        assert_eq!(app.flash_active(), Some("edge of due/priority group"));
    }

    #[test]
    fn task_movement_is_unrestricted_in_file_sort() {
        let mut app = build_app_with_archive(
            "(B) first due:2026-06-20\n(A) second due:2026-06-01\n",
            None,
        );
        app.prefs.sort = Sort::File;
        app.recompute_visible();
        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(
            task_lines(&app),
            ["(A) second due:2026-06-01", "(B) first due:2026-06-20"]
        );
        assert_eq!(app.cursor, 1);
    }

    #[test]
    fn filtered_movement_swaps_visible_tasks_without_moving_hidden_tasks() {
        let mut app = build_app_with_archive("first +work\nhidden +home\nsecond +work\n", None);
        app.prefs.sort = Sort::File;
        app.set_project_filter(Some("work".into()));

        apply_action(&mut app, Action::MoveTaskDown);

        assert_eq!(
            task_lines(&app),
            ["second +work", "hidden +home", "first +work"]
        );
        assert_eq!(app.cursor, 1);
    }

    #[test]
    fn movement_rejects_selections_with_hidden_tasks() {
        let mut app = build_app_with_archive("first +work\nhidden +home\nsecond +work\n", None);
        app.prefs.sort = Sort::File;
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(1);
        app.set_project_filter(Some("work".into()));

        apply_action(&mut app, Action::MoveTaskDown);

        assert_eq!(
            task_lines(&app),
            ["first +work", "hidden +home", "second +work"]
        );
        assert_eq!(app.flash_active(), Some("selection includes hidden tasks"));
    }

    #[test]
    fn movement_rejects_selections_across_sort_groups() {
        let mut app =
            build_app_with_archive("(A) first\n(A) second\n(B) third\n(B) fourth\n", None);
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(2);

        apply_action(&mut app, Action::MoveTaskDown);

        assert_eq!(
            task_lines(&app),
            ["(A) first", "(A) second", "(B) third", "(B) fourth"]
        );
        assert_eq!(app.flash_active(), Some("selection spans sort groups"));
    }

    #[test]
    fn visual_selection_crosses_sort_groups_in_file_sort() {
        let mut app = build_app_with_archive("(A) first\n(B) second\n(C) third\n", None);
        app.prefs.sort = Sort::File;
        app.recompute_visible();
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(1);

        apply_action(&mut app, Action::MoveTaskDown);

        assert_eq!(task_lines(&app), ["(C) third", "(A) first", "(B) second"]);
        assert!(app.selection.is_selected(1));
        assert!(app.selection.is_selected(2));
    }

    #[test]
    fn visual_selection_moves_as_one_undoable_block() {
        let mut app =
            build_app_with_archive("(A) first\n(A) second\n(A) third\n(A) fourth\n", None);
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(1);
        app.cursor = 1;

        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(
            task_lines(&app),
            ["(A) third", "(A) first", "(A) second", "(A) fourth"]
        );
        assert!(app.selection.is_selected(1));
        assert!(app.selection.is_selected(2));
        assert_eq!(app.cursor, 2);

        apply_action(&mut app, Action::Undo);
        assert_eq!(
            task_lines(&app),
            ["(A) first", "(A) second", "(A) third", "(A) fourth"]
        );
        assert!(app.selection.is_empty());
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn disjoint_visual_selection_moves_independently() {
        let mut app =
            build_app_with_archive("(A) first\n(A) second\n(A) third\n(A) fourth\n", None);
        app.mode = Mode::Visual;
        app.selection.toggle(0);
        app.selection.toggle(2);
        app.cursor = 2;

        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(
            task_lines(&app),
            ["(A) second", "(A) first", "(A) fourth", "(A) third"]
        );
        assert!(app.selection.is_selected(1));
        assert!(app.selection.is_selected(3));
        assert_eq!(app.cursor, 3);

        apply_action(&mut app, Action::MoveTaskUp);
        assert_eq!(
            task_lines(&app),
            ["(A) first", "(A) second", "(A) third", "(A) fourth"]
        );
        assert!(app.selection.is_selected(0));
        assert!(app.selection.is_selected(2));
        assert_eq!(app.cursor, 2);
    }

    /// Build an isolated App rooted in a fresh temp dir, optionally seeding
    /// done.txt and waiting for the startup loader to land.
    fn build_app_with_archive(todo_raw: &str, done_raw: Option<&str>) -> App {
        use std::time::{Duration, Instant};
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("tuxedo-bindings-{}-{}", std::process::id(), n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, todo_raw).expect("write todo.txt");
        if let Some(body) = done_raw {
            std::fs::write(dir.join("done.txt"), body).expect("write done.txt");
        }
        let mut app = App::new(
            todo_path,
            todo_raw.into(),
            "2026-05-06".into(),
            Config::default(),
        );
        app.config_path = Some(dir.join("config.toml"));
        if done_raw.is_some() {
            // Drain the startup archive loader so app.archive is populated.
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                let _ = app.poll_archive();
                if !app.archive().is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!app.archive().is_empty(), "archive failed to load in time");
        }
        app
    }

    #[test]
    fn cursor_navigation_works_in_archive() {
        let mut app = build_app_with_archive(
            "a due:2026-05-04\nb due:2026-05-06\nc due:2026-05-08\n",
            Some("x 2026-05-01 2026-04-01 first\nx 2026-05-02 2026-04-02 second\n"),
        );
        app.set_view(View::Archive);
        assert_eq!(app.cursor, 0);
        apply_action(&mut app, Action::CursorDown);
        assert_eq!(app.cursor, 1, "Archive view must allow CursorDown");
        apply_action(&mut app, Action::CursorTop);
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn archive_x_unarchives_task_under_cursor() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done one\n"));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::ToggleComplete);
        assert_eq!(app.archive().len(), 0, "task must leave the archive");
        assert!(
            app.tasks()
                .iter()
                .any(|t| t.raw.contains("done one") && !t.done),
            "un-completed entry must rejoin live tasks"
        );
    }

    #[test]
    fn archive_dd_permanently_deletes_task_under_cursor() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done one\n"));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::Delete);
        assert_eq!(app.archive().len(), 0);
        assert_eq!(app.tasks().len(), 1, "todo.txt must be untouched");
    }

    #[test]
    fn cycle_priority_on_done_task_flashes_and_keeps_line() {
        let raw = "x 2026-05-05 2026-05-01 report pri:A";
        let mut app = build_app_with_raw(&format!("{raw}\n"));
        apply_action(&mut app, Action::ToggleShowDone);
        apply_action(&mut app, Action::CyclePriority);
        assert_eq!(app.flash_active(), Some("press x to reactivate first"));
        assert_eq!(app.tasks()[0].raw, raw);
    }

    #[test]
    fn archive_mutations_flash_readonly() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done one\n"));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::BeginEdit);
        assert_eq!(app.flash_active(), Some("read-only in archive"));
        apply_action(&mut app, Action::CyclePriority);
        assert_eq!(app.flash_active(), Some("read-only in archive"));
        apply_action(&mut app, Action::MoveTaskDown);
        assert_eq!(app.flash_active(), Some("read-only in archive"));
        assert!(app.archive().tasks()[0].done);
    }

    #[test]
    fn archive_r_flashes_readonly_and_leaves_todo_txt_alone() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done one\n"));
        app.set_view(View::Archive);
        handle_key(&mut app, key('r'));
        assert_eq!(app.flash_active(), Some("read-only in archive"));
        assert_eq!(app.mode, Mode::Normal, "no reschedule dialog opens");
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        handle_key(&mut app, KeyEvent::from(KeyCode::Enter));
        let on_disk = std::fs::read_to_string(&app.file_path).expect("read todo");
        assert_eq!(on_disk, "a\n");
        assert_eq!(task_lines(&app), ["a"]);
    }

    #[test]
    fn own_prefs_save_reloads_quietly_and_keeps_keys_merged_from_disk() {
        let mut app = build_app();
        let (tx, rx) = mpsc::channel();
        let rx = Some(rx);
        apply_action(&mut app, Action::CycleSort);
        let flash = app.flash_active().map(str::to_owned);
        tx.send(()).expect("test channel receiver is alive");
        assert!(
            poll_config_reload(&mut app, &rx),
            "our own save echoing back is still reloaded"
        );
        assert_eq!(app.flash_active(), flash.as_deref(), "feedback flash kept");

        // An outside edit lands while the theme picker holds reloads back;
        // accepting the theme saves, merging that edit into the file. The
        // queued signal must then bring the merged key into memory.
        let path = app
            .config_path
            .clone()
            .expect("build_app sets a config path");
        assert!(app.prefs.mouse, "mouse defaults on");
        app.enter_pick_theme();
        let body = std::fs::read_to_string(&path).expect("saved config");
        std::fs::write(&path, format!("mouse = false\n{body}")).expect("edit config");
        tx.send(()).expect("test channel receiver is alive");
        assert!(!poll_config_reload(&mut app, &rx), "deferred in the picker");
        app.pick_theme_accept();
        // The save's own echo queues behind the held-back signal.
        tx.send(()).expect("test channel receiver is alive");
        let flash = app.flash_active().map(str::to_owned);
        assert!(poll_config_reload(&mut app, &rx));
        assert!(!app.prefs.mouse, "the merged outside edit reaches memory");
        assert_eq!(app.flash_active(), flash.as_deref(), "theme flash kept");
        // Regression: the first reload forgot the own-save hash, so this
        // second echo of the same save flashed `config reloaded`.
        assert!(poll_config_reload(&mut app, &rx));
        assert_eq!(
            app.flash_active(),
            flash.as_deref(),
            "second echo still quiet"
        );

        let mut body = std::fs::read_to_string(&path).expect("saved config");
        body.push_str("# edited elsewhere\n");
        std::fs::write(&path, body).expect("edit config");
        tx.send(()).expect("test channel receiver is alive");
        assert!(poll_config_reload(&mut app, &rx));
        assert_eq!(app.flash_active(), Some("config reloaded"));
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn suspend_cancels_a_pending_chord_leader() {
        let mut app = build_app_with_raw("a\nb\n");
        handle_key(&mut app, key('d'));
        reset_for_suspend(&mut app);
        handle_key(&mut app, key('d'));
        assert_eq!(task_lines(&app), ["a", "b"], "`d` Ctrl-Z `d` is not `dd`");
        assert_eq!(app.mode, Mode::Normal);
    }

    /// Regression: re-entering after `fg` or `$EDITOR` called
    /// `Terminal::clear`, which needs a cursor-position reply and ended the
    /// TUI when none came. The re-entry reset must not ask, and must still
    /// make the next frame repaint every cell over the cleared screen.
    #[test]
    fn reentry_redraw_needs_no_cursor_reply_and_repaints_the_frame() {
        use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
        use ratatui::buffer::Cell;
        use ratatui::layout::{Position, Size};

        /// A terminal that never answers `CSI 6n`; counts painted cells.
        struct Silent {
            inner: TestBackend,
            painted: usize,
        }
        fn ok<T>(r: Result<T, std::convert::Infallible>) -> io::Result<T> {
            r.map_err(|e| match e {})
        }
        impl Backend for Silent {
            type Error = io::Error;
            fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
            where
                I: Iterator<Item = (u16, u16, &'a Cell)>,
            {
                let cells: Vec<_> = content.collect();
                self.painted += cells.len();
                ok(self.inner.draw(cells.into_iter()))
            }
            fn hide_cursor(&mut self) -> io::Result<()> {
                ok(self.inner.hide_cursor())
            }
            fn show_cursor(&mut self) -> io::Result<()> {
                ok(self.inner.show_cursor())
            }
            fn get_cursor_position(&mut self) -> io::Result<Position> {
                Err(io::Error::other("cursor position could not be read"))
            }
            fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
                ok(self.inner.set_cursor_position(position))
            }
            fn clear(&mut self) -> io::Result<()> {
                ok(self.inner.clear())
            }
            fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
                ok(self.inner.clear_region(clear_type))
            }
            fn size(&self) -> io::Result<Size> {
                ok(self.inner.size())
            }
            fn window_size(&mut self) -> io::Result<WindowSize> {
                ok(self.inner.window_size())
            }
            fn flush(&mut self) -> io::Result<()> {
                ok(self.inner.flush())
            }
        }

        let backend = Silent {
            inner: TestBackend::new(8, 2),
            painted: 0,
        };
        let mut terminal = Terminal::new(backend).expect("silent backend");
        let fill = |f: &mut ratatui::Frame| {
            let area = f.area();
            f.render_widget(ratatui::widgets::Paragraph::new("xxxxxxxx\nxxxxxxxx"), area);
        };
        terminal.draw(fill).expect("first frame");
        terminal.backend_mut().painted = 0;
        terminal.draw(fill).expect("unchanged frame");
        assert_eq!(
            terminal.backend().painted,
            0,
            "an unchanged frame is diffed away"
        );

        redraw_from_scratch(&mut terminal).expect("no cursor query");
        terminal
            .backend()
            .inner
            .assert_buffer_lines(["        ", "        "]);
        terminal.draw(fill).expect("frame after re-entry");
        assert_eq!(terminal.backend().painted, 16, "every cell repainted");
        terminal
            .backend()
            .inner
            .assert_buffer_lines(["xxxxxxxx", "xxxxxxxx"]);
    }

    #[cfg(unix)]
    #[test]
    fn ctrl_z_suspends_unless_the_active_table_binds_it() {
        let ctrl_z = ctrl('z');
        let mut app = build_app();
        assert!(is_suspend_key(&app, ctrl_z), "unbound: suspends");
        app.keybinds = KeyBindings::parse("[normal]\nundo = \"ctrl-z\"\n");
        assert!(!is_suspend_key(&app, ctrl_z), "task-list binding wins");

        // Regression: a `[recurrence]` binding was overridden by the suspend.
        app.keybinds = KeyBindings::parse("[recurrence]\ncancel = \"ctrl-z\"\n");
        assert!(is_suspend_key(&app, ctrl_z), "overlay closed: suspends");
        handle_key(&mut app, key('n'));
        assert_eq!(app.mode, Mode::Insert);
        app.open_recurrence_builder();
        assert!(!is_suspend_key(&app, ctrl_z), "overlay binding wins");
        handle_key(&mut app, ctrl_z);
        assert!(app.recurrence_state().is_none(), "bound cancel ran");
        assert!(is_suspend_key(&app, ctrl_z), "dialog without the overlay");
    }

    #[test]
    fn multi_line_paste_stays_in_the_draft_and_never_runs_keys() {
        let mut app = build_app();
        assert!(!handle_paste(&mut app, "x\ndd\n"), "Normal ignores a paste");
        assert_eq!(task_lines(&app), ["a", "b", "c"]);
        handle_key(&mut app, key('n'));
        assert!(handle_paste(&mut app, "fix bug\r\nadd tests\n"));
        assert_eq!(app.mode, Mode::Insert, "a pasted newline doesn't submit");
        assert_eq!(app.draft.text(), "fix bug add tests");
        assert_eq!(task_lines(&app), ["a", "b", "c"]);
    }

    const ARCHIVE_TAGGED: &str = "x 2026-05-03 2026-04-01 ship +release @laptop\n\
                                  x 2026-05-02 2026-04-01 plant +garden @home\n\
                                  x 2026-05-01 2026-04-01 tag +release @phone\n";

    fn archive_bodies(app: &App) -> Vec<String> {
        app.visible_indices()
            .iter()
            .map(|&i| app.archive().tasks()[i].raw.clone())
            .collect()
    }

    #[test]
    fn archive_project_picker_cycles_done_txt_projects() {
        let mut app = build_app_with_archive("live +work @desk\n", Some(ARCHIVE_TAGGED));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::PickProject);
        assert_eq!(app.mode, Mode::PickProject);
        // Seeded from the cursor row (newest first), never from todo.txt.
        assert_eq!(app.filter().projects, ["release"]);
        let mut seen = app.filter().projects.clone();
        for _ in 0..2 {
            app.pick_step(true);
            seen.extend(app.filter().projects.clone());
        }
        assert_eq!(seen, ["release", "garden", "release"]);
        assert!(!seen.iter().any(|p| p == "work"));
        // `space` pins a value, so either project shows.
        app.pick_toggle();
        app.pick_step(true);
        assert_eq!(app.filter().projects, ["release", "garden"]);
        assert_eq!(archive_bodies(&app).len(), 3);
    }

    #[test]
    fn archive_due_picker_walks_done_txt_due_dates() {
        let archive = "x 2026-05-03 2026-04-01 ship +release due:2026-05-02T09:00\n\
                       x 2026-05-02 2026-04-01 plant +garden due:2026-04-20\n\
                       x 2026-05-01 2026-04-01 tag +release\n";
        let mut app = build_app_with_archive("live due:2026-04-25\n", Some(archive));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::PickDueDate);
        assert_eq!(app.mode, Mode::PickDueDate);
        // Seeded from the cursor row's timed due, matched by its date part.
        assert_eq!(app.filter().due.as_deref(), Some("2026-05-02"));
        assert_eq!(
            archive_bodies(&app),
            ["x 2026-05-03 2026-04-01 ship +release due:2026-05-02T09:00"]
        );
        // `K` skips todo.txt's 2026-04-25: only done.txt dates count here.
        handle_pick(&mut app, key('K'));
        assert_eq!(app.filter().due.as_deref(), Some("2026-04-20"));
        app.pick_accept();
        // The archive's due filter stays with the archive.
        app.set_view(View::List);
        assert_eq!(app.filter().due, None);
        assert_eq!(app.visible_indices().len(), 1);
        app.set_view(View::Archive);
        assert_eq!(app.filter().due.as_deref(), Some("2026-04-20"));
    }

    #[test]
    fn archive_context_picker_filters_rows_keeping_date_groups() {
        let mut app = build_app_with_archive("live @desk\n", Some(ARCHIVE_TAGGED));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::PickContext);
        assert_eq!(app.filter().contexts, ["laptop"]);
        assert_eq!(
            archive_bodies(&app),
            ["x 2026-05-03 2026-04-01 ship +release @laptop"]
        );
        app.pick_cancel();
        app.set_project_filter(Some("release".into()));
        assert_eq!(
            archive_bodies(&app),
            [
                "x 2026-05-03 2026-04-01 ship +release @laptop",
                "x 2026-05-01 2026-04-01 tag +release @phone",
            ]
        );
        assert_eq!(
            app.visible_groups(),
            [
                GroupKey::ArchiveDate("2026-05-03".into()),
                GroupKey::ArchiveDate("2026-05-01".into()),
            ]
        );
    }

    #[test]
    fn archive_search_filters_archived_rows() {
        let mut app = build_app_with_archive("a\n", Some(ARCHIVE_TAGGED));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::BeginSearch);
        assert_eq!(app.mode, Mode::Search);
        app.set_search("plant".into());
        assert_eq!(
            archive_bodies(&app),
            ["x 2026-05-02 2026-04-01 plant +garden @home"]
        );
    }

    #[test]
    fn archive_and_list_filters_are_independent() {
        let mut app = build_app_with_archive("a +work\nb +home\n", Some(ARCHIVE_TAGGED));
        app.set_project_filter(Some("work".into()));
        app.set_view(View::Archive);
        assert!(
            app.filter().projects.is_empty(),
            "list filter leaked into archive"
        );
        app.set_project_filter(Some("garden".into()));
        app.set_view(View::List);
        assert_eq!(app.filter().projects, ["work"]);
        assert_eq!(app.visible_indices().len(), 1);
        app.set_view(View::Archive);
        assert_eq!(app.filter().projects, ["garden"]);
        assert_eq!(app.visible_indices().len(), 1);
    }

    #[test]
    fn archive_picker_rename_is_read_only() {
        let mut app = build_app_with_archive("a\n", Some(ARCHIVE_TAGGED));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::PickProject);
        handle_pick(&mut app, key('r'));
        assert_eq!(app.mode, Mode::PickProject);
        assert_eq!(app.flash_active(), Some("read-only in archive"));
    }

    #[test]
    fn lowercase_r_reschedules_task_with_due_date() {
        let mut app = build_app_with_due();
        assert_eq!(app.tasks().len(), 1);
        assert_eq!(app.tasks()[0].due.as_deref(), Some("2026-06-30"));
        assert_eq!(app.mode, Mode::Normal);

        assert_eq!(resolve(&mut app, key('r')), Some(Action::Reschedule),);
        apply_action(&mut app, Action::Reschedule);
        assert_eq!(app.mode, Mode::Insert);

        let s = app.calendar_state().expect("calendar should be open");
        assert_eq!(
            s.focused,
            NaiveDate::from_ymd_opt(2026, 6, 30).expect("there should be a date set")
        );

        app.calendar_add_months(1);
        app.calendar_accept();
        assert!(app.draft.overlay().is_none());
        app.add_from_draft();
        let task = app.tasks().last().expect("task added");
        assert_eq!(task.due.as_deref(), Some("2026-07-30"));
    }

    #[test]
    fn lowercase_r_reschedule_keeps_due_time() {
        let body = "Standup due:2026-06-30T09:30\n";
        let path = mktempcfg("reschedule-time");
        let _ = std::fs::write(&path, body);
        let mut app = App::new(path, body.into(), "2026-05-07".into(), Config::default());
        app.config_path = Some(mktempcfg("reschedule-time-config"));

        apply_action(&mut app, Action::Reschedule);
        let s = app.calendar_state().expect("calendar should be open");
        assert_eq!(
            s.focused,
            NaiveDate::from_ymd_opt(2026, 6, 30).expect("date")
        );
        app.calendar_move(1, 0);
        app.calendar_accept();
        assert_eq!(app.draft.text(), "Standup due:2026-07-01T09:30");
    }

    #[test]
    fn lowercase_r_reschedules_task_without_due_date() {
        let mut app = build_app();
        assert_eq!(app.tasks().len(), 3);
        assert_eq!(app.tasks()[0].due.as_deref(), None);
        assert_eq!(app.mode, Mode::Normal);

        assert_eq!(resolve(&mut app, key('r')), Some(Action::Reschedule),);
        apply_action(&mut app, Action::Reschedule);
        assert_eq!(app.mode, Mode::Insert);

        let s = app.calendar_state().expect("calendar should be open");
        assert_eq!(
            s.focused,
            NaiveDate::from_ymd_opt(2026, 5, 7).expect("there should be a date set")
        );

        app.calendar_add_months(1);
        app.calendar_accept();
        app.add_from_draft();
        assert!(app.draft.overlay().is_none());
        let task = app.tasks().last().expect("task added");
        assert_eq!(task.due.as_deref(), Some("2026-06-07"));
    }

    #[test]
    fn calendar_w_and_shift_w_step_a_week_from_focused_date() {
        let mut app = build_app_with_due();
        apply_action(&mut app, Action::Reschedule);
        let focused = |app: &App| app.calendar_state().expect("calendar open").focused;
        assert_eq!(
            focused(&app),
            NaiveDate::from_ymd_opt(2026, 6, 30).expect("valid date")
        );

        // `w` moves relative to the focused date, not today, so it composes with `m`.
        handle_insert_calendar(&mut app, key('m'));
        handle_insert_calendar(&mut app, key('w'));
        assert_eq!(
            focused(&app),
            NaiveDate::from_ymd_opt(2026, 8, 6).expect("valid date")
        );
        handle_insert_calendar(&mut app, key('w'));
        assert_eq!(
            focused(&app),
            NaiveDate::from_ymd_opt(2026, 8, 13).expect("valid date")
        );

        handle_insert_calendar(&mut app, key('W'));
        handle_insert_calendar(&mut app, key('W'));
        handle_insert_calendar(&mut app, key('W'));
        assert_eq!(
            focused(&app),
            NaiveDate::from_ymd_opt(2026, 7, 23).expect("valid date")
        );
    }

    #[test]
    fn begin_add_seeds_draft_from_active_filter() {
        let mut app = build_app();
        app.set_project_filter(Some("work".to_string()));
        app.set_context_filter(Some("home".to_string()));
        apply_action(&mut app, Action::BeginAdd);
        assert_eq!(app.mode, Mode::Insert);
        assert_eq!(app.draft.text(), "+work @home ");
        assert_eq!(
            app.draft.cursor(),
            "+work @home ".len(),
            "cursor parks after the seed so the body types straight in"
        );
        for c in "Buy milk".chars() {
            app.draft_insert_char(c);
        }
        assert_eq!(app.draft.text(), "+work @home Buy milk");
    }

    #[test]
    fn begin_add_seeds_due_date_from_due_picker() {
        let mut app = build_app_with_due();
        apply_action(&mut app, Action::PickDueDate);
        assert_eq!(app.mode, Mode::PickDueDate);
        app.pick_accept();
        apply_action(&mut app, Action::BeginAdd);
        assert_eq!(app.draft.text(), "due:2026-06-30 ");
    }

    #[test]
    fn fd_chord_routes_to_pick_due_date_not_delete() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, key('f')), Some(Action::ArmF));
        apply_action(&mut app, Action::ArmF);
        assert_eq!(resolve(&mut app, key('d')), Some(Action::PickDueDate));
    }

    #[test]
    fn begin_add_leaves_draft_empty_without_a_filter() {
        let mut app = build_app();
        apply_action(&mut app, Action::BeginAdd);
        assert_eq!(app.mode, Mode::Insert);
        assert_eq!(app.draft.text(), "");
        assert_eq!(app.draft.cursor(), 0);
    }

    #[test]
    fn capital_w_toggles_week_start() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, key('W')), Some(Action::ChangeWeekStart));
    }

    #[test]
    fn rec_builder_hl_changes_value_and_jk_moves_focus() {
        use tuxedo::app::BuilderField;

        fn code(c: KeyCode) -> KeyEvent {
            KeyEvent::new(c, KeyModifiers::NONE)
        }

        // Regression: h/l/j/k all called `recurrence_focus`, so no navigation
        // key could change a field's value — only `+`/`-` did, and the hint
        // advertising them was clipped off the bottom of the popup.
        let mut app = build_app();
        app.open_recurrence_builder();
        assert_eq!(
            app.recurrence_state().expect("builder open").field,
            BuilderField::Interval
        );

        // Horizontal keys change the value and leave focus put.
        handle_insert_rec_builder(&mut app, key('l'));
        let s = app.recurrence_state().expect("builder open");
        assert_eq!(s.field, BuilderField::Interval, "h/l must not move focus");
        assert_eq!(s.interval, 2, "l must increment the interval");
        handle_insert_rec_builder(&mut app, code(KeyCode::Left));
        assert_eq!(app.recurrence_state().expect("builder open").interval, 1);

        // Vertical keys move focus and leave the value put.
        handle_insert_rec_builder(&mut app, key('j'));
        let s = app.recurrence_state().expect("builder open");
        assert_eq!(s.field, BuilderField::Unit, "j must move focus");
        assert_eq!(s.interval, 1, "j must not change the interval");

        // With Unit focused, horizontal now cycles the unit.
        let before = app.recurrence_state().expect("builder open").unit;
        handle_insert_rec_builder(&mut app, key('l'));
        assert_ne!(
            app.recurrence_state().expect("builder open").unit,
            before,
            "l must cycle the unit"
        );

        // Tab / k also move focus.
        handle_insert_rec_builder(&mut app, code(KeyCode::Tab));
        assert_eq!(
            app.recurrence_state().expect("builder open").field,
            BuilderField::Mode
        );
        handle_insert_rec_builder(&mut app, key('k'));
        assert_eq!(
            app.recurrence_state().expect("builder open").field,
            BuilderField::Unit
        );
    }

    #[test]
    fn rec_builder_custom_binding_wins_over_builtin() {
        use tuxedo::app::BuilderField;

        // `[recurrence]` swaps the built-in meaning of `l`: it should move
        // focus rather than change the value, proving custom bindings are
        // consulted before the defaults.
        let mut app = build_app();
        app.keybinds = KeyBindings::parse("[recurrence]\nfocus_next = \"l\"\n");
        app.open_recurrence_builder();
        handle_insert_rec_builder(&mut app, key('l'));
        let s = app.recurrence_state().expect("builder open");
        assert_eq!(s.field, BuilderField::Unit);
        assert_eq!(s.interval, 1, "rebound l must not touch the interval");

        // Keys the user did not rebind keep their built-in behavior.
        handle_insert_rec_builder(&mut app, key('k'));
        assert_eq!(
            app.recurrence_state().expect("builder open").field,
            BuilderField::Interval
        );
    }

    #[test]
    fn ctrl_emacs_keys_resolve_to_edit_actions() {
        assert_eq!(resolve_edit_key(ctrl('a')), Some(EditAction::MoveHome));
        assert_eq!(resolve_edit_key(ctrl('e')), Some(EditAction::MoveEnd));
        assert_eq!(resolve_edit_key(ctrl('b')), Some(EditAction::MoveLeft));
        assert_eq!(resolve_edit_key(ctrl('f')), Some(EditAction::MoveRight));
        assert_eq!(
            resolve_edit_key(ctrl('h')),
            Some(EditAction::DeleteBackward)
        );
        assert_eq!(resolve_edit_key(ctrl('d')), Some(EditAction::DeleteForward));
        assert_eq!(
            resolve_edit_key(ctrl('w')),
            Some(EditAction::DeleteWordBackward)
        );
        assert_eq!(resolve_edit_key(ctrl('u')), Some(EditAction::KillToStart));
        assert_eq!(resolve_edit_key(ctrl('k')), Some(EditAction::KillToEnd));
    }

    #[test]
    fn alt_word_keys_resolve_to_word_actions() {
        assert_eq!(
            resolve_edit_key(alt('b')),
            Some(EditAction::MoveWordBackward)
        );
        assert_eq!(
            resolve_edit_key(alt('f')),
            Some(EditAction::MoveWordForward)
        );
        assert_eq!(
            resolve_edit_key(alt('d')),
            Some(EditAction::DeleteWordForward)
        );
    }

    #[test]
    fn unmapped_ctrl_chord_is_swallowed_not_typed() {
        // The historical bug: Ctrl+H (and friends) inserted a literal letter.
        // Unmapped control chords must resolve to nothing, never an Insert.
        assert_eq!(resolve_edit_key(ctrl('g')), None);
        assert_eq!(resolve_edit_key(ctrl('z')), None);
    }

    #[test]
    fn plain_and_shifted_chars_insert() {
        assert_eq!(resolve_edit_key(key('x')), Some(EditAction::Insert('x')));
        let shifted = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT);
        assert_eq!(resolve_edit_key(shifted), Some(EditAction::Insert('A')));
    }

    #[test]
    fn altgr_char_inserts_not_swallowed() {
        // AltGr is reported as CONTROL|ALT by crossterm for printable chars on
        // international layouts. It must insert text, not fire a Ctrl chord —
        // both a letter that collides with the ctrl table ('e') and one that
        // doesn't ('€') must reach Insert.
        let altgr = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT);
        assert_eq!(resolve_edit_key(altgr('e')), Some(EditAction::Insert('e')));
        assert_eq!(resolve_edit_key(altgr('€')), Some(EditAction::Insert('€')));
    }

    #[test]
    fn ctrl_h_deletes_instead_of_inserting_in_insert_mode() {
        // End-to-end through handle_insert: Ctrl+H must delete the char before
        // the cursor rather than typing 'h'.
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_clear();
        app.draft_insert_char('a');
        app.draft_insert_char('b');
        handle_insert(&mut app, ctrl('h'));
        assert_eq!(app.draft.text(), "a");
    }

    /// Edit dialog seeded with `text` in Normal mode, cursor at the end.
    fn dialog_normal(text: &str) -> App {
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_set(text.into());
        app
    }

    fn code(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn dialog_normal_zero_and_home_jump_to_line_start() {
        for k in [key('0'), code(KeyCode::Home)] {
            let mut app = dialog_normal("  buy milk +home");
            handle_insert(&mut app, k);
            assert_eq!(app.draft.cursor(), 0, "{k:?}");
            assert_eq!(app.draft.input_mode(), DialogInputMode::Normal);
        }
    }

    #[test]
    fn dialog_normal_caret_jumps_to_first_non_blank() {
        let mut app = dialog_normal("  buy milk +home");
        handle_insert(&mut app, key('^'));
        assert_eq!(app.draft.cursor(), 2);
    }

    #[test]
    fn dialog_normal_dollar_and_end_jump_to_line_end() {
        // Terminals report `$` with or without SHIFT; both must jump.
        let shifted = KeyEvent::new(KeyCode::Char('$'), KeyModifiers::SHIFT);
        for k in [key('$'), shifted, code(KeyCode::End)] {
            let mut app = dialog_normal("buy milk +home");
            app.draft_home();
            handle_insert(&mut app, k);
            assert_eq!(app.draft.cursor(), app.draft.text().len(), "{k:?}");
            assert_eq!(app.draft.text(), "buy milk +home", "{k:?} must not edit");
        }
    }

    #[test]
    fn dialog_normal_capital_i_inserts_at_line_start() {
        let mut app = dialog_normal("  buy milk");
        handle_insert(&mut app, key('I'));
        assert_eq!(app.draft.input_mode(), DialogInputMode::Insert);
        handle_insert(&mut app, key('x'));
        assert_eq!(app.draft.text(), "  xbuy milk");
    }

    #[test]
    fn dialog_insert_home_end_and_ctrl_a_e_jump_without_typing() {
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_set_insert("buy milk".into());
        let len = app.draft.text().len();
        for (k, want) in [
            (code(KeyCode::Home), 0),
            (code(KeyCode::End), len),
            (ctrl('a'), 0),
            (ctrl('e'), len),
        ] {
            handle_insert(&mut app, k);
            assert_eq!(app.draft.cursor(), want, "{k:?}");
        }
        assert_eq!(app.draft.text(), "buy milk");
        assert_eq!(app.draft.input_mode(), DialogInputMode::Insert);
    }

    #[test]
    fn ctrl_u_clears_to_start_in_search_mode() {
        // Ctrl+U in the search box wipes back to the start and re-runs the
        // filter via the TextChanged effect.
        let mut app = build_app();
        app.mode = Mode::Search;
        app.draft_clear();
        for c in "abc".chars() {
            app.draft_insert_char(c);
        }
        app.set_search("abc".into());
        handle_search(&mut app, ctrl('u'));
        assert_eq!(app.draft.text(), "");
    }

    fn kev(c: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(c, m)
    }

    #[test]
    fn ctrl_and_alt_arrows_move_by_word() {
        for m in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            assert_eq!(
                resolve_edit_key(kev(KeyCode::Left, m)),
                Some(EditAction::MoveWordBackward)
            );
            assert_eq!(
                resolve_edit_key(kev(KeyCode::Right, m)),
                Some(EditAction::MoveWordForward)
            );
        }

        // End-to-end in the add/edit input.
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_set_insert("buy milk now".into());
        handle_insert(&mut app, kev(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(app.draft.cursor(), "buy milk ".len());
        handle_insert(&mut app, kev(KeyCode::Left, KeyModifiers::ALT));
        assert_eq!(app.draft.cursor(), "buy ".len());
        handle_insert(&mut app, kev(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(app.draft.text(), "buy milk now", "motion must not edit");
        assert!(app.draft.cursor() > "buy ".len());
    }

    #[test]
    fn up_down_jump_to_line_start_and_end_in_insert() {
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_set_insert("buy milk".into());
        handle_insert(&mut app, kev(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.draft.cursor(), 0);
        handle_insert(&mut app, kev(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.draft.cursor(), "buy milk".len());
        assert_eq!(app.draft.text(), "buy milk");
    }

    #[test]
    fn up_down_move_between_wrapped_rows_then_to_line_ends() {
        let mut app = build_app();
        app.mode = Mode::Insert;
        // Width 10 wraps "aaaa bbbb cccc dd" into "aaaa bbbb " / "cccc dd".
        app.draft_set_insert("aaaa bbbb cccc dd".into());
        app.dialog_input_w.set(10);
        handle_insert(&mut app, kev(KeyCode::Up, KeyModifiers::NONE));
        // From the end of row 2 (column 7), up keeps column 7 on row 1.
        assert_eq!(app.draft.cursor(), 7);
        handle_insert(&mut app, kev(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.draft.cursor(), 0, "first row: jump to line start");
        handle_insert(&mut app, kev(KeyCode::Right, KeyModifiers::NONE));
        handle_insert(&mut app, kev(KeyCode::Right, KeyModifiers::NONE));
        handle_insert(&mut app, kev(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(
            app.draft.cursor(),
            "aaaa bbbb cc".len(),
            "column 2 on row 2"
        );
        handle_insert(&mut app, kev(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(
            app.draft.cursor(),
            "aaaa bbbb cccc dd".len(),
            "last row: line end"
        );
        // A short target row clamps to its last cell, not into the next row.
        app.draft_set_insert("aaaa bb cccccccc".into());
        handle_insert(&mut app, kev(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.draft.cursor(), "aaaa bb".len());
        assert_eq!(app.draft.text(), "aaaa bb cccccccc");
    }

    #[test]
    fn up_down_navigate_autocomplete_instead_of_moving_cursor() {
        let mut app = build_app_with_archive("a +alpha +beta\n", None);
        app.mode = Mode::Insert;
        app.draft_set_insert("X +".into());
        assert!(app.autocomplete_visible());
        handle_insert(&mut app, kev(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.draft.autocomplete_index(), 1);
        assert_eq!(app.draft.cursor(), "X +".len(), "cursor stays put");
        handle_insert(&mut app, kev(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.draft.autocomplete_index(), 0);
        assert_eq!(app.draft.cursor(), "X +".len(), "cursor stays put");
    }

    #[test]
    fn up_down_navigate_slash_menu_instead_of_moving_cursor() {
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_set_insert("Hi ".into());
        handle_insert(&mut app, key('/'));
        assert_eq!(app.slash_selected(), 0);
        handle_insert(&mut app, kev(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.slash_selected(), 1);
        assert_eq!(app.draft.cursor(), "Hi /".len(), "cursor stays put");
    }

    #[test]
    fn up_down_jump_to_line_start_and_end_in_search() {
        let mut app = build_app();
        app.mode = Mode::Search;
        app.draft_set("abc".into());
        handle_search(&mut app, kev(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.draft.cursor(), 0);
        handle_search(&mut app, kev(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.draft.cursor(), 3);
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn render_for_mouse_test(app: &App) {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(40, 20)).expect("test backend");
        terminal
            .draw(|f| ui::draw(f, app))
            .expect("render for mouse test");
    }
    fn build_app_for_mouse() -> App {
        let mut app = build_app();
        app.prefs.sort = Sort::File;
        app.prefs.density = Density::Compact;
        app.prefs.layout.left = false;
        app.prefs.layout.right = false;
        app.recompute_visible();
        app
    }

    #[test]
    fn click_on_task_row_moves_cursor_there() {
        let mut app = build_app_for_mouse();
        render_for_mouse_test(&app);
        assert_eq!(app.cursor, 0);

        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 3, 4),
        );

        assert_eq!(app.cursor, 2);
    }

    #[test]
    fn clicks_map_to_rows_when_a_group_is_folded() {
        let mut app = build_app_with_archive("(A) a1\n(A) a2\n(B) b1\n(B) b2\n", None);
        app.prefs.density = Density::Compact;
        app.prefs.layout.left = false;
        app.prefs.layout.right = false;
        app.toggle_group(); // fold PRIORITY A: rows = [fold A, b1, b2]
        render_for_mouse_test(&app);

        // Lines: fold A, PRIORITY B header, b1, b2 (body starts at y = 2).
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 6, 4),
        );
        assert_eq!(app.cur_abs(), Some(2), "b1");
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 6, 2),
        );
        assert_eq!(app.cursor, 0, "the folded row is clickable");
        assert_eq!(app.cur_abs(), None);
    }

    #[test]
    fn click_above_the_list_body_is_ignored() {
        let mut app = build_app_for_mouse();
        app.cursor = 1;
        render_for_mouse_test(&app);

        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 3, 0),
        );

        assert_eq!(
            app.cursor, 1,
            "clicking the header must not move the cursor"
        );
    }

    #[test]
    fn click_is_ignored_outside_normal_and_visual_modes() {
        let mut app = build_app_for_mouse();
        render_for_mouse_test(&app);
        app.mode = Mode::Insert;

        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 3, 4),
        );

        assert_eq!(
            app.cursor, 0,
            "a click behind an open overlay must not move the cursor underneath it"
        );
    }

    #[test]
    fn scroll_wheel_moves_cursor_like_j_and_k() {
        let mut app = build_app_for_mouse();
        render_for_mouse_test(&app);
        assert_eq!(app.cursor, 0);

        handle_mouse(&mut app, mouse(MouseEventKind::ScrollDown, 3, 4));
        assert_eq!(app.cursor, 1);

        handle_mouse(&mut app, mouse(MouseEventKind::ScrollDown, 3, 4));
        assert_eq!(app.cursor, 2);

        handle_mouse(&mut app, mouse(MouseEventKind::ScrollUp, 3, 4));
        assert_eq!(app.cursor, 1);
    }

    #[test]
    fn scroll_wheel_clamps_at_list_bounds() {
        let mut app = build_app_for_mouse();
        render_for_mouse_test(&app);

        handle_mouse(&mut app, mouse(MouseEventKind::ScrollUp, 3, 4));
        assert_eq!(app.cursor, 0, "must not go negative");

        app.cursor = 2;
        handle_mouse(&mut app, mouse(MouseEventKind::ScrollDown, 3, 4));
        assert_eq!(app.cursor, 2, "must not scroll past the last task");
    }

    fn build_app_with_raw(raw: &str) -> App {
        let path = mktempcfg("mouse-bindings");
        let _ = std::fs::write(&path, raw);
        let mut app = App::new(path, raw.into(), "2026-05-07".into(), Config::default());
        app.config_path = Some(mktempcfg("mouse-config"));
        app
    }

    fn build_app_for_filters_mouse() -> App {
        let mut app = build_app_with_raw("buy milk +home\ncall bob +work @phone\n");
        app.prefs.layout.left = true;
        app.prefs.layout.right = false;
        app
    }

    fn render_filters_test(app: &App) {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).expect("test backend");
        terminal
            .draw(|f| ui::draw(f, app))
            .expect("render for filters mouse test");
    }

    #[test]
    fn click_project_row_applies_filter_click_again_clears_it() {
        let mut app = build_app_for_filters_mouse();
        render_filters_test(&app);

        // Sidebar rows: 0 filters, 1 blank, 2 projects, 3 home, 4 work,
        // 5 blank, 6 contxt, 7 phone.
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 3),
        );
        assert_eq!(app.filter().projects, ["home"]);

        // A second project row adds to the filter instead of replacing it.
        render_filters_test(&app);
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 4),
        );
        assert_eq!(app.filter().projects, ["home", "work"]);
        assert_eq!(app.visible_indices().len(), 2, "tasks with either project");

        render_filters_test(&app);
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 3),
        );
        assert_eq!(
            app.filter().projects,
            ["work"],
            "clicking an active project row again must remove just that project"
        );
    }

    #[test]
    fn click_context_row_applies_filter() {
        let mut app = build_app_for_filters_mouse();
        render_filters_test(&app);

        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 7),
        );
        assert_eq!(app.filter().contexts, ["phone"]);
    }

    #[test]
    fn click_sidebar_header_row_does_nothing() {
        let mut app = build_app_for_filters_mouse();
        render_filters_test(&app);

        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 2),
        );
        assert!(app.filter().projects.is_empty());
        assert!(app.filter().contexts.is_empty());
    }

    fn build_app_for_detail_mouse() -> App {
        let mut app = build_app_with_raw("call bob +work @phone\n");
        app.prefs.layout.left = false;
        app.prefs.layout.right = true;
        app
    }

    fn render_detail_test(app: &App) {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).expect("test backend");
        terminal
            .draw(|f| ui::draw(f, app))
            .expect("render for detail mouse test");
    }

    #[test]
    fn click_project_token_in_detail_pane_applies_filter() {
        let mut app = build_app_for_detail_mouse();
        render_detail_test(&app);

        let rect = app.detail_rect();
        handle_mouse(
            &mut app,
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                rect.x + 12,
                rect.y + 4,
            ),
        );
        assert_eq!(app.filter().projects, ["work"]);
    }

    #[test]
    fn click_context_token_in_detail_pane_applies_filter() {
        let mut app = build_app_for_detail_mouse();
        render_detail_test(&app);

        let rect = app.detail_rect();
        handle_mouse(
            &mut app,
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                rect.x + 12,
                rect.y + 5,
            ),
        );
        assert_eq!(app.filter().contexts, ["phone"]);
    }

    #[test]
    fn click_between_detail_tokens_does_nothing() {
        let mut app = build_app_for_detail_mouse();
        render_detail_test(&app);

        let rect = app.detail_rect();
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), rect.x, rect.y + 4),
        );
        assert!(app.filter().projects.is_empty());
    }

    #[test]
    fn repro_stale_filters_rect_after_hiding_left_pane() {
        let mut app = build_app_for_filters_mouse();
        render_filters_test(&app);
        assert!(app.filter().projects.is_empty());

        app.prefs.layout.left = false;
        render_filters_test(&app);

        handle_mouse(
            &mut app,
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 3),
        );
        assert!(
            app.filter().projects.is_empty(),
            "clicking where the sidebar used to be, after it was hidden, must not apply a stale filter"
        );
    }

    #[test]
    fn mouse_motion_does_not_request_a_redraw() {
        let mut app = build_app_for_mouse();
        render_for_mouse_test(&app);
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            assert!(!handle_mouse(&mut app, mouse(kind, 3, 4)), "{kind:?}");
        }
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn mouse_redraws_only_when_the_cursor_moves() {
        let mut app = build_app_for_mouse();
        render_for_mouse_test(&app);
        let click = mouse(MouseEventKind::Down(MouseButton::Left), 3, 4);
        assert!(handle_mouse(&mut app, click));
        assert!(
            !handle_mouse(&mut app, click),
            "re-clicking the current row"
        );
        app.cursor = 0;
        assert!(
            !handle_mouse(&mut app, mouse(MouseEventKind::ScrollUp, 3, 4)),
            "scrolling up at the top"
        );
    }

    #[test]
    fn e_resolves_to_launch_editor() {
        let mut app = build_app();
        let action = resolve(&mut app, key('E'));
        assert_eq!(action, Some(Action::LaunchEditor));
    }

    /// Write an executable fake editor that replaces its file argument with
    /// `body`. A `sh` child writes it so this process never holds a writable
    /// fd that a sibling test thread's fork could inherit (exec would then
    /// fail with ETXTBSY).
    #[cfg(unix)]
    fn fake_editor(name: &str, body: &str) -> String {
        use std::io::Write;
        use std::process::Stdio;
        let path = mktempcfg(name);
        let mut child = Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .expect("spawn sh to write fake editor");
        child
            .stdin
            .take()
            .expect("sh stdin")
            .write_all(format!("#!/bin/sh\nprintf '{body}' > \"$1\"\n").as_bytes())
            .expect("write fake editor");
        assert!(child.wait().expect("wait for sh").success());
        path.display().to_string()
    }

    /// `E` → run loop takes the pending task → editor → finish. Mirrors the
    /// run loop so a second take of the pending task can't silently drop the
    /// edit again.
    #[cfg(unix)]
    #[test]
    fn launch_editor_round_trip_saves_edited_line() {
        let mut app = build_app();
        apply_action(&mut app, Action::LaunchEditor);
        let (idx, raw) = app.take_pending_editor_task().expect("E queues the task");
        assert_eq!(raw, "a");
        let editor = fake_editor("editor-ok", "(A) edited +proj\\n");
        let result = tuxedo::editor::edit_task_line(&editor, &raw);
        app.finish_editor_edit(idx, raw, result);
        assert_eq!(app.task_raw(idx).as_deref(), Some("(A) edited +proj"));
        let on_disk = std::fs::read_to_string(&app.file_path).expect("read todo");
        assert_eq!(on_disk, "(A) edited +proj\nb\nc\n");
    }

    #[cfg(unix)]
    #[test]
    fn launch_editor_multi_line_result_leaves_file_unchanged() {
        let mut app = build_app();
        apply_action(&mut app, Action::LaunchEditor);
        let (idx, raw) = app.take_pending_editor_task().expect("E queues the task");
        let editor = fake_editor("editor-multi", "one\\ntwo\\n");
        let result = tuxedo::editor::edit_task_line(&editor, &raw);
        app.finish_editor_edit(idx, raw, result);
        assert_eq!(app.tasks().len(), 3);
        assert_eq!(app.task_raw(idx).as_deref(), Some("a"));
        let on_disk = std::fs::read_to_string(&app.file_path).expect("read todo");
        assert_eq!(on_disk, "a\nb\nc\n");
        assert!(app.flash_active().is_some_and(|f| f.contains("one line")));
    }

    /// #87: the palette's "edit todo.txt" queues the whole file for the
    /// editor, and the run loop's reload picks up what the editor wrote.
    #[cfg(unix)]
    #[test]
    fn edit_file_round_trip_reloads_the_list() {
        let mut app = build_app();
        apply_action(&mut app, Action::EditFile);
        let path = app.take_pending_editor_path().expect("queues todo.txt");
        assert_eq!(path, app.file_path);
        let editor = fake_editor("editor-file", "a\\n(B) new +proj\\nc\\n");
        tuxedo::editor::run_editor(&editor, &path).expect("editor runs");
        app.check_external_changes();
        let raws: Vec<&str> = app.tasks().iter().map(|t| t.raw.as_str()).collect();
        assert_eq!(raws, ["a", "(B) new +proj", "c"]);
    }

    #[test]
    fn help_scroll_keys_move_and_reopening_resets() {
        let mut app = build_app();
        apply_action(&mut app, Action::OpenHelp);
        handle_key(&mut app, key('j'));
        handle_key(&mut app, key('j'));
        assert_eq!(app.help_scroll(), 2);
        handle_key(&mut app, key('k'));
        assert_eq!(app.help_scroll(), 1);
        handle_key(&mut app, key('G'));
        assert_eq!(app.help_scroll(), u16::MAX, "renderer clamps the overshoot");
        handle_key(&mut app, key('g'));
        assert_eq!(app.help_scroll(), 0);
        handle_key(&mut app, key('j'));
        handle_key(&mut app, key('?'));
        assert_eq!(app.mode, Mode::Normal);
        apply_action(&mut app, Action::OpenHelp);
        assert_eq!(app.help_scroll(), 0);
    }

    struct DraftRecoveryFixture {
        dir: PathBuf,
        app: App,
    }

    impl DraftRecoveryFixture {
        fn new(name: &str) -> Self {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "tuxedo-draft-recovery-{name}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            let todo = dir.join("todo.txt");
            let content = "one two\nother +work @home\n";
            std::fs::write(&todo, content).expect("write initial todo.txt");
            let mut app = App::new(
                todo,
                content.to_string(),
                "2026-05-07".into(),
                Config::default(),
            );
            app.config_path = Some(dir.join("config.toml"));
            Self { dir, app }
        }

        fn disk(&self) -> String {
            std::fs::read_to_string(self.dir.join("todo.txt")).expect("read todo.txt")
        }

        fn press(&mut self, code: KeyCode) {
            handle_key(&mut self.app, KeyEvent::new(code, KeyModifiers::NONE));
        }

        fn keys(&mut self, s: &str) {
            for c in s.chars() {
                handle_key(&mut self.app, key(c));
            }
        }
    }

    impl Drop for DraftRecoveryFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    // `todo::block_writes_for_test` only exists in debug builds, so release
    // test runs (e.g. the Nix package's check phase) skip this test.
    #[cfg(debug_assertions)]
    #[test]
    fn failed_persist_rolls_back_store_keeps_draft_and_retries_cleanly() {
        for trigger in ['n', 'i', 'N'] {
            let mut f = DraftRecoveryFixture::new("failed-persist");
            let original = f.disk();
            f.keys(&trigger.to_string());
            f.keys(" persisted");
            let expected_draft = f.app.draft.text().to_string();

            // Block writes to todo.txt (reads keep working) so persist fails;
            // unlike a read-only directory, this also fails when tests run
            // as root.
            let blocker = todo::block_writes_for_test(&f.app.file_path);
            f.press(KeyCode::Enter);

            assert_eq!(f.app.mode, Mode::Insert, "dialog stays open on failed save");
            assert_eq!(f.app.draft.text(), expected_draft);
            assert_eq!(task_lines(&f.app), ["one two", "other +work @home"]);
            assert_eq!(f.disk(), original);

            // Unblock the write and retry the same draft.
            drop(blocker);
            f.press(KeyCode::Enter);

            assert_eq!(f.app.mode, Mode::Normal);
            assert_eq!(f.app.draft.text(), "");
            assert!(f.disk().contains("persisted"));

            // One undo restores the original file — the failed save pushed no
            // extra history entry.
            f.keys("u");
            assert_eq!(f.disk(), original);
            assert_eq!(task_lines(&f.app), ["one two", "other +work @home"]);
        }
    }

    #[test]
    fn external_reload_marks_draft_stale_when_target_line_is_ambiguous_or_gone() {
        let externals = [
            ("changed", "one two edited\nother +work @home\n"),
            ("duplicated", "one two\nother +work @home\none two\n"),
            ("deleted", "other +work @home\n"),
        ];
        for trigger in ['i', 'N'] {
            for (case, external) in externals {
                let mut f = DraftRecoveryFixture::new("stale-reload");
                f.keys(&trigger.to_string());
                f.keys(" unsaved");
                let kept = f.app.draft.text().to_string();

                std::fs::write(f.dir.join("todo.txt"), external).expect("external edit");

                // First Enter detects the reload, marks the edit stale, and
                // keeps the draft open for recovery.
                f.press(KeyCode::Enter);
                assert_eq!(f.app.mode, Mode::Insert, "{trigger} {case}");
                assert_eq!(f.app.draft.text(), kept, "{trigger} {case}");
                assert!(f.app.selection.edit_stale(), "{trigger} {case}");
                assert_eq!(f.disk(), external, "{trigger} {case}");

                // Second Enter still refuses to guess which task was meant.
                f.press(KeyCode::Enter);
                assert_eq!(f.app.mode, Mode::Insert, "{trigger} {case}");
                assert_eq!(f.app.draft.text(), kept, "{trigger} {case}");
                assert_eq!(f.disk(), external, "{trigger} {case}");

                // Cancelling clears the stale flag.
                f.press(KeyCode::Esc);
                f.press(KeyCode::Esc);
                assert_eq!(f.app.mode, Mode::Normal, "{trigger} {case}");
                assert!(!f.app.selection.edit_stale(), "{trigger} {case}");
            }
        }
    }

    #[test]
    fn external_reload_retargets_edit_and_subtask_to_the_moved_line() {
        for trigger in ['i', 'N'] {
            let mut f = DraftRecoveryFixture::new("retarget-reload");
            f.keys(&trigger.to_string());
            f.keys(" unsaved");
            let kept = f.app.draft.text().to_string();

            let external = "inserted above\none two\nother +work @home\n";
            std::fs::write(f.dir.join("todo.txt"), external).expect("external edit");

            // The Enter that discovers the reload is consumed; the dialog now
            // points at the task's new line.
            f.press(KeyCode::Enter);
            assert_eq!(f.app.mode, Mode::Insert);
            assert_eq!(f.app.draft.text(), kept);
            assert!(!f.app.selection.edit_stale());
            let target = if trigger == 'i' {
                f.app.selection.editing()
            } else {
                f.app.selection.subtask_of()
            };
            assert_eq!(target, Some(1));
            assert_eq!(f.disk(), external);

            f.press(KeyCode::Enter);
            assert_eq!(f.app.mode, Mode::Normal);
            let disk = f.disk();
            let lines: Vec<&str> = disk.lines().collect();
            assert_eq!(lines[0], "inserted above");
            assert_eq!(lines[2], "other +work @home");
            if trigger == 'i' {
                assert_eq!(lines[1], kept);
            } else {
                let id = lines[1]
                    .strip_prefix("one two id:")
                    .expect("parent gets an id");
                assert!(lines[3].ends_with(&format!("unsaved p:{id}")), "{disk}");
            }

            // One undo restores the externally edited file.
            f.keys("u");
            assert_eq!(f.disk(), external);
        }
    }

    /// A save that itself discovers the external change (the file changed
    /// between the key's reconcile and the store write) retargets too. That
    /// Enter saves nothing; the next one writes the task's new line.
    #[test]
    fn aborted_save_retargets_edit_and_next_enter_saves_moved_line() {
        let mut f = DraftRecoveryFixture::new("retarget-abort");
        f.keys("i");
        f.keys(" unsaved");
        let kept = f.app.draft.text().to_string();

        let external = "inserted above\none two\nother +work @home\n";
        std::fs::write(f.dir.join("todo.txt"), external).expect("external edit");

        assert_eq!(f.app.save_edit(), AddOutcome::Invalid);
        assert_eq!(f.app.mode, Mode::Insert);
        assert_eq!(f.app.selection.editing(), Some(1));
        assert!(!f.app.selection.edit_stale());
        assert_eq!(f.disk(), external);

        f.press(KeyCode::Enter);
        assert_eq!(f.app.mode, Mode::Normal);
        assert_eq!(
            f.disk(),
            format!("inserted above\n{kept}\nother +work @home\n")
        );

        f.keys("u");
        assert_eq!(f.disk(), external);
    }

    #[test]
    fn persistent_read_error_keeps_draft_usable_and_blocks_unverified_writes() {
        for edit in [false, true] {
            let mut f = DraftRecoveryFixture::new("read-error");
            let original = f.disk();
            f.keys(if edit { "i" } else { "n" });
            f.keys(" recover");

            // Make todo.txt unreadable (invalid UTF-8) and drop a pending inbox
            // capture that must NOT be drained over unverified disk state.
            let unreadable = [0xff, 0xfe, b'\n'];
            std::fs::write(f.dir.join("todo.txt"), unreadable).expect("write bad utf8");
            let inbox = "incoming due:2026-11-15\n";
            std::fs::write(f.dir.join("inbox.txt"), inbox).expect("write inbox");

            // Local draft editing still works while read fails.
            f.keys("!");
            assert!(f.app.draft.text().ends_with("recover!"));
            let intended = f.app.draft.text().to_string();

            // Submit refuses to write or drain inbox while unreadable.
            f.press(KeyCode::Enter);
            assert_eq!(f.app.mode, Mode::Insert);
            assert_eq!(f.app.draft.text(), intended);
            assert_eq!(
                std::fs::read(f.dir.join("todo.txt")).expect("read raw bytes"),
                unreadable
            );
            assert_eq!(
                std::fs::read_to_string(f.dir.join("inbox.txt")).expect("read inbox"),
                inbox
            );

            // Restore readable file; Enter now saves the retained draft once.
            std::fs::write(f.dir.join("todo.txt"), &original).expect("restore todo.txt");
            f.press(KeyCode::Enter);
            assert_eq!(f.app.mode, Mode::Normal);
            assert_eq!(f.disk().matches("recover!").count(), 1);
        }
    }
}
