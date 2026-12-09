//! Shared CLI helpers used by the TUI entry point and the one-shot CLI
//! commands. Kept in the library crate so both resolve target paths the same
//! way. This module is the single place that reads the todo.txt environment
//! variables (`TODO_FILE`, `TODO_DIR`, `DONE_FILE`) — the core stays env-free.

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

use crate::sample;

/// Resolve the todo.txt path. Resolution order (todo.sh-compatible):
///
/// * `Some(path)` — an explicit positional CLI argument (TUI only) wins,
///   creating an empty file if it doesn't exist.
/// * `$TODO_FILE` — used verbatim if set.
/// * `$TODO_DIR/todo.txt` — if `TODO_DIR` is set.
/// * `./todo.txt` — if it exists in the current directory. With
///   `search_up`, the nearest `todo.txt` in the current directory or any
///   ancestor instead.
/// * Otherwise — the bundled sample in the temp dir.
///
/// For every case except the cwd/sample fallbacks the file (and any missing
/// parent directories) is created if absent, so a first run just works.
pub fn resolve_path(arg: Option<String>, search_up: bool) -> io::Result<PathBuf> {
    match resolve_target(arg, search_up)? {
        Target::File(p) => Ok(p),
        Target::FirstRun => sample_path(),
    }
}

/// The local `todo.txt` to fall back on: `./todo.txt` if it exists, or with
/// `search_up` the first `todo.txt` found walking from the current directory
/// up to the filesystem root.
fn local_todo(search_up: bool) -> io::Result<Option<PathBuf>> {
    if search_up {
        return Ok(find_upwards(&std::env::current_dir()?));
    }
    let cwd_todo = PathBuf::from("todo.txt");
    Ok(cwd_todo.is_file().then_some(cwd_todo))
}

/// First `todo.txt` in `start` or one of its ancestors, nearest first.
fn find_upwards(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .map(|dir| dir.join("todo.txt"))
        .find(|p| p.is_file())
}

/// Resolve the `done.txt` path for archiving. Honors `$DONE_FILE`; otherwise
/// the sibling `done.txt` next to the todo file (the core's default).
pub fn done_path(todo_path: &Path) -> PathBuf {
    if let Some(f) = std::env::var_os("DONE_FILE") {
        return PathBuf::from(f);
    }
    todo_path
        .parent()
        .map(|p| p.join("done.txt"))
        .unwrap_or_else(|| PathBuf::from("done.txt"))
}

/// Create `pb` (and any missing parent directories) if it doesn't exist, then
/// return it. `create_new` avoids the TOCTOU window where a concurrently-created
/// file would otherwise be truncated.
pub fn ensure_file(pb: PathBuf) -> io::Result<PathBuf> {
    if let Some(parent) = pb.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    match OpenOptions::new().write(true).create_new(true).open(&pb) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    Ok(pb)
}

/// Resolve the TUI target without the sample fallback. Mirrors
/// [`resolve_path`]'s precedence (arg → `$TODO_FILE` → `$TODO_DIR` →
/// local `todo.txt`), but when none of those apply it returns
/// [`Target::FirstRun`] so the caller can prompt instead of silently
/// opening the sample. `File` targets are created if absent, exactly like
/// `resolve_path`.
pub fn resolve_target(arg: Option<String>, search_up: bool) -> io::Result<Target> {
    let todo_file = std::env::var_os("TODO_FILE");
    let todo_dir = std::env::var_os("TODO_DIR");
    // Only walk the filesystem when nothing earlier in the chain applies.
    let local = if arg.is_none() && todo_file.is_none() && todo_dir.is_none() {
        local_todo(search_up)?
    } else {
        None
    };
    let decision = decide_target(arg, todo_file, todo_dir, local);
    match decision {
        TargetDecision::File(pb) => Ok(Target::File(ensure_file(pb)?)),
        TargetDecision::FirstRun => Ok(Target::FirstRun),
    }
}

/// What the TUI should open. `File` is a concrete path (created on resolve if
/// missing); `FirstRun` means nothing was specified and no `./todo.txt`
/// exists, so the caller should show the welcome prompt.
pub enum Target {
    File(PathBuf),
    FirstRun,
}

