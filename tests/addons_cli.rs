#![cfg(unix)]
//! todo.txt-cli add-on compatibility (`TODO_ACTIONS_DIR`, `listaddons`).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A fresh sandbox with `home/`, `actions/`, and a seeded `todo/todo.txt`.
fn sandbox() -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tuxedo-addons-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for sub in ["home", "actions", "todo", "cwd"] {
        std::fs::create_dir_all(dir.join(sub)).expect("create sandbox dir");
    }
    std::fs::write(dir.join("todo/todo.txt"), "builtin task\n").expect("seed todo");
    dir
}

fn script(path: &Path, body: &str, executable: bool) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    let mode = if executable { 0o755 } else { 0o644 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

fn run(dir: &Path, actions: &Path, args: &[&str]) -> Output {
    run_with(dir, Some(actions.as_os_str()), args)
}

/// `actions`: the `TODO_ACTIONS_DIR` value, or `None` to leave it unset.
fn run_with(dir: &Path, actions: Option<&std::ffi::OsStr>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuxedo"));
    match actions {
        Some(a) => cmd.env("TODO_ACTIONS_DIR", a),
        None => cmd.env_remove("TODO_ACTIONS_DIR"),
    };
    cmd.args(args)
        .current_dir(dir.join("cwd"))
        .env("HOME", dir.join("home"))
        .env("XDG_CONFIG_HOME", dir.join("home/.config"))
        .env("XDG_CACHE_HOME", dir.join("home/.cache"))
        .env("XDG_STATE_HOME", dir.join("home/.local/state"))
        .env("TODO_DIR", dir.join("todo"))
        .env_remove("TODO_FILE")
        .env_remove("DONE_FILE")
        .env("TUXEDO_NO_UPDATE_CHECK", "1")
        .output()
        .expect("run tuxedo")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn listaddons_lists_flat_and_nested_executables_sorted() {
    let dir = sandbox();
    let actions = dir.join("actions");
    script(&actions.join("zed"), "exit 0", true);
    script(&actions.join("alpha/alpha"), "exit 0", true);
    script(&actions.join("notexec"), "exit 0", false);
    std::fs::create_dir_all(actions.join("emptydir")).expect("mkdir");
    let out = run(&dir, &actions, &["listaddons"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "alpha\nzed\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_actions_dir_fails_listaddons_but_builtins_work() {
    let dir = sandbox();
    let missing = dir.join("nope");
    let out = run(&dir, &missing, &["listaddons"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!("TODO: '{}' does not exist.\n", missing.display())
    );
    // Built-ins still work without any actions dir.
    let out = run(&dir, &missing, &["ls"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("builtin task"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn home_fallback_dir_is_used_only_when_env_unset() {
    let dir = sandbox();
    let fallback = dir.join("home/.todo.actions.d");
    script(
        &fallback.join("hello"),
        "echo \"hi $TODO_ACTIONS_DIR\"",
        true,
    );
    let out = run_with(&dir, None, &["hello"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), format!("hi {}\n", fallback.display()));
    // A set-but-missing TODO_ACTIONS_DIR does not fall back.
    let out = run(&dir, &dir.join("nope"), &["listaddons"]);
    assert_eq!(out.status.code(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn addon_receives_action_args_env_and_exit_code() {
    let dir = sandbox();
    let actions = dir.join("actions");
    script(
        &actions.join("echoer/echoer"),
        r#"printf '%s|' "$@"; echo
echo "dir=$TODO_DIR"
echo "file=$TODO_FILE"
echo "done=$DONE_FILE"
echo "actions=$TODO_ACTIONS_DIR"
echo "force=$TODOTXT_FORCE"
"$TODO_FULL_SH" ls
exit 7"#,
        true,
    );
    let out = run(
        &dir,
        &actions,
        &["-f", "echoer", "one", "two words", "--json"],
    );
    assert_eq!(out.status.code(), Some(7), "stderr: {:?}", out.stderr);
    let text = stdout(&out);
    let todo_dir = dir.join("todo");
    assert!(text.starts_with("echoer|one|two words|--json|\n"), "{text}");
    assert!(text.contains(&format!("dir={}\n", todo_dir.display())));
    assert!(text.contains(&format!("file={}\n", todo_dir.join("todo.txt").display())));
    assert!(text.contains(&format!("done={}\n", todo_dir.join("done.txt").display())));
    assert!(text.contains(&format!("actions={}\n", actions.display())));
    assert!(text.contains("force=1\n"));
    assert!(
        text.contains("builtin task"),
        "TODO_FULL_SH should run tuxedo"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn addon_overrides_builtin_and_command_bypasses_it() {
    let dir = sandbox();
    let actions = dir.join("actions");
    script(&actions.join("ls"), "echo custom ls", true);
    let out = run(&dir, &actions, &["ls"]);
    assert_eq!(stdout(&out), "custom ls\n");
    let out = run(&dir, &actions, &["command", "ls"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("builtin task"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn existing_file_wins_over_non_builtin_addon() {
    let dir = sandbox();
    let actions = dir.join("actions");
    let marker = dir.join("ran");
    script(
        &actions.join("notes.txt"),
        &format!("touch '{}'", marker.display()),
        true,
    );
    std::fs::write(dir.join("cwd/notes.txt"), "a note\n").expect("write file");
    // Not a terminal, so the TUI path refuses to start — but the add-on must
    // not have run.
    let out = run(&dir, &actions, &["notes.txt"]);
    assert_ne!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("terminal"));
    assert!(!marker.exists());
    // Without the file, the same name runs the add-on.
    std::fs::remove_file(dir.join("cwd/notes.txt")).expect("rm");
    let out = run(&dir, &actions, &["notes.txt"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(marker.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn colon_separated_dirs_any_subdir_and_lowercased_action() {
    let dir = sandbox();
    let first = dir.join("actions");
    let second = dir.join("more");
    script(&second.join("pack/greet"), "echo \"greet $1\"", true);
    script(&second.join("other"), "echo other", true);
    script(&first.join("other"), "echo first-other", true);
    let value = std::env::join_paths([dir.join("nope"), first.clone(), second.clone()])
        .expect("join paths");
    let out = run_with(&dir, Some(&value), &["GREET"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {:?}", out.stderr);
    assert_eq!(stdout(&out), "greet greet\n");
    let out = run_with(&dir, Some(&value), &["other"]);
    assert_eq!(stdout(&out), "first-other\n");
    let out = run_with(&dir, Some(&value), &["listaddons"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "greet\nother\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn broken_symlink_action_is_fatal() {
    let dir = sandbox();
    let actions = dir.join("actions");
    std::os::unix::fs::symlink(dir.join("missing-target"), actions.join("dangling"))
        .expect("symlink");
    let out = run(&dir, &actions, &["dangling"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Broken link to custom action"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builtin_actions_are_case_insensitive() {
    let dir = sandbox();
    let out = run(&dir, &dir.join("actions"), &["LS"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("builtin task"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tuxedo_commands_are_never_shadowed_by_addons() {
    let dir = sandbox();
    let actions = dir.join("actions");
    for name in ["help", "listaddons", "command"] {
        script(&actions.join(name), "echo hijacked; exit 9", true);
    }
    let out = run(&dir, &actions, &["listaddons"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "command\nhelp\nlistaddons\n");
    let out = run(&dir, &actions, &["help"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("usage: tuxedo"), "{}", stdout(&out));
    let out = run(&dir, &actions, &["command", "ls"]);
    assert!(stdout(&out).contains("builtin task"), "{}", stdout(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn addon_follows_search_up_and_color_flags_before_it() {
    let dir = sandbox();
    let actions = dir.join("actions");
    std::fs::write(dir.join("todo.txt"), "ancestor task\n").expect("seed ancestor");
    script(
        &actions.join("where"),
        r#"echo "dir=$TODO_DIR"
echo "file=$TODO_FILE"
"$TODO_FULL_SH" ls"#,
        true,
    );
    let out = run(&dir, &actions, &["--search-up", "-p", "where"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {:?}", out.stderr);
    let text = stdout(&out);
    let name = dir.file_name().expect("sandbox name").to_string_lossy();
    assert!(text.contains(&format!("{name}/todo.txt\n")), "{text}");
    // `TODO_DIR` agrees with the ancestor `TODO_FILE`.
    assert!(text.contains(&format!("{name}\nfile=")), "{text}");
    assert!(text.contains("ancestor task"), "{text}");
    // Without it, `$TODO_DIR` decides as before.
    let out = run(&dir, &actions, &["-c", "where"]);
    let text = stdout(&out);
    assert!(text.contains("todo/todo.txt\n"), "{text}");
    assert!(text.contains("builtin task"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn serve_is_never_shadowed_by_an_addon() {
    let dir = sandbox();
    let actions = dir.join("actions");
    script(&actions.join("serve"), "echo hijacked; exit 9", true);
    let out = run(&dir, &actions, &["serve", "status"]);
    assert!(!stdout(&out).contains("hijacked"), "{}", stdout(&out));
    assert_ne!(out.status.code(), Some(9));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn listaddons_with_relative_home_and_no_actions_dir_explains() {
    let dir = sandbox();
    let out = Command::new(env!("CARGO_BIN_EXE_tuxedo"))
        .arg("listaddons")
        .current_dir(dir.join("cwd"))
        .env("HOME", "relative/home")
        .env_remove("TODO_ACTIONS_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env("TODO_DIR", dir.join("todo"))
        .env("TUXEDO_NO_UPDATE_CHECK", "1")
        .output()
        .expect("run tuxedo");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("TODO: no add-on directory: set TODO_ACTIONS_DIR or an absolute HOME"),
        "{err}"
    );
    assert!(err.contains("HOME"), "{err}");
    assert!(!err.contains("''"), "{err}");
}
