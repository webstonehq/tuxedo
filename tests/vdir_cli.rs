use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "tuxedo-vdir-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("tasks")).expect("create vdir");
        std::fs::create_dir_all(root.join("config/tuxedo")).expect("create config dir");
        std::fs::write(
            root.join("config/tuxedo/config.toml"),
            format!("vdir = \"{}\"\n", root.join("tasks").display()),
        )
        .expect("write config");
        std::fs::write(root.join("todo.txt"), "Pay rent +home\n").expect("seed todo");
        Self(root)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.0, args)
    }

    fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tuxedo"))
            .args(args)
            .current_dir(cwd)
            .env("TODO_FILE", self.path("todo.txt"))
            .env("DONE_FILE", self.path("done.txt"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("TUXEDO_NO_UPDATE_CHECK", "1")
            .stdin(Stdio::null())
            .output()
            .expect("run tuxedo")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ics_count(dir: &Path) -> usize {
    std::fs::read_dir(dir).expect("read vdir").count()
}

#[test]
fn sync_vdir_uses_configured_dir_and_state_home() {
    let sb = Sandbox::new();

    let dry = sb.run(&["sync-vdir", "--dry-run", "--json"]);
    assert_eq!(dry.status.code(), Some(0), "{dry:?}");
    let out = String::from_utf8_lossy(&dry.stdout);
    assert!(out.contains("\"dry_run\":true"), "{out}");
    assert!(out.contains("\"op\":\"create-vdir\""), "{out}");
    assert_eq!(ics_count(&sb.path("tasks")), 0);
    assert!(!sb.path("state").exists());

    let first = sb.run(&["--json", "sync-vdir"]);
    assert_eq!(first.status.code(), Some(0), "{first:?}");
    assert!(String::from_utf8_lossy(&first.stdout).contains("\"uids_assigned\":1"));
    assert_eq!(ics_count(&sb.path("tasks")), 1);
    assert_eq!(ics_count(&sb.path("state/tuxedo/vdir")), 1);
    let todo = std::fs::read_to_string(sb.path("todo.txt")).expect("read todo");
    assert!(todo.starts_with("Pay rent +home uid:"), "{todo}");

    let second = sb.run(&["sync-vdir"]);
    assert_eq!(second.status.code(), Some(0), "{second:?}");
    assert!(String::from_utf8_lossy(&second.stdout).contains("already in sync"));
}

#[test]
fn dry_run_is_rejected_for_other_commands() {
    let sb = Sandbox::new();
    let out = sb.run(&["--dry-run", "add", "x"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        std::fs::read_to_string(sb.path("todo.txt")).expect("read todo"),
        "Pay rent +home\n"
    );
}

#[cfg(unix)]
#[test]
fn search_up_syncs_the_ancestor_file_and_an_addon_cannot_shadow_sync_vdir() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    // An add-on named like the command must not run.
    let actions = sb.path("actions");
    std::fs::create_dir_all(&actions).expect("actions dir");
    std::fs::write(
        actions.join("sync-vdir"),
        "#!/bin/sh\necho hijacked\nexit 9\n",
    )
    .expect("write add-on");
    std::fs::set_permissions(
        actions.join("sync-vdir"),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("chmod add-on");
    let project = sb.path("project");
    let nested = project.join("deep");
    std::fs::create_dir_all(&nested).expect("nested dir");
    std::fs::write(project.join("todo.txt"), "Ancestor task\n").expect("seed ancestor");

    let out = Command::new(env!("CARGO_BIN_EXE_tuxedo"))
        .args(["--search-up", "sync-vdir"])
        .current_dir(&nested)
        .env("TODO_ACTIONS_DIR", &actions)
        .env("TODO_FILE", sb.path("todo.txt"))
        .env("DONE_FILE", sb.path("done.txt"))
        .env("XDG_CONFIG_HOME", sb.path("config"))
        .env("XDG_STATE_HOME", sb.path("state"))
        .env("TUXEDO_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null())
        .output()
        .expect("run tuxedo");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("hijacked"));
    let synced = std::fs::read_to_string(project.join("todo.txt")).expect("read ancestor");
    assert!(synced.starts_with("Ancestor task uid:"), "{synced}");
    assert_eq!(
        std::fs::read_to_string(sb.path("todo.txt")).expect("read env todo"),
        "Pay rent +home\n"
    );
}
