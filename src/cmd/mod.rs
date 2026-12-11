//! One-shot CLI commands (a todo.txt-cli-style surface), driving the headless
//! [`Store`]. A recognized subcommand runs once; otherwise the binary launches
//! the TUI.

mod addons;
mod color;
mod json;

use anyhow::{Context, Result};

use crate::app::Filter;
use crate::config::Config;
use crate::core::filter as corefilter;
use crate::core::{
    AddOutcome, ArchiveOutcome, CompleteOutcome, DeleteOutcome, EditOutcome, PriorityOutcome, Store,
};
use crate::todo::Task;

static STDOUT_CLOSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set when a stdout write failed with anything but `BrokenPipe` (e.g.
/// ENOSPC/EIO on a redirected stdout): the output is truncated, so the
/// command must not report success.
static STDOUT_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a stdout write failed with an error other than `BrokenPipe`.
pub fn stdout_failed() -> bool {
    STDOUT_FAILED.load(std::sync::atomic::Ordering::Relaxed)
}

/// A successful exit becomes 1 when stdout output was lost to a write
/// error; any other code is kept.
fn exit_code_after_output(code: i32, stdout_failed: bool) -> i32 {
    if code == 0 && stdout_failed { 1 } else { code }
}

/// Write `args` to the locked stdout. Once a write fails (a reader such as
/// `head` closed the pipe: `BrokenPipe`), every later write is dropped
/// instead of panicking, so a command still finishes normally — including
/// its post-commit hook. Other write errors are reported once on stderr and
/// recorded in [`stdout_failed`], turning a 0 exit code into 1.
/// Use through [`out!`](crate::out) / [`outln!`](crate::outln).
#[doc(hidden)]
pub fn write_stdout(args: std::fmt::Arguments<'_>) {
    use std::sync::atomic::Ordering;
    if STDOUT_CLOSED.load(Ordering::Relaxed) {
        return;
    }
    if let Err(e) = write_stdout_raw(args) {
        STDOUT_CLOSED.store(true, Ordering::Relaxed);
        if e.kind() != std::io::ErrorKind::BrokenPipe {
            STDOUT_FAILED.store(true, Ordering::Relaxed);
            // Not `eprintln!`: stderr often shares the full disk
            // (`> file 2>&1`) and a panic would abort under `panic = "abort"`.
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(), "tuxedo: writing to stdout: {e}");
        }
    }
}

#[cfg(not(test))]
fn write_stdout_raw(args: std::fmt::Arguments<'_>) -> std::io::Result<()> {
    use std::io::Write;
    std::io::stdout().lock().write_fmt(args)
}

/// Under `cargo test`, go through `print!` so libtest captures the output.
#[cfg(test)]
fn write_stdout_raw(args: std::fmt::Arguments<'_>) -> std::io::Result<()> {
    print!("{args}");
    Ok(())
}

/// `print!` that never panics on a closed stdout; see [`cmd::write_stdout`](crate::cmd::write_stdout).
#[macro_export]
macro_rules! out {
    ($($t:tt)*) => {
        $crate::cmd::write_stdout(::std::format_args!($($t)*))
    };
}

/// `println!` that never panics on a closed stdout; see [`cmd::write_stdout`](crate::cmd::write_stdout).
#[macro_export]
macro_rules! outln {
    () => {
        $crate::cmd::write_stdout(::std::format_args!("\n"))
    };
    ($($t:tt)*) => {
        $crate::cmd::write_stdout(::std::format_args!("{}\n", ::std::format_args!($($t)*)))
    };
}

/// Parsed global options shared by every subcommand.
struct Args {
    json: bool,
    /// `-f`/`--force`: skip confirmation prompts (matches todo.sh's `-f`).
    force: bool,
    /// `--dry-run`: report planned changes without writing (`sync-vdir`).
    dry_run: bool,
    /// `-c`/`--color` → `Some(true)`, `-p`/`--plain` → `Some(false)`; the
    /// last one wins (todo.sh). `None` defers to the environment.
    color: Option<bool>,
    /// `--search-up`: find `todo.txt` in the nearest ancestor directory.
    search_up: bool,
    /// Positional arguments; everything after a `--` lands here verbatim.
    free: Vec<String>,
}

fn parse_args(rest: &[String]) -> Result<Args, String> {
    let mut json = false;
    let mut force = false;
    let mut dry_run = false;
    let mut color = None;
    let mut search_up = false;
    let mut free = Vec::new();
    let mut iter = rest.iter();
    for a in iter.by_ref() {
        match a.as_str() {
            // End of options: everything after is passed through verbatim.
            "--" => break,
            "--json" => json = true,
            "-f" | "--force" => force = true,
            "--dry-run" => dry_run = true,
            "-c" | "--color" => color = Some(true),
            "-p" | "--plain" => color = Some(false),
            "--search-up" => search_up = true,
            s if s.starts_with('-') && s != "-" => {
                return Err(format!("unknown option: {s}"));
            }
            _ => free.push(a.clone()),
        }
    }
    free.extend(iter.cloned());
    Ok(Args {
        json,
        force,
        dry_run,
        color,
        search_up,
        free,
    })
}

/// Whether config enables walking up parent directories for `todo.txt`.
pub fn search_parent_dirs(cfg: &Config) -> bool {
    cfg.search_parent_dirs.unwrap_or(false)
}

/// tuxedo's own commands (todo.sh has no such action). Unlike todo.sh's
/// commands, an add-on can't override these: `tuxedo ACTION` always runs the
/// built-in. Every tuxedo-specific command belongs here, whether it is
/// dispatched by [`run_builtin`] (and so also listed in [`SUBCOMMANDS`]) or
/// by `main`.
pub const PROTECTED_COMMANDS: &[&str] = &[
    "help",
    "update",
    "listaddons",
    "command",
    "serve",
    "sync-vdir",
];

