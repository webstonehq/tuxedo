//! Shared CLI helpers used by the TUI entry point and the one-shot CLI
//! commands. Kept in the library crate so both resolve target paths the same
//! way. This module is the single place that reads the todo.txt environment
//! variables (`TODO_FILE`, `TODO_DIR`, `DONE_FILE`) — the core stays env-free.

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

use crate::sample;

/// A resolved todo file together with the `done.txt` it archives into.
#[derive(Debug, PartialEq, Eq)]
pub struct Resolved {
    pub todo: PathBuf,
    pub done: PathBuf,
}

/// Resolve the todo.txt path for add-ons. Same precedence as
/// [`resolve_target`], but falls back to the bundled sample in the temp dir
/// instead of a first-run prompt.
pub fn resolve_path(arg: Option<String>, search_up: bool) -> io::Result<Resolved> {
    match resolve_target(arg, search_up)? {
        Target::File(r) => Ok(r),
        Target::FirstRun => sample_path(),
    }
}

/// The local `todo.txt`: `./todo.txt` if it exists, or with `search_up` the
/// first `todo.txt` found walking from the current directory up to the
/// filesystem root.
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
    sibling_done(todo_path)
}

/// The `done.txt` next to `todo_path`. Use this rather than [`done_path`]
/// for a todo file that is not the env-configured one (e.g. the `./todo.txt`
/// the welcome screen creates), so `$DONE_FILE` never receives its archive.
pub fn sibling_done(todo_path: &Path) -> PathBuf {
    todo_path
        .parent()
        .map(|p| p.join("done.txt"))
        .unwrap_or_else(|| PathBuf::from("done.txt"))
}

/// `path` canonicalized, else made absolute, else as given, so two
/// spellings of one file or directory compare equal where possible.
pub fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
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

/// Resolve the todo file. Resolution order:
///
/// * `Some(path)` — an explicit positional CLI argument (TUI only) wins.
/// * `./todo.txt` — if it exists in the current directory. With `search_up`,
///   the nearest `todo.txt` in the current directory or any ancestor
///   instead. Its done file is the sibling `done.txt`, unless it is the very
///   file `$TODO_FILE` / `$TODO_DIR` names: then `$DONE_FILE` applies too.
/// * `$TODO_FILE` — used verbatim if set.
/// * `$TODO_DIR/todo.txt` — if `TODO_DIR` is set.
/// * Otherwise [`Target::FirstRun`], so the caller can prompt (TUI), use the
///   sample (read-only CLI commands), or refuse (mutating CLI commands).
///
/// `File` targets (and any missing parent directories) are created if absent,
/// so a first run just works.
pub fn resolve_target(arg: Option<String>, search_up: bool) -> io::Result<Target> {
    // Only touch the filesystem when no explicit argument wins.
    let local = if arg.is_none() {
        local_todo(search_up)?
    } else {
        None
    };
    let decision = decide_target(
        arg,
        local,
        std::env::var_os("TODO_FILE"),
        std::env::var_os("TODO_DIR"),
    );
    match decision {
        TargetDecision::File { path, local } => {
            let done = if local {
                sibling_done(&path)
            } else {
                done_path(&path)
            };
            Ok(Target::File(Resolved {
                todo: ensure_file(path)?,
                done,
            }))
        }
        TargetDecision::FirstRun => Ok(Target::FirstRun),
    }
}

/// What the TUI should open. `File` is a concrete path (created on resolve if
/// missing); `FirstRun` means nothing was specified and no todo file could be
/// found, so the caller should show the welcome prompt.
pub enum Target {
    File(Resolved),
    FirstRun,
}

/// Pure decision half of [`resolve_target`]: precedence only, no writes.
/// Split out so the precedence is unit-testable without touching the
/// process environment or cwd. `local` is an existing `./todo.txt`, if any;
/// it is compared (canonicalized) with the env-configured file to decide
/// whether `$DONE_FILE` applies to it.
fn decide_target(
    arg: Option<String>,
    local: Option<PathBuf>,
    todo_file: Option<std::ffi::OsString>,
    todo_dir: Option<std::ffi::OsString>,
) -> TargetDecision {
    if let Some(p) = arg {
        return TargetDecision::File {
            path: PathBuf::from(p),
            local: false,
        };
    }
    if let Some(path) = local {
        let env_todo = todo_file
            .map(PathBuf::from)
            .or_else(|| todo_dir.map(|d| PathBuf::from(d).join("todo.txt")));
        let is_env_todo = env_todo.is_some_and(|e| canonical(&e) == canonical(&path));
        return TargetDecision::File {
            path,
            local: !is_env_todo,
        };
    }
    if let Some(f) = todo_file {
        return TargetDecision::File {
            path: PathBuf::from(f),
            local: false,
        };
    }
    if let Some(dir) = todo_dir {
        return TargetDecision::File {
            path: PathBuf::from(dir).join("todo.txt"),
            local: false,
        };
    }
    TargetDecision::FirstRun
}

