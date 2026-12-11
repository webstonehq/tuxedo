use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

const DEBOUNCE: Duration = Duration::from_millis(200);

/// Spawn a background filesystem watcher on the parent directory of
/// `config_path`. Returns a receiver that produces a `()` notification each
/// time `config.toml` has been modified, created, or renamed (atomic save).
/// Events are debounced so burst saves trigger only one reload signal.
/// When the path resolves elsewhere (a symlink into a dotfiles repo), the
/// real file's directory is watched too; see [`watch_targets`].
///
/// When the config directory cannot be watched (e.g. missing parent, platform
/// limit) the function returns `None` and the caller should silently skip
/// hot-reload support rather than crashing or flashing an error.
pub fn spawn(config_path: PathBuf) -> Option<mpsc::Receiver<()>> {
    let (dirs, targets) = watch_targets(&config_path)?;

    let (tx, rx) = mpsc::channel();
    let (evt_tx, evt_rx) = mpsc::channel();

    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                let _ = evt_tx.send(event);
            }
        },
        notify::Config::default(),
    )
    .ok()?;

    let (dir, extra) = dirs.split_first()?;
    watcher.watch(dir, RecursiveMode::NonRecursive).ok()?;
    // The link's own directory still reports a re-pointed or replaced
    // link, so an unwatchable target directory only costs edits made
    // through the target.
    for dir in extra {
        let _ = watcher.watch(dir, RecursiveMode::NonRecursive);
    }

    thread::spawn(move || {
        let _watcher = watcher;
        let mut pending: Option<Instant> = None;

        loop {
            match evt_rx.recv_timeout(DEBOUNCE) {
                Ok(event) => {
                    if is_relevant(&event, &targets) {
                        pending = Some(Instant::now());
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }

            if let Some(since) = pending
                && since.elapsed() >= DEBOUNCE
            {
                if tx.send(()).is_err() {
                    break;
                }
                pending = None;
            }
        }
    });

    Some(rx)
}

/// One file that counts as the config: its name in its (canonical, where it
/// resolves) directory. A name only counts in the directory it belongs to.
#[derive(Debug, PartialEq)]
struct Target {
    dir: PathBuf,
    name: String,
}

/// The directories to watch and the files that count as the config:
/// `config_path` itself, plus, when it resolves to another file (a symlink,
/// or a symlinked directory), the real file. Edits through the link change
/// the target, and inotify/FSEvents report that under the target's
/// directory only.
fn watch_targets(config_path: &Path) -> Option<(Vec<PathBuf>, Vec<Target>)> {
    let name = config_path.file_name()?.to_str()?;
    let dir = config_path.parent()?;
    let mut dirs = vec![dir.to_path_buf()];
    let mut targets = vec![Target {
        dir: canonical_dir(dir),
        name: name.to_string(),
    }];
    if let Ok(real) = fs::canonicalize(config_path)
        && let Some(real_dir) = real.parent()
        && let Some(real_name) = real.file_name().and_then(|n| n.to_str())
    {
        if targets[0].dir != real_dir {
            dirs.push(real_dir.to_path_buf());
        }
        let real_target = Target {
            dir: real_dir.to_path_buf(),
            name: real_name.to_string(),
        };
        if real_target != targets[0] {
            targets.push(real_target);
        }
    }
    Some((dirs, targets))
}

/// `dir` canonicalized, so it compares equal to the directories notify
/// reports (FSEvents resolves `/var` to `/private/var`); as given if it
/// can't be resolved.
fn canonical_dir(dir: &Path) -> PathBuf {
    fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

fn is_relevant(event: &Event, targets: &[Target]) -> bool {
    let matches_file = event.paths.iter().any(|p| {
        let (Some(name), Some(dir)) = (p.file_name().and_then(|n| n.to_str()), p.parent()) else {
            return false;
        };
        // Canonicalize (a syscall) only for an event on a config file name.
        if !targets.iter().any(|t| t.name == name) {
            return false;
        }
        let dir = canonical_dir(dir);
        targets.iter().any(|t| t.name == name && t.dir == dir)
    });

    if !matches_file {
        return false;
    }

    matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_delivers_changes() {
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-config-watcher-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("config.toml");
        std::fs::write(&path, "theme = Muted Slate\n").expect("write config");
        let rx = spawn(path.clone()).expect("start watcher");
        std::fs::write(path, "theme = Terminal\n").expect("update config");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(()));
        drop(rx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_config_watches_the_target_too() {
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-config-watcher-link-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let (link_dir, real_dir) = (dir.join("config"), dir.join("dotfiles"));
        fs::create_dir_all(&link_dir).expect("create link dir");
        fs::create_dir_all(&real_dir).expect("create dotfiles dir");
        let real = real_dir.join("tuxedo.toml");
        fs::write(&real, "theme = \"Nord\"\n").expect("write target");
        let path = link_dir.join("config.toml");
        std::os::unix::fs::symlink(&real, &path).expect("symlink");

        let (dirs, targets) = watch_targets(&path).expect("targets");
        let real_dir = fs::canonicalize(&real_dir).expect("canonical dotfiles");
        let canon_link_dir = fs::canonicalize(&link_dir).expect("canonical link dir");
        assert_eq!(dirs, vec![link_dir.clone(), real_dir.clone()]);
        assert_eq!(
            targets,
            vec![
                Target {
                    dir: canon_link_dir.clone(),
                    name: "config.toml".into()
                },
                Target {
                    dir: real_dir.clone(),
                    name: "tuxedo.toml".into()
                },
            ]
        );
        // A plain file in a symlinked temp dir (macOS `/var`) adds nothing.
        let (dirs, targets) = watch_targets(&real).expect("targets");
        assert_eq!((dirs.len(), targets.len()), (1, 1));

        // Each name counts only in its own directory: a `config.toml` next
        // to the target, or a `tuxedo.toml` next to the link, is unrelated.
        let (_, targets) = watch_targets(&path).expect("targets");
        let modified =
            |p: PathBuf| Event::new(EventKind::Modify(notify::event::ModifyKind::Any)).add_path(p);
        assert!(is_relevant(
            &modified(link_dir.join("config.toml")),
            &targets
        ));
        assert!(is_relevant(
            &modified(real_dir.join("tuxedo.toml")),
            &targets
        ));
        assert!(!is_relevant(
            &modified(real_dir.join("config.toml")),
            &targets
        ));
        assert!(!is_relevant(
            &modified(link_dir.join("tuxedo.toml")),
            &targets
        ));

        // An edit to the target, a change the link directory never sees,
        // still signals a reload.
        let rx = spawn(path).expect("start watcher");
        fs::write(real_dir.join("tuxedo.toml"), "theme = \"Dawn\"\n").expect("edit target");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(()));
        drop(rx);
        let _ = fs::remove_dir_all(dir);
    }
}