/// Every one-shot command and alias [`run_builtin`] dispatches. An add-on of
/// the same name overrides a todo.sh-compatible one, as in todo.sh
/// (`tuxedo command ACTION` runs the built-in regardless); tuxedo's own are
/// also in [`PROTECTED_COMMANDS`].
const SUBCOMMANDS: &[&str] = &[
    "add",
    "a",
    "append",
    "app",
    "prepend",
    "prep",
    "replace",
    "edit",
    "e",
    "pri",
    "p",
    "depri",
    "dp",
    "done",
    "do",
    "complete",
    "del",
    "rm",
    "archive",
    "list",
    "ls",
    "listall",
    "lsa",
    "listpri",
    "lsp",
    "listproj",
    "lsprj",
    "listcon",
    "lsc",
    "sync-vdir",
];

/// Locate the subcommand: the first non-global token, if it is a known
/// subcommand. Returns its index in `argv`. Global flags (`--json`, `-f`/
/// `--force`, `-c`/`--color`, `-p`/`--plain`, `--search-up`) may precede
/// it, todo.sh-style.
fn find_subcommand(argv: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        if is_global_flag(a) {
            i += 1;
        } else {
            return SUBCOMMANDS
                .contains(&a.to_lowercase().as_str())
                .then_some(i);
        }
    }
    None
}

/// Try to run a one-shot CLI command from the full argument list (everything
/// after the binary name). Returns `Ok(None)` when the args are not a CLI
/// invocation, so the caller falls through to the TUI. Otherwise returns the
/// process exit code (0 ok, 1 user error, 2 usage error).
pub fn run(argv: &[String]) -> Result<Option<i32>> {
    let code = run_inner(argv)?;
    Ok(code.map(|c| exit_code_after_output(c, stdout_failed())))
}

fn run_inner(argv: &[String]) -> Result<Option<i32>> {
    let Some(pos) = argv.iter().position(|a| !is_global_flag(a)) else {
        return run_builtin(argv);
    };
    let token = argv[pos].as_str();
    // todo.sh lowercases the action before lookup and dispatch.
    let action = token.to_lowercase();
    match action.as_str() {
        // todo.sh: `command ACTION` runs the built-in, bypassing add-ons.
        "command" => {
            let mut rest = argv.to_vec();
            rest.remove(pos);
            match run_builtin(&rest)? {
                Some(code) => Ok(Some(code)),
                None => Ok(Some(usage("command ACTION [args...]"))),
            }
        }
        "listaddons" => {
            let Some(names) = addons::list() else {
                if addons::actions_dir_value().is_empty() {
                    // Surfaces the warn-once note for a relative `HOME`.
                    let _ = crate::xdg::config_home();
                    eprintln!(
                        "TODO: no add-on directory: set TODO_ACTIONS_DIR or an absolute HOME"
                    );
                    return Ok(Some(1));
                }
                eprintln!(
                    "TODO: '{}' does not exist.",
                    addons::actions_dir_value().to_string_lossy()
                );
                return Ok(Some(1));
            };
            for name in names {
                crate::outln!("{name}");
            }
            Ok(Some(0))
        }
        a if addon_candidate(token, a) => match addons::find(a) {
            Ok(Some(exe)) => {
                let globals = &argv[..pos];
                let force = globals.iter().any(|a| a == "-f" || a == "--force");
                let search_up = globals.iter().any(|a| a == "--search-up")
                    || search_parent_dirs(&Config::load());
                addons::run(&exe, a, &argv[pos + 1..], force, search_up).map(Some)
            }
            Ok(None) => run_builtin(argv),
            Err(e) => {
                eprintln!("TODO: {e}");
                Ok(Some(1))
            }
        },
        _ => run_builtin(argv),
    }
}

/// Options accepted before the subcommand, todo.sh-style.
fn is_global_flag(a: &str) -> bool {
    matches!(
        a,
        "--json"
            | "-f"
            | "--force"
            | "-c"
            | "--color"
            | "-p"
            | "--plain"
            | "--search-up"
            | "--dry-run"
    )
}

/// Whether `token` may name an add-on. Add-ons override todo.sh's built-in
/// commands ([`SUBCOMMANDS`]), as in todo.sh; tuxedo's own commands
/// ([`PROTECTED_COMMANDS`]) are never shadowed. Any other token is an add-on
/// only when no file or directory of that name exists, so `tuxedo notes.txt`
/// still opens the file. `action` is `token` lowercased.
fn addon_candidate(token: &str, action: &str) -> bool {
    if PROTECTED_COMMANDS.contains(&action) {
        return false;
    }
    SUBCOMMANDS.contains(&action) || !std::path::Path::new(token).exists()
}

