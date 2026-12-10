#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn fixture(script_body: &str) -> (PathBuf, PathBuf) {
    seeded_fixture("", script_body)
}

fn seeded_fixture(seed: &str, script_body: &str) -> (PathBuf, PathBuf) {
    hook_fixture("after_mutation", seed, script_body)
}

/// Fixture whose hook is configured as `hook.<key>`.
fn hook_fixture(key: &str, seed: &str, script_body: &str) -> (PathBuf, PathBuf) {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tuxedo-cli-hook-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create fixture directory");
    let todo = dir.join("todo.txt");
    std::fs::write(&todo, seed).expect("seed todo file");
    let script = dir.join("hook");
    std::fs::write(&script, format!("#!/bin/sh\n{script_body}\n")).expect("write hook");
    let mut permissions = std::fs::metadata(&script)
        .expect("hook metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&script, permissions).expect("make hook executable");
    let config = dir.join("config/tuxedo/config.toml");
    std::fs::create_dir_all(config.parent().expect("config parent")).expect("create config dir");
    std::fs::write(&config, format!("hook.{key} = \"{}\"\n", script.display()))
        .expect("write config");
    (dir, todo)
}

fn run_cli(dir: &Path, todo: &Path, args: &[&str]) -> std::process::Output {
    run_cli_with(dir, todo, args, &[])
}

/// [`run_cli`] with extra environment variables.
fn run_cli_with(
    dir: &Path,
    todo: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuxedo"));
    cmd.args(args)
        .env("TODO_FILE", todo)
        .env("DONE_FILE", dir.join("done.txt"))
        .env("HOME", dir.join("home"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TODO_ACTIONS_DIR", dir.join("actions"))
        .env("TUXEDO_NO_UPDATE_CHECK", "1")
        .env_remove("VISUAL")
        .env_remove("EDITOR");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("run tuxedo")
}

/// An executable `editor` script in `dir` that replaces the edited file's
/// contents with `line`.
fn scripted_editor(dir: &Path, line: &str) -> PathBuf {
    let editor = dir.join("editor");
    std::fs::write(
        &editor,
        format!("#!/bin/sh\nprintf '%s\\n' '{line}' > \"$1\"\n"),
    )
    .expect("write editor");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755))
        .expect("make editor executable");
    editor
}

fn run_add(dir: &Path, todo: &Path) -> std::process::Output {
    run_cli(dir, todo, &["--json", "add", "hooked task"])
}

#[test]
fn successful_hook_preserves_json_success() {
    let (dir, todo) = fixture("exit 0");
    let output = run_add(&dir, &todo);
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"ok\":true"));
    assert!(output.stderr.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_hook_preserves_json_and_returns_one() {
    let (dir, todo) =
        fixture("printf 'child output with hooked task'\nprintf 'child error' >&2\nexit 7");
    let output = run_add(&dir, &todo);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"ok\":true"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("post-commit hook create failed"));
    assert!(stderr.contains("exited with status 7"));
    assert!(!stderr.contains("hooked task"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("child output"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_task_done_survives_a_hook_that_rewrites_the_file() {
    // A linter that rewrites todo.txt in place and logs each run.
    let (dir, todo) = seeded_fixture(
        "a\nb\n",
        r#"echo "$TUXEDO_HOOK_EVENT" >> "$TUXEDO_ROOT/events"
f="$TUXEDO_TODO_FILE"; awk '{ if ($0 !~ /[+]linted$/) $0 = $0 " +linted"; print }' "$f" > "$f.tmp" && mv "$f.tmp" "$f""#,
    );
    let output = run_cli(&dir, &todo, &["done", "1", "2"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = std::fs::read_to_string(&todo).expect("read todo file");
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(
        lines
            .iter()
            .all(|line| line.starts_with("x ") && line.ends_with(" +linted")),
        "{body}"
    );
    let events = std::fs::read_to_string(dir.join("events")).expect("hook ran");
    assert_eq!(events, "complete\n", "hook runs once per command");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backgrounded_hook_job_does_not_delay_the_command() {
    let (dir, todo) = fixture("sleep 3 &");
    let started = std::time::Instant::now();
    let output = run_add(&dir, &todo);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "tuxedo waited {:?} for the hook's background job",
        started.elapsed()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

const GUARD: &str = r#"cat >> "$TUXEDO_ROOT/stdin"
echo "$TUXEDO_HOOK_EVENT" >> "$TUXEDO_ROOT/events"
if grep -q 'lock:yes' "$TUXEDO_ROOT/stdin"; then echo "refusing $TUXEDO_HOOK_EVENT" >&2; exit 1; fi"#;

#[test]
fn before_hook_veto_blocks_create_delete_and_complete() {
    for (args, event) in [
        (&["add", "new lock:yes"][..], "create"),
        (&["-f", "del", "1"][..], "delete"),
        (&["done", "1"][..], "complete"),
    ] {
        let (dir, todo) = hook_fixture("before_mutation", "a lock:yes\n", GUARD);
        let output = run_cli(&dir, &todo, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("blocked by hook: refusing {event}")),
            "{stderr}"
        );
        assert_eq!(
            std::fs::read_to_string(&todo).expect("read todo"),
            "a lock:yes\n"
        );
        let stdin = std::fs::read_to_string(dir.join("stdin")).expect("hook ran");
        let expected = if event == "create" {
            "new lock:yes"
        } else {
            "a lock:yes\n"
        };
        assert!(
            stdin.ends_with(&format!("{}\n", expected.trim_end())),
            "{stdin:?}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("events")).expect("events"),
            format!("{event}\n")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn before_hook_that_allows_lets_the_command_write() {
    let (dir, todo) = hook_fixture("before_mutation", "a\nb\n", GUARD);
    let output = run_cli(&dir, &todo, &["-f", "del", "1"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&todo).expect("read todo"), "b\n");
    assert_eq!(
        std::fs::read_to_string(dir.join("stdin")).expect("hook ran"),
        "a\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn before_hook_veto_blocks_edit() {
    let (dir, todo) = hook_fixture("before_mutation", "a lock:yes\n", GUARD);
    let editor = scripted_editor(&dir, "edited lock:yes");
    let output = run_cli_with(&dir, &todo, &["edit", "1"], &[("EDITOR", &editor)]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("blocked by hook: refusing update"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&todo).expect("read todo"),
        "a lock:yes\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("events")).expect("events"),
        "update\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edit_runs_the_after_mutation_hook() {
    let (dir, todo) = seeded_fixture(
        "a\n",
        r#"echo "$TUXEDO_HOOK_EVENT" >> "$TUXEDO_ROOT/events""#,
    );
    let editor = scripted_editor(&dir, "b");
    let output = run_cli_with(&dir, &todo, &["edit", "1"], &[("EDITOR", &editor)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(std::fs::read_to_string(&todo).expect("read todo"), "b\n");
    assert_eq!(
        std::fs::read_to_string(dir.join("events")).expect("hook ran"),
        "update\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pri_and_depri_refuse_done_tasks() {
    let raw = "x 2026-05-05 2026-05-01 report pri:A\n";
    let (dir, todo) = seeded_fixture(raw, "true");
    for args in [&["pri", "1", "B"][..], &["depri", "1"][..]] {
        let out = run_cli(&dir, &todo, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("task 1 is done; reactivate it first")
        );
    }
    assert_eq!(std::fs::read_to_string(&todo).unwrap(), raw);
}
