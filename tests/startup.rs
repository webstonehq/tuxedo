use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "tuxedo-startup-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("create test directory");
        Self(path)
    }

    /// Per-sandbox home/XDG/temp dir, kept beside the sandbox so the
    /// "creates no files" assertions only see what tuxedo wrote there.
    fn env_dir(&self) -> PathBuf {
        self.0.with_extension("env")
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuxedo"));
        cmd.args(args)
            .current_dir(&self.0)
            .env("TODO_FILE", self.0.join("todo.txt"))
            .env("DONE_FILE", self.0.join("done.txt"));
        isolate(&mut cmd, &self.env_dir());
        cmd.output().expect("run tuxedo")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        let _ = std::fs::remove_dir_all(self.env_dir());
    }
}

/// Point every per-user location (`HOME`, `XDG_*`, `TMPDIR`, the add-on
/// dir) into `env`, so a test never reads or writes the developer's own
/// config, cache, state, add-ons, or temp sample.
fn isolate(cmd: &mut Command, env: &Path) {
    std::fs::create_dir_all(env.join("tmp")).expect("create test temp dir");
    cmd.env("HOME", env.join("home"))
        .env("XDG_CONFIG_HOME", env)
        .env("XDG_CACHE_HOME", env)
        .env("XDG_STATE_HOME", env)
        .env("TMPDIR", env.join("tmp"))
        .env("TODO_ACTIONS_DIR", env.join("actions"))
        .env("TUXEDO_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null());
}

#[test]
fn help_alias_works_without_a_terminal_or_creating_a_file() {
    let sandbox = Sandbox::new();
    let help = sandbox.run(&["help"]);
    let flag = sandbox.run(&["--help"]);
    assert!(help.status.success());
    assert!(flag.status.success());
    assert_eq!(help.stdout, flag.stdout);
    assert!(String::from_utf8_lossy(&help.stdout).contains("usage: tuxedo"));
    assert_eq!(std::fs::read_dir(&sandbox.0).unwrap().count(), 0);
}

#[test]
fn interactive_startup_without_terminal_exits_cleanly_before_creating_files() {
    let sandbox = Sandbox::new();
    for args in [&[][..], &["new-tasks.txt"][..], &["--sample"][..]] {
        let output = sandbox.run(args);
        assert_eq!(output.status.code(), Some(1), "args: {args:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("requires a terminal"), "{error}");
        assert!(!error.contains("panicked"), "{error}");
        assert_eq!(std::fs::read_dir(&sandbox.0).unwrap().count(), 0);
    }
}

#[test]
fn headless_list_keeps_working_and_preserves_tasks() {
    let sandbox = Sandbox::new();
    let tasks = "Check startup regression +tuxedo\n";
    std::fs::write(sandbox.0.join("todo.txt"), tasks).unwrap();
    let output = sandbox.run(&["ls"]);
    assert!(output.status.success(), "{:?}", output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("Check startup regression"));
    assert_eq!(
        std::fs::read_to_string(sandbox.0.join("todo.txt")).unwrap(),
        tasks
    );
}

#[test]
fn ls_prints_date_only_and_timed_due_lines_verbatim() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.0.join("todo.txt"),
        "b plain due:2026-06-01\na timed due:2026-06-01T09:00\n",
    )
    .expect("seed todo file");

    let ls = sandbox.run(&["ls"]);
    assert!(ls.status.success());
    let stdout = String::from_utf8_lossy(&ls.stdout);
    let rows: Vec<&str> = stdout.lines().take(2).collect();
    assert_eq!(
        rows,
        ["2 a timed due:2026-06-01T09:00", "1 b plain due:2026-06-01"]
    );

    let json = sandbox.run(&["--json", "ls"]);
    let stdout = String::from_utf8_lossy(&json.stdout);
    assert!(
        stdout.contains(r#""due":"2026-06-01","due_time":null"#),
        "{stdout}"
    );
    assert!(
        stdout.contains(r#""due":"2026-06-01","due_time":"09:00""#),
        "{stdout}"
    );
}

#[test]
fn local_todo_txt_takes_precedence_over_env_and_archives_beside_it() {
    let sandbox = Sandbox::new();
    let local = sandbox.0.join("project");
    let global = sandbox.0.join("global");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(local.join("todo.txt"), "x 2026-01-02 local done task\n").unwrap();
    std::fs::write(global.join("todo.txt"), "global task\n").unwrap();
    let xdg = sandbox.0.join("xdg");
    let run = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuxedo"));
        cmd.args(args)
            .current_dir(&local)
            .env("TODO_FILE", global.join("todo.txt"))
            .env("DONE_FILE", global.join("done.txt"));
        isolate(&mut cmd, &xdg);
        cmd.output().expect("run tuxedo")
    };

    let ls = run(&["ls"]);
    assert!(ls.status.success(), "{ls:?}");
    let out = String::from_utf8_lossy(&ls.stdout);
    assert!(out.contains("local done task"), "{out}");
    assert!(!out.contains("global task"), "{out}");

    let archive = run(&["archive"]);
    assert!(archive.status.success(), "{archive:?}");
    assert!(
        std::fs::read_to_string(local.join("done.txt"))
            .unwrap()
            .contains("local done task")
    );
    assert!(!global.join("done.txt").exists());
    assert_eq!(
        std::fs::read_to_string(global.join("todo.txt")).unwrap(),
        "global task\n"
    );
}

fn run_in(dir: &Path, xdg: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuxedo"));
    cmd.args(args)
        .current_dir(dir)
        .env_remove("TODO_FILE")
        .env_remove("TODO_DIR")
        .env_remove("DONE_FILE");
    isolate(&mut cmd, xdg);
    cmd.output().expect("run tuxedo")
}

#[test]
fn search_up_finds_todo_txt_in_an_ancestor_directory() {
    let sandbox = Sandbox::new();
    let root = sandbox.0.join("project");
    let nested = root.join("src/deep");
    let xdg = sandbox.0.join("xdg");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();
    std::fs::write(root.join("todo.txt"), "x 2026-01-02 ancestor task\n").unwrap();

    // Without the flag the nested dir has no todo.txt: the sample is used.
    let plain = run_in(&nested, &xdg, &["ls"]);
    assert!(plain.status.success(), "{plain:?}");
    assert!(!String::from_utf8_lossy(&plain.stdout).contains("ancestor task"));

    let ls = run_in(&nested, &xdg, &["--search-up", "lsa"]);
    assert!(ls.status.success(), "{ls:?}");
    assert!(String::from_utf8_lossy(&ls.stdout).contains("ancestor task"));

    // Archiving lands in the found file's sibling done.txt.
    let archive = run_in(&nested, &xdg, &["--search-up", "archive"]);
    assert!(archive.status.success(), "{archive:?}");
    assert!(
        std::fs::read_to_string(root.join("done.txt"))
            .unwrap()
            .contains("ancestor task")
    );
    assert!(!nested.join("todo.txt").exists());
}

#[test]
fn search_up_ancestor_wins_over_env_and_ignores_done_file() {
    let sandbox = Sandbox::new();
    let root = sandbox.0.join("project");
    let nested = root.join("a/b");
    let global = sandbox.0.join("global");
    let xdg = sandbox.0.join("xdg");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();
    std::fs::write(root.join("todo.txt"), "x 2026-01-02 ancestor done task\n").unwrap();
    std::fs::write(global.join("todo.txt"), "global task\n").unwrap();
    let run = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuxedo"));
        cmd.args(args)
            .current_dir(&nested)
            .env("TODO_FILE", global.join("todo.txt"))
            .env("DONE_FILE", global.join("done.txt"));
        isolate(&mut cmd, &xdg);
        cmd.output().expect("run tuxedo")
    };

    let ls = run(&["--search-up", "lsa"]);
    assert!(ls.status.success(), "{ls:?}");
    let out = String::from_utf8_lossy(&ls.stdout);
    assert!(out.contains("ancestor done task"), "{out}");
    assert!(!out.contains("global task"), "{out}");

    let archive = run(&["--search-up", "archive"]);
    assert!(archive.status.success(), "{archive:?}");
    assert!(
        std::fs::read_to_string(root.join("done.txt"))
            .unwrap()
            .contains("ancestor done task")
    );
    assert!(!global.join("done.txt").exists());
    assert_eq!(
        std::fs::read_to_string(global.join("todo.txt")).unwrap(),
        "global task\n"
    );
}