fn run_builtin(argv: &[String]) -> Result<Option<i32>> {
    let Some(cmd_pos) = find_subcommand(argv) else {
        return Ok(None);
    };
    let cmd = argv[cmd_pos].to_lowercase();
    // Everything except the subcommand token is options + the command's args.
    let mut rest: Vec<String> = Vec::with_capacity(argv.len().saturating_sub(1));
    rest.extend_from_slice(&argv[..cmd_pos]);
    rest.extend_from_slice(&argv[cmd_pos + 1..]);

    let args = match parse_args(&rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("tuxedo: {e}");
            return Ok(Some(2));
        }
    };
    if args.dry_run && cmd != "sync-vdir" {
        eprintln!("tuxedo: --dry-run is only supported by sync-vdir");
        return Ok(Some(2));
    }

    // Path resolution: ./todo.txt (or, with search-up, the nearest ancestor
    // todo.txt), then $TODO_FILE / $TODO_DIR / $DONE_FILE. With none of
    // those, read-only commands show the bundled sample; mutating ones
    // refuse, since writes to the throwaway sample would be lost (and
    // `sync-vdir` would sync the sample against a real calendar).
    let cfg = Config::load();
    let search_up = args.search_up || search_parent_dirs(&cfg);
    let target = crate::cli::resolve_target(None, search_up).context("resolving todo file")?;
    let crate::cli::Resolved { todo: path, done } = match target {
        crate::cli::Target::File(r) => r,
        crate::cli::Target::FirstRun if is_mutating_command(&cmd) => {
            return Ok(Some(store_error(
                args.json,
                &cmd,
                "no todo.txt found; set TODO_FILE or TODO_DIR, or run from the directory holding todo.txt",
            )));
        }
        crate::cli::Target::FirstRun => {
            crate::cli::sample_path().context("writing the sample todo file")?
        }
    };
    let body = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut store = Store::open_sync_with_done(path, done, body, today);
    let mut config_vdir = None;
    if is_mutating_command(&cmd) {
        store.set_hooks(cfg.hooks);
        store.set_track_updated(cfg.track_updated.unwrap_or(false));
        config_vdir = cfg.vdir;
    }

    let json = args.json;
    let force = args.force;
    let pos = &args.free;
    let palette = (!json
        && color::enabled(
            args.color,
            std::env::var("TODOTXT_PLAIN").ok().as_deref(),
            std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()),
            std::io::IsTerminal::is_terminal(&std::io::stdout()),
        ))
    .then(color::Palette::from_env);
    let palette = palette.as_ref();
    let mut code = match cmd.as_str() {
        "add" | "a" => cmd_add(&mut store, pos, json),
        "append" | "app" => cmd_text_op(&mut store, pos, json, TextOp::Append),
        "prepend" | "prep" => cmd_text_op(&mut store, pos, json, TextOp::Prepend),
        "replace" => cmd_text_op(&mut store, pos, json, TextOp::Replace),
        "pri" | "p" => cmd_pri(&mut store, pos, json),
        "depri" | "dp" => cmd_depri(&mut store, pos, json),
        "done" | "do" | "complete" => {
            let done_status = Config::load().effective_done_status();
            cmd_done(&mut store, pos, json, done_status.as_deref())
        }
        "del" | "rm" => cmd_del(&mut store, pos, json, force),
        "archive" => cmd_archive(&mut store, json),
        "list" | "ls" => cmd_list(&store, pos, json, palette),
        "listall" | "lsa" => cmd_listall(&store, pos, json, palette),
        "listpri" | "lsp" => cmd_listpri(&store, pos, json, palette),
        "listproj" | "lsprj" => cmd_listtags(&store, json, TagKind::Project, palette),
        "listcon" | "lsc" => cmd_listtags(&store, json, TagKind::Context, palette),
        "edit" | "e" => cmd_edit(&mut store, pos, json),
        "sync-vdir" => cmd_sync_vdir(&mut store, pos, json, args.dry_run, config_vdir),
        other => {
            eprintln!("tuxedo: unknown command: {other}");
            2
        }
    };
    // One hook run for the whole command, after every mutation committed.
    if let Some(run) = store.run_pending_hook()
        && run.report.failed()
    {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr().lock(),
            "tuxedo: {}",
            run.report.diagnostic()
        );
        if code == 0 {
            code = 1;
        }
    }
    Ok(Some(code))
}

fn is_mutating_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "add"
            | "a"
            | "append"
            | "app"
            | "prepend"
            | "prep"
            | "replace"
            | "edit"
            | "e"
            | "pri"
            | "p"
            | "depri"
            | "dp"
            | "done"
            | "do"
            | "complete"
            | "del"
            | "rm"
            | "archive"
            | "sync-vdir"
    )
}

// ----- helpers -----------------------------------------------------------

fn usage(msg: impl std::fmt::Display) -> i32 {
    eprintln!("usage: tuxedo {msg}");
    2
}

/// Parse a 1-based task number against the live list, returning a 0-based index.
fn parse_index(s: &str, len: usize) -> Result<usize, String> {
    let n: usize = s.parse().map_err(|_| format!("not a task number: {s}"))?;
    if n == 0 || n > len {
        return Err(format!("no task {n}"));
    }
    Ok(n - 1)
}

/// The message prefix todo.sh derives from the file name: the basename up to
/// the first `.`, uppercased (e.g. `todo.txt` → `TODO`).
fn file_prefix(store: &Store) -> String {
    store
        .file_path()
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.split('.').next())
        .unwrap_or("TODO")
        .to_uppercase()
}

/// Emit a single-task JSON success object (`{"ok":true,"action":..,"task":..}`).
fn json_task(action: &str, n: usize, t: &Task) {
    let mut s = String::from("{\"ok\":true,\"action\":\"");
    s.push_str(action);
    s.push_str("\",\"task\":");
    json::task_object(n, t, &mut s);
    s.push('}');
    crate::outln!("{s}");
}

fn store_error(json: bool, action: &str, e: impl std::fmt::Display) -> i32 {
    if json {
        let mut s = String::from("{\"ok\":false,\"action\":\"");
        s.push_str(action);
        s.push_str("\",\"error\":");
        json::esc(&e.to_string(), &mut s);
        s.push('}');
        eprintln!("{s}");
    } else {
        eprintln!("tuxedo: {e}");
    }
    1
}

// ----- mutating commands -------------------------------------------------

fn cmd_add(store: &mut Store, pos: &[String], json: bool) -> i32 {
    let text = pos.join(" ");
    if text.trim().is_empty() {
        return usage("add TEXT...");
    }
    match store.add_line(&text) {
        AddOutcome::Added { abs } => {
            let n = abs + 1;
            if json {
                json_task("add", n, &store.tasks()[abs]);
            } else {
                crate::outln!("{n} {}", crate::todo::single_line(&store.tasks()[abs].raw));
                crate::outln!("{}: {n} added.", file_prefix(store));
            }
            0
        }
        AddOutcome::Empty => usage("add TEXT..."),
        AddOutcome::Aborted(_) => store_error(json, "add", "file changed on disk; nothing added"),
        AddOutcome::Error(e) => store_error(json, "add", e),
    }
}

enum TextOp {
    Append,
    Prepend,
    Replace,
}

