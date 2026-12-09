use std::path::PathBuf;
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

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tuxedo"))
            .args(args)
            .current_dir(&self.0)
            .env("TODO_FILE", self.0.join("todo.txt"))
            .env("DONE_FILE", self.0.join("done.txt"))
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
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tuxedo"))
            .args(args)
            .current_dir(&local)
            .env("TODO_FILE", global.join("todo.txt"))
            .env("DONE_FILE", global.join("done.txt"))
            .env("TUXEDO_NO_UPDATE_CHECK", "1")
            .stdin(Stdio::null())
            .output()
            .expect("run tuxedo")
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

fn run_in(dir: &std::path::Path, xdg: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tuxedo"))
        .args(args)
        .current_dir(dir)
        .env_remove("TODO_FILE")
        .env_remove("TODO_DIR")
        .env_remove("DONE_FILE")
        .env("XDG_CONFIG_HOME", xdg)
        .env("XDG_CACHE_HOME", xdg)
        .env("XDG_STATE_HOME", xdg)
        .env("TUXEDO_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null())
        .output()
        .expect("run tuxedo")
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
        Command::new(env!("CARGO_BIN_EXE_tuxedo"))
            .args(args)
            .current_dir(&nested)
            .env("TODO_FILE", global.join("todo.txt"))
            .env("DONE_FILE", global.join("done.txt"))
            .env("XDG_CONFIG_HOME", &xdg)
            .env("XDG_CACHE_HOME", &xdg)
            .env("XDG_STATE_HOME", &xdg)
            .env("TUXEDO_NO_UPDATE_CHECK", "1")
            .stdin(Stdio::null())
            .output()
            .expect("run tuxedo")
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