#[test]
fn search_parent_dirs_config_enables_search_up() {
    let sandbox = Sandbox::new();
    let root = sandbox.0.join("project");
    let nested = root.join("a/b");
    let xdg = sandbox.0.join("xdg");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(xdg.join("tuxedo")).unwrap();
    std::fs::write(
        xdg.join("tuxedo/config.toml"),
        "search_parent_dirs = true\n",
    )
    .unwrap();
    std::fs::write(root.join("todo.txt"), "configured ancestor task\n").unwrap();

    let ls = run_in(&nested, &xdg, &["ls"]);
    assert!(ls.status.success(), "{ls:?}");
    assert!(String::from_utf8_lossy(&ls.stdout).contains("configured ancestor task"));
}

#[test]
fn local_todo_that_is_the_env_file_archives_into_done_file() {
    let sandbox = Sandbox::new();
    let todo_dir = sandbox.0.join("todo");
    let nested = todo_dir.join("sub");
    let xdg = sandbox.0.join("xdg");
    std::fs::create_dir_all(&nested).unwrap();
    let run = |dir: &Path, args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuxedo"));
        cmd.args(args)
            .current_dir(dir)
            .env_remove("TODO_FILE")
            .env("TODO_DIR", &todo_dir)
            .env("DONE_FILE", todo_dir.join("archive.txt"));
        isolate(&mut cmd, &xdg);
        cmd.output().expect("run tuxedo")
    };

    // From the env dir itself, and found by search-up from a subdirectory.
    for (dir, args, task) in [
        (&todo_dir, &["archive"][..], "first"),
        (&nested, &["--search-up", "archive"][..], "second"),
    ] {
        std::fs::write(todo_dir.join("todo.txt"), format!("x 2026-01-02 {task}\n")).unwrap();
        let out = run(dir, args);
        assert!(out.status.success(), "{out:?}");
        assert!(
            std::fs::read_to_string(todo_dir.join("archive.txt"))
                .unwrap()
                .contains(task)
        );
        assert!(!todo_dir.join("done.txt").exists());
    }
}