fn cmd_text_op(store: &mut Store, pos: &[String], json: bool, op: TextOp) -> i32 {
    let name = match op {
        TextOp::Append => "append",
        TextOp::Prepend => "prepend",
        TextOp::Replace => "replace",
    };
    if pos.len() < 2 {
        return usage(format!("{name} N TEXT..."));
    }
    let len = store.tasks().len();
    let abs = match parse_index(&pos[0], len) {
        Ok(i) => i,
        Err(e) => return store_error(json, name, e),
    };
    let text = pos[1..].join(" ");
    // Capture the pre-edit line so `replace` can echo it like todo.sh.
    let old_raw = store.tasks()[abs].raw.clone();
    let outcome = match op {
        TextOp::Append => store.append_at(abs, &text),
        TextOp::Prepend => store.prepend_at(abs, &text),
        TextOp::Replace => store.edit_line(abs, &text),
    };
    match outcome {
        EditOutcome::Saved { abs } => {
            let n = abs + 1;
            let t = &store.tasks()[abs];
            if json {
                json_task(name, n, t);
            } else if matches!(op, TextOp::Replace) {
                // todo.sh: old line, "Replaced task with:", new line.
                crate::outln!("{n} {}", crate::todo::single_line(&old_raw));
                crate::outln!("TODO: Replaced task with:");
                crate::outln!("{n} {}", crate::todo::single_line(&t.raw));
            } else {
                // append/prepend: just the updated, renumbered line.
                crate::outln!("{n} {}", crate::todo::single_line(&t.raw));
            }
            0
        }
        EditOutcome::Empty => usage(format!("{name} N TEXT...")),
        EditOutcome::OutOfRange => store_error(json, name, format!("no task {}", abs + 1)),
        EditOutcome::TermNotFound => store_error(json, name, "term not found"),
        EditOutcome::Aborted(_) => store_error(json, name, "file changed on disk; nothing changed"),
        EditOutcome::Error(e) => store_error(json, name, e),
    }
}

fn cmd_edit(store: &mut Store, pos: &[String], json: bool) -> i32 {
    if pos.is_empty() {
        return usage("edit N");
    }
    let len = store.tasks().len();
    let abs = match parse_index(&pos[0], len) {
        Ok(i) => i,
        Err(e) => return store_error(json, "edit", e),
    };
    let Some(editor) = crate::editor::editor_from_env() else {
        return store_error(json, "edit", crate::editor::NO_EDITOR);
    };
    let old_raw = store.tasks()[abs].raw.clone();
    let new_raw = match crate::editor::edit_task_line(&editor, &old_raw) {
        Ok(Some(line)) => line,
        Ok(None) => return 0,
        Err(e) => return store_error(json, "edit", format!("{e:#}")),
    };
    match store.edit_line(abs, &new_raw) {
        EditOutcome::Saved { abs } => {
            let n = abs + 1;
            let t = &store.tasks()[abs];
            if json {
                json_task("edit", n, t);
            } else {
                crate::outln!("{n} {}", crate::todo::single_line(&old_raw));
                crate::outln!("TODO: Edited task to:");
                crate::outln!("{n} {}", crate::todo::single_line(&t.raw));
            }
            0
        }
        EditOutcome::Empty => store_error(json, "edit", "task text cannot be empty"),
        EditOutcome::OutOfRange => store_error(json, "edit", format!("no task {}", abs + 1)),
        EditOutcome::TermNotFound => store_error(json, "edit", "term not found"),
        EditOutcome::Aborted(_) => {
            store_error(json, "edit", "file changed on disk; nothing changed")
        }
        EditOutcome::Error(e) => store_error(json, "edit", e),
    }
}

fn cmd_pri(store: &mut Store, pos: &[String], json: bool) -> i32 {
    if pos.len() != 2 {
        return usage("pri N PRIORITY");
    }
    let len = store.tasks().len();
    let abs = match parse_index(&pos[0], len) {
        Ok(i) => i,
        Err(e) => return store_error(json, "pri", e),
    };
    let p = pos[1].to_uppercase();
    let mut chars = p.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return usage("pri N PRIORITY (A-Z)");
    };
    if !c.is_ascii_uppercase() {
        return usage("pri N PRIORITY (A-Z)");
    }
    let prefix = file_prefix(store);
    let old = store.tasks()[abs].priority;
    match store.set_priority_at(abs, Some(c)) {
        PriorityOutcome::Changed { abs, priority } => {
            let n = abs + 1;
            let t = &store.tasks()[abs];
            if json {
                json_task("pri", n, t);
            } else {
                crate::outln!("{n} {}", crate::todo::single_line(&t.raw));
                let new = priority.unwrap_or(c);
                match old {
                    Some(o) if o != new => {
                        crate::outln!("{prefix}: {n} re-prioritized from ({o}) to ({new}).")
                    }
                    _ => crate::outln!("{prefix}: {n} prioritized ({new})."),
                }
            }
            0
        }
        PriorityOutcome::OutOfRange => store_error(json, "pri", format!("no task {}", abs + 1)),
        PriorityOutcome::TaskDone => store_error(
            json,
            "pri",
            format!("task {} is done; reactivate it first", abs + 1),
        ),
        PriorityOutcome::Aborted(_) => {
            store_error(json, "pri", "file changed on disk; nothing changed")
        }
        PriorityOutcome::Error(e) => store_error(json, "pri", e),
    }
}

fn cmd_depri(store: &mut Store, pos: &[String], json: bool) -> i32 {
    if pos.is_empty() {
        return usage("depri N...");
    }
    let prefix = file_prefix(store);
    let len = store.tasks().len();
    let mut indices = Vec::new();
    for s in pos {
        match parse_index(s, len) {
            Ok(i) => indices.push(i),
            Err(e) => return store_error(json, "depri", e),
        }
    }
    let mut code = 0;
    for abs in indices {
        match store.set_priority_at(abs, None) {
            PriorityOutcome::Changed { abs, .. } => {
                let n = abs + 1;
                let t = &store.tasks()[abs];
                if json {
                    json_task("depri", n, t);
                } else {
                    crate::outln!("{n} {}", crate::todo::single_line(&t.raw));
                    crate::outln!("{prefix}: {n} deprioritized.");
                }
            }
            PriorityOutcome::OutOfRange => {
                code = store_error(json, "depri", format!("no task {}", abs + 1))
            }
            PriorityOutcome::TaskDone => {
                code = store_error(
                    json,
                    "depri",
                    format!("task {} is done; reactivate it first", abs + 1),
                )
            }
            // The store reloaded a changed file: the remaining numbers may
            // now name other tasks, so stop.
            PriorityOutcome::Aborted(_) => {
                code = store_error(json, "depri", "file changed on disk; nothing changed");
                break;
            }
            PriorityOutcome::Error(e) => code = store_error(json, "depri", e),
        }
    }
    code
}