#[derive(Debug, PartialEq, Eq)]
enum TargetDecision {
    /// `local` marks a discovered `./todo.txt` other than the env-configured
    /// file, whose done file is always the sibling `done.txt`.
    File {
        path: PathBuf,
        local: bool,
    },
    FirstRun,
}

/// Write the bundled sample todo.txt to the system temp dir and return it
/// with a private done file (`tuxedo-sample-done.txt` beside it), never
/// `$DONE_FILE` or a generic `done.txt`, so sample sessions can't touch a
/// real archive. That done file is reset so a previous session's archived
/// rows don't leak back as duplicates.
pub fn sample_path() -> io::Result<Resolved> {
    let dir = std::env::temp_dir();
    let todo = dir.join("tuxedo-sample.txt");
    std::fs::write(&todo, sample::TODO_RAW)?;
    let done = dir.join("tuxedo-sample-done.txt");
    match std::fs::remove_file(&done) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(Resolved { todo, done })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn file(path: &str, local: bool) -> TargetDecision {
        TargetDecision::File {
            path: PathBuf::from(path),
            local,
        }
    }

    #[test]
    fn explicit_arg_wins_over_everything() {
        let d = decide_target(
            Some("custom.txt".into()),
            Some(PathBuf::from("todo.txt")),
            Some(OsString::from("/env/file.txt")),
            Some(OsString::from("/env/dir")),
        );
        assert_eq!(d, file("custom.txt", false));
    }

    #[test]
    fn existing_cwd_todo_txt_wins_over_env() {
        let d = decide_target(
            None,
            Some(PathBuf::from("todo.txt")),
            Some(OsString::from("/env/file.txt")),
            Some(OsString::from("/env/dir")),
        );
        assert_eq!(d, file("todo.txt", true));
    }

    #[test]
    fn todo_file_env_used_verbatim_without_local_file() {
        let d = decide_target(
            None,
            None,
            Some(OsString::from("/env/file.txt")),
            Some(OsString::from("/env/dir")),
        );
        assert_eq!(d, file("/env/file.txt", false));
    }

    #[test]
    fn todo_dir_env_appends_todo_txt() {
        let d = decide_target(None, None, None, Some(OsString::from("/env/dir")));
        assert_eq!(d, file("/env/dir/todo.txt", false));
    }

    #[test]
    fn nothing_specified_is_first_run() {
        let d = decide_target(None, None, None, None);
        assert_eq!(d, TargetDecision::FirstRun);
    }

    #[test]
    fn sibling_done_of_bare_relative_path_is_bare_done_txt() {
        assert_eq!(
            sibling_done(Path::new("todo.txt")),
            PathBuf::from("done.txt")
        );
        assert_eq!(
            sibling_done(Path::new("/a/b/todo.txt")),
            PathBuf::from("/a/b/done.txt")
        );
    }

    #[test]
    fn local_todo_that_is_the_env_file_is_not_local() {
        let t = Tree::new("env-local");
        std::fs::write(t.0.join("todo.txt"), "").expect("test fs setup");
        let local = Some(t.0.join("a/b/../../todo.txt"));
        // `$TODO_DIR` naming the found file's directory: `$DONE_FILE` applies.
        let d = decide_target(None, local.clone(), None, Some(t.0.clone().into()));
        assert!(
            matches!(d, TargetDecision::File { local: false, .. }),
            "{d:?}"
        );
        // Same via `$TODO_FILE`, spelled differently.
        let d = decide_target(
            None,
            local.clone(),
            Some(t.0.join("a/../todo.txt").into()),
            None,
        );
        assert!(
            matches!(d, TargetDecision::File { local: false, .. }),
            "{d:?}"
        );
        // A different env file keeps the sibling done.txt.
        let d = decide_target(None, local, Some(t.0.join("a/todo.txt").into()), None);
        assert!(
            matches!(d, TargetDecision::File { local: true, .. }),
            "{d:?}"
        );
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