/// Pure decision half of [`resolve_target`]: precedence only, no filesystem
/// side effects. Split out so the precedence is unit-testable without
/// touching the process environment or cwd.
fn decide_target(
    arg: Option<String>,
    todo_file: Option<std::ffi::OsString>,
    todo_dir: Option<std::ffi::OsString>,
    local: Option<PathBuf>,
) -> TargetDecision {
    if let Some(p) = arg {
        return TargetDecision::File(PathBuf::from(p));
    }
    if let Some(f) = todo_file {
        return TargetDecision::File(PathBuf::from(f));
    }
    if let Some(dir) = todo_dir {
        return TargetDecision::File(PathBuf::from(dir).join("todo.txt"));
    }
    if let Some(p) = local {
        return TargetDecision::File(p);
    }
    TargetDecision::FirstRun
}

#[derive(Debug, PartialEq, Eq)]
enum TargetDecision {
    File(PathBuf),
    FirstRun,
}

/// Write the bundled sample todo.txt to the system temp dir and return
/// its path. Also resets the sibling `done.txt` so a previous session's
/// archived rows don't leak back as duplicates.
pub fn sample_path() -> io::Result<PathBuf> {
    let dir = std::env::temp_dir();
    let pb = dir.join("tuxedo-sample.txt");
    std::fs::write(&pb, sample::TODO_RAW)?;
    match std::fs::remove_file(dir.join("done.txt")) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(pb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn explicit_arg_wins_over_everything() {
        let d = decide_target(
            Some("custom.txt".into()),
            Some(OsString::from("/env/file.txt")),
            Some(OsString::from("/env/dir")),
            Some(PathBuf::from("todo.txt")),
        );
        assert_eq!(d, TargetDecision::File(PathBuf::from("custom.txt")));
    }

    #[test]
    fn todo_file_env_used_verbatim_when_no_arg() {
        let d = decide_target(
            None,
            Some(OsString::from("/env/file.txt")),
            None,
            Some(PathBuf::from("todo.txt")),
        );
        assert_eq!(d, TargetDecision::File(PathBuf::from("/env/file.txt")));
    }

    #[test]
    fn todo_dir_env_appends_todo_txt() {
        let d = decide_target(
            None,
            None,
            Some(OsString::from("/env/dir")),
            Some(PathBuf::from("todo.txt")),
        );
        assert_eq!(d, TargetDecision::File(PathBuf::from("/env/dir/todo.txt")));
    }

    #[test]
    fn existing_cwd_todo_txt_opens_directly() {
        let d = decide_target(None, None, None, Some(PathBuf::from("todo.txt")));
        assert_eq!(d, TargetDecision::File(PathBuf::from("todo.txt")));
    }

    #[test]
    fn nothing_specified_is_first_run() {
        let d = decide_target(None, None, None, None);
        assert_eq!(d, TargetDecision::FirstRun);
    }

    /// Fresh nested temp tree `root/a/b/c`, removed on drop.
    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("tuxedo-search-up-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("a/b/c")).expect("test fs setup");
            Self(root)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn find_upwards_returns_nearest_ancestor_todo() {
        let t = Tree::new("nearest");
        std::fs::write(t.0.join("todo.txt"), "").expect("test fs setup");
        std::fs::write(t.0.join("a/todo.txt"), "").expect("test fs setup");
        assert_eq!(
            find_upwards(&t.0.join("a/b/c")),
            Some(t.0.join("a/todo.txt"))
        );
    }

    #[test]
    fn find_upwards_prefers_start_dir_itself() {
        let t = Tree::new("self");
        std::fs::write(t.0.join("todo.txt"), "").expect("test fs setup");
        std::fs::write(t.0.join("a/b/c/todo.txt"), "").expect("test fs setup");
        assert_eq!(
            find_upwards(&t.0.join("a/b/c")),
            Some(t.0.join("a/b/c/todo.txt"))
        );
    }

    #[test]
    fn find_upwards_skips_directories_named_todo_txt() {
        let t = Tree::new("dir");
        std::fs::create_dir(t.0.join("a/b/todo.txt")).expect("test fs setup");
        std::fs::write(t.0.join("todo.txt"), "").expect("test fs setup");
        assert_eq!(find_upwards(&t.0.join("a/b/c")), Some(t.0.join("todo.txt")));
    }
}