/// `done_status` (when configured) is set on each completed task, as `x`
/// does in the TUI.
fn cmd_done(store: &mut Store, pos: &[String], json: bool, done_status: Option<&str>) -> i32 {
    if pos.is_empty() {
        return usage("done N...");
    }
    let len = store.tasks().len();
    let mut indices = Vec::new();
    for s in pos {
        match parse_index(s, len) {
            Ok(i) => indices.push(i),
            Err(e) => return store_error(json, "done", e),
        }
    }
    // Process highest-first so a recurrence successor inserted after a row
    // doesn't shift the indices of rows we haven't completed yet.
    indices.sort_unstable();
    indices.dedup();
    indices.reverse();

    let prefix = file_prefix(store);
    // (number, completed task, optional (next number, spawned task))
    type Completed = (usize, Task, Option<(usize, Task)>);
    let mut completed: Vec<Completed> = Vec::new();
    let mut code = 0;
    for abs in indices {
        let Some(task) = store.tasks().get(abs) else {
            code = store_error(json, "done", format!("no task {}", abs + 1));
            break;
        };
        if task.done {
            code = store_error(json, "done", format!("task {} already done", abs + 1));
            continue;
        }
        match store.toggle_complete_with_status(abs, done_status.map(Some)) {
            CompleteOutcome::Completed { abs, .. } => {
                completed.push((abs + 1, store.tasks()[abs].clone(), None));
            }
            CompleteOutcome::CompletedSpawned { abs, next, .. } => {
                completed.push((
                    abs + 1,
                    store.tasks()[abs].clone(),
                    Some((next + 1, store.tasks()[next].clone())),
                ));
            }
            CompleteOutcome::Uncompleted { .. } | CompleteOutcome::OutOfRange => {}
            // The store reloaded a changed file: the remaining numbers may
            // now name other tasks, so stop.
            CompleteOutcome::Aborted(_) => {
                code = store_error(json, "done", "file changed on disk; nothing done");
                break;
            }
            CompleteOutcome::Error(e) => code = store_error(json, "done", e),
        }
    }
    completed.reverse(); // back to ascending for display
    if json {
        let refs: Vec<(usize, &Task)> = completed.iter().map(|(n, t, _)| (*n, t)).collect();
        crate::outln!(
            "{{\"ok\":{},\"action\":\"done\",\"tasks\":{}}}",
            code == 0,
            json::task_array(&refs)
        );
    } else {
        for (n, t, next) in &completed {
            // todo.sh format for the completion itself.
            crate::outln!("{n} {}", crate::todo::single_line(&t.raw));
            crate::outln!("{prefix}: {n} marked as done.");
            // Recurrence is a tuxedo feature todo.sh lacks; surface the spawned
            // next instance as a freshly-added task in the same idiom.
            if let Some((nn, nt)) = next {
                crate::outln!("{nn} {}", crate::todo::single_line(&nt.raw));
                crate::outln!("{prefix}: {nn} added.");
            }
        }
    }
    code
}

/// Ask the user to confirm an action on stdin (todo.sh-style). Returns false on
/// anything but an affirmative answer, including EOF (piped/non-interactive).
fn confirm(prompt: &str) -> bool {
    use std::io::Write;
    crate::out!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(n) if n > 0 => matches!(line.trim(), "y" | "Y" | "yes" | "YES"),
        _ => false,
    }
}

fn cmd_del(store: &mut Store, pos: &[String], json: bool, force: bool) -> i32 {
    if pos.is_empty() {
        return usage("del N [TERM]");
    }
    let prefix = file_prefix(store);
    let len = store.tasks().len();
    let all_numeric = pos.iter().all(|s| s.parse::<usize>().is_ok());

    if !all_numeric {
        // `del N TERM` — remove a single whitespace term from one task. todo.sh
        // does not prompt for term removal, only whole-task deletion.
        let abs = match parse_index(&pos[0], len) {
            Ok(i) => i,
            Err(e) => return store_error(json, "del", e),
        };
        let term = pos[1..].join(" ");
        let old_raw = store.tasks()[abs].raw.clone();
        return match store.remove_term_at(abs, &term) {
            EditOutcome::Saved { abs } => {
                let n = abs + 1;
                if json {
                    json_task("del", n, &store.tasks()[abs]);
                } else {
                    // todo.sh: old line, "Removed '..' from task.", new line.
                    crate::outln!("{n} {}", crate::todo::single_line(&old_raw));
                    crate::outln!(
                        "{prefix}: Removed '{}' from task.",
                        crate::todo::single_line(&term)
                    );
                    crate::outln!("{n} {}", crate::todo::single_line(&store.tasks()[abs].raw));
                }
                0
            }
            EditOutcome::TermNotFound => store_error(
                json,
                "del",
                format!("term '{term}' not found on task {}", abs + 1),
            ),
            EditOutcome::OutOfRange => store_error(json, "del", format!("no task {}", abs + 1)),
            EditOutcome::Empty => usage("del N TERM"),
            EditOutcome::Aborted(_) => {
                store_error(json, "del", "file changed on disk; nothing changed")
            }
            EditOutcome::Error(e) => store_error(json, "del", e),
        };
    }

    // `del N...` — delete whole tasks. Highest-first so removals don't shift.
    let mut indices = Vec::new();
    for s in pos {
        match parse_index(s, len) {
            Ok(i) => indices.push(i),
            Err(e) => return store_error(json, "del", e),
        }
    }
    indices.sort_unstable();
    indices.dedup();
    indices.reverse();
    let mut removed: Vec<(usize, Task)> = Vec::new();
    let mut code = 0;
    for abs in indices {
        let Some(task) = store.tasks().get(abs).cloned() else {
            code = store_error(json, "del", format!("no task {}", abs + 1));
            break;
        };
        // todo.sh prompts before each deletion unless `-f`/`--force`.
        if !force
            && !confirm(&format!(
                "Delete '{}'? (y/n) ",
                crate::todo::single_line(&task.raw)
            ))
        {
            if !json {
                crate::outln!("TODO: No tasks were deleted.");
            }
            continue;
        }
        match store.delete(abs) {
            DeleteOutcome::Deleted { .. } => removed.push((abs + 1, task)),
            DeleteOutcome::OutOfRange => {
                code = store_error(json, "del", format!("no task {}", abs + 1))
            }
            // The store reloaded a changed file: the remaining numbers may
            // now name other tasks, so stop.
            DeleteOutcome::Aborted(_) => {
                code = store_error(json, "del", "file changed on disk; nothing deleted");
                break;
            }
            DeleteOutcome::Error(e) => code = store_error(json, "del", e),
        }
    }
    removed.reverse();
    if json {
        let refs: Vec<(usize, &Task)> = removed.iter().map(|(n, t)| (*n, t)).collect();
        crate::outln!(
            "{{\"ok\":{},\"action\":\"del\",\"tasks\":{}}}",
            code == 0,
            json::task_array(&refs)
        );
    } else {
        for (n, t) in &removed {
            crate::outln!("{n} {}", crate::todo::single_line(&t.raw));
            crate::outln!("{prefix}: {n} deleted.");
        }
    }
    code
}

