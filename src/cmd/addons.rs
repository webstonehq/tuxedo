//! todo.txt-cli add-on support: custom actions installed as executables in
//! the actions directory, invoked as `<addon> <action> [args...]` with the
//! todo.sh environment exported, exactly like `todo.sh` does.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// The `TODO_ACTIONS_DIR` value, todo.sh-style: the variable verbatim when
/// set (a `:`-separated list of base directories); otherwise the first of
/// `~/.todo/actions`, `~/.todo.actions.d`, and
/// `${XDG_CONFIG_HOME:-~/.config}/todo/actions` that exists, defaulting to
/// `~/.todo/actions`. Empty (no base dir) when `HOME` is unset, empty or
/// relative, so add-ons never resolve against the cwd.
pub fn actions_dir_value() -> OsString {
    if let Some(v) = std::env::var_os("TODO_ACTIONS_DIR") {
        return v;
    }
    default_actions_dir(
        std::env::var_os("HOME"),
        std::env::var_os("XDG_CONFIG_HOME"),
    )
}

/// The default actions dir for `home` / `xdg_config_home`. Without a home
/// there is none: a relative `.todo/actions` would resolve against the cwd
/// and let any checkout shadow built-in commands.
fn default_actions_dir(home: Option<OsString>, xdg_config_home: Option<OsString>) -> OsString {
    let Some(home) = home.map(PathBuf::from).filter(|h| h.is_absolute()) else {
        return OsString::new();
    };
    let xdg = xdg_config_home
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let default = home.join(".todo/actions");
    [home.join(".todo.actions.d"), xdg.join("todo/actions")]
        .into_iter()
        .find(|d| d.is_dir())
        .filter(|_| !default.is_dir())
        .unwrap_or(default)
        .into_os_string()
}

/// The existing base directories listed in `value`, in order.
fn base_dirs(value: &OsString) -> Vec<PathBuf> {
    std::env::split_paths(value)
        .filter(|d| d.is_dir())
        .collect()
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

/// Sorted entries of `dir` (like a shell glob `dir/*`).
fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .collect();
    v.sort();
    v
}

/// A symlink whose target is missing.
fn is_broken_link(p: &Path) -> bool {
    p.symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
        && !p.exists()
}

/// Find add-on `name` (already lowercased) like todo.sh: in each existing
/// base dir, `<base>/*/<name>` first, then `<base>/<name>`. A broken symlink
/// with the action's name is an error.
pub fn find(name: &str) -> Result<Option<PathBuf>> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with(['.', '-']) {
        return Ok(None);
    }
    for base in base_dirs(&actions_dir_value()) {
        let nested = sorted_entries(&base)
            .into_iter()
            .filter(|d| d.is_dir())
            .map(|d| d.join(name));
        for candidate in nested.chain(std::iter::once(base.join(name))) {
            if is_broken_link(&candidate) {
                anyhow::bail!("Broken link to custom action: '{}'", candidate.display());
            }
            if is_executable_file(&candidate) {
                return Ok(Some(candidate));
            }
        }
    }
    Ok(None)
}

/// Names of every installed add-on (`<base>/*/*` and `<base>/*` executables
/// across all base dirs), sorted and de-duplicated. `None` when no base dir
/// exists.
pub fn list() -> Option<Vec<String>> {
    let bases = base_dirs(&actions_dir_value());
    if bases.is_empty() {
        return None;
    }
    let mut names: Vec<String> = bases
        .iter()
        .flat_map(|b| sorted_entries(b))
        .flat_map(|e| {
            let mut v = if e.is_dir() {
                sorted_entries(&e)
            } else {
                Vec::new()
            };
            v.push(e);
            v
        })
        .filter(|p| is_executable_file(p))
        .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
        .collect();
    names.sort();
    names.dedup();
    Some(names)
}

/// Run add-on `exe` as `exe <action> [args...]` with the todo.sh environment,
/// returning its exit code. `TODO_FILE` / `DONE_FILE` follow the built-in
/// commands' resolution (`./todo.txt`, or with `search_up` the nearest
/// ancestor `todo.txt`, then `$TODO_FILE` / `$TODO_DIR` / `$DONE_FILE`).
pub fn run(exe: &Path, action: &str, args: &[String], force: bool, search_up: bool) -> Result<i32> {
    let crate::cli::Resolved { todo, done } =
        crate::cli::resolve_path(None, search_up).context("resolving todo file")?;
    // The directory of the file actually resolved, so `TODO_DIR` and
    // `TODO_FILE` agree even when `./todo.txt` or `--search-up` won over
    // `$TODO_DIR`.
    let todo_dir = todo
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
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
    cmd.env("TODO_ACTIONS_DIR", actions_dir_value());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_home_means_no_default_actions_dir() {
        for home in [None, Some(OsString::new()), Some("relative/home".into())] {
            let v = default_actions_dir(home, Some("relative/xdg".into()));
            assert!(v.is_empty());
            assert!(base_dirs(&v).is_empty());
        }
        let home = std::env::temp_dir().join("tuxedo-nonexistent-home");
        assert_eq!(
            default_actions_dir(Some(home.clone().into()), None),
            home.join(".todo/actions").into_os_string()
        );
    }
}