#[test]
fn sync_vdir_without_a_todo_file_refuses_and_leaves_the_vdir_alone() {
    let sandbox = Sandbox::new();
    let cwd = sandbox.0.join("cwd");
    let xdg = sandbox.0.join("xdg");
    let vdir = sandbox.0.join("vdir");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(xdg.join("tuxedo")).unwrap();
    std::fs::create_dir_all(&vdir).unwrap();
    std::fs::write(
        xdg.join("tuxedo/config.toml"),
        format!("vdir = \"{}\"\n", vdir.display()),
    )
    .unwrap();
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
               UID:real-task\r\nSUMMARY:real task\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\n\
               END:VCALENDAR\r\n";
    std::fs::write(vdir.join("real-task.ics"), ics).unwrap();

    for args in [&["sync-vdir"][..], &["sync-vdir", "--dry-run"][..]] {
        let out = run_in(&cwd, &xdg, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("no todo.txt found"), "{stderr}");
    }
    let entries: Vec<_> = std::fs::read_dir(&vdir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["real-task.ics"]);
    assert_eq!(
        std::fs::read_to_string(vdir.join("real-task.ics")).unwrap(),
        ics
    );
    assert!(!xdg.join("tmp/tuxedo-sample.txt").exists());
}

#[test]
fn mutating_commands_without_a_todo_file_refuse_but_ls_shows_the_sample() {
    let sandbox = Sandbox::new();
    let cwd = sandbox.0.join("cwd");
    let xdg = sandbox.0.join("xdg");
    std::fs::create_dir_all(&cwd).unwrap();
    for args in [
        &["add", "lost task"][..],
        &["do", "1"][..],
        &["archive"][..],
        &["edit", "1"][..],
    ] {
        let out = run_in(&cwd, &xdg, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("no todo.txt found"),
            "{args:?}: {out:?}"
        );
        assert!(!xdg.join("tmp/tuxedo-sample.txt").exists(), "{args:?}");
    }
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);

    let ls = run_in(&cwd, &xdg, &["ls"]);
    assert!(ls.status.success(), "{ls:?}");
    assert!(!String::from_utf8_lossy(&ls.stdout).is_empty());
    assert!(xdg.join("tmp/tuxedo-sample.txt").exists());
}