fn cmd_archive(store: &mut Store, json: bool) -> i32 {
    let path = store.file_path().display().to_string();
    // Capture the completed lines before they move, so we can echo them like
    // todo.sh (which greps `^x ` from the file in verbose mode).
    let moved: Vec<String> = store
        .tasks()
        .iter()
        .filter(|t| t.done)
        .map(|t| t.raw.clone())
        .collect();
    match store.archive_completed() {
        ArchiveOutcome::Archived { count } => {
            if json {
                crate::outln!("{{\"ok\":true,\"action\":\"archive\",\"count\":{count}}}");
            } else {
                for line in &moved {
                    crate::outln!("{}", crate::todo::single_line(line));
                }
                crate::outln!("TODO: {path} archived.");
            }
            0
        }
        ArchiveOutcome::Nothing => {
            if json {
                crate::outln!("{{\"ok\":true,\"action\":\"archive\",\"count\":0}}");
            } else {
                // todo.sh prints this unconditionally; nothing moved is just
                // an empty grep.
                crate::outln!("TODO: {path} archived.");
            }
            0
        }
        ArchiveOutcome::Aborted(_) => {
            store_error(json, "archive", "file changed on disk; nothing archived")
        }
        ArchiveOutcome::Error(e) => store_error(json, "archive", e),
    }
}

fn cmd_sync_vdir(
    store: &mut Store,
    pos: &[String],
    json: bool,
    dry_run: bool,
    config_vdir: Option<String>,
) -> i32 {
    let dir = match (pos, config_vdir) {
        ([dir], _) => std::path::PathBuf::from(dir),
        ([], Some(dir)) => crate::note::expand_tilde(dir.trim()),
        _ => return usage("sync-vdir [DIR]  (DIR defaults to `vdir` in config.toml)"),
    };
    if !dir.is_dir() {
        return store_error(
            json,
            "sync-vdir",
            format!("{}: not a directory", dir.display()),
        );
    }
    let Some(state) = crate::vdir::state_path(store.file_path(), &dir) else {
        return store_error(json, "sync-vdir", "no state directory: set HOME");
    };
    let report = match crate::vdir::sync(store, &dir, &state, dry_run) {
        Ok(r) => r,
        Err(e) => return store_error(json, "sync-vdir", format!("{e:#}")),
    };
    if json {
        let mut s = String::from("{\"ok\":true,\"action\":\"sync-vdir\",\"dry_run\":");
        s.push_str(if dry_run { "true" } else { "false" });
        s.push_str(",\"uids_assigned\":");
        s.push_str(&report.uids_assigned.to_string());
        s.push_str(",\"changes\":[");
        for (i, c) in report.changes.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str("{\"op\":\"");
            s.push_str(c.kind.as_str());
            s.push_str("\",\"uid\":");
            json::esc(&c.uid, &mut s);
            s.push_str(",\"summary\":");
            json::esc(&c.summary, &mut s);
            s.push('}');
        }
        s.push_str("],\"warnings\":");
        s.push_str(&json::string_array(&report.warnings));
        s.push('}');
        crate::outln!("{s}");
        return 0;
    }
    for w in &report.warnings {
        eprintln!("tuxedo: {}", crate::todo::single_line(w));
    }
    for c in &report.changes {
        crate::outln!(
            "{:<12} {} (uid:{})",
            c.kind.as_str(),
            crate::todo::single_line(&c.summary),
            crate::todo::single_line(&c.uid)
        );
    }
    let mut footer = format!("{}: ", file_prefix(store));
    footer.push_str(&match report.changes.len() {
        0 => "already in sync".to_string(),
        1 => "1 change".to_string(),
        n => format!("{n} changes"),
    });
    match report.conflicts() {
        0 => {}
        n => footer.push_str(&format!(", {n} conflict(s) resolved in favour of todo.txt")),
    }
    if report.uids_assigned > 0 {
        footer.push_str(&format!(", {} uid tag(s) added", report.uids_assigned));
    }
    footer.push_str(if dry_run {
        " (dry run, nothing written)."
    } else {
        "."
    });
    crate::outln!("{footer}");
    0
}

// ----- listing commands --------------------------------------------------

/// Build a [`Filter`] from `list` TERM tokens: `+proj`, `@ctx`, else text.
fn filter_from_terms(terms: &[String]) -> Filter {
    let mut f = Filter::default();
    let mut needle = String::new();
    for t in terms {
        if let Some(p) = t.strip_prefix('+').filter(|s| !s.is_empty()) {
            f.projects = vec![p.to_string()];
        } else if let Some(c) = t.strip_prefix('@').filter(|s| !s.is_empty()) {
            f.contexts = vec![c.to_string()];
        } else {
            if !needle.is_empty() {
                needle.push(' ');
            }
            needle.push_str(t);
        }
    }
    f.search = needle;
    f
}

