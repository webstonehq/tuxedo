#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("tuxedo-serve-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create sandbox");
        std::fs::write(dir.join("todo.txt"), "").expect("seed todo.txt");
        Self { dir }
    }

    fn pidfile(&self) -> PathBuf {
        self.dir.join("state/tuxedo/serve.pid")
    }

    fn todo(&self) -> PathBuf {
        self.dir.join("todo.txt")
    }

    fn serve(&self, sub: &str) -> Output {
        self.run_in(&self.dir, &["serve", sub])
    }

    /// Run `tuxedo args` from `cwd` with this sandbox's env.
    fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tuxedo"))
            .args(args)
            .current_dir(cwd)
            .env("TODO_FILE", self.todo())
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("HOME", &self.dir)
            .output()
            .expect("run tuxedo serve")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Never leave a detached server behind, even when an assertion failed.
        let _ = self.serve("stop");
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn pid_in(pidfile: &Path) -> String {
    let body = std::fs::read_to_string(pidfile).expect("read pidfile");
    body.lines()
        .find_map(|l| l.strip_prefix("pid="))
        .expect("pid line")
        .to_string()
}

#[test]
fn start_status_stop_lifecycle() {
    let sb = Sandbox::new("lifecycle");

    let status = sb.serve("status");
    assert_eq!(status.status.code(), Some(1));
    assert!(stdout(&status).contains("not running"));

    let start = sb.serve("start");
    assert_eq!(start.status.code(), Some(0), "{start:?}");
    let out = stdout(&start);
    assert!(out.contains("capture server started"), "{out}");
    assert!(out.contains("/t/"), "URL printed: {out}");
    assert!(
        out.contains('▀') || out.contains('▄') || out.contains('█'),
        "QR printed"
    );
    assert!(sb.pidfile().exists());
    let pid = pid_in(&sb.pidfile());

    let status = sb.serve("status");
    assert_eq!(status.status.code(), Some(0));
    assert!(stdout(&status).contains(&format!("pid {pid}")));
    assert!(stdout(&status).contains("/t/"));

    // A second start reports the running server rather than spawning another.
    let again = sb.serve("start");
    assert_eq!(again.status.code(), Some(0));
    assert!(stdout(&again).contains("already running"));
    assert_eq!(pid_in(&sb.pidfile()), pid);

    // The headless server drains inbox.txt into todo.txt on its own.
    std::fs::write(sb.dir.join("inbox.txt"), "buy milk\n").expect("write inbox");
    wait_for("the inbox drain", || {
        std::fs::read_to_string(sb.todo()).is_ok_and(|b| b.contains("buy milk"))
    });

    let stop = sb.serve("stop");
    assert_eq!(stop.status.code(), Some(0), "{stop:?}");
    assert!(stdout(&stop).contains("stopped"));
    assert!(!sb.pidfile().exists());

    let status = sb.serve("status");
    assert_eq!(status.status.code(), Some(1));
    let stop = sb.serve("stop");
    assert_eq!(stop.status.code(), Some(0));
    assert!(stdout(&stop).contains("not running"));
}

#[test]
fn stale_pidfile_is_discarded_without_signalling() {
    let sb = Sandbox::new("stale");
    let pidfile = sb.pidfile();
    std::fs::create_dir_all(pidfile.parent().expect("pidfile parent")).expect("state dir");
    // Our own pid on a port nobody serves: `stop` must not signal us.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port")
        .port();
    std::fs::write(
        &pidfile,
        format!(
            "pid={}\nport={port}\ntoken={}\nurl=http://127.0.0.1:{port}/\ntodo={}\n",
            std::process::id(),
            "a".repeat(64),
            sb.todo().display()
        ),
    )
    .expect("write stale pidfile");

    let stop = sb.serve("stop");
    assert_eq!(stop.status.code(), Some(0));
    assert!(stdout(&stop).contains("not running"));
    assert!(!pidfile.exists(), "stale pidfile removed");
}

#[test]
fn unknown_subcommand_is_a_usage_error() {
    let sb = Sandbox::new("usage");
    let out = sb.serve("restart");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("tuxedo serve start"));
}

#[test]
fn search_up_serves_the_ancestor_todo_file() {
    let sb = Sandbox::new("search-up");
    let project = sb.dir.join("project");
    let nested = project.join("src/deep");
    std::fs::create_dir_all(&nested).expect("nested dir");
    std::fs::write(project.join("todo.txt"), "").expect("seed ancestor todo");

    let start = sb.run_in(&nested, &["--search-up", "serve", "start"]);
    assert_eq!(start.status.code(), Some(0), "{start:?}");
    let pidfile = std::fs::read_to_string(sb.pidfile()).expect("read pidfile");
    let todo_line = pidfile
        .lines()
        .find_map(|l| l.strip_prefix("todo="))
        .expect("todo line");
    assert!(
        todo_line.ends_with("project/todo.txt"),
        "served {todo_line}, not the ancestor"
    );
    std::fs::write(project.join("inbox.txt"), "from phone\n").expect("write inbox");
    wait_for("the ancestor inbox drain", || {
        std::fs::read_to_string(project.join("todo.txt")).is_ok_and(|b| b.contains("from phone"))
    });
    assert_eq!(
        std::fs::read_to_string(sb.todo()).expect("read env todo"),
        ""
    );
}
