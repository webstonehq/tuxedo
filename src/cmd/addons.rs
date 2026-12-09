//! todo.txt-cli add-on support: custom actions installed as executables in
//! the actions directory, invoked as `<addon> <action> [args...]` with the
//! todo.sh environment exported, exactly like `todo.sh` does.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// The add-on directory, todo.sh-style: `$TODO_ACTIONS_DIR`, then
/// `~/.todo/actions`, `~/.todo.actions.d`, and
/// `${XDG_CONFIG_HOME:-~/.config}/todo/actions` — the first that is a directory.
pub fn actions_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let candidates = [
        std::env::var_os("TODO_ACTIONS_DIR").map(PathBuf::from),
        home.as_ref().map(|h| h.join(".todo/actions")),
        home.as_ref().map(|h| h.join(".todo.actions.d")),
        xdg.map(|x| x.join("todo/actions")),
    ];
    candidates.into_iter().flatten().find(|d| d.is_dir())
}

#[cfg(unix)]
fn is_executable_file(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(p: &Path) -> bool {
    p.is_file()
}

/// The executable for add-on `name` in `dir`: `<dir>/<name>/<name>` or
/// `<dir>/<name>`, matching todo.sh's lookup order.
fn addon_path(dir: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with(['.', '-']) {
        return None;
    }
    let nested = dir.join(name).join(name);
    if is_executable_file(&nested) {
        return Some(nested);
    }
    let flat = dir.join(name);
    is_executable_file(&flat).then_some(flat)
}

/// Find add-on `name` in the actions directory, if one is installed.
pub fn find(name: &str) -> Option<(PathBuf, PathBuf)> {
    let dir = actions_dir()?;
    let exe = addon_path(&dir, name)?;
    Some((dir, exe))
}

/// Names of every installed add-on, sorted (`tuxedo listaddons`).
pub fn list() -> Vec<String> {
    let Some(dir) = actions_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| addon_path(&dir, n).is_some())
        .collect();
    names.sort();
    names
}

/// Run add-on `exe` as `exe <action> [args...]` with the todo.sh environment,
/// returning its exit code. `dir` is the actions directory it was found in.
pub fn run(dir: &Path, exe: &Path, action: &str, args: &[String], force: bool) -> Result<i32> {
    let todo = crate::cli::resolve_path(None).context("resolving todo file")?;
    let done = crate::cli::done_path(&todo);
    let todo_dir = std::env::var_os("TODO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            todo.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        });
    let self_exe: OsString = std::env::current_exe()
        .map(PathBuf::into_os_string)
        .unwrap_or_else(|_| "tuxedo".into());
    let mut cmd = Command::new(exe);
    cmd.arg(action)
        .args(args)
        .env("TODO_DIR", &todo_dir)
        .env("TODO_FILE", &todo)
        .env("DONE_FILE", &done)
        .env("REPORT_FILE", todo_dir.join("report.txt"))
        .env("TODO_SH", &self_exe)
        .env("TODO_FULL_SH", &self_exe);
    cmd.env("TODO_ACTIONS_DIR", dir);
    if force {
        cmd.env("TODOTXT_FORCE", "1");
    }
    let status = cmd
        .status()
        .with_context(|| format!("running add-on {}", exe.display()))?;
    Ok(exit_code(status))
}

#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1)
}

#[cfg(not(unix))]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}