/// Indices into `tasks` matching `filter` (with an optional extra predicate),
/// ordered like todo.sh's default: a case-insensitive sort of the full task
/// line (`sort -f -k2 -b`), ties broken by file position.
fn matching_indices(
    tasks: &[Task],
    filter: &Filter,
    today: &str,
    extra: impl Fn(&Task) -> bool,
) -> Vec<usize> {
    // Resolved once for the whole list rather than per task; see the same
    // hoist in `app::visibility::rebuild_list_cache`.
    let needle = (!filter.search.is_empty()).then(|| {
        let mode = Config::load().search_mode.unwrap_or_default();
        corefilter::resolve_needle(&filter.search, today, mode)
    });
    let mut idxs: Vec<usize> = (0..tasks.len())
        .filter(|&i| {
            corefilter::passes_user_filter(&tasks[i], filter, needle.as_ref()) && extra(&tasks[i])
        })
        .collect();
    idxs.sort_by(|&a, &b| {
        tasks[a]
            .raw
            .to_lowercase()
            .cmp(&tasks[b].raw.to_lowercase())
            .then(a.cmp(&b))
    });
    idxs
}

/// Width to which todo.sh pads task numbers: the digit count of the file's
/// total task count.
fn num_width(total: usize) -> usize {
    total.max(1).to_string().len()
}

/// Print numbered task rows (todo.sh format: right-aligned number, single
/// space, raw line). `width` is shared so columns line up. With a `palette`
/// the rows are highlighted; the visible text is unchanged.
fn print_rows(
    tasks: &[Task],
    idxs: &[usize],
    width: usize,
    today: &str,
    palette: Option<&color::Palette>,
) {
    for &i in idxs {
        match palette {
            Some(p) => crate::outln!("{}", p.row(i + 1, width, &tasks[i], today)),
            None => crate::outln!(
                "{:>width$} {}",
                i + 1,
                crate::todo::single_line(&tasks[i].raw)
            ),
        }
    }
}

fn cmd_list(store: &Store, pos: &[String], json: bool, palette: Option<&color::Palette>) -> i32 {
    let filter = filter_from_terms(pos);
    let tasks = store.tasks();
    let idxs = matching_indices(tasks, &filter, store.today(), |_| true);
    if json {
        let refs: Vec<(usize, &Task)> = idxs.iter().map(|&i| (i + 1, &tasks[i])).collect();
        crate::outln!("{}", json::task_array(&refs));
    } else {
        print_rows(tasks, &idxs, num_width(tasks.len()), store.today(), palette);
        crate::outln!("--");
        crate::outln!(
            "{}: {} of {} tasks shown",
            file_prefix(store),
            idxs.len(),
            tasks.len()
        );
    }
    0
}

fn cmd_listall(store: &Store, pos: &[String], json: bool, palette: Option<&color::Palette>) -> i32 {
    let filter = filter_from_terms(pos);
    let tasks = store.tasks();
    let live = matching_indices(tasks, &filter, store.today(), |_| true);
    let archived_tasks = store.archive().tasks();
    let done = matching_indices(archived_tasks, &filter, store.today(), |_| true);
    if json {
        let live_refs: Vec<(usize, &Task)> = live.iter().map(|&i| (i + 1, &tasks[i])).collect();
        let done_refs: Vec<(usize, &Task)> =
            done.iter().map(|&i| (i + 1, &archived_tasks[i])).collect();
        crate::outln!(
            "{{\"ok\":true,\"action\":\"listall\",\"todo\":{},\"done\":{}}}",
            json::task_array(&live_refs),
            json::task_array(&done_refs)
        );
    } else {
        let width = num_width(tasks.len().max(archived_tasks.len()));
        print_rows(tasks, &live, width, store.today(), palette);
        print_rows(archived_tasks, &done, width, store.today(), palette);
        crate::outln!("--");
        crate::outln!(
            "{}: {} of {} tasks shown",
            file_prefix(store),
            live.len(),
            tasks.len()
        );
        crate::outln!(
            "DONE: {} of {} tasks shown",
            done.len(),
            archived_tasks.len()
        );
        crate::outln!(
            "total: {} of {} tasks shown",
            live.len() + done.len(),
            tasks.len() + archived_tasks.len()
        );
    }
    0
}

fn cmd_listpri(store: &Store, pos: &[String], json: bool, palette: Option<&color::Palette>) -> i32 {
    // Optional single PRIORITY filter (A-Z).
    let only: Option<char> = match pos.first() {
        None => None,
        Some(s) => {
            let up = s.to_uppercase();
            let mut chars = up.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_uppercase() => Some(c),
                _ => return usage("listpri [PRIORITY]"),
            }
        }
    };
    let tasks = store.tasks();
    let idxs = matching_indices(tasks, &Filter::default(), store.today(), |t| match only {
        Some(c) => t.priority == Some(c),
        None => t.priority.is_some(),
    });
    if json {
        let refs: Vec<(usize, &Task)> = idxs.iter().map(|&i| (i + 1, &tasks[i])).collect();
        crate::outln!("{}", json::task_array(&refs));
    } else {
        print_rows(tasks, &idxs, num_width(tasks.len()), store.today(), palette);
        crate::outln!("--");
        crate::outln!(
            "{}: {} of {} tasks shown",
            file_prefix(store),
            idxs.len(),
            tasks.len()
        );
    }
    0
}

enum TagKind {
    Project,
    Context,
}

