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
    Command::new(env!("CARGO_BIN_EXE_tuxedo"))
        .args(args)
        .current_dir(dir.join("cwd"))
        .env("HOME", dir.join("home"))
        .env("XDG_CONFIG_HOME", dir.join("home/.config"))
        .env("TODO_ACTIONS_DIR", actions)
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
fn missing_actions_dir_lists_nothing_and_falls_through() {
    let dir = sandbox();
    let missing = dir.join("nope");
    let out = run(&dir, &missing, &["listaddons"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "");
    // Built-ins still work without any actions dir.
    let out = run(&dir, &missing, &["ls"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("builtin task"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn home_fallback_dir_is_used_when_env_dir_missing() {
    let dir = sandbox();
    script(&dir.join("home/.todo.actions.d/hello"), "echo hi", true);
    let out = run(&dir, &dir.join("nope"), &["hello"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "hi\n");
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