fn cmd_listtags(store: &Store, json: bool, kind: TagKind, palette: Option<&color::Palette>) -> i32 {
    // todo.sh `listproj`/`listcon` greps the whole todo.txt (completed lines
    // included) and `sort -u`s the results — alphabetical and unique. This
    // differs from the TUI sidebar, which orders by count and excludes done
    // tasks (`core::filter::unique_values`).
    use std::collections::BTreeSet;
    let (sigil, action) = match kind {
        TagKind::Project => ('+', "listproj"),
        TagKind::Context => ('@', "listcon"),
    };
    let mut set: BTreeSet<&str> = BTreeSet::new();
    for t in store.tasks() {
        let src = match kind {
            TagKind::Project => &t.projects,
            TagKind::Context => &t.contexts,
        };
        for v in src {
            set.insert(v.as_str());
        }
    }
    let names: Vec<String> = set.into_iter().map(|s| s.to_string()).collect();
    if json {
        crate::outln!(
            "{{\"ok\":true,\"action\":\"{action}\",\"tags\":{}}}",
            json::string_array(&names)
        );
    } else {
        for n in &names {
            match palette {
                Some(p) => crate::outln!("{}", p.tag(sigil, n)),
                None => crate::outln!("{sigil}{}", crate::todo::single_line(n)),
            }
        }
    }
    0
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn stdout_write_failure_turns_success_into_failure() {
        assert_eq!(exit_code_after_output(0, false), 0);
        assert_eq!(exit_code_after_output(0, true), 1);
        assert_eq!(exit_code_after_output(2, true), 2);
        assert_eq!(exit_code_after_output(1, false), 1);
    }

    #[test]
    fn done_applies_done_status_and_spawn_drops_status() {
        let raw = "a status:todo\nb rec:1d due:2026-05-06 status:doing\nc status:todo\n";
        let mut store = crate::core::test_support::build_store(raw);
        let pos = argv(&["1", "2"]);
        assert_eq!(cmd_done(&mut store, &pos, true, Some("done")), 0);
        let raws: Vec<&str> = store.tasks().iter().map(|t| t.raw.as_str()).collect();
        assert_eq!(
            raws,
            [
                "x 2026-05-06 2026-05-06 a status:done",
                "x 2026-05-06 2026-05-06 b rec:1d due:2026-05-06 status:done",
                "2026-05-06 b rec:1d due:2026-05-07",
                "c status:todo",
            ]
        );
        let mut store = crate::core::test_support::build_store("a status:todo\n");
        assert_eq!(cmd_done(&mut store, &argv(&["1"]), true, None), 0);
        assert_eq!(
            store.tasks()[0].raw,
            "x 2026-05-06 2026-05-06 a status:todo"
        );
    }

    #[test]
    fn find_subcommand_after_global_flags() {
        assert_eq!(find_subcommand(&argv(&["add", "buy"])), Some(0));
        assert_eq!(find_subcommand(&argv(&["--json", "ls"])), Some(1));
        // `-f`/`--force` take no value; the next token is the subcommand.
        assert_eq!(find_subcommand(&argv(&["-f", "del", "3"])), Some(1));
        assert_eq!(
            find_subcommand(&argv(&["--force", "--json", "done", "3"])),
            Some(2)
        );
    }

    #[test]
    fn find_subcommand_none_for_tui_invocations() {
        assert_eq!(find_subcommand(&argv(&[])), None);
        assert_eq!(find_subcommand(&argv(&["todo.txt"])), None);
        assert_eq!(find_subcommand(&argv(&["--help"])), None);
        assert_eq!(find_subcommand(&argv(&["--sample"])), None);
    }

    #[test]
    fn parse_args_extracts_globals_anywhere() {
        let a = parse_args(&argv(&["3", "--json", "-f"])).unwrap();
        assert!(a.json);
        assert!(a.force);
        assert_eq!(a.free, vec!["3".to_string()]);
        assert_eq!(a.color, None);
    }

    #[test]
    fn color_flags_last_one_wins() {
        assert_eq!(parse_args(&argv(&["-c", "-p"])).unwrap().color, Some(false));
        assert_eq!(
            parse_args(&argv(&["--plain", "--color"])).unwrap().color,
            Some(true)
        );
        assert_eq!(find_subcommand(&argv(&["-p", "ls"])), Some(1));
        assert_eq!(find_subcommand(&argv(&["--color", "-f", "lsa"])), Some(2));
    }

    #[test]
    fn parse_args_rejects_unknown_option() {
        assert!(parse_args(&argv(&["--bogus"])).is_err());
    }

    #[test]
    fn filter_from_terms_splits_sigils_and_text() {
        let f = filter_from_terms(&argv(&["+work", "@home", "pay", "rent"]));
        assert_eq!(f.projects, ["work"]);
        assert_eq!(f.contexts, ["home"]);
        assert_eq!(f.search, "pay rent");
    }

    #[test]
    fn edit_subcommand_recognized() {
        let args: Vec<String> = ["edit".into(), "1".into()].into();
        let idx = find_subcommand(&args);
        assert_eq!(idx, Some(0));
    }

    #[test]
    fn e_alias_recognized() {
        let args: Vec<String> = ["e".into(), "1".into()].into();
        let idx = find_subcommand(&args);
        assert_eq!(idx, Some(0));
    }

    #[test]
    fn double_dash_ends_options() {
        let a = parse_args(&argv(&["--json", "--", "-5C", "freezer", "-p", "check"])).unwrap();
        assert!(a.json);
        assert_eq!(a.color, None);
        assert_eq!(a.free, argv(&["-5C", "freezer", "-p", "check"]));
    }

    /// A store whose file was rewritten by another process.
    fn store_changed_underneath(raw: &str, on_disk: &str) -> Store {
        let store = crate::core::test_support::build_store(raw);
        std::fs::write(store.file_path(), on_disk).unwrap();
        store
    }

    #[test]
    fn del_stops_after_file_changed_on_disk() {
        let mut store = store_changed_underneath("a\nb\nc\n", "keep\n");
        assert_eq!(cmd_del(&mut store, &argv(&["1", "3"]), true, true), 1);
        let disk = std::fs::read_to_string(store.file_path()).unwrap();
        assert_eq!(disk, "keep\n");
    }

    #[test]
    fn done_stops_after_file_changed_on_disk() {
        let mut store = store_changed_underneath("a\nb\nc\n", "keep\n");
        assert_eq!(cmd_done(&mut store, &argv(&["1", "3"]), true, None), 1);
        let disk = std::fs::read_to_string(store.file_path()).unwrap();
        assert_eq!(disk, "keep\n");
    }

    #[test]
    fn depri_stops_after_file_changed_on_disk() {
        let mut store = store_changed_underneath("(A) a\n(A) b\n", "(B) keep\n(C) other\n");
        assert_eq!(cmd_depri(&mut store, &argv(&["1", "2"]), true), 1);
        let disk = std::fs::read_to_string(store.file_path()).unwrap();
        assert_eq!(disk, "(B) keep\n(C) other\n");
    }
}
